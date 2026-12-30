//! What a context of the engine draws and dispatches, recorded into lists of ours (`docs/PC_RENDER.md`, "The recorder").
//!
//! One recorder for each context of the engine, used by the thread that has the context. At a draw it reads the state passes stored in the
//! context ([`super::engine`]), compares it with what its list has, and sets what differs. The engine's bits say only which of its tables
//! changed; everything else is read again each time, so nothing can be forgotten because a bit was missed.
//!
//! **Lists.** A list of ours is one of the things a list of the engine's has its queue do (its *token*: the engine goes on taking, closing and
//! publishing those; [`super::submit`]). Before the engine puts a wait or a write into its list, ours is ended ([`Recorder::end`]): what is
//! drawn then comes behind it, in the next one.
//!
//! **Tables.** A program's word for a table says where the words of its entries lie ([`super::views`]). A ready table of the engine's is a
//! run of persistent records, whose words are always there. One the engine would put together for the draw becomes a run of words of ours:
//! the slot of each persistent view, the short address of constants and raw bytes in the engine's arena, and a slot of the ring for the few
//! other views made for one draw.
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Acquire, Ordering::Relaxed, Ordering::Release};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use super::ends::Ends;
use super::engine::{self, Engine, Pipe, Roots, at, block};
use super::fast::Map;
use super::kept::Kept;
use super::clock;
use super::crash;
use super::created;
use super::layouts::{self, Bound, Range, Tracker};
use super::listing;
use super::panes;
use super::parts::{self, Parts};
use super::pipelines::{Made, Rectangles};
use super::plan::{Plan, Run, Source, StagePlan, TableWords, WordsAt};
use super::programs::{Program, Programs};
use super::rays::Rays;
use super::records::Says;
use super::resources::{self, Name, What};
use super::rr;
use super::slow;
use super::space::{Space, Wants};
use super::targets::Targets;
use super::textures::{Shape, Tex, Textures};
use super::waits::{self, Wait};
use super::decode::BufferView;
use super::views::{BLOCK, Blocks, Mapped, NULL, RawView, SYSTEM, TITLE, Views, WORDS, short_word};
use crate::d3d::err;
use crate::title::get;

/// A piece of the tables' buffer a recorder writes words and constants to.
const PIECE: u64 = 64 << 10;
/// Zeros that stand for constants and raw bytes nobody bound.
const NOTHING: u64 = 1 << 20;
/// No slot, no place, no value.
const NONE: u32 = u32::MAX;
/// Bytes that are written down of what a program that is looked at reads.
const LOOKED: u64 = 4096;
/// Entries of a table whose layout does not say how many it has.
const UNSAID: u32 = 64;

/// A list of ours that is being recorded.
pub(crate) struct Open {
    pub(crate) list: ID3D12GraphicsCommandList7,
    /// Whatever the lists' keeper wants to know it by.
    pub(crate) number: usize,
    /// Its number in a frame that is written down ([`listing`]).
    pub(crate) name: u64,
    /// The kinds of its work, while the card's time is taken ([`clock`]).
    pub(crate) marks: Vec<u64>,
    /// What its markers stand for, while the runtime keeps its commands ([`crash`]).
    pub(crate) crumbs: Vec<String>,
    /// Async `COPY`-queue readbacks sourced by this list.
    pub(crate) readbacks: Vec<super::readback_queue::ReadbackBatch>,
    /// `None` for raw or externally recorded lists: no proof of independence from DMA.
    pub(crate) rb_uses: Option<super::readback_queue::Uses>,
}

/// Borrow only the open list, leaving other recorder fields free to change. The recorder
/// owns the interface until the list closes, including across a failed draw or dispatch.
#[inline]
pub(super) fn commands(open: &Option<Open>) -> &ID3D12GraphicsCommandList7 {
    &open.as_ref().expect("a list is open").list
}

/// What the engine says of textures' states and of memory.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Said {
    /// It wants a texture in a state for the first time in its segment (`written`: shaders write it).
    First { object: usize, range: [u16; 3], written: bool },
    /// A barrier: what waits for what, the layouts before and after, the texture, the part.
    Texture { sync: [u32; 2], access: [u32; 2], layouts: [u32; 2], object: usize, sub: [u32; 6] },
    /// The same for a buffer.
    Memory { sync: [u32; 2], access: [u32; 2] },
    /// What nobody knows: all memory.
    Everything,
}

/// What the engine says outside a draw or dispatch of ours, from inside functions of its own that a recorder calls or that call one: it is
/// written down here, and the recorder reads it before the next thing it records.
#[derive(Default)]
pub(crate) struct Inbox(Mutex<Vec<Said>>, AtomicBool);

impl Inbox {
    pub(crate) fn put(&self, said: impl IntoIterator<Item = Said>) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).extend(said);
        self.1.store(true, Release);
    }
    fn take_into(&self, out: &mut Vec<Said>) {
        if self.1.load(Acquire) && self.1.swap(false, Acquire) {
            out.append(&mut self.0.lock().unwrap_or_else(|e| e.into_inner()));
        }
    }
}

/// The barriers that wait in the engine's block at `b`; they are taken out of it.
///
/// # Safety
/// `b` is a block of a context of the engine's, on the thread that records into it.
pub(crate) unsafe fn waiting(b: usize) -> Vec<Said> {
    let mut said = Vec::new();
    // SAFETY: the caller's.
    unsafe { waiting_into(b, &mut said) };
    said
}

/// The same into a list that may already have room.
///
/// # Safety
/// As [`waiting`].
pub(crate) unsafe fn waiting_into(b: usize, said: &mut Vec<Said>) {
    // SAFETY: the caller's; groups and records as the engine wrote them ([`block`]).
    unsafe {
        let groups = get::<u32>(b + block::GROUP_COUNT);
        if groups == 0 {
            return;
        }
        for g in 0..groups as usize {
            let group = b + block::GROUPS + 16 * g;
            let (kind, count, records) = (get::<u32>(group), get::<u32>(group + 4), get::<usize>(group + 8));
            let len = match kind {
                1 if records != 0 => 64,
                2 if records != 0 => 40,
                _ => {
                    said.push(Said::Everything);
                    continue;
                }
            };
            said.extend((0..count as usize).map(|i| {
                let record = records + len * i;
                let (sync, access) = (get(record), get(record + 8));
                if kind == 2 {
                    return Said::Memory { sync, access };
                }
                Said::Texture { sync, access, layouts: get(record + 16), object: get(record + 24), sub: get(record + 32) }
            }));
        }
        ((b + block::GROUP_COUNT) as *mut [u64; 2]).write([0; 2]);
        ((b + block::GROUP_ROOM) as *mut u64).write(0);
    }
}

/// Who keeps our lists and runs them in the engine's order ([`super::submit`]).
pub(crate) trait Lists: Send + Sync {
    /// `compute`: for the context of a compute queue.
    fn open(&self, compute: bool) -> Result<Open, String>;
    /// The list is closed and runs in front of the engine's list `token`.
    fn send(&self, open: Open, token: usize);
    /// Nothing in it is worth running.
    fn waste(&self, open: Open);
    /// Runs `f` when there is no list that was begun and that the card is not through with; none is begun meanwhile. An error: it did not come to
    /// that soon; so many were not sent yet, and so many the card had.
    fn still(&self, f: &mut dyn FnMut()) -> Result<(), [usize; 2]>;
    /// Whether the card is through with every list that was begun before `when`, and none of those is still being recorded.
    fn through(&self, when: Instant) -> bool;
    /// Optional async `COPY` queue for offloading `rows_in_place` PCIe readbacks.
    fn readback_queue(&self) -> Option<&super::readback_queue::ReadbackQueue> {
        None
    }
}

/// Everything recorders share.
pub(crate) struct Renderer {
    pub(crate) device: ID3D12Device,
    pub(crate) engine: Engine,
    pub(crate) space: Arc<Space>,
    pub(crate) textures: Arc<Textures>,
    pub(crate) views: Arc<Views>,
    /// Pieces of the tables' buffer behind the persistent words.
    pieces: Blocks,
    pub(crate) programs: Programs,
    pub(crate) lists: Arc<dyn Lists>,
    pub(crate) ends: Ends,
    uploads: Uploads,
    queries: Queries,
    /// Indirect arguments: draws, indexed draws, dispatches, mesh draws.
    signatures: [ID3D12CommandSignature; 4],
    parts: Parts,
    nothing: Mapped,
    pub(crate) kept: Kept,
    pub(crate) rays: Arc<Rays>,
    pub(crate) counts: Counts,
    whys: Mutex<HashMap<String, u64>>,
}

/// Makes the numbers since the start ([`Counts`], for all recorders) and those a recorder has counted since it gave its own in ([`Tally`]). A line
/// of the processor's cache that several threads write costs each of them more than the work that is counted there.
macro_rules! counts {
    ($($(#[$doc:meta])* $name:ident,)*) => {
        /// Since the start.
        #[derive(Default)]
        pub(crate) struct Counts {
            $($(#[$doc])* pub(crate) $name: AtomicU64,)*
        }

        #[derive(Default)]
        pub(crate) struct Tally {
            $($name: u64,)*
        }

        impl Counts {
            fn take(&self, tally: &mut Tally) {
                let t = std::mem::take(tally);
                $(if t.$name != 0 {
                    self.$name.fetch_add(t.$name, Relaxed);
                })*
            }
        }
    };
}

counts! {
    /// Calls with barriers, the layouts they change, and of those what a list began with and what copies did.
    barriers,
    changes,
    entered,
    handed,
    draws,
    dispatches,
    indirect,
    clears,
    /// Those of a depth or stencil through a view that only tests it: nothing is cleared.
    kept,
    copies,
    lists,
    wasted,
    /// Left out: no target or no program (those the engine has not made a pipeline for yet: it leaves them out too), a quad mask that
    /// leaves nothing.
    left_out,
    not_made,
    masked,
    /// Tables put together for a draw, their words, and ready ones that needed words of their own.
    tables,
    table_words,
    ready_copied,
    /// Those whose words were in the tables' buffer already, and how many that spared.
    tables_reused,
    words_reused,
    /// The same for a program's words behind a constant view.
    spills_reused,
    /// Tables the engine has made itself, bound anew.
    ready,
    runs,
    /// Calls of the driver for those.
    run_copies,
    runs_kept,
    /// Those that lie in a row already, and those another draw of the frame had copied.
    runs_in_place,
    runs_again,
    /// Entries of ready tables the engine has written.
    ready_written,
    /// Constants copied for a list, and their bytes.
    beside,
    beside_bytes,
}

impl Renderer {
    #[expect(clippy::too_many_arguments, reason = "the parts it is made of")]
    pub(crate) fn new(
        device: &ID3D12Device,
        engine: Engine,
        space: Arc<Space>,
        textures: Arc<Textures>,
        views: Arc<Views>,
        programs: Programs,
        lists: Arc<dyn Lists>,
    ) -> Result<Renderer, String> {
        let signature = |kind, stride| {
            let argument = D3D12_INDIRECT_ARGUMENT_DESC { Type: kind, ..Default::default() };
            let desc = D3D12_COMMAND_SIGNATURE_DESC { ByteStride: stride, NumArgumentDescs: 1, pArgumentDescs: &argument, NodeMask: 0 };
            let mut s: Option<ID3D12CommandSignature> = None;
            // SAFETY: the description lives for the call.
            unsafe { device.CreateCommandSignature(&desc, None, &mut s) }.map_err(err("an indirect signature"))?;
            s.ok_or_else(|| "no indirect signature".to_owned())
        };
        let of = Arc::downgrade(&views);
        textures.on_birth(Box::new(move |object| {
            if let Some(views) = of.upgrade() {
                views.born(object);
            }
        }));
        let of = Arc::downgrade(&space);
        textures.on_leaving(Box::new(move |address, len| {
            if let Some(space) = of.upgrade() {
                space.no_longer(address, len);
            }
        }));
        let (of, all) = (Arc::downgrade(&views), lists.clone());
        textures.on_want_of_room(Box::new(move |these| {
            all.still(&mut || {
                if let Some(views) = of.upgrade() {
                    views.let_go_of(these);
                }
            })
        }));
        let of = Arc::downgrade(&views);
        textures.on_stale(Box::new(move |these| {
            if let Some(views) = of.upgrade() {
                views.release_stale(these);
            }
        }));
        let rays = Arc::new(Rays::new(device, space.mapper())?);
        views.set_rays(rays.clone());
        Ok(Renderer {
            signatures: [
                signature(D3D12_INDIRECT_ARGUMENT_TYPE_DRAW, 16)?,
                signature(D3D12_INDIRECT_ARGUMENT_TYPE_DRAW_INDEXED, 20)?,
                signature(D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH, 12)?,
                signature(D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH_MESH, 12)?,
            ],
            parts: Parts::new(device)?,
            pieces: Blocks::new((views.tables.bytes - WORDS) / PIECE),
            nothing: Mapped::new(device, NOTHING)?,
            kept: Kept::new(space.clone()),
            rays,
            uploads: Uploads::new(device),
            queries: Queries::default(),
            device: device.clone(),
            engine,
            space,
            textures,
            views,
            programs,
            lists,
            ends: Ends::default(),
            counts: Counts::default(),
            whys: Mutex::default(),
        })
    }

    /// The texture of an object, if something was done with it so far or is now (`written`: shaders are to write it).
    pub(crate) fn texture(&self, object: usize, written: bool) -> Option<Arc<Tex>> {
        let there = self.textures.get(object);
        if there.is_some() || !written {
            return there;
        }
        match resources::what(object) {
            Some(What::Texture { desc, .. }) if Shape::of(&desc).drawn() => self.textures.of(object, &desc),
            _ => None,
        }
    }

    /// The texture of the API object `object` is one the card writes: what is in it is in ours, and not in the title's memory.
    pub(crate) fn draws(&self, object: usize) -> bool {
        let drawn = || matches!(resources::what(object), Some(What::Texture { desc, .. }) if Shape::of(&desc).drawn());
        match self.textures.get(object) {
            Some(t) => !t.depth() && t.title.samples == 1,
            None => drawn(),
        }
    }

    /// Counts why something was not drawn, or not as the engine wants it.
    pub(crate) fn why(&self, why: &str) {
        let mut n = self.whys.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = n.get_mut(why) {
            *c += 1;
        } else if n.len() < 200 {
            tracing::warn!(why, "PC renderer: something is not drawn as the engine wants it (counted from here on)");
            n.insert(why.to_owned(), 1);
        }
    }

    /// The same, and says the first few whole.
    pub(crate) fn why_of(&self, why: &str, what: impl FnOnce() -> String) {
        let first = self.whys.lock().unwrap_or_else(|e| e.into_inner()).get(why).is_none_or(|n| *n < 6);
        if first {
            tracing::info!(what = what(), why, "PC renderer: for example");
        }
        self.why(why);
    }

    /// The bytes at a title address as the card has them now, for people: 16 a line, as words and as numbers.
    fn bytes_at(&self, address: u64, len: u64) -> String {
        let len = len.min(LOOKED) & !3;
        let mut words = vec![0u32; (len / 4) as usize];
        // SAFETY: the room is that large. (Somebody may write the bytes meanwhile: they are for people to look at.)
        if !unsafe { self.space.read(address, words.as_mut_ptr().cast(), len) } {
            return "  no memory\n".into();
        }
        let mut text = String::new();
        for (i, row) in words.chunks(4).enumerate() {
            let hex: Vec<String> = row.iter().map(|w| format!("{w:08x}")).collect();
            let numbers: Vec<String> = row.iter().map(|&w| format!("{:.6e}", f32::from_bits(w))).collect();
            text.push_str(&format!("  {:4x}: {} | {}\n", 16 * i, hex.join(" "), numbers.join(" ")));
        }
        text
    }

    /// Resolves a title view record to its backing texture resource if present.
    ///
    /// # Safety
    /// `record` is a live title view descriptor address or 0.
    pub(crate) unsafe fn texture_shown(&self, record: u64) -> Option<Arc<Tex>> {
        if record == 0 {
            return None;
        }
        // SAFETY: caller guarantees `record` is readable.
        match unsafe { self.views.read(record)? } {
            Says::Shader { resource, .. } | Says::Unordered { resource, .. } => self.textures.get(resource.object),
            Says::Placed { resource, desc, .. } if resource[0] != D3D12_RESOURCE_DIMENSION_BUFFER.0 as u32 => {
                let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                let object = self.textures.target_at(address).or_else(|| self.textures.copied_at(address))?;
                self.textures.get(object)
            }
            _ => None,
        }
    }

    /// What a view's record says, for people.
    ///
    /// # Safety
    /// A record of the engine's, or 0.
    pub(crate) unsafe fn of_record(&self, record: u64) -> String {
        if record == 0 {
            return "-".into();
        }
        let of = |resource: Name| match resource.what() {
            Some(What::Buffer { address, bytes }) => format!("buffer {:#x}+{bytes:#x}", self.space.title_address(address)),
            Some(What::Texture { desc, .. }) => match self.textures.get(resource.object) {
                Some(t) => format!("tex{}", t.id),
                None => format!("file({}x{} format {})", desc[4], desc[6], desc[8]),
            },
            None => format!("nobody's {:#x}", resource.object),
        };
        // SAFETY: the caller's.
        unsafe {
            match self.views.read(record) {
                Some(Says::Constant { address, size }) => format!("{:#x}+{size:#x}", self.space.title_address(address)),
                Some(Says::Shader { resource, desc } | Says::Unordered { resource, desc }) => {
                    let words = desc.filter(|d| d[1] == 1 || self.textures.get(resource.object).is_none());
                    of(resource) + &words.map_or(String::new(), |d| format!("{d:x?}").replace(", ", ","))
                }
                Some(Says::Placed { resource, desc, .. }) => {
                    let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                    let ours = || {
                        let object = self.textures.target_at(address).or_else(|| self.textures.copied_at(address))?;
                        self.textures.get(object).map(|t| format!("tex{}", t.id))
                    };
                    match ours().filter(|_| resource[0] != D3D12_RESOURCE_DIMENSION_BUFFER.0 as u32) {
                        Some(tex) => format!("{tex}@{address:#x}[{:x},{:x}]", desc[0], desc[1]),
                        None => format!("placed({}x{},f{},{address:#x})", resource[4], resource[6], desc[0]),
                    }
                }
                None => format!("nothing{:x?}", get::<[u32; 8]>(record as usize)).replace(", ", ","),
            }
        }
    }

    /// The engine ended a frame. What is given back by the number of frames goes on if it counts ([`super::ends`]).
    pub(crate) fn frame(&self) {
        super::card::look();
        if !self.ends.frame(Instant::now(), |when| self.lists.through(when)) {
            return;
        }
        self.pieces.frame();
        self.kept.frame();
        self.uploads.frame();
        self.space.frame();
        self.textures.frame();
        self.views.frame();
        self.rays.frame();
    }

    pub(crate) fn line(&self) -> String {
        let c = &self.counts;
        let n = |v: &AtomicU64| v.load(Relaxed);
        let mut whys: Vec<(String, u64)> = self.whys.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|(k, v)| (k.clone(), *v)).collect();
        whys.sort_by_key(|(_, c)| std::cmp::Reverse(*c));
        whys.truncate(16);
        format!(
            "recorded: {} draws, {} dispatches ({} of both with arguments of the card's), {} clears ({} of a depth that is only tested: kept), {} copies in {} lists ({} with nothing in them); left out {} ({} of them because the engine has no pipeline for them yet) and {} by \
             their quad mask; {} tables of {} words, {} ready ones ({} copied); {} runs of views copied in {} calls, {} kept, {} in place, {} copied before in the frame; {} entries of ready tables written; {} constants copied for a list ({} KiB); pieces: at most {} a frame, {} too \
             many; {} tables of {} words and {} blocks of constants were there already; {whys:?}",
            n(&c.draws),
            n(&c.dispatches),
            n(&c.indirect),
            n(&c.clears),
            n(&c.kept),
            n(&c.copies),
            n(&c.lists),
            n(&c.wasted),
            n(&c.left_out),
            n(&c.not_made),
            n(&c.masked),
            n(&c.tables),
            n(&c.table_words),
            n(&c.ready),
            n(&c.ready_copied),
            n(&c.runs),
            n(&c.run_copies),
            n(&c.runs_kept),
            n(&c.runs_in_place),
            n(&c.runs_again),
            n(&c.ready_written),
            n(&c.beside),
            n(&c.beside_bytes) >> 10,
            n(&self.pieces.most),
            n(&self.pieces.over),
            n(&c.tables_reused),
            n(&c.words_reused),
            n(&c.spills_reused),
        ) + &format!(
            "; {} barriers with {} changes of layouts ({} at the beginning of a list, {} by a copy)",
            n(&c.barriers),
            n(&c.changes),
            n(&c.entered),
            n(&c.handed)
        )
    }
}

/// What a draw draws.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Work {
    Vertices { count: u32, instances: u32, first: u32 },
    Indices { count: u32, instances: u32, first: u32, base: i32 },
    Groups { count: u32 },
    /// Arguments the card reads at a title address: of [`Work::Vertices`], [`Work::Indices`] or [`Work::Groups`] (0, 1, 3).
    Indirect { kind: usize, address: u64 },
}

/// The pixel program that draws lit windows on distant buildings.
const FAR_WINDOWS: u64 = 0xa09d_cf11_2c93_45a7;
/// Compute shader that sums the exposure histogram immediately after `0xd511_f57a_b09c_0a90` clears it
/// without an explicit engine UAV barrier; without a drain, GPU overlap wipes the histogram mid-sum
/// and drives auto-exposure to blinding white glare.
const EXPOSURE_SUMS: u64 = 0x214c_ae4f_6e1e_f745;

/// Whether a draw waits for preceding dispatches even without an explicit engine barrier.
/// A compute culling dispatch populates the visible window list and indirect draw arguments right
/// before this draw without a covering barrier, causing distant lit windows to stay white or flash at night.
fn waits_for_windows(pixel: Option<u64>, work: Work) -> bool {
    pixel == Some(FAR_WINDOWS) && matches!(work, Work::Indirect { .. })
}

fn exposure_uav_barrier_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !std::env::var("LARP_EXPOSURE_UAV_BARRIER")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
    })
}

fn waits_for_exposure_histogram(compute: Option<u64>) -> bool {
    compute == Some(EXPOSURE_SUMS) && exposure_uav_barrier_enabled()
}

// Encode the unresolved state and persistent-record tag in the slot. Neither sentinel names a
// descriptor. Keeping a cell to 24 bytes matters on every table rebuild.
const UNRESOLVED: u32 = NONE - 1;
/// Base tag in `Cell::slot` encoding a persistent title record `place` (`0..TITLE`) directly during
/// `table()` rebuilds, so `slot_of()`, `bytes_of()`, and `words()` resolve persistent views without
/// `look_up()` or reading unused `SlotMeta::va`.
const PERSISTENT_BASE: u32 = 1 << 30;
const _: () = assert!(super::views::SLOTS <= PERSISTENT_BASE);
const _: () = assert!(PERSISTENT_BASE + super::views::TITLE < UNRESOLVED);

/// Where a table's entry leads.
#[derive(Clone, Copy, Debug)]
struct Cell {
    /// The engine's record (0: nobody bound anything and the layout does not say what stands for it).
    record: u64,
    /// A concrete heap slot (`< PERSISTENT_BASE`), `PERSISTENT_BASE + place` for a persistent title
    /// record, [`UNRESOLVED`] before transient lookup, or [`NONE`] for a resolved transient view
    /// that has no descriptor yet.
    slot: u32,
    /// The word with its short address, 0 where it has none (persistent records: ask their slot).
    short: u32,
    /// Non-constant raw buffer length in bytes (`0` for constants / persistent / other views).
    len: u32,
    /// The card's address of its bytes (0: no bytes).
    va: u64,
}

/// Largest non-constant raw buffer view that compute dispatches bind through a bounded descriptor
/// rather than an unbounded short address (prevents ray-hit instance-row over-reads causing black props in mirrors/windows).
const ONE_ROW: u32 = 64;

fn rows_end() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !std::env::var("LARP_PC_ROWS_END")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
    })
}

/// Skips `PS_BlitColourAndDepth` when it writes cutscene black bars to an upscaled color target
/// paired with a smaller scene depth buffer (prevents a dark/stale strip beneath the top bar; UI redraws bars).
/// Set `LARP_PC_BARS_DEPTH=1` to keep the stock draw.
fn bars_miss([picture, depth]: [[u64; 2]; 2]) -> bool {
    static KEEP: OnceLock<bool> = OnceLock::new();
    let keep = *KEEP.get_or_init(|| std::env::var("LARP_PC_BARS_DEPTH").is_ok_and(|v| v.trim() == "1"));
    !keep && (picture[0] > depth[0] || picture[1] > depth[1])
}

impl Cell {
    /// Returns the persistent title record `place` (`0..TITLE`) if this cell was tagged by `table()`.
    #[inline(always)]
    fn persistent_place(self) -> Option<u32> {
        let place = self.slot.wrapping_sub(PERSISTENT_BASE);
        (place < TITLE).then_some(place)
    }

    /// Short address word, or `0` when a compute dispatch must use a bounded descriptor view.
    #[inline(always)]
    fn short_for(self, dispatch: bool) -> u32 {
        if dispatch && (1..=ONE_ROW).contains(&self.len) && rows_end() { 0 } else { self.short }
    }
}

/// Non-owning pointer into `Recorder::program_cache`, avoiding cross-core `Arc<Program>` refcount
/// atomic traffic on every pipeline switch.
#[derive(Clone, Copy)]
struct ProgramRef(*const Program);

// SAFETY: `Program` is `Send + Sync`, and the owning `Arc<Program>` remains in the same
// `Recorder::program_cache` (which is strictly append-only for the lifetime of the `Recorder`).
unsafe impl Send for ProgramRef {}

const EMPTY: Cell = Cell { record: 0, slot: NULL, short: 0, len: 0, va: 0 };

/// Which table words a cached entry of a table holds: the plan and stage whose special entries it was built for, the
/// title's slot and whether raw views carry their shift.
#[derive(Clone, Copy, PartialEq, Eq)]
struct WordsKey {
    packed: bool,
    plan: usize,
    stage: u32,
    slot: u8,
}

/// A table rebuild gives it a new, never-repeated stamp. Most tables use
/// few distinct runs. Keep the first four here, so single-use tables do
/// not leave unreachable entries in the command list's hash map.
#[derive(Default)]
struct LocalRuns {
    stamp: u64,
    len: usize,
    entries: [(usize, (u32, u32)); 8],
}

/// 8-slot inline ring cache per `Run` pointer to stop alternating materials from thrashing
/// `self.runs` on every draw (`70%` miss rate in single-slot map).
#[derive(Clone, Copy)]
struct RunCache {
    entries: [([u64; 4], (u32, u32)); 8],
    len: u8,
    next: u8,
}

impl Default for RunCache {
    fn default() -> Self {
        Self { entries: [([0; 4], (0, 0)); 8], len: 0, next: 0 }
    }
}

impl RunCache {
    #[inline]
    fn get(&self, stamps: [u64; 4]) -> Option<(u32, u32)> {
        let n = self.len as usize;
        for i in 0..n {
            if self.entries[i].0 == stamps {
                return Some(self.entries[i].1);
            }
        }
        None
    }

    #[inline]
    fn insert(&mut self, stamps: [u64; 4], result: (u32, u32)) {
        let idx = self.next as usize;
        self.entries[idx] = (stamps, result);
        self.next = (self.next + 1) & 7;
        if self.len < 8 {
            self.len += 1;
        }
    }
}

/// Cached cross-frame permanent buffer descriptor (window or shown, SRV or UAV).
#[derive(Clone, Copy)]
struct PersistEntry {
    slot: u32,
    short: u32,
    len: u32,
    va: u64,
    uav_addr: u64,
    uav_bytes: u64,
}

/// Fast-hashed 32-byte raw engine record key (`[u64; 4]` with 1-round XOR-fold instead of 8x `u128` mul).
#[derive(Clone, Copy, PartialEq, Eq)]
struct RecordKey([u64; 4]);

impl RecordKey {
    #[inline]
    fn from_words(w: [u32; 8]) -> Self {
        // SAFETY: `[u32; 8]` and `[u64; 4]` have identical size (32 bytes) and no padding.
        Self(unsafe { std::mem::transmute::<[u32; 8], [u64; 4]>(w) })
    }
}

impl Hash for RecordKey {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        let h = self.0[0].wrapping_mul(0x9e37_79b9_7f4a_7c15)
            ^ self.0[1].rotate_left(17).wrapping_mul(0xbf58_476d_1ce4_e5b9)
            ^ self.0[2].rotate_left(31)
            ^ self.0[3].rotate_left(47);
        state.write_u64(h);
    }
}

/// Fast-hashed short descriptor-run key (`len <= 8`), replacing 9x `u128` muls with 1 mixed `u64`.
#[derive(Clone, Copy, PartialEq, Eq)]
struct CopyKey {
    len: u8,
    words: [u32; 8],
}

impl Hash for CopyKey {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        let mut h = u64::from(self.len);
        h ^= (u64::from(self.words[0]) | (u64::from(self.words[1]) << 32)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        h ^= (u64::from(self.words[2]) | (u64::from(self.words[3]) << 32)).rotate_left(19);
        if self.len > 4 {
            h ^= (u64::from(self.words[4]) | (u64::from(self.words[5]) << 32)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            h ^= (u64::from(self.words[6]) | (u64::from(self.words[7]) << 32)).rotate_left(37);
        }
        state.write_u64(h);
    }
}

/// One of the engine's tables as it is bound now.
#[derive(Default)]
struct Table {
    /// What it was made from: the layout and the ready table's address.
    layout: usize,
    ready: u64,
    dirty: bool,
    /// The slot of the first record of a ready table; [`NONE`]: the cells say what is in it.
    run: u32,
    cells: Vec<Cell>,
    /// A number no other content has (0: there is no table).
    stamp: u64,
    /// Cached upload places for plain/packed table words when a stage has no special entries (`halves`/`numbers` empty).
    plain_words: [Option<u64>; 2],
    /// Words written for it: for whose special entries, and where.
    words: Vec<(WordsKey, u64)>,
    /// Some of its entries are records in the engine's heap, which may change while a list is recorded.
    persistent_cells: bool,
    /// Runs of views that are of this table alone, for as long as it has its stamp.
    local: LocalRuns,
}

impl Table {
    /// Only a resolved cell with a materialized concrete descriptor (`< PERSISTENT_BASE`) can skip lookup.
    #[inline]
    fn bound_slot(&self, entry: u32) -> Option<u32> {
        debug_assert_eq!(self.run, NONE);
        let Some(c) = self.cells.get(entry as usize) else { return Some(NULL) };
        (c.slot < PERSISTENT_BASE).then_some(c.slot)
    }

    /// Forget all bindings when a pipeline omits this table. Keep the two
    /// allocations so switching back to a material can rebuild them in place.
    #[inline]
    fn unbind(&mut self) {
        self.dirty = true;
        if self.stamp != 0 || self.run != NONE {
            (self.layout, self.ready, self.run, self.stamp) = (0, 0, NONE, 0);
            self.plain_words = [None; 2];
            self.cells.clear();
            self.words.clear();
            self.persistent_cells = false;
            self.local.len = 0;
        }
    }
}

/// A small two-way cache of immutable, frame-local upload offsets. The shader receives
/// the same words even when two different layouts happen to encode them alike.
/// Keep a CPU copy: the upload buffer is write-combined, never read it back here.
const SHORT_TABLE: usize = 16;
const UPLOAD_BUCKETS: usize = 512;
const WIDE_TABLE: usize = 64;
const WIDE_BUCKETS: usize = 256;

type Upload = SavedWords<SHORT_TABLE>;
type WideUpload = SavedWords<WIDE_TABLE>;
type Spill = SavedWords<64>;
const SPILL_BUCKETS: usize = 256;

/// Rebuilt material tables often have the same size and contents as the
/// previous draw. The hint names a cache entry, never a GPU offset. Validate
/// the complete entry even if a different length has since evicted it.
#[derive(Default)]
struct UploadHints {
    tables: [u16; 16],
    wide: [u16; 16],
    spills: [u16; 16],
}

impl UploadHints {
    #[inline]
    fn find<const N: usize>(hints: &mut [u16; 16], cache: &[SavedWords<N>], frame: u64, words: &[u32]) -> Result<u64, usize> {
        let hint = &mut hints[words.len() & 15];
        if let Some(entry) = cache.get(*hint as usize)
            && entry.matches(frame, words)
        {
            return Ok(entry.at);
        }
        let result = SavedWords::locate(cache, frame, words);
        *hint = result.0 as u16;
        result.1.ok_or(result.0)
    }
}

#[derive(Clone)]
struct SavedWords<const N: usize> {
    frame: u64,
    at: u64,
    len: usize,
    words: [u32; N],
}

impl<const N: usize> Default for SavedWords<N> {
    fn default() -> Self {
        Self { frame: 0, at: 0, len: 0, words: [0; N] }
    }
}

impl<const N: usize> SavedWords<N> {
    #[inline]
    fn bucket(words: &[u32]) -> usize {
        let mut h = (words.len() as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let (pairs, rem) = words.as_chunks::<2>();
        for &[a, b] in pairs {
            let v = u64::from(a) | (u64::from(b) << 32);
            h = (h ^ v).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        }
        if let Some(&last) = rem.first() {
            h = (h ^ u64::from(last)).wrapping_mul(0x94d0_49bb_1331_11eb);
        }
        (h ^ (h >> 30)) as usize
    }

    #[inline]
    fn locate(cache: &[Self], frame: u64, words: &[u32]) -> (usize, Option<u64>) {
        debug_assert!(cache.len().is_power_of_two());
        let b = Self::bucket(words) & (cache.len() - 1);
        let entry = &cache[b];
        if entry.matches(frame, words) {
            return (b, Some(entry.at));
        }
        let other = b ^ (cache.len() >> 1);
        let spare = &cache[other];
        if spare.matches(frame, words) {
            return (other, Some(spare.at));
        }
        let free = if entry.frame == frame && entry.len != 0 && (spare.frame != frame || spare.len == 0) { other } else { b };
        (free, None)
    }

    #[inline]
    fn matches(&self, frame: u64, words: &[u32]) -> bool {
        self.frame == frame && self.len == words.len() && self.words[..self.len] == *words
    }

    #[inline]
    fn remember(&mut self, frame: u64, at: u64, words: &[u32]) {
        self.words[..words.len()].copy_from_slice(words);
        (self.frame, self.at, self.len) = (frame, at, words.len());
    }
}

/// Whether the one-shot `#1` identical-table-rebuild probe is active (`LARP_SUBRENDER_PROF=1`).
#[inline]
fn table_probe_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| match std::env::var("LARP_SUBRENDER_PROF").ok().as_deref().map(str::trim) {
        Some(v) if matches!(v.to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no") => false,
        Some(v) if matches!(v.to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes") => true,
        _ => crate::env_flag_with_xray("LARP_JOB_PROFILE"),
    })
}

static TP_MISS: AtomicU64 = AtomicU64::new(0);
static TP_READY: AtomicU64 = AtomicU64::new(0);
static TP_DIFF_LAYOUT: AtomicU64 = AtomicU64::new(0);
static TP_SAME_LAYOUT: AtomicU64 = AtomicU64::new(0);
static TP_SAME_PTRS: AtomicU64 = AtomicU64::new(0);
static TP_SAME_BYTES: AtomicU64 = AtomicU64::new(0);
static TP_PTR_DIFF_BYTES: AtomicU64 = AtomicU64::new(0);
static TP_ALL_PERSIST: AtomicU64 = AtomicU64::new(0);
static TP_LAST_FRAME: AtomicU64 = AtomicU64::new(0);

#[inline]
fn table_probe_maybe_log(frame: u64) {
    if !table_probe_on() || frame < 300 {
        return;
    }
    let last = TP_LAST_FRAME.load(Relaxed);
    if frame.saturating_sub(last) < 300 {
        return;
    }
    if TP_LAST_FRAME.compare_exchange(last, frame, Relaxed, Relaxed).is_err() {
        return;
    }
    let miss = TP_MISS.swap(0, Relaxed);
    if miss == 0 {
        return;
    }
    let ready = TP_READY.swap(0, Relaxed);
    let diff_l = TP_DIFF_LAYOUT.swap(0, Relaxed);
    let same_l = TP_SAME_LAYOUT.swap(0, Relaxed);
    let same_p = TP_SAME_PTRS.swap(0, Relaxed);
    let same_b = TP_SAME_BYTES.swap(0, Relaxed);
    let p_diff = TP_PTR_DIFF_BYTES.swap(0, Relaxed);
    let all_per = TP_ALL_PERSIST.swap(0, Relaxed);
    let d = 300.0;
    let pct_b = if miss > 0 { 100.0 * same_b as f64 / miss as f64 } else { 0.0 };
    let pct_p = if miss > 0 { 100.0 * same_p as f64 / miss as f64 } else { 0.0 };
    tracing::info!(
        "table probe (300fr): miss={:.0}/fr ready={:.0}/fr diff_layout={:.0}/fr same_layout={:.0}/fr same_ptrs={:.0}/fr ({pct_p:.1}%) same_bytes={:.0}/fr ({pct_b:.1}%) ptr_match_diff_bytes={:.0}/fr all_persist={:.0}/fr",
        miss as f64 / d,
        ready as f64 / d,
        diff_l as f64 / d,
        same_l as f64 / d,
        same_p as f64 / d,
        same_b as f64 / d,
        p_diff as f64 / d,
        all_per as f64 / d,
    );
}

/// Whether what is the same as before in the frame is taken again (`LARP_PC_RENDER_REUSE=0`: words and runs of views are always put together anew).
fn reuses() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| !std::env::var("LARP_PC_RENDER_REUSE").is_ok_and(|v| v.trim() == "0"))
}

/// What one kind of root arguments is set to in the list.
struct Set {
    signature: usize,
    system: bool,
    values: [u64; 64],
    /// Parameters of `values` that were set for this signature.
    valid: u64,
    /// The signature puts the two stages' word blocks first. Zero length means unset.
    lengths: [usize; 2],
    words: [[u32; 64]; 2],
}

impl Default for Set {
    fn default() -> Self {
        Set { signature: 0, system: false, values: [0; 64], valid: 0, lengths: [0; 2], words: [[0; 64]; 2] }
    }
}

impl Set {
    /// Another root signature is set: nothing of its arguments is.
    fn anew(&mut self, signature: usize) {
        (self.signature, self.system, self.valid, self.lengths) = (signature, false, 0, [0; 2]);
    }

    /// One contiguous write covers all changed root constants. A view can stay bound
    /// when identical, but any change needs a fresh, complete, immutable upload.
    #[inline]
    fn change(&mut self, at: WordsAt, words: &[u32]) -> std::ops::Range<usize> {
        let n = match at {
            WordsAt::Constants { param } | WordsAt::View { param } => param as usize,
        };
        let Some(len) = self.lengths.get_mut(n) else { return 0..words.len() };
        let kept = &mut self.words[n][..words.len()];
        if *len == words.len() {
            if *kept == *words {
                return 0..0;
            }
            if matches!(at, WordsAt::Constants { .. }) {
                let mut first = 0;
                let mut end = words.len();
                // At least one word differs, so neither scan can pass it.
                while kept[first] == words[first] {
                    first += 1;
                }
                while kept[end - 1] == words[end - 1] {
                    end -= 1;
                }
                kept[first..end].copy_from_slice(&words[first..end]);
                return first..end;
            }
        }
        *len = words.len();
        kept.copy_from_slice(words);
        0..words.len()
    }
}

#[derive(Clone, Copy)]
enum Kind {
    Constants,
    Shader,
    Unordered,
    Views,
}

/// The fixed state the list has.
#[derive(Default, PartialEq, Clone, Copy)]
struct Fixed {
    viewport: Option<[u32; 6]>,
    scissor_pass: Option<[i32; 4]>,
    scissor: Option<[i32; 4]>,
    blend: Option<[u32; 4]>,
    stencil: Option<u32>,
    bounds: Option<[u32; 2]>,
    topology: Option<i32>,
    index: Option<(u64, u32, bool)>,
}

impl Fixed {
    /// A pass and the bit-exact viewport determine the clipped rectangle.
    /// A changed pass may still clip to the very same rectangle.
    #[inline]
    fn clip(&mut self, viewport: [u32; 6], pass: [i32; 4]) -> Option<[i32; 4]> {
        if self.viewport == Some(viewport) && self.scissor_pass == Some(pass) {
            return None;
        }
        self.viewport = Some(viewport);
        self.scissor_pass = Some(pass);
        let [x, y, w, h, ..] = viewport.map(f32::from_bits);
        let next = engine::scissor(pass, [x, y, w, h]);
        (self.scissor.replace(next) != Some(next)).then_some(next)
    }
}

/// The compacted input streams bound on this list. IASetVertexBuffers only
/// writes its specified range. A draw using a shorter prefix leaves the tail
/// bound, and our indirect signatures never contain vertex-buffer arguments.
#[derive(Default)]
struct VertexBindings {
    views: [D3D12_VERTEX_BUFFER_VIEW; 16],
    bound: usize,
}

impl VertexBindings {
    /// Extend a single binding command to cover each change, including new slots.
    #[inline]
    fn update(&mut self, slot: usize, view: D3D12_VERTEX_BUFFER_VIEW, changed: &mut std::ops::Range<usize>) {
        debug_assert!(slot <= self.bound);
        if slot >= self.bound || self.views[slot] != view {
            self.bound = self.bound.max(slot + 1);
            self.views[slot] = view;
            if changed.start == changed.end {
                changed.start = slot;
            }
            changed.end = slot + 1;
        }
    }
}

/// See the module.
pub(crate) struct Recorder {
    r: Arc<Renderer>,
    ctx: usize,
    /// The engine's block of the context's queue.
    block: usize,
    compute_queue: bool,
    /// The engine's list `open` was begun for is closed, but its segment goes on: so does ours, which runs in front of the next one.
    loose: bool,
    open: Option<Open>,
    /// The engine's list that has ours run.
    token: usize,
    /// Our list's number and the calls written down of it ([`listing`]).
    number: u64,
    calls: u32,
    inbox: Arc<Inbox>,
    /// Something was recorded that is worth running.
    worked: bool,
    pub(crate) tracker: Tracker,
    /// Per-segment `in_place` textures seen so `LARP_RB_DEFER_WAIT` never drops segment-level readback dependencies.
    rb_segment: Option<super::readback_queue::Uses>,
    tally: Tally,
    /// Graphics, compute.
    sets: [Set; 2],
    tables: [[Table; 4]; 2],
    /// What lies in the tables' buffer already, of this frame and this recorder.
    uploads: Box<[Upload]>,
    wide_uploads: Box<[WideUpload]>,
    spills: Box<[Spill]>,
    upload_hints: UploadHints,
    stamps: u64,
    fixed: Fixed,
    vertices: VertexBindings,
    /// Last draw's raw VB `(object, place, address, elements, stride)` and IB `(object, address, count, stride)`
    /// to avoid re-scanning multi-MB `Space::backed()` granule ranges on unchanged bindings.
    vb_raw: [(usize, u64, u64, u32, u16); 16],
    vb_raw_n: u8,
    vb_raw_valid: bool,
    ib_raw: Option<(usize, u64, u32, u16)>,
    state: usize,
    targets: Targets,
    /// The targets bound in the list are the context's (views and depth's sampled byte).
    targets_of: Option<([usize; 9], u32)>,
    bound: Vec<Bound>,
    /// The engine's pipeline record of the last draw, and the program of the API object in use.
    object: usize,
    program: Option<(usize, ProgramRef)>,
    /// Per-recorder cache of API pipeline objects (`object -> Arc<Program>`) avoiding `RwLock` on draws.
    program_cache: Map<usize, Arc<Program>>,
    /// Per-recorder texture barrier cache guarded by `Textures::release_epoch()`.
    tex_cache: Map<usize, Arc<Tex>>,
    tex_cache_epoch: u64,
    /// Runs of views put together in this list, keyed by `Run` pointer with an 8-slot inline ring cache.
    runs: Map<usize, RunCache>,
    /// The runs of views copied in a frame, by the slots they were copied from: most draws with other tables show the same ones.
    /// Short runs (at most eight views) keep their key inline; longer ones box it.
    copies: Map<CopyKey, u32>,
    copies_long: Map<Box<[u32]>, u32>,
    /// Per-frame cache of transient buffer views keyed by their 32-byte raw engine record `(slot, short, len, va)`.
    transient_cache: Map<RecordKey, (u32, u32, u32, u64)>,
    /// Cross-frame persistent cache of permanent window/shown buffer SRVs and UAVs (swaps region immediately on `space.layout_epoch()` change).
    persist_transient: Map<RecordKey, PersistEntry>,
    persist_region: Option<(u32, u32)>,
    persist_used: u32,
    persist_epoch: u64,
    persist_retired: Vec<(u64, u32, u32)>,
    /// Per-list cache of transient CBV `(address, size) -> (short_word, va)` (may point at list-local `beside` copies).
    const_cache: Map<(u64, u32), (u32, u64)>,
    /// Per-frame cache of space-backed transient CBV `(address, size) -> (short_word, va)` (cleared on frame or `layout_epoch` change).
    const_space_cache: Map<(u64, u32), (u32, u64)>,
    /// Per-frame cache of materialized transient CBV ring slots keyed by `(gpu_va, aligned_size)`.
    const_slot_cache: Map<(u64, u32), u32>,
    /// Cached base address of the engine's persistent views table (`r.engine.views`).
    views_base: u64,
    /// How often textures went from under the views so far ([`Views::let_go_of`]): copies from before that may show one.
    went: u64,
    /// The frame in which the piece and the block of the ring were taken.
    frame: u64,
    /// Constants copied for this list, by the title's address and size: their places in the tables' buffer.
    beside: Map<(u64, u32), (u64, u64)>,
    /// Queries that have begun in this list.
    asking: Vec<Asking>,
    /// Our piece of the tables' buffer and our block of the ring, and what is used of them.
    piece: (u64, u64),
    ring: (u64, u32),
    /// What builds of structures work in.
    bench: Option<structures::Bench>,
    /// Where the numbers of groups of a dispatch go that is cut into parts, and the first group of the part that is recorded.
    cuts: Option<parts::Room>,
    first_group: u32,
    /// Words gathered for a table before they are copied into the tables' buffer.
    word_scratch: Vec<u32>,
    /// Barriers gathered for one call before they are dealt with.
    said: Vec<Said>,
    /// A draw's own buffer view decoded by [`Self::look_up`], for [`Self::slot_for`] to write without decoding the record again.
    last_view: Option<(u64, RecordKey, BufferView)>,
    /// Deferred cross-draw `CopyDescriptors` batch flushed when full or at list end.
    copy_batch: CopyBatch,
    /// In-flight mesh-draw counter for `LARP_PC_RENDER_DRAIN` barrier serialization.
    mesh_drain: u32,
    /// Opt-in (`LARP_SUBRENDER_PROF=1`) previous table entries for `#1` identical-rebuild kill test.
    probe_prev: [[Vec<(u64, [u32; 8])>; 4]; 2],
}

/// Maximum destination ranges per batched `CopyDescriptors` call across draws in one command list.
const COPY_BATCH_DESTS: usize = 64;
/// Maximum source ranges per batched `CopyDescriptors` call across draws in one command list.
const COPY_BATCH_SRCS: usize = 128;

/// Inline cross-draw `CopyDescriptors` accumulator for one command list (zero heap allocation).
/// Coalesces adjacent ring destinations and adjacent plain-heap sources across draws, flushing
/// when full or before the list closes in [`Recorder::end`].
struct CopyBatch {
    dest_starts: [D3D12_CPU_DESCRIPTOR_HANDLE; COPY_BATCH_DESTS],
    dest_sizes: [u32; COPY_BATCH_DESTS],
    dest_len: usize,
    last_dest_end: u32,
    src_starts: [D3D12_CPU_DESCRIPTOR_HANDLE; COPY_BATCH_SRCS],
    src_sizes: [u32; COPY_BATCH_SRCS],
    src_len: usize,
    last_src_end: u32,
    runs_in_batch: u32,
}

impl Default for CopyBatch {
    fn default() -> Self {
        Self {
            dest_starts: [D3D12_CPU_DESCRIPTOR_HANDLE::default(); COPY_BATCH_DESTS],
            dest_sizes: [0; COPY_BATCH_DESTS],
            dest_len: 0,
            last_dest_end: 0,
            src_starts: [D3D12_CPU_DESCRIPTOR_HANDLE::default(); COPY_BATCH_SRCS],
            src_sizes: [0; COPY_BATCH_SRCS],
            src_len: 0,
            last_src_end: 0,
            runs_in_batch: 0,
        }
    }
}

impl CopyBatch {
    #[inline]
    fn push_run_with(
        &mut self,
        mut dest: u32,
        from: &[u32],
        mut seen_at: impl FnMut(u32) -> D3D12_CPU_DESCRIPTOR_HANDLE,
        mut plain_at: impl FnMut(u32) -> D3D12_CPU_DESCRIPTOR_HANDLE,
        mut emit: impl FnMut(&[D3D12_CPU_DESCRIPTOR_HANDLE], &[u32], &[D3D12_CPU_DESCRIPTOR_HANDLE], &[u32]),
    ) -> u32 {
        if from.is_empty() {
            return 0;
        }
        let mut calls = 0u32;
        self.runs_in_batch += 1;
        for span in from.chunk_by(|a, b| *b == *a + 1) {
            let src_slot = span[0];
            let len = span.len() as u32;
            let merge_dest = self.dest_len > 0 && self.last_dest_end == dest;
            let merge_src = self.src_len > 0 && self.last_src_end == src_slot;
            if (!merge_dest && self.dest_len == COPY_BATCH_DESTS) || (!merge_src && self.src_len == COPY_BATCH_SRCS) {
                calls += self.flush_with(&mut emit);
            }
            if self.dest_len > 0 && self.last_dest_end == dest {
                self.dest_sizes[self.dest_len - 1] += len;
            } else {
                self.dest_starts[self.dest_len] = seen_at(dest);
                self.dest_sizes[self.dest_len] = len;
                self.dest_len += 1;
            }
            self.last_dest_end = dest + len;
            if self.src_len > 0 && self.last_src_end == src_slot {
                self.src_sizes[self.src_len - 1] += len;
            } else {
                self.src_starts[self.src_len] = plain_at(src_slot);
                self.src_sizes[self.src_len] = len;
                self.src_len += 1;
            }
            self.last_src_end = src_slot + len;
            dest += len;
        }
        calls
    }

    #[inline]
    fn flush_with(
        &mut self,
        mut emit: impl FnMut(&[D3D12_CPU_DESCRIPTOR_HANDLE], &[u32], &[D3D12_CPU_DESCRIPTOR_HANDLE], &[u32]),
    ) -> u32 {
        if self.dest_len == 0 {
            return 0;
        }
        static HEARTBEAT: AtomicBool = AtomicBool::new(false);
        if self.runs_in_batch > 1 && !HEARTBEAT.swap(true, Relaxed) {
            tracing::info!(
                runs = self.runs_in_batch,
                dest_ranges = self.dest_len,
                src_ranges = self.src_len,
                "PC renderer: cross-draw CopyDescriptors batching active"
            );
        }
        emit(
            &self.dest_starts[..self.dest_len],
            &self.dest_sizes[..self.dest_len],
            &self.src_starts[..self.src_len],
            &self.src_sizes[..self.src_len],
        );
        self.dest_len = 0;
        self.src_len = 0;
        self.last_dest_end = 0;
        self.last_src_end = 0;
        self.runs_in_batch = 0;
        1
    }
}

/// Reads a `T` of the context.
macro_rules! ctx {
    ($s:expr, $at:expr) => {
        peek($s.ctx + $at)
    };
    ($s:expr, $at:expr, $t:ty) => {
        peek::<$t>($s.ctx + $at)
    };
}

/// See [`ctx`].
#[inline(always)]
fn peek<T: Copy>(place: usize) -> T {
    // SAFETY: a place in the context, whose thread we are on (every caller's promise).
    unsafe { get(place) }
}

#[path = "transfer.rs"]
mod transfer;
use transfer::{Asking, Queries, Uploads};
#[path = "structures.rs"]
mod structures;

impl Recorder {
    /// `compute_queue`: the context records for a compute queue.
    pub(crate) fn new(r: Arc<Renderer>, ctx: usize, compute_queue: bool, inbox: Arc<Inbox>) -> Result<Recorder, String> {
        let rb_segment = (!compute_queue && super::readback_queue::defer_wait() && r.lists.readback_queue().is_some()).then(Default::default);
        Ok(Recorder {
            targets: Targets::new(&r.device)?,
            r,
            ctx,
            block: ctx + if compute_queue { engine::COMPUTE_BLOCK } else { engine::GRAPHICS_BLOCK },
            compute_queue,
            loose: false,
            open: None,
            token: 0,
            number: 0,
            calls: 0,
            inbox,
            worked: false,
            tracker: Tracker::new(compute_queue),
            rb_segment,
            tally: Tally::default(),
            sets: Default::default(),
            tables: Default::default(),
            uploads: vec![Upload::default(); UPLOAD_BUCKETS].into_boxed_slice(),
            wide_uploads: vec![WideUpload::default(); WIDE_BUCKETS].into_boxed_slice(),
            spills: vec![Spill::default(); SPILL_BUCKETS].into_boxed_slice(),
            upload_hints: UploadHints::default(),
            stamps: 0,
            fixed: Fixed::default(),
            vertices: VertexBindings::default(),
            vb_raw: [(0, 0, 0, 0, 0); 16],
            vb_raw_n: 0,
            vb_raw_valid: false,
            ib_raw: None,
            state: 0,
            targets_of: None,
            bound: Vec::new(),
            object: 0,
            program: None,
            program_cache: Map::default(),
            tex_cache: Map::default(),
            tex_cache_epoch: 0,
            runs: Map::default(),
            copies: Map::default(),
            copies_long: Map::default(),
            transient_cache: Map::default(),
            persist_transient: Map::default(),
            persist_region: None,
            persist_used: 0,
            persist_epoch: 0,
            persist_retired: Vec::new(),
            const_cache: Map::default(),
            const_space_cache: Map::default(),
            const_slot_cache: Map::default(),
            views_base: 0,
            went: 0,
            frame: 0,
            beside: Map::default(),
            asking: Vec::new(),
            piece: (0, PIECE),
            ring: (0, BLOCK),
            bench: None,
            cuts: None,
            first_group: 0,
            word_scratch: Vec::new(),
            said: Vec::new(),
            last_view: None,
            copy_batch: CopyBatch::default(),
            mesh_drain: super::drain::UNKNOWN,
            probe_prev: Default::default(),
        })
    }

    /// Queue a run copy into the per-list [`CopyBatch`], flushing automatically if full.
    #[inline]
    fn queue_copy_run(&mut self, first: u32, from: &[u32]) {
        let views = &self.shared().views;
        let calls = self.copy_batch.push_run_with(
            first,
            from,
            |slot| views.seen_at(slot),
            |slot| views.plain_at(slot),
            |ds, dsz, ss, ssz| views.copy_batch(ds, dsz, ss, ssz),
        );
        self.tally.run_copies += u64::from(calls);
    }

    /// Flush any queued cross-draw descriptor copies into the shader-visible ring heap.
    #[inline]
    fn flush_copy_batch(&mut self) {
        let views = &self.shared().views;
        let calls = self.copy_batch.flush_with(|ds, dsz, ss, ssz| views.copy_batch(ds, dsz, ss, ssz));
        self.tally.run_copies += u64::from(calls);
    }

    pub(crate) fn renderer(&self) -> Arc<Renderer> {
        self.r.clone()
    }

    /// The same for the time of a call, without another count of it: all threads that record would change that count, in one line of the
    /// processor's cache, dozens of times a draw.
    #[inline(always)]
    pub(super) fn shared<'a>(&self) -> &'a Renderer {
        // SAFETY: `self.r` is there until the recorder is gone and never becomes another; nobody keeps this longer than the call it is asked in.
        unsafe { &*Arc::as_ptr(&self.r) }
    }

    /// The work recorded from here on is of this kind ([`clock`], [`crash`]).
    #[inline]
    pub(super) fn mark(&mut self, kind: u64, name: impl Fn() -> String) {
        self.crumb(&name);
        if let Some(clock) = clock::running()
            && let Some(open) = &mut self.open
        {
            clock.mark(open, kind, name);
        }
    }

    /// Says of what comes next what it is, for when the card stops at it ([`crash`]).
    #[inline]
    pub(super) fn crumb(&mut self, name: impl Fn() -> String) {
        if crash::on()
            && let Some(open) = &mut self.open
        {
            crash::mark(open, name());
        }
    }

    /// Gives in what was counted here.
    pub(super) fn tell(&mut self) {
        let c = std::mem::take(&mut self.tracker.counts);
        self.tally.barriers += c.emitted;
        self.tally.changes += c.textures;
        self.tally.entered += c.entered;
        self.tally.handed += c.handed;
        self.r.counts.take(&mut self.tally);
        super::prof::flush_thread();
    }

    fn put<T>(&self, at: usize, value: T) {
        // SAFETY: a place in the context, whose thread we are on (every caller's promise).
        unsafe { ((self.ctx + at) as *mut T).write(value) }
    }

    /// Where the arguments of an indirect draw or dispatch lie: `offset` bytes into a buffer of the engine's.
    ///
    /// # Safety
    /// `buffer` is a buffer object of the engine's, alive for the call.
    pub(crate) unsafe fn arguments_in(&self, buffer: usize, offset: u32) -> u64 {
        // SAFETY: the caller's.
        unsafe { (self.r.engine.address_of)(buffer) + transfer::within(buffer) + u64::from(offset) }
    }

    /// Take an owned handle only when the caller needs it across recorder mutations.
    fn list(&self) -> ID3D12GraphicsCommandList7 {
        #[cfg(test)]
        tests::LIST_CLONES.with(|n| n.set(n.get() + 1));
        commands(&self.open).clone()
    }

    /// Opens a list of ours: the next thing the engine's list has its queue do ([`super::submit::Order`]). `false`: there is none to be had.
    ///
    /// # Safety
    /// This and every other `unsafe` function here: the recorder's context is one of the engine's, and this is the thread that records
    /// into it.
    pub(crate) unsafe fn begin(&mut self) -> bool {
        let r = self.shared();
        let list = self.block + block::LIST;
        let take = if self.compute_queue { r.engine.take_async } else { r.engine.take };
        // SAFETY: the caller's; the engine's own functions for a block of a context of its.
        unsafe {
            let token = get::<usize>(list);
            if self.open.is_some() {
                if self.loose && token != 0 {
                    (self.loose, self.token) = (false, token);
                }
                if token == self.token || self.loose {
                    return true;
                }
                // (The engine closed its list without telling us: a way out we do not know.)
                r.why("a list of the engine's went before ours was ended");
                self.end();
            }
            if get::<usize>(list) == 0 {
                take(self.block);
            }
            self.token = get::<usize>(list);
        }
        if self.token == 0 {
            r.why("no list of the engine's to run ours in front of");
            return false;
        }
        match r.lists.open(self.compute_queue) {
            Ok(mut open) => {
                self.number = listing::number();
                open.name = self.number;
                // SAFETY: a fresh list of ours; heaps that live as long as we do.
                unsafe { open.list.SetDescriptorHeaps(&r.views.heaps()) };
                if self.rb_segment.is_some() {
                    open.rb_uses = Some(Default::default());
                }
                self.open = Some(open);
                self.mesh_drain = super::drain::UNKNOWN;
            }
            Err(why) => {
                r.why(&why);
                return false;
            }
        }
        self.worked = false;
        self.calls = 0;
        self.sets.iter_mut().for_each(|set| set.anew(0));
        self.fixed = Fixed::default();
        self.vertices.bound = 0;
        self.vb_raw_valid = false;
        self.ib_raw = None;
        self.state = 0;
        self.targets_of = None;
        self.runs.clear();
        self.beside.clear();
        self.const_cache.clear();
        // What is left of a piece or a block goes with its frame: some frames on it is another recorder's. (Each of the engine's: a copy shows what a
        // view was then.)
        let frame = r.ends.all();
        if self.frame != frame {
            table_probe_maybe_log(frame);
            self.flush_copy_batch();
            (self.frame, self.piece.1, self.ring.1) = (frame, PIECE, BLOCK);
            self.copies.clear();
            self.copies_long.clear();
            self.transient_cache.clear();
            self.const_space_cache.clear();
            self.const_slot_cache.clear();
            let mut i = 0;
            while i < self.persist_retired.len() {
                let (retire_at, start, end) = self.persist_retired[i];
                if frame >= retire_at {
                    r.views.return_persist_region((start, end));
                    self.persist_retired.swap_remove(i);
                } else {
                    i += 1;
                }
            }
        }
        let epoch = r.space.layout_epoch();
        if self.persist_epoch != epoch {
            self.transient_cache.clear();
            self.const_space_cache.clear();
            self.const_slot_cache.clear();
            if !self.persist_transient.is_empty() || self.persist_used != 0 {
                self.persist_transient.clear();
                if let Some((start, end)) = self.persist_region.take() {
                    self.persist_retired.push((frame + 6, start, end));
                }
                self.persist_used = 0;
            }
            self.persist_epoch = epoch;
        }
        if std::mem::replace(&mut self.went, r.views.went()) != self.went {
            self.flush_copy_batch();
            self.copies.clear();
            self.copies_long.clear();
            self.transient_cache.clear();
            self.const_slot_cache.clear();
        }
        // (Runs noted with a table lie where they were put for the last list.)
        self.tables.iter_mut().flatten().for_each(|t| (t.dirty, t.local.len) = (true, 0));
        self.tracker.enter();
        true
    }

    /// The engine does something with its own list that ours need not end for; `closes`: it begins another one in the same segment. (The lists of a
    /// segment run one after the other, with nothing of others between.)
    pub(super) fn goes_on(&mut self, closes: bool) {
        self.loose |= closes && self.open.is_some();
    }

    /// Our list ends here, if one is open: it runs in front of the engine's list it was begun for.
    pub(crate) fn end(&mut self) {
        self.loose = false;
        let Some(mut open) = self.open.take() else { return };
        let r = self.shared();
        self.end_queries(&open.list);
        let read = self.tracker.leave();
        if let Some(uses) = &mut open.rb_uses {
            uses.merge(self.rb_segment.as_ref());
            for tex in &read {
                uses.texture(tex);
            }
        }
        r.views.settle();
        self.flush_copy_batch();
        if self.worked {
            if let Some(clock) = clock::running() {
                clock.mark(&mut open, clock::HOME, || "back to the layouts between lists".into());
            }
            self.tracker.emit(&open.list);
            if self.compute_queue {
                // (The frame's end is on the other queue, which this one need not have come to by then.)
                read.iter().for_each(|t| self.put_in_place(&open.list, t));
            } else {
                r.textures.wrote(read);
            }
            if listing::on() {
                // SAFETY: the list's end; everything went home.
                unsafe { listing::left(self.number, &open.list, &r.device, self.tracker.seen()) };
            }
            if let Some(clock) = clock::running() {
                clock.close(&mut open);
            }
            // SAFETY: a list of ours, recorded on this thread.
            if let Err(e) = unsafe { open.list.Close() } {
                r.why(&format!("a list that does not close: {e}"));
                r.lists.waste(open);
                return;
            }
            self.tally.lists += 1;
            crash::sent(&mut open);
            r.lists.send(open, self.token);
        } else {
            self.tracker.forget();
            self.tally.wasted += 1;
            // SAFETY: as above.
            let _ = unsafe { open.list.Close() };
            r.lists.waste(open);
        }
        self.tell();
    }

    /// Records something of our own in a list by itself, with textures of ours at home for it. `false`: there is no list to be had.
    ///
    /// # Safety
    /// See [`Self::begin`].
    pub(crate) unsafe fn aside(&mut self, textures: &[Arc<Tex>], f: impl FnOnce(&ID3D12GraphicsCommandList7)) -> bool {
        self.end();
        // SAFETY: the caller's.
        if !unsafe { self.begin() } {
            return false;
        }
        if let Some(open) = self.open.as_mut() {
            open.rb_uses = None;
        }
        textures.iter().for_each(|t| self.tracker.open(t));
        self.mark(clock::ASIDE, || "lists of our own".into());
        let list = self.list();
        self.tracker.emit(&list);
        f(&list);
        textures.iter().for_each(|t| self.tracker.after_visit(t, Range::whole(t)));
        self.tracker.memory();
        self.worked = true;
        self.end();
        true
    }

    /// Records something of our own in a list by itself, with textures read and written at home for it.
    ///
    /// # Safety
    /// See [`Self::begin`].
    pub(super) unsafe fn aside_at(&mut self, reads: &[Arc<Tex>], writes: &[Arc<Tex>], f: impl FnOnce(&ID3D12GraphicsCommandList7)) -> bool {
        // SAFETY: the caller's.
        unsafe { self.aside(&[reads, writes].concat(), f) }
    }

    /// The engine's segment ended: what it said of textures is said anew.
    pub(crate) fn segment(&mut self) {
        self.end();
        self.tracker.segment();
        if let Some(segment) = &mut self.rb_segment {
            segment.clear();
        }
        // (Between two segments a recorder keeps no texture alive.)
        self.bound.clear();
        self.program = None;
        self.object = 0;
    }

    /// The bits raised for a draw or dispatch, after the passes that want to be called were; and those before that.
    ///
    /// The graphics context keeps two sets, one for its draws and one for its dispatches: what is raised counts for both, and each takes its
    /// own away. A compute queue's context has the raised bits alone.
    unsafe fn raised(&mut self, pipe: Pipe) -> (u64, u64) {
        const SETS: [(usize, u64); 2] = [(at::DRAW_BITS, engine::DRAW_MASK), (at::DISPATCH_BITS, engine::DISPATCH_MASK)];
        let pending: u64 = ctx!(self, at::PENDING);
        let own = usize::from(pipe == Pipe::Compute);
        let before = if pipe == Pipe::Async {
            pending
        } else {
            SETS.iter().for_each(|&(place, mask)| self.put(place, ctx!(self, place, u64) | pending & mask));
            self.put(at::PENDING, 0u64);
            ctx!(self, SETS[own].0)
        };
        let callback: usize = ctx!(self, at::CALLBACK);
        if before & engine::CALL_BACK != 0 && callback != 0 {
            let status: usize = ctx!(self, at::STATUS);
            // SAFETY: the context's status word, which the engine changes with locked instructions too; its callback, as it calls it.
            unsafe {
                let status = &*(status as *const std::sync::atomic::AtomicU32);
                status.fetch_add(0x400_0000, Relaxed);
                std::mem::transmute::<usize, extern "system" fn(usize, u64, usize)>(callback)(self.ctx, before, ctx!(self, at::CALLBACK_DATA));
                status.fetch_sub(0x400_0000, Relaxed);
            }
        }
        // With what the callback raised.
        let more: u64 = ctx!(self, at::PENDING);
        self.put(at::PENDING, 0u64);
        if pipe == Pipe::Async {
            return (before | more, before);
        }
        let ((mine, _), (others, mask)) = (SETS[own], SETS[1 - own]);
        let bits = ctx!(self, mine, u64) | more;
        self.put(mine, 0u64);
        self.put(others, ctx!(self, others, u64) | more & mask);
        (bits, before)
    }

    /// Notes which tables a pipe's bits say are others now.
    fn note_tables(&mut self, pipe: usize, bits: u64) {
        for (i, t) in self.tables[pipe].iter_mut().enumerate() {
            t.dirty |= bits & engine::table_bits(i) != 0;
        }
    }

    /// The engine's barriers that wait in the context: what they say of our textures.
    ///
    /// # Safety
    /// See [`Self::begin`].
    pub(crate) unsafe fn barriers(&mut self) {
        // (What was written down came before any barrier that waits now.)
        let mut said = std::mem::take(&mut self.said);
        said.clear();
        self.inbox.take_into(&mut said);
        // SAFETY: the caller's.
        unsafe { waiting_into(self.block, &mut said) };
        for s in &said {
            match *s {
                Said::First { object, range, written } => self.first_use(object, range, written),
                Said::Texture { sync, access, layouts, object, sub } => {
                    const WRITTEN: u32 = 3;
                    if matches!(layouts[0], WRITTEN | 8 | 10)
                        || layouts[1] == 8
                        || access[1] & D3D12_BARRIER_ACCESS_COPY_DEST.0 as u32 != 0
                    {
                        self.wait(Wait::of(sync, access).unwrap_or(Wait::FULL));
                    }
                    self.texture_barrier(layouts, object, sub);
                }
                Said::Memory { sync, access } => {
                    if let Some(w) = Wait::of(sync, access) {
                        self.wait(w);
                    }
                }
                Said::Everything => self.tracker.memory(),
            }
        }
        self.said = said;
    }

    /// What comes waits for what was before it.
    fn wait(&mut self, w: Wait) {
        if self.compute_queue {
            self.tracker.memory_work();
        } else if !waits::exact() {
            self.tracker.memory();
        } else {
            self.tracker.wait(w);
        }
    }

    fn visit_for_readback(&mut self, tex: &Tex) {
        if tex.in_place.is_some()
            && let Some(uses) = self.open.as_mut().and_then(|o| o.rb_uses.as_mut())
        {
            uses.texture(tex);
        }
    }

    /// Lock-free per-recorder texture lookup for barriers, invalidated whenever `Textures::release_epoch()` bumps.
    #[inline]
    fn cached_texture(&mut self, object: usize, written: bool) -> Option<Arc<Tex>> {
        let epoch = self.r.textures.release_epoch();
        if self.tex_cache_epoch != epoch {
            self.tex_cache.clear();
            self.tex_cache_epoch = epoch;
        }
        if let Some(tex) = self.tex_cache.get(&object) {
            if !written || tex.written() {
                return Some(tex.clone());
            }
        }
        let tex = self.r.texture(object, written)?;
        self.tex_cache.insert(object, tex.clone());
        Some(tex)
    }

    /// One texture barrier of the engine's: its layouts before and after, the texture, the part.
    pub(crate) fn texture_barrier(&mut self, layouts: [u32; 2], object: usize, sub: [u32; 6]) {
        const WRITTEN: u32 = 3;
        let after = layouts[1];
        let written = after == WRITTEN;
        if let Some(tex) = self.cached_texture(object, written) {
            if let Some(segment) = &mut self.rb_segment {
                segment.texture(&tex);
            }
            // (Targets become ones when they are bound.)
            let target = matches!(after, 2 | 4);
            self.tracker.state(&tex, Range::of_barrier(sub, &tex), written, self.open.is_some() && !target);
        } else if let Some(segment) = &mut self.rb_segment
            && (written || !matches!(resources::what(object), Some(What::Texture { address, .. }) if super::handles::is_handle(address)))
        {
            segment.unknown = true;
        }
    }

    /// The engine wants a texture in a state for the first time in its segment (`written`: shaders write it).
    pub(crate) fn first_use(&mut self, object: usize, range: [u16; 3], written: bool) {
        if let Some(tex) = self.cached_texture(object, written) {
            if let Some(segment) = &mut self.rb_segment {
                segment.texture(&tex);
            }
            self.tracker.state(&tex, Range::of_engine(range, &tex), written, self.open.is_some());
        } else if let Some(segment) = &mut self.rb_segment
            && (written || !matches!(resources::what(object), Some(What::Texture { address, .. }) if super::handles::is_handle(address)))
        {
            segment.unknown = true;
        }
    }

    /// Records a draw with the state in the context.
    ///
    /// # Safety
    /// See [`Self::begin`].
    pub(crate) unsafe fn draw(&mut self, work: Work) {
        let prof_top = super::prof::enter_top();
        struct Guard(u64);
        impl Drop for Guard {
            fn drop(&mut self) {
                super::prof::exit_top(super::prof::DRAW, self.0);
            }
        }
        let _prof_g = Guard(prof_top);
        // SAFETY: the caller's, all the way down.
        unsafe {
            if !self.begin() {
                return;
            }
            let (bits, before) = self.raised(Pipe::Graphics);
            if before & engine::SHARED != 0 {
                self.put(at::DISPATCH_BITS, ctx!(self, at::DISPATCH_BITS, u64) | engine::SHARED);
            }
            self.note_tables(0, bits);
            if bits & engine::TARGETS != 0 {
                self.targets_of = None;
            }
            self.put(at::WORKED, 1u8);
            let t_bar = super::prof::sub_begin();
            self.barriers();
            super::prof::sub_end(super::prof::DRAW_BARRIERS, t_bar);
            let r = self.shared();
            let t_pso = super::prof::sub_begin();
            let Some(made) = self.graphics_program(bits) else {
                super::prof::sub_end(super::prof::DRAW_PSO, t_pso);
                r.counts.left_out.fetch_add(1, Relaxed);
                self.write_down(Pipe::Graphics, "LEFT OUT (no pipeline)", None, None, None);
                return;
            };
            if let Err(why) = self.bind_targets() {
                super::prof::sub_end(super::prof::DRAW_PSO, t_pso);
                r.why(&why);
                r.counts.left_out.fetch_add(1, Relaxed);
                self.write_down(Pipe::Graphics, "LEFT OUT (targets)", None, None, None);
                return;
            }
            if self.bound.len() >= 2 && self.current_program().is_some_and(Program::paints_the_bars) {
                let size = |b: Option<&Bound>| b.map_or([0u64; 2], |b| [b.tex.title.width, u64::from(b.tex.title.height)]);
                if bars_miss([size(self.bound.first()), size(self.bound.last())]) {
                    super::prof::sub_end(super::prof::DRAW_PSO, t_pso);
                    self.write_down(Pipe::Graphics, "LEFT OUT (cutscene bars)", None, None, None);
                    return;
                }
            }
            let (made, quad) = made;
            self.mark_draw();
            let Some(work) = self.fixed_state(made, work) else {
                super::prof::sub_end(super::prof::DRAW_PSO, t_pso);
                r.counts.left_out.fetch_add(1, Relaxed);
                self.write_down(Pipe::Graphics, "LEFT OUT (state)", None, None, None);
                return;
            };
            super::prof::sub_end(super::prof::DRAW_PSO, t_pso);
            let t_args = super::prof::sub_begin();
            if !self.arguments(Pipe::Graphics, made, quad) {
                super::prof::sub_end(super::prof::DRAW_ARGS, t_args);
                r.counts.left_out.fetch_add(1, Relaxed);
                self.write_down(Pipe::Graphics, "LEFT OUT (arguments)", None, None, None);
                return;
            }
            super::prof::sub_end(super::prof::DRAW_ARGS, t_args);
            if waits_for_windows(self.current_program().and_then(Program::pixel), work) {
                self.wait(Wait::WINDOWS);
            }
            let t_d3d = super::prof::sub_begin();
            let list = commands(&self.open);
            self.tracker.emit(list);
            if self.current_program().is_some_and(|p| created::waits(p.mesh())) {
                layouts::after_the_draws(list);
                static FIRST: std::sync::Once = std::sync::Once::new();
                FIRST.call_once(|| tracing::info!("PC renderer: RDNA 3 field-foliage mesh drain fired"));
            }
            let counted = if listing::on() { listing::count(list) } else { None };
            let mut drawn = true;
            let began = slow::begins();
            match work {
                Work::Vertices { count, instances, first } => list.DrawInstanced(count, instances, first, 0),
                Work::Indices { count, instances, first, base } => list.DrawIndexedInstanced(count, instances, first, base, 0),
                Work::Groups { count } => {
                    let hashes = self.current_program().map_or([None; 3], |p| [None, p.mesh(), p.pixel()]);
                    super::drain::before(list, &mut self.mesh_drain, hashes);
                    list.DispatchMesh(count, 1, 1);
                }
                Work::Indirect { kind, address } => drawn = self.indirect(kind, address),
            }
            super::prof::sub_end(super::prof::DRAW_D3D, t_d3d);
            slow::is_over(began, || format!("to draw with {} ({work:?})", made.past()));
            if let Some(n) = counted {
                listing::counted(commands(&self.open), n);
            }
            if !drawn {
                return;
            }
            if listing::on() {
                let (what, from) = match work {
                    Work::Vertices { count, instances, first } => (format!("draw {count} x {instances} from {first}"), None),
                    Work::Indices { count, instances, first, base } => (format!("indexed {count} x {instances} from {first} base {base}"), None),
                    Work::Groups { count } => (format!("mesh {count}"), None),
                    Work::Indirect { kind, address } => (format!("{} at {address:#x}", ["draw", "indexed", "", "mesh"][kind]), Some((kind, address))),
                };
                self.write_down(Pipe::Graphics, &what, from, Some((made, quad)), counted);
            }
            if listing::watches() {
                self.tell_of_writes(Pipe::Graphics, made, &format!("{work:?}"));
            }
            self.worked = true;
            if made.plan().is_some_and(|p| p.may_write_uav()) {
                self.tracker.mark_wrote_work();
            }
            self.tally.draws += 1;
            if rr::on() {
                self.tell_of_rays(Pipe::Graphics);
            }
        }
    }

    /// What an entry of a table of the last draw or dispatch says, by the table's place among the root's parameters.
    ///
    /// # Safety
    /// See [`Self::begin`]; nothing of the engine's ran since that draw.
    pub(super) unsafe fn says(&mut self, pipe: Pipe, slot: u8, entry: u32) -> Option<Says> {
        // SAFETY: the caller's.
        unsafe { self.record_at(pipe, slot, entry).and_then(|record| self.r.views.read(record)) }
    }

    unsafe fn record_at(&mut self, pipe: Pipe, slot: u8, entry: u32) -> Option<u64> {
        // SAFETY: the caller's.
        unsafe {
            let i = pipe.roots(self.ctx)?.table_at(slot)?;
            let record = self.cell(usize::from(pipe != Pipe::Graphics), i, entry).record;
            (record != 0).then_some(record)
        }
    }

    /// The programs of the last draw or dispatch: compute, vertex, pixel.
    pub(super) fn hashes(&self) -> [Option<u64>; 3] {
        self.current_program().map_or([None; 3], Program::hashes)
    }

    /// The depth texture that is bound.
    pub(super) fn bound_depth(&self) -> Option<Arc<Tex>> {
        self.bound.iter().map(|b| &b.tex).find(|t| t.depth()).cloned()
    }

    /// The engine's context.
    pub(super) fn ctx(&self) -> usize {
        self.ctx
    }

    /// Cuts the numbers of groups the card reads at a title address into `parts` ([`super::parts`]): where the first of them is. `None`: they are nowhere. (The list
    /// has neither the pipeline nor the arguments of a dispatch any more.)
    ///
    /// # Safety
    /// See [`Self::begin`].
    unsafe fn cut(&mut self, address: u64, [parts, whose]: [u32; 2]) -> Option<(ID3D12Resource, u64)> {
        let r = self.shared();
        let address = r.space.title_address(address);
        self.reach("arguments of the card's", address, parts::EACH);
        let from = r.space.va(address);
        if from == 0 {
            r.why("arguments of the card's outside the space");
            return None;
        }
        if self.cuts.is_none() {
            match parts::Room::new(&r.device) {
                Ok(room) => self.cuts = Some(room),
                Err(why) => {
                    r.why(&why);
                    return None;
                }
            }
        }
        let room = self.cuts.as_mut()?;
        let at = room.take(parts);
        let (buffer, to) = (room.buffer.clone(), room.va + at);
        let list = commands(&self.open);
        self.tracker.memory();
        self.tracker.emit(list);
        // SAFETY: a list of ours; bytes that were seen to be there, and room for the parts.
        unsafe { r.parts.cut(list, from, to, parts, whose) };
        self.tracker.memory();
        self.state = 0;
        self.sets[1] = Set::default();
        Some((buffer, at))
    }

    /// Records a dispatch with the state in the context; `indirect`: the card reads the numbers of groups at a title address.
    ///
    /// # Safety
    /// See [`Self::begin`].
    pub(crate) unsafe fn dispatch(&mut self, groups: [u32; 3], indirect: Option<u64>) {
        let prof_top = super::prof::enter_top();
        struct Guard(u64);
        impl Drop for Guard {
            fn drop(&mut self) {
                super::prof::exit_top(super::prof::DISP, self.0);
            }
        }
        let _prof_g = Guard(prof_top);
        // SAFETY: the caller's, all the way down.
        unsafe {
            if !self.begin() {
                return;
            }
            let pipe = if self.compute_queue { Pipe::Async } else { Pipe::Compute };
            let (bits, before) = self.raised(pipe);
            if pipe == Pipe::Compute && before & engine::SHARED != 0 {
                self.put(at::DRAW_BITS, ctx!(self, at::DRAW_BITS, u64) | engine::SHARED);
            }
            self.note_tables(1, bits);
            self.put(at::WORKED, 1u8);
            let t_bar = super::prof::sub_begin();
            self.barriers();
            super::prof::sub_end(super::prof::DISP_BARRIERS, t_bar);
            let r = self.shared();
            let t_pso = super::prof::sub_begin();
            let program: usize = ctx!(self, at::PROGRAM);
            // (A program whose pipeline the engine has not made yet has another number there.)
            let object = if program == 0 || get::<u64>(program + 0x50) & 0x300_0000_0000_0000 == 0x200_0000_0000_0000 { 0 } else { get::<usize>(program + 0x120) };
            let made = self.program_of(object).and_then(|p| r.programs.ready(p, false));
            super::prof::sub_end(super::prof::DISP_PSO, t_pso);
            let Some(made) = made else {
                r.counts.left_out.fetch_add(1, Relaxed);
                self.write_down(pipe, "LEFT OUT (no pipeline)", None, None, None);
                return;
            };
            if clock::running().is_some() || crash::on() {
                let names = self.current_program().map(Program::names).unwrap_or_default();
                self.mark(object as u64, || names.clone());
            }
            // More groups than Direct3D promises go in parts when the shader accepts FirstGroupX.
            let (most, whose) = self.current_program().map_or((1, 0), |p| (p.parts, p.whose));
            let in_parts = made.plan().is_some_and(|p| p.in_parts());
            if most > 1 && indirect.is_some() && !in_parts {
                r.why_of("a large dispatch whose program knows of no parts", || made.past().to_string());
            }
            let mut parts = match indirect {
                _ if !in_parts => 1,
                None => groups[0].div_ceil(parts::MOST).max(1),
                Some(_) => most,
            };
            // Cut indirect args before `arguments()` so `part = 0` never binds twice after `r.parts.cut` resets compute state.
            let cut = indirect.filter(|_| parts > 1).and_then(|address| self.cut(address, [parts, whose]));
            if indirect.is_some() && cut.is_none() {
                parts = 1;
            }
            let t_args = super::prof::sub_begin();
            if let Some(panes) = panes::panes()
                && self.current_program().and_then(Program::compute) == Some(panes::RAYS)
            {
                self.one_picture_in_double_glass(panes, pipe);
                if !self.begin() {
                    super::prof::sub_end(super::prof::DISP_ARGS, t_args);
                    return;
                }
            }
            if !self.arguments(pipe, made, 0) {
                super::prof::sub_end(super::prof::DISP_ARGS, t_args);
                r.counts.left_out.fetch_add(1, Relaxed);
                self.write_down(pipe, "LEFT OUT (arguments)", None, None, None);
                return;
            }
            super::prof::sub_end(super::prof::DISP_ARGS, t_args);
            if waits_for_exposure_histogram(self.current_program().and_then(Program::compute)) {
                static HEARTBEAT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
                if !HEARTBEAT.swap(true, Relaxed) {
                    tracing::info!(
                        hash = format_args!("{EXPOSURE_SUMS:016x}"),
                        "PC renderer: exposure histogram memory barrier active (LARP_EXPOSURE_UAV_BARRIER=0 disables)"
                    );
                }
                self.wait(Wait::SUMS);
            }
            let t_d3d = super::prof::sub_begin();
            self.tracker.emit(commands(&self.open));
            let began = slow::begins();
            for part in 0..parts {
                if part != 0 {
                    let first_group = part * parts::MOST;
                    self.first_group = first_group;
                    if !self.set_first_group(made, first_group) {
                        self.arguments(pipe, made, 0);
                    }
                }
                let list = commands(&self.open);
                match (indirect, &cut) {
                    (None, _) if parts > 1 => list.Dispatch((groups[0] - part * parts::MOST).min(parts::MOST), groups[1], groups[2]),
                    (None, _) => list.Dispatch(groups[0], groups[1], groups[2]),
                    (Some(_), Some((buffer, at))) => {
                        list.ExecuteIndirect(&r.signatures[2], 1, buffer, at + parts::EACH * u64::from(part), None, 0);
                        self.tally.indirect += 1;
                    }
                    (Some(address), None) => {
                        if !self.indirect(2, address) {
                            super::prof::sub_end(super::prof::DISP_D3D, t_d3d);
                            return;
                        }
                    }
                }
            }
            super::prof::sub_end(super::prof::DISP_D3D, t_d3d);
            self.first_group = 0;
            slow::is_over(began, || format!("to dispatch {} ({pipe:?}, {indirect:x?})", made.past()));
            if listing::on() {
                let mut what = indirect.map_or_else(|| format!("dispatch {} {} {}", groups[0], groups[1], groups[2]), |a| format!("dispatch at {a:#x}"));
                if parts > 1 {
                    what += &format!(" in {parts} parts");
                }
                self.write_down(pipe, &what, indirect.map(|a| (2, a)), Some((made, 0)), None);
            }
            if listing::watches() {
                self.tell_of_writes(pipe, made, &format!("{groups:?} {indirect:x?}"));
            }
            self.worked = true;
            self.tracker.mark_wrote_work();
            self.tally.dispatches += 1;
            if rr::on() {
                self.tell_of_rays(pipe);
            }
        }
    }

    /// Runs the double-glass normal-unification compute pass right before `CS_RayPrePass_Alpha`.
    unsafe fn one_picture_in_double_glass(&mut self, panes: &panes::Panes, pipe: Pipe) {
        let r = self.shared();
        // SAFETY: reads active compute root table for the upcoming dispatch; texture stays alive until list runs.
        unsafe {
            let Some(roots) = pipe.roots(self.ctx) else { return };
            let Some(at) = roots.table_at(0) else { return };
            self.table(pipe, 1, at, &roots);
            let record = self.cell(1, at, 117).record;
            match r.texture_shown(record).filter(|t| panes::known(t)) {
                Some(glass) => {
                    self.aside(std::slice::from_ref(&glass), |list| panes.record(list, &glass));
                }
                None => r.why_of("double glass: not the surfaces we know", || r.of_record(record)),
            }
        }
    }

    /// The work of a draw begins: into these targets, and by these programs if that is asked for.
    fn mark_draw(&mut self) {
        if crash::on() {
            let names = self.current_program().map(Program::names).unwrap_or_default();
            self.crumb(|| format!("draw {names}"));
        }
        if let Some(clock) = clock::running()
            && let Some(open) = &mut self.open
        {
            let mut kind = DefaultHasher::new();
            let by_program = clock::wanted() > 1;
            (self.targets_of, by_program.then_some(self.object)).hash(&mut kind);
            let (bound, program) = (&self.bound, self.program);
            clock.mark(open, kind.finish() | 1 << 63, || {
                let to: Vec<String> = bound.iter().map(|b| b.says()).collect();
                // SAFETY: `self.program_cache` owns the `Arc<Program>` for the lifetime of `self`.
                let names = program.filter(|_| by_program).map(|(_, p)| unsafe { (&*p.0).names() }).unwrap_or_default();
                format!("draws {names} to [{}]", to.join(" "))
            });
        }
    }

    unsafe fn indirect(&mut self, kind: usize, address: u64) -> bool {
        let r = self.shared();
        let address = r.space.title_address(address);
        self.reach("arguments of the card's", address, 20);
        let Some((buffer, at)) = r.space.place(address) else {
            r.why("arguments of the card's outside the space");
            return false;
        };
        // SAFETY: a live buffer, a signature of ours; the caller's list.
        unsafe { commands(&self.open).ExecuteIndirect(&r.signatures[kind], 1, buffer, at, None, 0) };
        self.tally.indirect += 1;
        true
    }

    /// Fused `reach()` + `space.va()` avoiding redundant `backed()` + `va()` granule/window lookups.
    #[inline]
    fn reach_va(&self, who: &'static str, address: u64, len: u64) -> u64 {
        if address == 0 {
            return 0;
        }
        if let Some(va) = self.r.space.va_if_backed(address, len) {
            return va;
        }
        if let Err(why) = self.r.space.show(address, len, Wants::Always(who)) {
            self.r.why_of(&format!("an address without memory: {}", why.split(" at ").next().unwrap_or(&why)), || why.clone());
        }
        self.r.space.va(address)
    }

    /// Sees to it that memory stands behind bytes named by an address alone.
    fn reach(&self, who: &'static str, address: u64, len: u64) {
        if address != 0 && !self.r.space.backed(address, len) {
            if let Err(why) = self.r.space.show(address, len, Wants::Always(who)) {
                self.r.why_of(&format!("an address without memory: {}", why.split(" at ").next().unwrap_or(&why)), || why.clone());
            }
        }
    }

    /// The program of an API object.
    /// Writes a call down, if the frame is ([`listing`]): just behind the call.
    ///
    /// # Safety
    /// As [`Self::draw`].
    unsafe fn write_down(&mut self, pipe: Pipe, call: &str, from: Option<(usize, u64)>, made: Option<(&Made, u32)>, counted: Option<u32>) {
        if !listing::on() {
            return;
        }
        let r = self.shared();
        let mut what = format!(
            "{} {:x} {} {call}",
            match pipe {
                Pipe::Graphics => "G",
                Pipe::Compute => "C",
                Pipe::Async => "A",
            },
            self.ctx,
            self.current_program().map_or_else(|| "?".to_owned(), Program::names),
        );
        if pipe == Pipe::Graphics {
            let to: Vec<String> = self.bound.iter().map(|b| b.says()).collect();
            what.push_str(&format!(" TO [{}]", to.join(" ")));
        }
        // SAFETY: the caller's.
        unsafe {
            if let (Some((made, quad)), Some(roots)) = (made, pipe.roots(self.ctx)) {
                if pipe == Pipe::Graphics && quad != 0xf {
                    what.push_str(&format!(" QUAD {quad:x}"));
                }
                let n = usize::from(pipe != Pipe::Graphics);
                let (_, _, shader, unordered) = pipe.values();
                let Some(plan) = made.plan().cloned() else { return };
                let looked = self.current_program().is_some_and(|p| listing::wanted(&p.names()));
                let mut bytes = String::new();
                if looked {
                    for stage in &plan.stages {
                        let views = [("t", &stage.srvs), ("u", &stage.uavs)];
                        let views = views.iter().flat_map(|(l, runs)| runs.iter().flat_map(|run| &run.views).map(move |(_, v)| (*l, v.slot, v.entry)));
                        let plain = stage.cbvs.iter().map(|v| ("b", v.slot, v.entry)).chain(stage.raw_srvs.iter().map(|v| ("r", v.slot, v.entry)));
                        for (letter, slot, entry) in plain.chain(views) {
                            let Some(i) = roots.table_at(slot) else { continue };
                            let record = self.cell(n, i, entry).record;
                            if let Some((address, len)) = r.views.bytes_shown(record) {
                                bytes.push_str(&format!("{letter}{slot}.{entry} at {address:#x}, {len:#x} bytes\n"));
                                bytes.push_str(&r.bytes_at(address, len));
                            }
                        }
                        for (letter, all, (first, count), values) in [("T", &stage.root_srvs, roots.shader, shader), ("U", &stage.root_uavs, roots.unordered, unordered)] {
                            for v in all {
                                let i = v.slot.wrapping_sub(first);
                                let address = if i < count { r.space.title_address(ctx!(self, values + 8 * usize::from(i))) } else { 0 };
                                bytes.push_str(&format!("{letter}{} at {address:#x}\n", v.slot));
                                bytes.push_str(&r.bytes_at(address, LOOKED));
                            }
                        }
                    }
                }
                for stage in &plan.stages {
                    for v in &stage.cbvs {
                        what.push_str(&format!(" b{}.{}={}", v.slot, v.entry, self.of_entry(n, &roots, v.slot, v.entry)));
                    }
                    for v in &stage.raw_srvs {
                        what.push_str(&format!(" r{}.{}={}", v.slot, v.entry, self.of_entry(n, &roots, v.slot, v.entry)));
                    }
                    for (letter, runs) in [("t", &stage.srvs), ("u", &stage.uavs)] {
                        for (_, v) in runs.iter().flat_map(|run| &run.views) {
                            what.push_str(&format!(" {letter}{}.{}={}", v.slot, v.entry, self.of_entry(n, &roots, v.slot, v.entry)));
                        }
                    }
                    for (letter, all, (first, count), values) in [("T", &stage.root_srvs, roots.shader, shader), ("U", &stage.root_uavs, roots.unordered, unordered)] {
                        for v in all {
                            let i = v.slot.wrapping_sub(first);
                            let address = if i < count { r.space.title_address(ctx!(self, values + 8 * usize::from(i))) } else { 0 };
                            what.push_str(&format!(" {letter}{}={address:#x}", v.slot));
                        }
                    }
                    for s in &stage.structures {
                        let at = roots.table_at(s.slot).and_then(|i| self.structure_named(n, i, s.entry)).unwrap_or(0);
                        what.push_str(&format!(" S{}.{}={at:#x}", s.slot, s.entry));
                    }
                }
                // (What a program takes by its number alone, which hand-written ones do: whether it reads or writes there only it knows.)
                for &(slot, entry) in &plan.slot_entries {
                    what.push_str(&format!(" n{slot}.{entry}={}", self.of_entry(n, &roots, slot, entry)));
                }
                if looked {
                    let from: Vec<String> = super::hooks::base().map(engine::callers).unwrap_or_default().iter().map(|at| format!("+{at:x}")).collect();
                    listing::look(&format!("{}.{} {what}\ncalled from {}", self.number, self.calls, from.join(" < ")), &bytes);
                    // Its buffers whole, as they are behind it.
                    let names: String = self.current_program().map(Program::names).unwrap_or_default().split_whitespace().collect::<Vec<_>>().join("+");
                    for stage in &plan.stages {
                        for (letter, runs) in [("t", &stage.srvs), ("u", &stage.uavs)] {
                            for (_, v) in runs.iter().flat_map(|run| &run.views) {
                                let Some(i) = roots.table_at(v.slot) else { continue };
                                let record = self.cell(n, i, v.entry).record;
                                if let Some((address, len)) = r.views.bytes_shown(record)
                                    && let Some((buffer, at)) = r.space.place(address)
                                {
                                    listing::keep(commands(&self.open), &r.device, format!("-{names}-{letter}{}.{}.buf", v.slot, v.entry), buffer, at, len);
                                }
                            }
                        }
                    }
                }
            }
            let place = from.and_then(|(kind, address)| r.space.place(r.space.title_address(address)).map(|(b, at)| (kind, b, at)));
            listing::say(self.number, self.calls, what, commands(&self.open), place, counted);
        }
        self.calls += 1;
    }

    /// Writes down what is neither a draw nor a dispatch.
    fn note(&mut self, what: impl FnOnce() -> String) {
        if listing::on() {
            // SAFETY: the list that is open.
            unsafe { listing::say(self.number, self.calls, format!("- {:x} {}", self.ctx, what()), commands(&self.open), None, None) };
            self.calls += 1;
        }
    }

    /// Has it logged when the call just recorded writes a texture somebody watches ([`listing::watches`]), or names one by its number alone.
    ///
    /// # Safety
    /// As [`Self::draw`].
    unsafe fn tell_of_writes(&mut self, pipe: Pipe, made: &Made, call: &str) {
        let mut all: Vec<(u32, String)> = Vec::new();
        if pipe == Pipe::Graphics {
            all.extend(self.bound.iter().map(|b| (b.tex.id, "drawn into".to_owned())));
        }
        // SAFETY: the caller's.
        unsafe {
            let Some(roots) = pipe.roots(self.ctx) else { return };
            let n = usize::from(pipe != Pipe::Graphics);
            let Some(plan) = made.plan().cloned() else { return };
            let views = plan.stages.iter().flat_map(|s| &s.uavs).flat_map(|run| &run.views).map(|(_, v)| (v.slot, v.entry, "u"));
            for (slot, entry, how) in views.chain(plan.slot_entries.iter().map(|&(slot, entry)| (slot, entry, "n"))) {
                let says = self.of_entry(n, &roots, slot, entry);
                let number = says.strip_prefix("tex").and_then(|t| t.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok());
                all.extend(number.map(|id| (id, format!("{how}{slot}.{entry}"))));
            }
        }
        let names = || self.current_program().map_or_else(|| "?".to_owned(), Program::names);
        for (id, how) in all.iter().filter(|(id, _)| listing::watched(*id)) {
            tracing::info!("PC renderer: watched: tex{id} {how} in frame {} by {} {call} (list {})", self.r.space.frames(), names(), self.number);
        }
    }

    /// What an entry of a table shows, for people.
    unsafe fn of_entry(&mut self, n: usize, roots: &Roots, slot: u8, entry: u32) -> String {
        let Some(i) = roots.table_at(slot) else { return "no table".into() };
        // SAFETY: the caller's: the record is the engine's, bound now.
        unsafe {
            let c = self.cell(n, i, entry);
            let mut says = self.r.of_record(c.record);
            // (What our slot really shows, where that is not what the record says.)
            if let Some(shown) = self.r.views.shown(c.slot)
                && !says.starts_with(&shown)
            {
                says.push_str(&format!("~{shown}"));
            }
            says
        }
    }

    /// The program currently bound to this recorder, borrowed without touching its `Arc` refcount.
    #[inline]
    fn current_program(&self) -> Option<&Program> {
        // SAFETY: every `ProgramRef` stored in `self.program` points into an `Arc<Program>` owned
        // by `self.program_cache`, which never removes entries for the lifetime of `self`.
        self.program.map(|(_, p)| unsafe { &*p.0 })
    }

    /// The program of an object of the engine's API. The recorder's `program_cache` owns the `Arc`
    /// permanently so switching pipelines performs zero cross-core atomic refcount traffic.
    fn program_of<'a>(&mut self, object: usize) -> Option<&'a Program> {
        if object == 0 {
            self.r.counts.not_made.fetch_add(1, Relaxed);
            return None;
        }
        if let Some((o, p)) = self.program
            && o == object
        {
            // SAFETY: `self.program_cache` keeps the `Program` alive for the lifetime of `self`.
            return Some(unsafe { &*p.0 });
        }
        if let Some(cached) = self.program_cache.get(&object) {
            let ptr = ProgramRef(Arc::as_ptr(cached));
            self.program = Some((object, ptr));
            // SAFETY: `self.program_cache` keeps `cached` alive for the lifetime of `self`.
            return Some(unsafe { &*ptr.0 });
        }
        match self.r.programs.of(object) {
            Some(p) => {
                let ptr = ProgramRef(Arc::as_ptr(&p));
                self.program_cache.insert(object, p);
                self.program = Some((object, ptr));
                // SAFETY: `self.program_cache` now owns the `Arc<Program>` permanently.
                Some(unsafe { &*ptr.0 })
            }
            None => {
                self.r.why("a pipeline object nobody described");
                None
            }
        }
    }

    /// The pipeline of the next draw, and its quad mask. (For how long: see [`Self::program_of`].)
    unsafe fn graphics_program<'a>(&mut self, bits: u64) -> Option<(&'a Made, u32)> {
        // SAFETY: the caller's.
        unsafe {
            let r = self.shared();
            let object = r.engine.graphics_pipeline(self.ctx, bits, self.object);
            self.object = object;
            if object == 0 {
                self.program_of(0)?;
            }
            if ctx!(self, at::PIPELINE_WAIT, u8) == 1 {
                // The engine waits here for its own thread that makes the object.
                while get::<i8>(object + 0x1d) >= 0 && ctx!(self, at::PIPELINE_WAIT, u8) != 0 {
                    std::thread::yield_now();
                }
            }
            let p = self.program_of(get::<usize>(object + 0x38))?;
            let quad = engine::quad_pixels(ctx!(self, at::QUAD_MASK), p.samples, p.sample_mask);
            if quad == Some(0) {
                r.counts.masked.fetch_add(1, Relaxed);
                return None;
            }
            let made = r.programs.ready(p, quad.is_some())?;
            Some((made, quad.unwrap_or(0xf)))
        }
    }

    /// Binds the context's targets, in their layouts.
    pub(crate) unsafe fn bind_targets(&mut self) -> Result<(), String> {
        let r = self.shared();
        let count = ctx!(self, at::TARGET_COUNT, u32).min(8);
        let mut views = [0usize; 9];
        let mut colours = 0;
        for (i, v) in views.iter_mut().enumerate().take(count as usize) {
            *v = ctx!(self, at::TARGETS + 8 * i);
            if *v == 0 {
                break;
            }
            colours += 1;
        }
        views[8] = ctx!(self, at::DEPTH);
        let changed = self.targets_of != Some((views, colours));
        if changed {
            self.targets_of = None;
            self.targets.room();
            self.bound.clear();
            let mut handles = [D3D12_CPU_DESCRIPTOR_HANDLE::default(); 8];
            let mut formats = [0u32; 8];
            for (i, h) in handles.iter_mut().enumerate().take(colours as usize) {
                // SAFETY: a target view the engine has bound.
                let (tex, t) = unsafe { self.targets.get(&r.textures, views[i], false) }?;
                *h = t.at;
                formats[i] = t.format();
                self.bound.extend(t.with(&tex));
            }
            let depth = match views[8] {
                0 => None,
                v => {
                    // SAFETY: as above.
                    let (tex, t) = unsafe { self.targets.get(&r.textures, v, true) }?;
                    self.bound.extend(t.with(&tex));
                    Some(t.at)
                }
            };
            // SAFETY: descriptors of our own heaps, read during the call.
            unsafe {
                commands(&self.open).OMSetRenderTargets(colours, (colours != 0).then_some(handles.as_ptr()), false, depth.as_ref().map(std::ptr::from_ref));
            }
            self.targets_of = Some((views, colours));
            if rr::on() {
                rr::targets(&formats[..colours as usize], &self.bound, r.space.frames());
            }
        }
        if changed || !self.tracker.is_settled() {
            self.tracker.bind(&self.bound);
        }
        Ok(())
    }

    /// The viewport, scissor, factors, vertex and index buffers and the topology of a draw; the draw as the card has to make it.
    unsafe fn fixed_state(&mut self, made: &Made, work: Work) -> Option<Work> {
        let r = self.shared();
        // SAFETY: the caller's; plain settings on a list of ours, with values on our stack.
        unsafe {
            let list = commands(&self.open);
            let viewport: [u32; 6] = ctx!(self, at::VIEWPORT);
            if self.fixed.viewport != Some(viewport) {
                let [x, y, w, h, from, to] = viewport.map(f32::from_bits);
                list.RSSetViewports(&[D3D12_VIEWPORT { TopLeftX: x, TopLeftY: y, Width: w, Height: h, MinDepth: from, MaxDepth: to }]);
            }
            if let Some(scissor) = self.fixed.clip(viewport, ctx!(self, at::SCISSOR)) {
                let [left, top, right, bottom] = scissor;
                list.RSSetScissorRects(&[RECT { left, top, right, bottom }]);
            }
            let blend: [u32; 4] = ctx!(self, at::BLEND_FACTOR);
            if self.fixed.blend != Some(blend) {
                self.fixed.blend = Some(blend);
                list.OMSetBlendFactor(Some(&blend.map(f32::from_bits)));
            }
            let stencil = ctx!(self, at::STENCIL, u32) & 0xff;
            if self.fixed.stencil != Some(stencil) {
                self.fixed.stencil = Some(stencil);
                list.OMSetStencilRef(stencil);
            }
            let bounds = r.engine.depth_bounds(self.ctx).map(f32::to_bits);
            if self.fixed.bounds != Some(bounds) {
                self.fixed.bounds = Some(bounds);
                list.OMSetDepthBounds(f32::from_bits(bounds[0]), f32::from_bits(bounds[1]));
            }
            if let Work::Groups { .. } | Work::Indirect { kind: 3, .. } = work {
                return Some(work);
            }
            self.vertex_buffers();
            let topology: u8 = ctx!(self, at::TOPOLOGY);
            let (card, work) = match (topology, work) {
                (engine::RECTANGLES, w) => (4, rectangles(made.rectangles(), w).or_else(|| why(&r, "rectangles drawn in a way we cannot"))?),
                (engine::FAN | engine::QUADS, Work::Vertices { count, instances, first }) => {
                    let (object, count) =
                        if topology == engine::FAN { (r.engine.fan_indices, (count * 3).saturating_sub(6)) } else { (r.engine.quad_indices, count * 6 / 4) };
                    self.index_buffer(get::<usize>(object));
                    (4, Work::Indices { count, instances, first: 0, base: first as i32 })
                }
                (engine::FAN | engine::QUADS, _) => why(&r, "fans or quads with indices of their own")?,
                (1..=5, w) => (i32::from(topology), w),
                _ => why(&r, &format!("topology {topology}"))?,
            };
            if self.fixed.topology != Some(card) {
                self.fixed.topology = Some(card);
                commands(&self.open).IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY(card));
            }
            if matches!(work, Work::Indices { .. } | Work::Indirect { kind: 1, .. }) && !matches!(topology, engine::FAN | engine::QUADS) {
                self.index_buffer(ctx!(self, at::INDEX));
            }
            Some(work)
        }
    }

    unsafe fn index_buffer(&mut self, object: usize) {
        // SAFETY: the caller's: an index buffer object of the engine's, or none.
        unsafe {
            let raw = if object == 0 {
                (0, 0, 0, 0)
            } else {
                (object, get::<u64>(object + 0x38), get::<u32>(object + 8), get::<u16>(object + 0xc) & 0xfff)
            };
            if self.ib_raw == Some(raw) {
                return;
            }
            self.ib_raw = Some(raw);
            let set = if object == 0 {
                (0, 0, false)
            } else {
                let (_, address, count, stride) = raw;
                let stride = u32::from(stride);
                let address = self.r.space.title_address(address);
                let va = self.reach_va("indices", address, u64::from(count) * u64::from(stride));
                (va, count * stride, stride == 4)
            };
            if self.fixed.index != Some(set) {
                self.fixed.index = Some(set);
                let view = D3D12_INDEX_BUFFER_VIEW {
                    BufferLocation: set.0,
                    SizeInBytes: set.1,
                    Format: if set.2 { DXGI_FORMAT_R32_UINT } else { DXGI_FORMAT_R16_UINT },
                };
                commands(&self.open).IASetIndexBuffer((set.0 != 0).then_some(&raw const view));
            }
        }
    }

    unsafe fn vertex_buffers(&mut self) {
        let count = ctx!(self, at::VERTEX_COUNT, u32).min(16) as usize;
        let mut raw = [(0usize, 0u64, 0u64, 0u32, 0u16); 16];
        let mut n = 0usize;
        for i in 0..count {
            let object: usize = ctx!(self, at::VERTEX + 8 * i);
            // (Places with nothing in them are left out and the rest moves up, as the engine does it.)
            if object == 0 {
                continue;
            }
            let place: u64 = ctx!(self, at::VERTEX_PLACE + 8 * i);
            // SAFETY: the caller's: a vertex buffer object of the engine's.
            let (address, elements, stride) =
                unsafe { (get::<u64>(object + 0x38), get::<u32>(object + 8), get::<u16>(object + 0xc) & 0xfff) };
            raw[n] = (object, place, address, elements, stride);
            n += 1;
        }
        if self.vb_raw_valid && self.vb_raw_n as usize == n && self.vb_raw[..n] == raw[..n] {
            return;
        }
        self.vb_raw[..n].copy_from_slice(&raw[..n]);
        self.vb_raw_n = n as u8;
        self.vb_raw_valid = true;
        let mut changed = 0..0;
        for i in 0..n {
            let (_, place, address, elements, stride) = raw[i];
            let (offset, step) = (place >> 32, place as u32);
            let bytes = u64::from(stride) * u64::from(elements);
            let address = self.r.space.title_address(address) + offset;
            let remaining = bytes.saturating_sub(offset);
            let va = self.reach_va("vertices", address, remaining.max(1));
            let view = D3D12_VERTEX_BUFFER_VIEW {
                BufferLocation: va,
                SizeInBytes: remaining as u32,
                StrideInBytes: step,
            };
            self.vertices.update(i, view, &mut changed);
        }
        if changed.start < changed.end {
            // SAFETY: the recorder owns this range of compacted views for the call.
            unsafe { commands(&self.open).IASetVertexBuffers(changed.start as u32, Some(&self.vertices.views[changed])) };
        }
    }

    /// Sets a pipeline, its root signature and everything its plan names. `false`: it cannot run.
    unsafe fn arguments(&mut self, pipe: Pipe, made: &Made, quad: u32) -> bool {
        let (Some(state), Some(signature), Some(plan)) = (made.state(), made.signature(), made.plan()) else { return false };
        let n = usize::from(pipe != Pipe::Graphics);
        // SAFETY: the caller's.
        let Some(roots) = (unsafe { pipe.roots(self.ctx) }) else {
            self.r.why("a draw or dispatch without the engine's layout");
            return false;
        };
        let t_tbl = super::prof::sub_begin();
        for i in 0..4 {
            // SAFETY: the caller's.
            unsafe { self.table(pipe, n, i, &roots) };
        }
        super::prof::sub_end(super::prof::ARG_TABLE, t_tbl);
        // SAFETY: objects that live as long as the pipelines do; a list of ours.
        let t_st = super::prof::sub_begin();
        unsafe {
            let list = commands(&self.open);
            if self.state != state.as_raw() as usize {
                self.state = state.as_raw() as usize;
                made.set(list);
                if t_st != 0 {
                    super::prof::count(super::prof::C_PSO);
                }
            }
            if self.sets[n].signature != signature.as_raw() as usize {
                self.sets[n].anew(signature.as_raw() as usize);
                if n == 0 { list.SetGraphicsRootSignature(signature) } else { list.SetComputeRootSignature(signature) }
                if t_st != 0 {
                    super::prof::count(super::prof::C_RS);
                }
            }
        }
        if let Some(param) = plan.system
            && !self.sets[n].system
        {
            self.sets[n].system = true;
            let value = self.r.views.card(SYSTEM).ptr;
            self.set(n, param, Kind::Views, value);
        }
        super::prof::sub_end(super::prof::ARG_STATE, t_st);
        for (stage_no, stage) in plan.stages.iter().enumerate() {
            // SAFETY: the caller's.
            if !unsafe { self.stage(pipe, n, &roots, plan, stage_no as u32, stage, quad) } {
                return false;
            }
        }
        true
    }

    /// Updates only the `FirstGroupX` root constant dword for subsequent parts of a split dispatch.
    /// Returns `false` if the shader stores `FirstGroupX` in an upload CBV (`WordsAt::View`), so caller re-runs `arguments()`.
    unsafe fn set_first_group(&mut self, made: &Made, first_group: u32) -> bool {
        let Some(plan) = made.plan() else { return false };
        let mut updated = false;
        let list = commands(&self.open);
        for stage in &plan.stages {
            let Some(w) = &stage.words else { continue };
            for &(dword, from) in &w.from {
                if matches!(from, Source::FirstGroupX) {
                    match w.at {
                        WordsAt::Constants { param } => {
                            let idx = dword as usize;
                            if idx >= 64 {
                                return false;
                            }
                            if let Some(words) = self.sets[1].words.get_mut(param as usize) {
                                words[idx] = first_group;
                            }
                            // SAFETY: verified compute root constant parameter from `made.plan`.
                            unsafe {
                                list.SetComputeRoot32BitConstants(param, 1, (&raw const first_group).cast(), dword);
                            }
                            updated = true;
                        }
                        WordsAt::View { .. } => return false,
                    }
                }
            }
        }
        updated
    }

    #[inline]
    fn set(&mut self, n: usize, param: u32, kind: Kind, value: u64) {
        let bit = 1u64 << param;
        let set = &mut self.sets[n];
        if set.valid & bit != 0 && set.values[param as usize] == value {
            return;
        }
        set.valid |= bit;
        set.values[param as usize] = value;
        let list = commands(&self.open);
        let handle = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: value };
        let t_set = super::prof::sub_begin();
        // SAFETY: a parameter of the root signature in place, of this kind (the plan is made with it), and a value for it.
        unsafe {
            match (n, kind) {
                (0, Kind::Constants) => list.SetGraphicsRootConstantBufferView(param, value),
                (0, Kind::Shader) => list.SetGraphicsRootShaderResourceView(param, value),
                (0, Kind::Unordered) => list.SetGraphicsRootUnorderedAccessView(param, value),
                (0, Kind::Views) => list.SetGraphicsRootDescriptorTable(param, handle),
                (_, Kind::Constants) => list.SetComputeRootConstantBufferView(param, value),
                (_, Kind::Shader) => list.SetComputeRootShaderResourceView(param, value),
                (_, Kind::Unordered) => list.SetComputeRootUnorderedAccessView(param, value),
                (_, Kind::Views) => list.SetComputeRootDescriptorTable(param, handle),
            }
        }
        if t_set != 0 {
            super::prof::sub_end_count(super::prof::ARG_SET, super::prof::C_SET, t_set);
        }
    }

    /// Brings table `i` of a pipe up to date: a ready one of the engine's, or the entries of what is bound to the engine's slots now.
    unsafe fn table(&mut self, pipe: Pipe, n: usize, i: usize, roots: &Roots) {
        let Some(layout) = roots.layout(i) else {
            self.tables[n][i].unbind();
            return;
        };
        let ready: u64 = ctx!(self, pipe.values().0 + 8 * i);
        {
            let t = &self.tables[n][i];
            if !t.dirty && t.stamp != 0 && t.layout == layout.address() && t.ready == ready {
                return;
            }
        }
        let r = self.shared();
        let first = self.views_base_or_load();
        let probe = table_probe_on();
        let t = &mut self.tables[n][i];
        let prev_layout = t.layout;
        let prev_ready = t.ready;
        if super::prof::enabled() {
            super::prof::count(super::prof::C_TABLE_MISS);
        }
        (t.dirty, t.layout, t.ready) = (false, layout.address(), ready);
        t.plain_words = [None; 2];
        t.words.clear();
        t.cells.clear();
        if ready != 0 {
            if probe {
                TP_READY.fetch_add(1, Relaxed);
            }
            // SAFETY: variable of the engine's.
            let delta = unsafe { get::<u64>(r.engine.views_delta) };
            let slot = ready.wrapping_sub(delta).wrapping_sub(first) / 32;
            if slot < u64::from(TITLE) {
                (t.run, t.stamp) = (slot as u32, 1 << 40 | slot);
                self.tally.ready += 1;
                return;
            }
            r.why("a ready table outside the engine's heap");
        }
        self.stamps += 1;
        (t.run, t.stamp) = (NONE, 2 << 40 | self.stamps);
        // SAFETY: the caller's; a layout of the engine's.
        unsafe {
            let size = layout.size();
            t.cells.resize(size as usize, EMPTY);
            if ready != 0 {
                return;
            }
            let ([n_srv, n_uav, n_cbv], base) = layout.line_spans();
            let cells = t.cells.as_mut_slice();
            let mut persistent = false;
            let mut put_cell = |entry: u32, record: u64| {
                if let Some(c) = cells.get_mut(entry as usize) {
                    // (The rest is as in [`EMPTY`] already.)
                    if record == 0 {
                        (c.record, c.slot) = (0, NULL);
                    } else {
                        c.record = record;
                        let place = record.wrapping_sub(first) / 32;
                        if first != 0 && place < u64::from(TITLE) {
                            c.slot = PERSISTENT_BASE + place as u32;
                            persistent = true;
                        } else {
                            c.slot = UNRESOLVED;
                        }
                    }
                }
            };
            for idx in 0..n_srv {
                let line = engine::TableLayout::entry_at(base, idx);
                let record = r.engine.record_kind::<0>(self.ctx, pipe, 0, line);
                put_cell(line.entry, record);
            }
            for idx in n_srv..n_srv + n_uav {
                let line = engine::TableLayout::entry_at(base, idx);
                let record = r.engine.record_kind::<1>(self.ctx, pipe, 0, line);
                put_cell(line.entry, record);
            }
            if n_cbv != 0 {
                let null_const = r.engine.null(2, 0);
                for idx in n_srv + n_uav..n_srv + n_uav + n_cbv {
                    let line = engine::TableLayout::entry_at(base, idx);
                    let record = r.engine.record_kind::<2>(self.ctx, pipe, null_const, line);
                    put_cell(line.entry, record);
                }
            }
            t.persistent_cells = persistent;
            if probe {
                TP_MISS.fetch_add(1, Relaxed);
                let prev = &mut self.probe_prev[n][i];
                let all_persist = t.cells.iter().all(|c| c.record == 0 || c.record.wrapping_sub(first) / 32 < u64::from(TITLE));
                if all_persist {
                    TP_ALL_PERSIST.fetch_add(1, Relaxed);
                }
                if prev_ready == 0 && prev_layout == layout.address() && prev.len() == t.cells.len() {
                    TP_SAME_LAYOUT.fetch_add(1, Relaxed);
                    let mut same_ptrs = true;
                    let mut same_bytes = true;
                    for (c, &(pr, pb)) in t.cells.iter().zip(prev.iter()) {
                        if c.record != pr {
                            same_ptrs = false;
                            same_bytes = false;
                            break;
                        }
                        if c.record != 0 && c.record.wrapping_sub(first) / 32 >= u64::from(TITLE) {
                            let cur = get::<[u32; 8]>(c.record as usize);
                            if cur != pb {
                                same_bytes = false;
                            }
                        }
                    }
                    if same_ptrs {
                        TP_SAME_PTRS.fetch_add(1, Relaxed);
                        if same_bytes {
                            TP_SAME_BYTES.fetch_add(1, Relaxed);
                        } else {
                            TP_PTR_DIFF_BYTES.fetch_add(1, Relaxed);
                        }
                    }
                } else {
                    TP_DIFF_LAYOUT.fetch_add(1, Relaxed);
                }
                prev.clear();
                prev.reserve(t.cells.len());
                for c in &t.cells {
                    let bytes = if c.record != 0 && c.record.wrapping_sub(first) / 32 >= u64::from(TITLE) {
                        get::<[u32; 8]>(c.record as usize)
                    } else {
                        [0u32; 8]
                    };
                    prev.push((c.record, bytes));
                }
            }
        }
        self.tally.tables += 1;
    }

    /// Cached base address of the engine's persistent view records table (`r.engine.views`).
    #[inline]
    fn views_base_or_load(&mut self) -> u64 {
        let mut first = self.views_base;
        if first == 0 {
            // SAFETY: a variable of the engine's.
            first = unsafe { get::<u64>(self.r.engine.views) };
            self.views_base = first;
        }
        first
    }

    /// The persistent place of a record of the engine's, if it has one.
    #[inline]
    fn persistent(&mut self, record: u64) -> Option<u32> {
        let first = self.views_base_or_load();
        let place = record.wrapping_sub(first) / 32;
        (first != 0 && place < u64::from(TITLE)).then_some(place as u32)
    }

    /// The entry of a table, looked up. Always returns a concrete slot (`< SLOTS`) or [`NONE`],
    /// never [`UNRESOLVED`] or a [`PERSISTENT_BASE`] tag.
    unsafe fn cell(&mut self, n: usize, i: usize, entry: u32) -> Cell {
        let run = self.tables[n][i].run;
        if run != NONE {
            let place = run + entry;
            if place >= TITLE {
                return EMPTY;
            }
            let first = self.views_base_or_load();
            let record = first + 32 * u64::from(place);
            let slot = self.r.views.of(place);
            return Cell { record, slot, short: 0, len: 0, va: self.r.views.va(slot) };
        }
        let Some(&c) = self.tables[n][i].cells.get(entry as usize) else { return EMPTY };
        if c.slot != UNRESOLVED {
            if let Some(place) = c.persistent_place() {
                let slot = self.r.views.of(place);
                return Cell { record: c.record, slot, short: 0, len: 0, va: self.r.views.va(slot) };
            }
            return c;
        }
        // SAFETY: the caller's: a record the engine wrote.
        let c = unsafe { self.look_up(c.record) };
        self.tables[n][i].cells[entry as usize] = c;
        c
    }

    unsafe fn look_up(&mut self, record: u64) -> Cell {
        let prof_lu = super::prof::sub_begin();
        struct LuGuard(u64);
        impl Drop for LuGuard {
            fn drop(&mut self) {
                if self.0 != 0 {
                    super::prof::sub_end_count(super::prof::ARG_LOOKUP, super::prof::C_LOOKUP, self.0);
                }
            }
        }
        let _prof_lu = LuGuard(prof_lu);
        self.last_view = None;
        if record == 0 {
            return EMPTY;
        }
        let r = self.shared();
        if let Some(place) = self.persistent(record) {
            let slot = r.views.of(place);
            return Cell { record, slot, short: 0, len: 0, va: r.views.va(slot) };
        }
        // Made for this draw. Read the 32-byte record once for both `constants_of_words` and `RecordKey`.
        // SAFETY: the caller's: 32 bytes the engine wrote.
        let raw_words = unsafe { get::<[u32; 8]>(record as usize) };
        let constants = Views::constants_of_words(&raw_words);
        let mut raw_key = RecordKey([0; 4]);
        if constants.is_none() {
            raw_key = RecordKey::from_words(raw_words);
            if !self.transient_cache.is_empty()
                && let Some(&(slot, short, len, va)) = self.transient_cache.get(&raw_key)
            {
                return Cell { record, slot, short, len, va };
            }
            if !self.persist_transient.is_empty()
                && let Some(&e) = self.persist_transient.get(&raw_key)
            {
                if e.uav_bytes != 0 {
                    r.space.mark_gpu_written(e.uav_addr, e.uav_bytes, super::space::Space::GPU_SRC_UAV_VIEW);
                }
                super::prof::count(super::prof::C_PHIT);
                return Cell { record, slot: e.slot, short: e.short, len: e.len, va: e.va };
            }
        } else if let Some((address, size)) = constants {
            let addr = r.space.title_address(address);
            if !self.const_space_cache.is_empty()
                && let Some(&(short, va)) = self.const_space_cache.get(&(addr, size))
            {
                return Cell { record, slot: NONE, short, len: 0, va };
            }
            if !self.const_cache.is_empty()
                && let Some(&(short, va)) = self.const_cache.get(&(addr, size))
            {
                return Cell { record, slot: NONE, short, len: 0, va };
            }
        }
        let bytes = match constants {
            Some((address, size)) => Some((address, u64::from(size))),
            None => match r.views.raw_view_of_words(&raw_words) {
                RawView::Buffer(v) => {
                    let raw = (v.form == super::decode::Form::Raw && !v.unordered)
                        .then(|| (v.address + u64::from(v.shift), v.bytes() - u64::from(v.shift)));
                    self.last_view = Some((record, raw_key, v));
                    raw
                }
                RawView::Other => None,
            },
        };
        match bytes {
            Some((address, len)) => {
                let address = r.space.title_address(address);
                let (va, short_opt) = match r.space.va_and_short_if_backed(address, len) {
                    Some(both) => both,
                    None => {
                        self.reach("a view of bytes", address, len);
                        let short = if address % 16 == 0 { r.space.short(address, len) } else { None };
                        (r.space.va(address), short)
                    }
                };
                let short = short_opt.map_or(0, short_word);
                if short == 0 && constants.is_some() {
                    // SAFETY: bytes the card would read.
                    if let Some((va, short)) = unsafe { self.copy_constants(address, len as u32) } {
                        let sw = short_word(short);
                        self.const_cache.insert((address, len as u32), (sw, va));
                        return Cell { record, slot: NONE, short: sw, len: 0, va };
                    }
                    r.why_of("constants of a draw the programs cannot name", || format!("{len} bytes at {address:#x}"));
                } else if constants.is_some() {
                    if va != 0 {
                        self.const_space_cache.insert((address, len as u32), (short, va));
                    } else {
                        self.const_cache.insert((address, len as u32), (short, va));
                    }
                } else if va != 0 {
                    let row_len = len.min(u64::from(u32::MAX)) as u32;
                    // Cache transient raw-buffer SRV `(NONE, short, row_len, va)` for this frame so repeated
                    // draws skip `raw_view_of_words` + `Space` lookups; `slot_for` upgrades or promotes
                    // this key cleanly if a descriptor slot is later needed.
                    self.transient_cache.insert(raw_key, (NONE, short, row_len, va));
                    return Cell { record, slot: NONE, short, len: row_len, va };
                }
                let row_len = if constants.is_some() { 0 } else { len.min(u64::from(u32::MAX)) as u32 };
                Cell { record, slot: NONE, short, len: row_len, va }
            }
            None => Cell { record, slot: NONE, short: 0, len: 0, va: 0 },
        }
    }

    /// The view in the slot is about to be read, by work that may be done only once: a texture that is on its way is waited for ([`Views::bring`]).
    /// (Entries a program names itself, nearly all of them the engine's own. What it looks up by numbers of its material comes when it comes.)
    #[inline]
    fn bring(&self, slot: u32) {
        if self.r.views.is_coming(slot) {
            self.r.views.bring(slot);
        }
    }

    /// Per-frame cached transient CBV ring slot for `(va, aligned_size)`.
    #[inline]
    fn const_ring_slot(&mut self, va: u64, size: u32) -> u32 {
        let aligned_size = size.min(65536).next_multiple_of(256);
        if let Some(&slot) = self.const_slot_cache.get(&(va, aligned_size)) {
            return slot;
        }
        let slot = self.ring_slots(1);
        self.r.views.copied(slot, va, aligned_size);
        self.const_slot_cache.insert((va, aligned_size), slot);
        slot
    }

    /// The slot with the view of an entry, made now if it is a draw's own.
    #[inline]
    unsafe fn slot_of(&mut self, n: usize, i: usize, entry: u32) -> u32 {
        // Ready tables and `PERSISTENT_BASE`-tagged cells know their persistent place directly
        // without populating a Cell or touching unused `SlotMeta::va`.
        let t = &self.tables[n][i];
        if t.run != NONE {
            let place = t.run + entry;
            if place >= TITLE {
                return NULL;
            }
            let slot = self.r.views.of(place);
            if slot != NONE {
                return slot;
            }
        } else {
            let Some(&c) = t.cells.get(entry as usize) else { return NULL };
            if c.slot < PERSISTENT_BASE {
                return c.slot;
            }
            if let Some(place) = c.persistent_place() {
                let slot = self.r.views.of(place);
                if slot != NONE {
                    return slot;
                }
            }
        }
        // SAFETY: the caller's.
        let c = unsafe { self.cell(n, i, entry) };
        // SAFETY: `c` is the resolved cell for `(n, i, entry)`.
        unsafe { self.slot_for(n, i, entry, c) }
    }

    /// Use the cell just resolved for this entry. Materializing a transient descriptor changes its slot, never its record.
    #[inline]
    unsafe fn slot_for(&mut self, n: usize, i: usize, entry: u32, c: Cell) -> u32 {
        debug_assert!(c.slot < PERSISTENT_BASE || c.slot == NONE);
        if c.slot != NONE {
            return c.slot;
        }
        let prof_sf = super::prof::sub_begin();
        struct SfGuard(u64);
        impl Drop for SfGuard {
            fn drop(&mut self) {
                if self.0 != 0 {
                    super::prof::sub_end_count(super::prof::ARG_SLOTFOR, super::prof::C_SLOTFOR, self.0);
                }
            }
        }
        let _prof_sf = SfGuard(prof_sf);
        let mut slot = u32::MAX;
        let mut cache_key: Option<RecordKey> = None;
        let mut cached_permanent = false;
        let mut cached_uav = (0u64, 0u64);
        // SAFETY: the engine's record of this draw.
        unsafe {
            let decoded = if let Some((record, key, v)) = self.last_view.take()
                && record == c.record
            {
                Some((key, v))
            } else if c.record != 0 {
                let raw_words = get::<[u32; 8]>(c.record as usize);
                if c.va != 0
                    && let Some((_, size)) = Views::constants_of_words(&raw_words)
                {
                    let va = if c.va % 256 == 0 { c.va } else { self.beside(n, i, entry).map_or(0, |(va, _)| va) };
                    slot = self.const_ring_slot(va, size);
                    None
                } else if let RawView::Buffer(v) = self.r.views.raw_view_of_words(&raw_words) {
                    Some((RecordKey::from_words(raw_words), v))
                } else {
                    None
                }
            } else {
                None
            };
            if let Some((raw_key, v)) = decoded {
                if self.persist_region.is_none() {
                    self.persist_region = self.r.views.take_persist_region();
                    self.persist_epoch = self.r.space.layout_epoch();
                }
                if let Some((start, end)) = self.persist_region
                    && start + self.persist_used < end
                {
                    slot = start + self.persist_used;
                    self.persist_used += 1;
                    let (perm, uav_bytes) = self.r.views.buffer_ring(slot, &v);
                    cached_permanent = perm;
                    if uav_bytes != 0 {
                        cached_uav = (v.address, uav_bytes);
                    }
                }
                if slot == u32::MAX {
                    slot = self.ring_slots(1);
                    let _ = self.r.views.buffer_ring(slot, &v);
                }
                cache_key = Some(raw_key);
            } else if slot == u32::MAX {
                slot = self.ring_slots(1);
                self.r.views.transient(slot, c.record);
            }
        }
        let va = if c.va == 0 { self.r.views.va(slot) } else { c.va };
        if let Some(raw_key) = cache_key {
            if cached_permanent {
                super::prof::count(super::prof::C_PMISS);
                // Keep `transient_cache` and `persist_transient` strictly disjoint so promoted UAVs
                // and permanent descriptors are never shadowed by an earlier `(NONE, short, va)` entry.
                self.transient_cache.remove(&raw_key);
                self.persist_transient.insert(raw_key, PersistEntry { slot, short: c.short, len: c.len, va, uav_addr: cached_uav.0, uav_bytes: cached_uav.1 });
            } else {
                self.transient_cache.insert(raw_key, (slot, c.short, c.len, va));
            }
        }
        if let Some(cell) = self.tables[n][i].cells.get_mut(entry as usize) {
            cell.slot = slot;
            if cell.va == 0 {
                cell.va = va;
            }
        }
        slot
    }

    /// The card's address of an entry's bytes (0: it has none).
    unsafe fn bytes_of(&mut self, n: usize, i: usize, entry: u32) -> u64 {
        // Ready tables and `PERSISTENT_BASE`-tagged cells only need the slot's card address, not a whole Cell.
        let t = &self.tables[n][i];
        if t.run != NONE {
            let place = t.run + entry;
            if place >= TITLE {
                return 0;
            }
            let slot = self.r.views.of(place);
            if slot != NONE {
                return self.r.views.va(slot);
            }
        } else {
            let Some(&c) = t.cells.get(entry as usize) else { return 0 };
            if let Some(place) = c.persistent_place() {
                let slot = self.r.views.of(place);
                if slot != NONE {
                    return self.r.views.va(slot);
                }
            } else if c.slot != UNRESOLVED && (c.va != 0 || c.slot != NONE) {
                return c.va;
            }
        }
        // SAFETY: the caller's.
        unsafe {
            let c = self.cell(n, i, entry);
            if c.va == 0 && c.slot == NONE {
                if c.record == 0 {
                    return 0;
                }
                let slot = self.slot_for(n, i, entry, c);
                return self.r.views.va(slot);
            }
            c.va
        }
    }

    /// The card's address of a copy of an entry's constants that begins on 256 bytes, made once a list, and their size. (Blocks of constants in
    /// the game's files begin on 16 bytes, which a card of a PC does not take as constants.) `None`: they are no constants, or have no memory.
    unsafe fn beside(&mut self, n: usize, i: usize, entry: u32) -> Option<(u64, u32)> {
        // SAFETY: the caller's: a record the engine wrote, and bytes the card would read.
        unsafe {
            let record = self.cell(n, i, entry).record;
            if record == 0 {
                return None;
            }
            let (address, size) = Views::constants_at(record)?;
            let (va, _) = self.copy_constants(self.r.space.title_address(address), size)?;
            Some((va, size.min(65536)))
        }
    }

    /// A copy of constants of the title's on a multiple of 256 bytes: its address on the card, and the short one. It serves until their memory
    /// is written again ([`Kept`]); where nobody sees that it is one of this list's, in the tables' buffer. `None`: they have no memory.
    unsafe fn copy_constants(&mut self, address: u64, size: u32) -> Option<(u64, u64)> {
        let size = size.min(65536);
        if let Some(&found) = self.beside.get(&(address, size)) {
            return Some(found);
        }
        // SAFETY: the caller's: bytes the card would read.
        if let Some(found) = unsafe { self.r.kept.get(address, size) } {
            self.beside.insert((address, size), found);
            return Some(found);
        }
        let (at, to) = self.room(u64::from(size), 256);
        // SAFETY: the caller's: bytes the card would read; the room is this long.
        if !unsafe { self.r.space.read(address, to.cast(), u64::from(size)) } {
            return None;
        }
        self.tally.beside += 1;
        self.tally.beside_bytes += u64::from(size);
        let t = &self.r.views.tables;
        let found = (t.va + at, t.short + at);
        self.beside.insert((address, size), found);
        Some(found)
    }

    /// `count` slots of the ring in a row.
    fn ring_slots(&mut self, count: u32) -> u32 {
        debug_assert!(count <= BLOCK);
        if self.ring.1 + count > BLOCK {
            self.ring = (self.r.views.blocks.take(), 0);
        }
        let slot = Views::ring_slot(self.ring.0, self.ring.1);
        self.ring.1 += count;
        slot
    }

    /// Room in the tables' buffer: its place there and where to write.
    fn room(&mut self, bytes: u64, align: u64) -> (u64, *mut u32) {
        debug_assert!(bytes <= PIECE);
        let mut at = self.piece.1.next_multiple_of(align);
        if at + bytes > PIECE {
            self.piece.0 = WORDS + self.r.pieces.take() * PIECE;
            at = 0;
        }
        self.piece.1 = at + bytes;
        let place = self.piece.0 + at;
        (place, (self.r.views.tables.cpu + place as usize) as *mut u32)
    }

    /// Issues a non-faulting L1 prefetch for a future cell's `told` entry or raw transient record.
    #[inline(always)]
    fn prefetch_cell(r: &Renderer, next: Cell) {
        #[cfg(target_arch = "x86_64")]
        // SAFETY: x86 prefetch hints never fault; `place < TITLE` is in-bounds of `views.told`.
        unsafe {
            use std::arch::x86_64::{_MM_HINT_T0, _mm_prefetch};
            if let Some(place) = next.persistent_place() {
                _mm_prefetch::<_MM_HINT_T0>(r.views.told_ptr(place).cast());
            } else if next.slot == UNRESOLVED && next.record != 0 {
                _mm_prefetch::<_MM_HINT_T0>(next.record as *const i8);
            }
        }
        #[cfg(not(target_arch = "x86_64"))]
        let _ = (r, next);
    }

    /// Where the words of table `i` lie in the tables' buffer, for a program that wants them so.
    ///
    /// Most programs take a word with a short address as well as a slot's number. `plan` names the entries it takes as a number only, and
    /// `halves` those it wants shown another way: a table with such an entry gets words of its own.
    #[expect(clippy::too_many_arguments, reason = "all of it is the call's")]
    unsafe fn words(&mut self, n: usize, i: usize, table: &TableWords, packed: bool, plan: &Plan, stage_no: u32, halves: &[(u8, u32)], has_coming: bool) -> u64 {
        let r = self.shared();
        let title_slot = table.slot;
        let (numbers, halves) = (&plan.slot_entries[table.numbers.clone()], &halves[table.halves.clone()]);
        if n == 1 && has_coming {
            for &(_, e) in numbers {
                // SAFETY: the caller's.
                let slot = unsafe { self.slot_of(n, i, e) };
                self.bring(slot);
            }
        }
        let run = self.tables[n][i].run;
        let special = if run != NONE {
            !halves.is_empty() || numbers.iter().any(|&(_, e)| run + e < TITLE && r.views.is_short(r.views.of(run + e)))
        } else {
            !halves.is_empty() || !numbers.is_empty()
        };
        if run != NONE && !special {
            return Views::table(run, packed);
        }
        let plain_case = halves.is_empty() && numbers.is_empty();
        if plain_case
            && let Some(at) = self.tables[n][i].plain_words[usize::from(packed)]
        {
            return at;
        }
        let key = WordsKey { packed, plan: std::ptr::from_ref(plan) as usize, stage: stage_no, slot: title_slot };
        if !plain_case
            && let Some(&(_, at)) = self.tables[n][i].words.iter().find(|w| w.0 == key)
        {
            return at;
        }
        // SAFETY: the caller's.
        unsafe {
            let last = numbers.last().into_iter().chain(halves.last()).map(|e| e.1 + 1).max().unwrap_or(0);
            let count = if run != NONE {
                self.tally.ready_copied += 1;
                let said = u32::from(get::<u16>(self.tables[n][i].layout + 8));
                if said == 0 { UNSAID.max(last) } else { said.max(last) }
            } else {
                self.tables[n][i].cells.len() as u32
            };
            // (Looked up first: a view made on the way takes room of the ring, not of the words.)
            let mut words = std::mem::take(&mut self.word_scratch);
            words.clear();
            if words.capacity() < count as usize {
                words.reserve(count as usize);
            }
            const PF_AHEAD: u32 = 4;
            let t_wg = super::prof::sub_begin();
            if plain_case {
                debug_assert_eq!(run, NONE);
                for e in 0..count {
                    if e + PF_AHEAD < count {
                        Self::prefetch_cell(r, self.tables[n][i].cells[(e + PF_AHEAD) as usize]);
                    }
                    let raw = self.tables[n][i].cells[e as usize];
                    let word = if raw.record == 0 {
                        NULL
                    } else if let Some(place) = raw.persistent_place() {
                        r.views.told_word(place, packed)
                    } else if let short @ 1.. = raw.short_for(n == 1) {
                        short
                    } else if raw.slot < PERSISTENT_BASE {
                        r.views.word(raw.slot, packed)
                    } else if raw.slot == NONE {
                        let slot = self.slot_for(n, i, e, raw);
                        r.views.word(slot, packed)
                    } else {
                        let c = self.look_up(raw.record);
                        self.tables[n][i].cells[e as usize] = c;
                        if let short @ 1.. = c.short_for(n == 1) {
                            short
                        } else {
                            let slot = self.slot_for(n, i, e, c);
                            r.views.word(slot, packed)
                        }
                    };
                    words.push(word);
                }
            } else {
                // Both lists are sorted: one cursor each replaces a binary search for every entry.
                let (mut ni, mut hi) = (0usize, 0usize);
                for e in 0..count {
                    if run == NONE && e + PF_AHEAD < count {
                        Self::prefetch_cell(r, self.tables[n][i].cells[(e + PF_AHEAD) as usize]);
                    }
                    while ni < numbers.len() && numbers[ni].1 < e {
                        ni += 1;
                    }
                    while hi < halves.len() && halves[hi].1 < e {
                        hi += 1;
                    }
                    let half = hi < halves.len() && halves[hi].1 == e;
                    let number = ni < numbers.len() && numbers[ni].1 == e;
                    if run != NONE && !half && !number {
                        let place = run + e;
                        words.push(if place < TITLE { r.views.told_word(place, packed) } else { NULL });
                        continue;
                    }
                    if !half && !number {
                        let raw = self.tables[n][i].cells[e as usize];
                        if raw.record == 0 {
                            words.push(NULL);
                            continue;
                        }
                        if let Some(place) = raw.persistent_place() {
                            words.push(r.views.told_word(place, packed));
                            continue;
                        }
                        if let short @ 1.. = raw.short_for(n == 1) {
                            words.push(short);
                            continue;
                        }
                        if raw.slot < PERSISTENT_BASE {
                            words.push(r.views.word(raw.slot, packed));
                            continue;
                        }
                    }
                    let c = self.cell(n, i, e);
                    let word = if half {
                        let twin = self.ring_slots(1);
                        if c.record != 0 && r.views.twin(twin, c.record) {
                            r.views.slot_word(twin, packed)
                        } else {
                            r.views.slot_word(self.slot_for(n, i, e, c), packed)
                        }
                    } else if number {
                        let copy = if c.va % 256 != 0 { self.beside(n, i, e) } else { None };
                        if let Some((va, size)) = copy {
                            self.const_ring_slot(va, size)
                        } else {
                            r.views.slot_word(self.slot_for(n, i, e, c), packed)
                        }
                    } else if let short @ 1.. = c.short_for(n == 1) {
                        short
                    } else {
                        let slot = self.slot_for(n, i, e, c);
                        r.views.word(slot, packed)
                    };
                    words.push(word);
                }
            }
            super::prof::sub_end(super::prof::W_GATHER, t_wg);
            let t_wh = super::prof::sub_begin();
            let wide = words.len() > SHORT_TABLE;
            let lookup = ((1..=WIDE_TABLE).contains(&words.len()) && reuses() && r.pieces.over.load(Relaxed) == 0).then(|| {
                if wide {
                    UploadHints::find(&mut self.upload_hints.wide, &self.wide_uploads, self.frame, &words)
                } else {
                    UploadHints::find(&mut self.upload_hints.tables, &self.uploads, self.frame, &words)
                }
            });
            super::prof::sub_end(super::prof::W_HINT, t_wh);
            let t_wr = super::prof::sub_begin();
            let at = if let Some(Ok(at)) = lookup {
                self.tally.tables_reused += 1;
                self.tally.words_reused += u64::from(count);
                at
            } else {
                let (at, to) = self.room(u64::from(count.max(1)) * 4, 16);
                std::ptr::copy_nonoverlapping(words.as_ptr(), to, words.len());
                match lookup {
                    Some(Err(b)) if wide => self.wide_uploads[b].remember(self.frame, at, &words),
                    Some(Err(b)) => self.uploads[b].remember(self.frame, at, &words),
                    _ => {}
                }
                self.tally.table_words += u64::from(count);
                at
            };
            super::prof::sub_end(super::prof::W_ROOM, t_wr);
            self.word_scratch = words;
            if plain_case {
                self.tables[n][i].plain_words[usize::from(packed)] = Some(at);
            } else {
                self.tables[n][i].words.push((key, at));
            }
            at
        }
    }

    /// Sets what one program of a pipeline wants. `false`: drop this draw/dispatch (e.g. unbuilt AMD TLAS).
    #[expect(clippy::too_many_arguments, reason = "all of it is the draw's")]
    unsafe fn stage(&mut self, pipe: Pipe, n: usize, roots: &Roots, plan: &Plan, stage_no: u32, stage: &StagePlan, quad: u32) -> bool {
        let r = self.shared();
        let nothing = r.nothing.va;
        let (_, constants, shader, unordered) = pipe.values();
        // SAFETY: the caller's, all the way down.
        unsafe {
            let t_raw = super::prof::sub_begin();
            let mut shifts = 0u32;
            for v in &stage.raw_srvs {
                let va = match roots.table_at(v.slot) {
                    Some(i) => self.bytes_of(n, i, v.entry),
                    None => 0,
                };
                shifts |= ((va % 16 / 4) as u32) << (2 * v.shift_index);
                self.set(n, v.param, Kind::Shader, if va == 0 { nothing } else { va & !15 });
            }
            for v in &stage.structures {
                let at = match roots.table_at(v.slot) {
                    Some(i) => match self.structure_of(n, i, v.entry) {
                        Some(at) => at,
                        None => return false,
                    },
                    None => r.rays.nothing,
                };
                self.set(n, v.param, Kind::Shader, at);
                if let Some(param) = v.places {
                    let places = r.rays.beside(at).map_or(nothing, |place| r.rays.pool() + place);
                    self.set(n, param, Kind::Unordered, places);
                }
            }
            if let Some(param) = stage.pool {
                self.set(n, param, Kind::Unordered, r.rays.pool());
            }
            for v in &stage.cbvs {
                let va = match roots.table_at(v.slot) {
                    Some(i) => match self.bytes_of(n, i, v.entry) {
                        va if va % 256 == 0 => va,
                        _ => self.beside(n, i, v.entry).map_or(0, |(va, _)| va),
                    },
                    None => 0,
                };
                if va == 0 {
                    let c = roots.table_at(v.slot).map(|i| self.cell(n, i, v.entry)).filter(|c| c.record != 0);
                    let says = c.and_then(|c| Views::constants_at(c.record));
                    // (The engine has records that say there are none.)
                    if !matches!(says, Some((0, _) | (_, 0))) && !c.is_some_and(|c| r.engine.no_constants(c.record as usize)) {
                        r.why_of("a program's constants that are nowhere", || format!("entry {} of table {}: {:?} says {}", v.entry, v.slot, c.map(|c| (c.slot, c.short)), r.of_record(c.map_or(0, |c| c.record))));
                    }
                }
                self.set(n, v.param, Kind::Constants, if va == 0 { nothing } else { va });
            }
            for (all, (first, count), values, kind) in
                [(&stage.root_srvs, roots.shader, shader, Kind::Shader), (&stage.root_uavs, roots.unordered, unordered, Kind::Unordered)]
            {
                for v in all {
                    let i = v.slot.wrapping_sub(first);
                    let mut va = 0;
                    if i < count {
                        let address = r.space.title_address(ctx!(self, values + 8 * usize::from(i)));
                        va = self.reach_va("a root address", address, 4);
                        if matches!(kind, Kind::Unordered) && va != 0 {
                            r.space.mark_gpu_written(address, 4, super::space::Space::GPU_SRC_ROOT_UAV);
                        }
                    }
                    self.set(n, v.param, kind, if va == 0 { nothing } else { va });
                }
            }
            if !stage.root_cbvs.is_empty() {
                r.why("a root constant view of the title's");
                stage.root_cbvs.iter().for_each(|v| self.set(n, v.param, Kind::Constants, nothing));
            }
            super::prof::sub_end(super::prof::ARG_RAW, t_raw);
            let has_coming = r.views.has_coming();
            let t_runs = super::prof::sub_begin();
            for run in stage.srvs.iter().chain(&stage.uavs) {
                let (slot, of_run) = self.run(n, roots, run, &stage.halves, has_coming);
                shifts |= of_run;
                self.set(n, run.param, Kind::Views, r.views.card(slot).ptr);
            }
            for s in &stage.samplers {
                // (All of them name the engine's sampler heap itself, by number.)
                if s.slot != 0xff {
                    r.why("samplers out of a table");
                }
                self.set(n, s.param, Kind::Views, r.views.sampler_card(s.first).ptr);
            }
            super::prof::sub_end(super::prof::ARG_RUNS, t_runs);
            let Some(w) = &stage.words else { return true };
            let t_words = super::prof::sub_begin();
            if t_words != 0 {
                super::prof::count(super::prof::C_WORDS);
            }
            let mut words = [0u32; 64];
            let mut tables = stage.table_words.iter();
            for &(i, from) in &w.from {
                let word = match from {
                    Source::Constant { dword, .. } => ctx!(self, constants + 4 * dword as usize),
                    Source::Table { slot, packed } => {
                        let table = tables.next().expect("one for each table among the words");
                        debug_assert_eq!(table.slot, slot);
                        match roots.table_at(slot) {
                            Some(i) => (self.words(n, i, table, packed, plan, stage_no, &stage.halves, has_coming) * 8) as u32,
                            None => {
                                r.why("a program wants a table the engine's layout does not have");
                                0
                            }
                        }
                    }
                    Source::Zero => 0,
                    Source::FirstGroupX => self.first_group,
                    Source::Address { slot, entry, high } => {
                        let at = roots.table_at(slot).and_then(|i| self.structure_named(n, i, entry)).unwrap_or(0);
                        if high { (at >> 32) as u32 } else { at as u32 }
                    }
                    Source::QuadMask => quad,
                    Source::RawShifts => shifts,
                    Source::Other(0x10d) => 1.0f32.to_bits(),
                    Source::Other(0x10e) => 0,
                    Source::Other(what) => {
                        r.why(&format!("a program wants a word of kind {what:#x}"));
                        0
                    }
                };
                if let Some(to) = words.get_mut(i as usize) {
                    *to = word;
                }
            }
            let words = &words[..(w.count as usize).min(64)];
            let changed = self.sets[n].change(w.at, words);
            if changed.is_empty() {
                super::prof::sub_end(super::prof::ARG_WORDS, t_words);
                return true;
            }
            match w.at {
                WordsAt::Constants { param } => {
                    let (first, words) = (changed.start as u32, &words[changed]);
                    let list = commands(&self.open);
                    let t_c32 = super::prof::sub_begin();
                    if n == 0 {
                        list.SetGraphicsRoot32BitConstants(param, words.len() as u32, words.as_ptr().cast(), first);
                    } else {
                        list.SetComputeRoot32BitConstants(param, words.len() as u32, words.as_ptr().cast(), first);
                    }
                    if t_c32 != 0 {
                        super::prof::sub_end_count(super::prof::W_C32, super::prof::C_CONST, t_c32);
                    }
                }
                WordsAt::View { param } => {
                    let lookup = (reuses() && r.pieces.over.load(Relaxed) == 0)
                        .then(|| UploadHints::find(&mut self.upload_hints.spills, &self.spills, self.frame, words));
                    let at = if let Some(Ok(at)) = lookup {
                        self.tally.spills_reused += 1;
                        at
                    } else {
                        let (at, to) = self.room(256, 256);
                        std::ptr::copy_nonoverlapping(words.as_ptr(), to, words.len());
                        if let Some(Err(b)) = lookup {
                            self.spills[b].remember(self.frame, at, words);
                        }
                        at
                    };
                    self.set(n, param, Kind::Constants, r.views.tables.va + at);
                }
            }
            super::prof::sub_end(super::prof::ARG_WORDS, t_words);
            true
        }
    }

    /// The first of the slots with a run of views: the view's own where it is one, else copies in the ring. And the bits of
    /// [`Source::RawShifts`] that belong to the raw views among them: their descriptors begin on 16 bytes, the program adds the rest.
    unsafe fn run(&mut self, n: usize, roots: &Roots, run: &Run, halves: &[(u8, u32)], has_coming: bool) -> (u32, u32) {
        let r = self.shared();
        let shift = |v: &super::plan::TableView, slot: u32| if v.shift_index < 16 { r.views.shift(slot) << (2 * v.shift_index) } else { 0 };
        // SAFETY: the caller's.
        unsafe {
            if let (1, [(0, v)]) = (run.count, &run.views[..])
                && (halves.is_empty() || halves.binary_search(&(v.slot, v.entry)).is_err())
            {
                return match roots.table_at(v.slot) {
                    Some(i) => {
                        let slot = self.slot_of(n, i, v.entry);
                        if has_coming {
                            self.bring(slot);
                        }
                        (slot, shift(v, slot))
                    }
                    None => (NULL, 0),
                };
            }
            let t_rl = super::prof::sub_begin();
            let run_key = std::ptr::from_ref(run) as usize;
            let single = run.single_table.and_then(|slot| roots.table_at(slot));
            let local_table = single.filter(|&i| {
                reuses()
                    && self.tables[n][i].run == NONE
                    && self.tables[n][i].ready == 0
                    && !self.tables[n][i].persistent_cells
                    && self.tables[n][i].stamp != 0
            });
            let mut local_slot = None;
            let mut stamps = [0u64; 4];
            if let Some(i) = local_table {
                let stamp = self.tables[n][i].stamp;
                let local = &mut self.tables[n][i].local;
                if local.stamp != stamp {
                    local.stamp = stamp;
                    local.len = 0;
                }
                for &(id, known) in &local.entries[..local.len] {
                    if id == run_key {
                        super::prof::sub_end(super::prof::R_LOOKUP, t_rl);
                        super::prof::count(super::prof::C_RUN_HIT);
                        self.tally.runs_kept += 1;
                        return known;
                    }
                }
                if local.len < local.entries.len() {
                    local_slot = Some((i, local.len));
                } else {
                    stamps = [u64::MAX; 4];
                    stamps[i] = stamp;
                    if let Some(known) = self.runs.get(&run_key).and_then(|c| c.get(stamps)) {
                        super::prof::sub_end(super::prof::R_LOOKUP, t_rl);
                        super::prof::count(super::prof::C_RUN_HIT);
                        self.tally.runs_kept += 1;
                        return known;
                    }
                }
            } else {
                for (_, v) in &run.views {
                    if let Some(i) = roots.table_at(v.slot) {
                        stamps[i] = self.tables[n][i].stamp;
                    }
                }
                if let Some(known) = self.runs.get(&run_key).and_then(|c| c.get(stamps)) {
                    super::prof::sub_end(super::prof::R_LOOKUP, t_rl);
                    super::prof::count(super::prof::C_RUN_HIT);
                    self.tally.runs_kept += 1;
                    return known;
                }
            }
            super::prof::sub_end(super::prof::R_LOOKUP, t_rl);
            super::prof::count(super::prof::C_RUN_MISS);
            let save_run = |tables: &mut [Table; 4], runs: &mut Map<usize, RunCache>, result: (u32, u32)| {
                if let Some((i, entry)) = local_slot {
                    let local = &mut tables[i].local;
                    local.entries[entry] = (run_key, result);
                    local.len += 1;
                } else {
                    runs.entry(run_key).or_default().insert(stamps, result);
                }
            };
            /// Nearly all runs are shorter: those take no memory of the heap's.
            const SHORT: usize = 64;
            let (mut few, mut many);
            let from: &mut [u32] = if run.count as usize <= SHORT {
                few = [NULL; SHORT];
                &mut few[..run.count as usize]
            } else {
                many = vec![NULL; run.count as usize];
                &mut many
            };
            let t_rg = super::prof::sub_begin();
            let has_halves = !halves.is_empty();
            let mut shifts = 0;
            for (place, v) in &run.views {
                let Some(i) = roots.table_at(v.slot) else { continue };
                let mut slot = self.slot_of(n, i, v.entry);
                if has_coming {
                    self.bring(slot);
                }
                if has_halves && halves.binary_search(&(v.slot, v.entry)).is_ok() {
                    let (twin, record) = (self.ring_slots(1), self.cell(n, i, v.entry).record);
                    if record != 0 && r.views.twin(twin, record) {
                        slot = twin;
                    }
                }
                if let Some(f) = from.get_mut(*place as usize) {
                    *f = slot;
                }
                shifts |= shift(v, slot);
            }
            super::prof::sub_end(super::prof::R_GATHER, t_rg);
            let t_rc = super::prof::sub_begin();
            if from.windows(2).all(|w| w[1] == w[0] + 1) {
                self.tally.runs_in_place += 1;
                save_run(&mut self.tables[n], &mut self.runs, (from[0], shifts));
                super::prof::sub_end(super::prof::R_COPY, t_rc);
                return (from[0], shifts);
            }
            let short = (from.len() <= 8).then(|| {
                let mut words = [0u32; 8];
                words[..from.len()].copy_from_slice(&from);
                CopyKey { len: from.len() as u8, words }
            });
            let known = match short {
                Some(k) => self.copies.get(&k).copied(),
                None => self.copies_long.get(&*from).copied(),
            };
            if let Some(first) = known {
                self.tally.runs_again += 1;
                save_run(&mut self.tables[n], &mut self.runs, (first, shifts));
                super::prof::sub_end(super::prof::R_COPY, t_rc);
                return (first, shifts);
            }
            let first = self.ring_slots(run.count);
            self.queue_copy_run(first, &from);
            self.tally.runs += 1;
            match short {
                Some(k) => {
                    self.copies.insert(k, first);
                }
                None => {
                    self.copies_long.insert((&*from).into(), first);
                }
            }
            save_run(&mut self.tables[n], &mut self.runs, (first, shifts));
            super::prof::sub_end(super::prof::R_COPY, t_rc);
            (first, shifts)
        }
    }
}

/// Counts why and gives nothing.
fn why<T>(r: &Renderer, why: &str) -> Option<T> {
    r.why(why);
    None
}

/// A list of rectangles as the pipeline draws them.
fn rectangles(how: Rectangles, work: Work) -> Option<Work> {
    match (how, work) {
        (Rectangles::GeometryStage, w) => Some(w),
        (Rectangles::Itself, Work::Vertices { count, instances, first }) => Some(Work::Vertices { count: 2 * count, instances, first: 2 * first }),
        _ => None,
    }
}

#[cfg(test)]
#[path = "recorder_tests.rs"]
mod tests;

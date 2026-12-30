//! The pool of what is streamed ("Memory" in docs/PC_SYSTEM.md).
//!
//! The engine asks for the memory of a resource as a list: chunks for the processor, then chunks for the card, all of them or none. The console's
//! program puts every chunk together from pages of 64 KiB, at one address for each processor. Here the pool is one range of addresses, the same
//! for both, with memory where something lies in it.
//!
//! A chunk of up to 61,441 bytes takes slots of 4 KiB in a page it shares with others of its kind. A larger one takes whole pages, from an address
//! that is a multiple of the next power of two: that makes it easy to find room and to join what comes back, and wastes nothing but addresses.
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering::Relaxed};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use super::aim::{Aim, KINDS, TEXTURES};
#[cfg(test)]
use super::aim::lowered;
use super::memory::{self, PAGE};

const SLOT: usize = 4 << 10;
const SLOTS: u32 = (PAGE / SLOT) as u32;
/// From this size on a chunk has pages of its own.
const LARGE: u64 = 61_442;
/// The sizes of blocks: 1, 2, 4 … 2^20 pages.
const ORDERS: usize = 21;
/// How much of what came back keeps its memory for those who come next: Windows takes its time to give some and to take it.
const KEPT: usize = 256 << 20;
/// How often in a row a list may be refused before the thread that asks waits for something to come back, and how long it does. (It asks again at
/// once, and those who would give something back have to get their turn.)
const PATIENCE: u32 = 16;
const MOMENT: Duration = Duration::from_millis(1);

fn env_enabled(name: &str) -> bool {
    !std::env::var(name).is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

fn physical_memory() -> u64 {
    use windows_sys::Win32::System::SystemInformation::{GetPhysicallyInstalledSystemMemory, GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut kib = 0;
    // SAFETY: both queries write to local structs of the required size.
    unsafe {
        if GetPhysicallyInstalledSystemMemory(&mut kib) != 0 {
            return kib.saturating_mul(1024);
        }
        let mut all = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
        if GlobalMemoryStatusEx(&mut all) != 0 { all.ullTotalPhys } else { 0 }
    }
}

fn kept_bytes(ram: u64, asked: Option<&str>) -> usize {
    let usual = if ram >= 24 << 30 { 2 * KEPT } else { KEPT };
    asked.and_then(|v| v.trim().parse::<usize>().ok()).and_then(|mb| mb.checked_mul(1 << 20)).unwrap_or(usual)
}

// ---- The engine's list ---------------------------------------------------------------------------------------------------------------------

/// How many chunks there are for the processor and for the card (a byte each), how many slots of the processor's last one stay when the list is
/// given back (two bytes), from byte 8 on the address of the first, and from byte 16 on for each chunk three words: what it came from, where it is
/// and how many bytes it has.
#[derive(Clone, Copy)]
struct List(*mut u8);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Side {
    Processor,
    Card,
}

impl List {
    /// # Safety
    /// `at` is a whole list of the engine's, and nobody else has it while this lives.
    unsafe fn new(at: *mut u8) -> List {
        List(at)
    }

    fn read<T: Copy>(self, at: usize) -> T {
        // SAFETY: inside the list ([`Self::new`]).
        unsafe { self.0.add(at).cast::<T>().read_unaligned() }
    }

    fn write(self, at: usize, value: u64) {
        // SAFETY: inside the list ([`Self::new`]).
        unsafe { self.0.add(at).cast::<u64>().write_unaligned(value) }
    }

    fn of_processor(self) -> usize {
        usize::from(self.read::<u8>(0))
    }

    fn count(self) -> usize {
        self.of_processor() + usize::from(self.read::<u8>(1))
    }

    fn side(self, chunk: usize) -> Side {
        if chunk < self.of_processor() { Side::Processor } else { Side::Card }
    }

    /// How many slots of a chunk stay when the list goes back.
    fn stays(self, chunk: usize) -> u32 {
        if chunk + 1 == self.of_processor() { u32::from(self.read::<u16>(2)) } else { 0 }
    }

    fn address(self, chunk: usize) -> usize {
        self.read::<u64>(24 + 24 * chunk) as usize
    }

    fn bytes(self, chunk: usize) -> u64 {
        self.read(32 + 24 * chunk)
    }

    fn put(self, chunk: usize, address: usize) {
        self.write(24 + 24 * chunk, address as u64);
    }

    /// (With no chunk at all the engine takes what stands where the first would have its address.)
    fn put_first(self) {
        self.write(8, self.read(24));
    }
}

/// How many slots a chunk takes. (One of no bytes takes one, so that its address is its own.)
fn slots_of(bytes: u64) -> u32 {
    bytes.div_ceil(SLOT as u64).clamp(1, u64::from(u32::MAX)) as u32
}

/// How many pages one takes that has them for itself.
fn pages_of(bytes: u64) -> u32 {
    slots_of(bytes).div_ceil(SLOTS)
}

// ---- Room ----------------------------------------------------------------------------------------------------------------------------------

/// The pages nobody has, in blocks of powers of two that begin at multiples of their size.
struct Free([BTreeSet<u32>; ORDERS]);

impl Free {
    fn new(pages: u32) -> Free {
        let mut free = Free(std::array::from_fn(|_| BTreeSet::new()));
        let mut at = 0;
        while at < pages {
            let fits = |order: &usize| at.is_multiple_of(1 << order) && pages - at >= 1 << order;
            let order = (0..ORDERS).rev().find(fits).unwrap_or(0);
            free.0[order].insert(at);
            at += 1 << order;
        }
        free
    }

    fn order_for(pages: u32) -> usize {
        pages.checked_next_power_of_two().map_or(ORDERS, |n| n.trailing_zeros() as usize)
    }

    /// The lowest block of 2^`order` pages outside all outstanding off-lock decommits.
    fn take(&mut self, order: usize, reserved: &BTreeMap<u32, u32>) -> Option<u32> {
        let first = |k: usize| {
            if reserved.is_empty() {
                return Some((*self.0[k].first()?, k));
            }
            let len = 1 << order;
            self.0[k].iter().find_map(|&block| {
                let mut at = block;
                while at < block + (1 << k) {
                    match reserved.range(..at + len).next_back() {
                        Some((_, &end)) if at < end => at = end.next_multiple_of(len),
                        _ => return Some((at, k)),
                    }
                }
                None
            })
        };
        let (at, mut have) = (order..ORDERS).filter_map(first).min()?;
        self.0[have].remove(&(at >> have << have));
        while have > order {
            have -= 1;
            self.0[have].insert(((at >> have) ^ 1) << have);
        }
        Some(at)
    }

    fn give(&mut self, mut at: u32, mut order: usize) {
        while order + 1 < ORDERS && self.0[order].remove(&(at ^ 1 << order)) {
            at &= !(1 << order);
            order += 1;
        }
        self.0[order].insert(at);
    }
}

/// Intrusive O(1) FIFO over pages still kept committed so recycled pages never build unbounded queue history.
struct Returns {
    links: Box<[Link]>,
    first: u32,
    last: u32,
}

#[derive(Clone, Copy, Default)]
struct Link {
    prev: u32,
    next: u32,
    end: bool,
}

impl Returns {
    const NONE: u32 = u32::MAX;

    fn new(pages: u32) -> Self {
        Self { links: vec![Link::default(); pages as usize].into(), first: Self::NONE, last: Self::NONE }
    }

    fn push(&mut self, page: u32, end: bool) {
        if self.last == Self::NONE {
            self.first = page;
        } else {
            self.links[self.last as usize].next = page;
        }
        self.links[page as usize] = Link { prev: self.last, next: Self::NONE, end };
        self.last = page;
    }

    fn unlink(&mut self, page: u32) -> bool {
        let Link { prev, next, end } = self.links[page as usize];
        if prev == Self::NONE {
            self.first = next;
        } else {
            let before = &mut self.links[prev as usize];
            before.next = next;
            before.end |= end;
        }
        if next == Self::NONE {
            self.last = prev;
        } else {
            self.links[next as usize].prev = prev;
        }
        end
    }
}

/// The pages that came back and still have their memory.
struct Kept {
    is: Box<[u64]>,
    pages: u32,
    /// Fallback FIFO queue when `live` is disabled.
    order: VecDeque<(u32, u32)>,
    live: Option<Returns>,
    coalesce: bool,
    most: u32,
}

impl Kept {
    fn new(pages: u32, most: u32) -> Kept {
        let live = env_enabled("LARP_PC_STREAM_FIFO").then(|| Returns::new(pages));
        let coalesce = env_enabled("LARP_PC_STREAM_COALESCE");
        Kept { is: vec![0; (pages as usize).div_ceil(64)].into(), pages: 0, order: VecDeque::new(), live, coalesce, most }
    }

    fn has(&self, page: u32) -> bool {
        self.is[(page / 64) as usize] & 1 << (page % 64) != 0
    }

    /// `pages` from `page` on are in use again. Whether all of them have memory.
    fn take(&mut self, page: u32, pages: u32) -> bool {
        let mut had = 0;
        for p in page..page + pages {
            if self.has(p) {
                if let Some(live) = &mut self.live {
                    live.unlink(p);
                }
                self.is[(p / 64) as usize] &= !(1 << (p % 64));
                had += 1;
            }
        }
        self.pages -= had;
        had == pages
    }

    /// They came back. `gone` gets those that have waited the longest, once there are too many: what is no longer kept has no memory.
    fn give(&mut self, page: u32, pages: u32, mut gone: impl FnMut(u32, u32)) {
        let mut pending: Option<(u32, u32)> = None;
        let join = self.coalesce;
        self.evict(page, pages, |at, n| {
            if !join {
                return gone(at, n);
            }
            if let Some((start, len)) = pending {
                if start + len == at || at + n == start {
                    pending = Some((start.min(at), len + n));
                    return;
                }
                gone(start, len);
            }
            pending = Some((at, n));
        });
        if let Some((at, n)) = pending {
            gone(at, n);
        }
    }

    fn evict(&mut self, page: u32, pages: u32, mut gone: impl FnMut(u32, u32)) {
        for p in page..page + pages {
            self.is[(p / 64) as usize] |= 1 << (p % 64);
            if let Some(live) = &mut self.live {
                live.push(p, p + 1 == page + pages);
            }
        }
        self.pages += pages;
        if let Some(live) = &mut self.live {
            while self.pages > self.most {
                let mut first = live.first;
                loop {
                    let p = live.first;
                    let end = live.unlink(p);
                    self.is[(p / 64) as usize] &= !(1 << (p % 64));
                    self.pages -= 1;
                    if end || live.first != p + 1 {
                        gone(first, p + 1 - first);
                        first = live.first;
                    }
                    if end {
                        break;
                    }
                }
            }
            return;
        }
        self.order.push_back((page, pages));
        while self.pages > self.most {
            let Some((from, n)) = self.order.pop_front() else { return };
            let mut run = 0;
            for p in from..from + n {
                if self.has(p) {
                    self.is[(p / 64) as usize] &= !(1 << (p % 64));
                    self.pages -= 1;
                    run += 1;
                } else if run != 0 {
                    gone(p - run, run);
                    run = 0;
                }
            }
            if run != 0 {
                gone(from + n - run, run);
            }
        }
    }
}

/// The longest run of free slots in a page.
fn longest_run(used: u16) -> u32 {
    let (mut free, mut run) = (!used, 0);
    while free != 0 {
        free &= free << 1;
        run += 1;
    }
    run
}

fn mask(slot: u32, n: u32) -> u16 {
    (((1u32 << n) - 1) << slot) as u16
}

/// The first run of `n` free slots.
fn first_run(used: u16, n: u32) -> Option<u32> {
    (0..=SLOTS - n).find(|&slot| used & mask(slot, n) == 0)
}

// ---- The pool ------------------------------------------------------------------------------------------------------------------------------

/// What the engine keeps about the pool, and reads in many places: the bytes in use and the most there have been, how many there may be, and
/// whether something was refused because of that.
struct Figures {
    used: &'static AtomicU64,
    most: &'static AtomicU64,
    budget: &'static AtomicU64,
    starved: &'static AtomicU8,
}

/// Pages one chunk has for itself: a block, and how many slots of it, from the first on.
#[derive(Clone, Copy, Debug)]
struct Block {
    order: usize,
    slots: u32,
    side: Side,
}

impl Block {
    /// The pages with memory.
    fn pages(&self) -> u32 {
        self.slots.div_ceil(SLOTS)
    }
    /// The slots of the chunk in one of its pages.
    fn slots_in(&self, page: u32) -> u16 {
        mask(0, self.slots.saturating_sub(page.saturating_mul(SLOTS)).min(SLOTS))
    }
}

/// A page in slots.
#[derive(Clone, Copy, Debug)]
struct Shared {
    side: Side,
    used: u16,
}

struct Pool {
    at: usize,
    pages: u32,
    free: Free,
    kept: Kept,
    /// When true, `VirtualAlloc`/`VirtualFree` run outside the pool mutex with contiguous batching.
    off_lock: bool,
    smooth: bool,
    cold: Vec<(u32, u32)>,
    evicted: Vec<(u32, u32)>,
    /// Outstanding off-lock decommits `[start, end)` excluded from `Free::take`.
    reserved: BTreeMap<u32, u32>,
    blocks: BTreeMap<u32, Block>,
    shared: BTreeMap<u32, Shared>,
    /// For each side and length of the longest free run: the shared pages that have it.
    room: [[BTreeSet<u32>; SLOTS as usize + 1]; 2],
    /// Blocks that came back while something is still being read into them.
    landing: Vec<(u32, usize, u32)>,
    batch_land: bool,
    figures: Figures,
    /// Whether something is being read into these bytes.
    awaited: fn(usize, usize) -> bool,
    refused_in_a_row: u32,
    counts: Counts,
}

#[derive(Default)]
struct Counts {
    out: u64,
    back: u64,
    over_budget: u64,
    no_room: u64,
    landed_late: u64,
    commits: u64,
    decommits: u64,
}

impl Pool {
    fn new(at: usize, bytes: usize, figures: Figures, awaited: fn(usize, usize) -> bool) -> Pool {
        let pages = (bytes / PAGE) as u32;
        Pool {
            at,
            pages,
            free: Free::new(pages),
            kept: Kept::new(pages, (KEPT / PAGE) as u32),
            off_lock: false,
            smooth: false,
            cold: Vec::new(),
            evicted: Vec::new(),
            reserved: BTreeMap::new(),
            blocks: BTreeMap::new(),
            shared: BTreeMap::new(),
            room: std::array::from_fn(|_| std::array::from_fn(|_| BTreeSet::new())),
            landing: Vec::new(),
            batch_land: env_enabled("LARP_PC_STREAM_LAND"),
            figures,
            awaited,
            refused_in_a_row: 0,
            counts: Counts::default(),
        }
    }

    fn optimize(&mut self, ram: u64, asked: Option<&str>) {
        self.off_lock = true;
        self.smooth = env_enabled("LARP_PC_STREAM_SMOOTH");
        self.kept.most = (kept_bytes(ram, asked) / PAGE).min(self.pages as usize) as u32;
    }

    fn address(&self, page: u32) -> usize {
        self.at + page as usize * PAGE
    }

    fn page(&self, address: usize) -> Option<u32> {
        let page = address.checked_sub(self.at)? / PAGE;
        (page < self.pages as usize).then_some(page as u32)
    }

    /// Whether `bytes` more may be in use.
    fn allowed(&mut self, bytes: u64) -> bool {
        let yes = self.figures.used.load(Relaxed).saturating_add(bytes) <= self.figures.budget.load(Relaxed);
        if !yes {
            self.figures.starved.store(1, Relaxed);
            self.counts.over_budget += 1;
        }
        yes
    }

    fn charge(&self, pages: u32) {
        let used = self.figures.used.fetch_add(u64::from(pages) * PAGE as u64, Relaxed);
        self.figures.most.fetch_max(used + u64::from(pages) * PAGE as u64, Relaxed);
    }

    fn discharge(&self, pages: u32) {
        self.figures.used.fetch_sub(u64::from(pages) * PAGE as u64, Relaxed);
    }

    /// 2^`order` pages, `pages` of them with memory.
    fn take(&mut self, order: usize, pages: u32) -> Option<u32> {
        if !self.batch_land {
            self.land();
        }
        let mut page = if order < ORDERS { self.free.take(order, &self.reserved) } else { None };
        if self.batch_land && page.is_none() && !self.landing.is_empty() && order < ORDERS {
            self.land();
            page = self.free.take(order, &self.reserved);
        }
        let Some(page) = page else {
            self.counts.no_room += 1;
            return None;
        };
        if !self.kept.take(page, pages) {
            if self.off_lock {
                self.cold.push((page, pages));
            } else {
                self.counts.commits += 1;
                if !memory::commit(self.address(page), pages as usize * PAGE) {
                    self.free.give(page, order);
                    self.counts.no_room += 1;
                    return None;
                }
                mark_committed_pages(page, pages, true);
            }
        }
        self.charge(pages);
        Some(page)
    }

    /// Pages that nobody has any more.
    fn give(&mut self, page: u32, order: usize, pages: u32) {
        self.discharge(pages);
        if self.cold.contains(&(page, pages)) {
            self.reserved.insert(page, page + pages);
            self.evicted.push((page, pages));
            self.free.give(page, order);
        } else if (self.awaited)(self.address(page), pages as usize * PAGE) {
            self.counts.landed_late += 1;
            self.landing.push((page, order, pages));
        } else {
            self.rest(page, order, pages);
        }
    }

    fn rest(&mut self, page: u32, order: usize, pages: u32) {
        let at = self.at;
        self.kept.give(page, pages, |page, pages| {
            if self.off_lock {
                self.reserved.insert(page, page + pages);
                self.evicted.push((page, pages));
            } else {
                for_each_unpinned_pages(page, pages, |sub_page, sub_pages| {
                    self.counts.decommits += 1;
                    // Clear bitmap BEFORE VirtualFree(MEM_DECOMMIT) so concurrent VirtualQuery probes
                    // never report MEM_COMMIT for a page being decommitted.
                    mark_committed_pages(sub_page, sub_pages, false);
                    memory::empty(at + sub_page as usize * PAGE, sub_pages as usize * PAGE);
                });
            }
        });
        self.free.give(page, order);
    }

    /// Those into which nothing is read any more.
    fn land(&mut self) {
        let mut i = 0;
        while i < self.landing.len() {
            let (page, order, pages) = self.landing[i];
            if (self.awaited)(self.address(page), pages as usize * PAGE) {
                i += 1;
            } else {
                self.landing.swap_remove(i);
                self.rest(page, order, pages);
            }
        }
    }

    fn block(&mut self, bytes: u64, side: Side) -> Option<usize> {
        let pages = pages_of(bytes);
        let order = Free::order_for(pages);
        let page = self.take(order, pages)?;
        self.blocks.insert(page, Block { order, slots: slots_of(bytes), side });
        Some(self.address(page))
    }

    /// Writes down which slots of a shared page are in use; none: the page goes back.
    fn share(&mut self, page: u32, side: Side, used: u16) {
        let room = &mut self.room[side as usize];
        if let Some(before) = self.shared.get(&page) {
            room[longest_run(before.used) as usize].remove(&page);
        }
        if used == 0 {
            self.shared.remove(&page);
            self.give(page, 0, 1);
        } else {
            room[longest_run(used) as usize].insert(page);
            self.shared.insert(page, Shared { side, used });
        }
    }

    /// (`promised` bytes of the budget are for chunks still to come.)
    fn slots(&mut self, n: u32, side: Side, promised: u64) -> Option<usize> {
        // The lowest page with room for them.
        let page = (n..=SLOTS).filter_map(|run| self.room[side as usize][run as usize].first().copied()).min();
        let (page, used) = match page {
            Some(page) => (page, self.shared[&page].used),
            None if !self.allowed(PAGE as u64 + promised) => return None,
            None => (self.take(0, 1)?, 0),
        };
        let slot = first_run(used, n)?;
        self.share(page, side, used | mask(slot, n));
        Some(self.address(page) + slot as usize * SLOT)
    }

    /// The chunks of a list, or none of them.
    fn hand_out(&mut self, list: List) -> bool {
        let chunks = 0..list.count();
        let large = chunks.clone().map(|i| list.bytes(i)).filter(|&bytes| bytes >= LARGE);
        let mut promised = large.fold(0u64, |sum, bytes| sum.saturating_add(u64::from(pages_of(bytes)) * PAGE as u64));
        if !self.allowed(promised) {
            return false;
        }
        if self.batch_land {
            self.land();
        }
        for i in chunks {
            let (bytes, side) = (list.bytes(i), list.side(i));
            let at = if bytes < LARGE {
                self.slots(slots_of(bytes), side, promised)
            } else {
                promised -= u64::from(pages_of(bytes)) * PAGE as u64;
                self.block(bytes, side)
            };
            let Some(at) = at else {
                self.undo(list, i);
                return false;
            };
            list.put(i, at);
        }
        if self.cold.is_empty() {
            list.put_first();
            self.counts.out += 1;
        }
        true
    }

    fn undo(&mut self, list: List, count: usize) {
        for i in (0..count).rev() {
            self.back(list.address(i), slots_of(list.bytes(i)));
        }
        self.cold.clear();
    }

    /// Hides/restores cold shared pages from other threads while their backing memory commits off-lock.
    fn share_cold(&mut self, available: bool) {
        for &(page, _) in &self.cold {
            if let Some(shared) = self.shared.get(&page) {
                let room = &mut self.room[shared.side as usize][longest_run(shared.used) as usize];
                if available { room.insert(page); } else { room.remove(&page); }
            }
        }
    }

    /// Whether all of these slots of a page are in use.
    fn has(&self, page: u32, slots: u16) -> bool {
        let used = match self.shared.get(&page) {
            Some(shared) => shared.used,
            None => self.blocks.range(..=page).next_back().map_or(0, |(first, block)| block.slots_in(page - first)),
        };
        used & slots == slots
    }

    /// `slots` slots from `at` on go back. That is a whole chunk, or a piece of one: the engine splits some that have pages of their own, and is done
    /// with the pieces one by one.
    fn back(&mut self, at: usize, slots: u32) {
        let first = self.page(at).filter(|_| at.is_multiple_of(SLOT));
        let slot = (at % PAGE / SLOT) as u32;
        if let Some(page) = first.filter(|page| slot == 0 && self.blocks.get(page).is_some_and(|block| block.slots == slots))
            && let Some(block) = self.blocks.remove(&page)
        {
            return self.give(page, block.order, block.pages());
        }
        // Page by page.
        let pieces = |page: u32| {
            (0..(slot + slots).div_ceil(SLOTS)).map(move |i| {
                let from = if i == 0 { slot } else { 0 };
                (page + i, mask(from, (slot + slots - i * SLOTS).min(SLOTS) - from))
            })
        };
        let Some(first) = first.filter(|&page| pieces(page).all(|(page, slots)| self.has(page, slots))) else {
            return wrong(format_args!("{slots} slots at {at:#x} come back, and not all of them are somebody's"));
        };
        for (page, slots) in pieces(first) {
            if !self.shared.contains_key(&page) {
                self.split(page);
            }
            if let Some(&Shared { side, used }) = self.shared.get(&page) {
                self.share(page, side, used & !slots);
            }
        }
    }

    /// The pages of the block a page lies in are shared ones from now on.
    fn split(&mut self, page: u32) {
        let Some((&first, &block)) = self.blocks.range(..=page).next_back() else { return };
        self.blocks.remove(&first);
        for i in 0..1 << block.order {
            // (Those at the end have no memory, and count for nothing.)
            if i < block.pages() { self.share(first + i, block.side, block.slots_in(i)) } else { self.free.give(first + i, 0) }
        }
    }

    /// All chunks of a list; of the processor's last one, what is to stay stays.
    fn give_back(&mut self, list: List) {
        for i in 0..list.count() {
            let (slots, stays) = (slots_of(list.bytes(i)), list.stays(i));
            if stays < slots {
                self.back(list.address(i) + stays as usize * SLOT, slots - stays);
            }
        }
        self.counts.back += 1;
    }
}

/// The engine and the pool do not agree. What it is about stays in use.
fn wrong(what: std::fmt::Arguments) {
    const SAID: u64 = 32;
    static COUNT: AtomicU64 = AtomicU64::new(0);
    #[cfg(test)]
    tests::WRONG.set(tests::WRONG.get() + 1);
    if COUNT.fetch_add(1, Relaxed) < SAID {
        tracing::error!("streamed memory: {what}");
    }
}

// ---- In the place of the engine's ----------------------------------------------------------------------------------------------------------

/// Where the engine keeps what it knows of the pool.
mod place {
    /// The range, once for each processor, and its size.
    pub const RANGE: [usize; 2] = [0x9E1_DAC0, 0x9E1_DAD0];
    pub const BYTES: usize = 0x9E1_DAC8;
    /// The range that was set aside when the program began, and its size.
    pub const ASIDE: usize = 0x71B_F970;
    pub const ASIDE_BYTES: usize = 0x71B_F980;
    pub const USED: usize = 0x98D_26D8;
    pub const MOST: usize = 0x75D_DB98;
    pub const BUDGET: usize = 0x9C3_E060;
    pub const STARVED: usize = 0x98D_26D0;
    /// The budgets of ten kinds of things, and how much of each kind is currently in use.
    pub const SHARES: usize = 0x98D_26E0;
    pub const OF_KINDS: usize = 0x9C3_E120;
    /// Current streamed texture resolution scale factor (1.0 = full, 0.5 = half).
    pub const SIZE: usize = 0x712_9328;
}

static POOL: OnceLock<Mutex<Pool>> = OnceLock::new();
static CAME_BACK: Condvar = Condvar::new();
static ASKED: OnceLock<Asked> = OnceLock::new();
/// Adaptive budgets following live VRAM headroom, plus timestamp of last adjustment.
static AIM: Mutex<Option<(Aim, Instant)>> = Mutex::new(None);

/// Lock-free committed-page and D3D12-pinned-page bitmaps (1 bit per 64 KiB page) covering the
/// entire streamed world pool so mod `VirtualQuery` probes bypass kernel transitions and pages
/// permanently pinned by `OpenExistingHeapFromAddress1` are never passed to `VirtualFree(MEM_DECOMMIT)`.
struct CommittedMap {
    base: usize,
    pages: usize,
    bits: Box<[AtomicU64]>,
    pinned: Box<[AtomicU64]>,
}

static COMMITTED_MAP: OnceLock<CommittedMap> = OnceLock::new();

impl CommittedMap {
    fn new(base: usize, pages: usize) -> Self {
        let words = pages.div_ceil(64);
        Self {
            base,
            pages,
            bits: (0..words).map(|_| AtomicU64::new(0)).collect(),
            pinned: (0..words).map(|_| AtomicU64::new(0)).collect(),
        }
    }

    fn set_range(&self, first_page: u32, count: u32, committed: bool) {
        let end = (first_page as usize).saturating_add(count as usize).min(self.pages);
        for p in (first_page as usize)..end {
            let word = &self.bits[p >> 6];
            let mask = 1u64 << (p & 63);
            if committed {
                word.fetch_or(mask, std::sync::atomic::Ordering::Release);
            } else {
                word.fetch_and(!mask, std::sync::atomic::Ordering::Release);
            }
        }
    }

    /// Marks any streamed-pool pages overlapping `[from, to)` as permanently pinned (e.g. opened
    /// via `ID3D12Device13::OpenExistingHeapFromAddress1`) so they stay committed and are skipped
    /// during `VirtualFree(MEM_DECOMMIT)`. Returns how many streamed pages were pinned.
    fn pin_range(&self, from: usize, to: usize) -> usize {
        let pool_end = self.base.saturating_add(self.pages.saturating_mul(PAGE));
        let start = from.max(self.base);
        let end = to.min(pool_end);
        if start >= end {
            return 0;
        }
        let first_page = (start - self.base) / PAGE;
        let end_page = (end - self.base).div_ceil(PAGE).min(self.pages);
        for p in first_page..end_page {
            let mask = 1u64 << (p & 63);
            self.pinned[p >> 6].fetch_or(mask, std::sync::atomic::Ordering::Release);
            self.bits[p >> 6].fetch_or(mask, std::sync::atomic::Ordering::Release);
        }
        end_page - first_page
    }

    #[inline]
    fn is_pinned(&self, page: u32) -> bool {
        let p = page as usize;
        if p >= self.pages {
            return false;
        }
        (self.pinned[p >> 6].load(std::sync::atomic::Ordering::Acquire) & (1u64 << (p & 63))) != 0
    }

    /// Splits `[first_page, first_page + count)` into maximal contiguous unpinned sub-runs.
    fn for_each_unpinned(&self, first_page: u32, count: u32, mut f: impl FnMut(u32, u32)) {
        let end = first_page.saturating_add(count);
        let mut run_start: Option<u32> = None;
        for p in first_page..end {
            if !self.is_pinned(p) {
                run_start.get_or_insert(p);
            } else if let Some(start) = run_start.take() {
                f(start, p - start);
            }
        }
        if let Some(start) = run_start {
            f(start, end - start);
        }
    }

    /// Returns `(allocation_base, region_start, region_size)` if `addr` lies in a committed
    /// 64 KiB page of the streamed pool, extending across contiguous committed pages (up to 4 MiB).
    fn query(&self, addr: usize) -> Option<(usize, usize, usize)> {
        let off = addr.checked_sub(self.base)?;
        let page = off / PAGE;
        if page >= self.pages {
            return None;
        }
        let word_idx = page >> 6;
        let bit = page & 63;
        let word = self.bits[word_idx].load(std::sync::atomic::Ordering::Acquire);
        if (word & (1u64 << bit)) == 0 {
            return None;
        }
        let mut run = (word >> bit).trailing_ones() as usize;
        let mut next_word = word_idx + 1;
        while bit + run == 64 && next_word < self.bits.len() && run < 64 {
            let w = self.bits[next_word].load(std::sync::atomic::Ordering::Acquire);
            let more = w.trailing_ones() as usize;
            run += more;
            if more < 64 {
                break;
            }
            next_word += 1;
        }
        let max_pages = self.pages - page;
        let region_pages = run.min(max_pages);
        Some((self.base, self.base + page * PAGE, region_pages * PAGE))
    }
}

fn mark_committed_pages(first_page: u32, count: u32, committed: bool) {
    if let Some(map) = COMMITTED_MAP.get() {
        map.set_range(first_page, count, committed);
    }
}

fn for_each_unpinned_pages(first_page: u32, count: u32, mut f: impl FnMut(u32, u32)) {
    if count == 0 {
        return;
    }
    if let Some(map) = COMMITTED_MAP.get() {
        map.for_each_unpinned(first_page, count, f);
    } else {
        f(first_page, count);
    }
}

/// Records that `[from, to)` was opened by D3D12 via `OpenExistingHeapFromAddress1` and is
/// permanently pinned by Windows. Any overlapping streamed-pool pages stay committed and are
/// skipped on decommit to prevent `ERROR_INVALID_PARAMETER` (`0x80070057`) errors.
pub(crate) fn pin_range(from: usize, to: usize) -> usize {
    COMMITTED_MAP.get().map_or(0, |map| map.pin_range(from, to))
}

/// Lock-free query for `mods::vq_cache`: returns `(allocation_base, region_start, region_size)`
/// if `addr` falls on a currently committed 64 KiB page in the streamed pool.
pub(crate) fn query_committed(addr: usize) -> Option<(usize, usize, usize)> {
    COMMITTED_MAP.get()?.query(addr)
}

#[cfg(test)]
mod committed_map_tests {
    use super::*;

    #[test]
    fn committed_bitmap_tracks_contiguous_runs_and_decommits() {
        let base = 0x10_0000_0000usize;
        let map = CommittedMap::new(base, 256);
        assert_eq!(map.query(base), None);
        assert_eq!(map.query(base - PAGE), None);
        assert_eq!(map.query(base + 256 * PAGE), None);

        // Commit pages 62..67 (straddles word 0 -> word 1 boundary!)
        map.set_range(62, 5, true);
        assert_eq!(map.query(base + 61 * PAGE), None);
        assert_eq!(
            map.query(base + 62 * PAGE + 0x1234),
            Some((base, base + 62 * PAGE, 5 * PAGE))
        );
        assert_eq!(
            map.query(base + 65 * PAGE),
            Some((base, base + 65 * PAGE, 2 * PAGE))
        );

        // Decommit middle page 64 -> splits into 62..64 and 65..67
        map.set_range(64, 1, false);
        assert_eq!(map.query(base + 64 * PAGE), None);
        assert_eq!(
            map.query(base + 62 * PAGE),
            Some((base, base + 62 * PAGE, 2 * PAGE))
        );
        assert_eq!(
            map.query(base + 65 * PAGE),
            Some((base, base + 65 * PAGE, 2 * PAGE))
        );
    }

    #[test]
    fn pinned_pages_are_excluded_from_decommit_subruns_and_stay_committed() {
        let base = 0x20_0000_0000usize;
        let map = CommittedMap::new(base, 256);
        map.set_range(10, 10, true);

        // Outside the streamed pool pins 0 pages.
        assert_eq!(map.pin_range(base - 4 * PAGE, base), 0);
        assert_eq!(map.pin_range(base + 300 * PAGE, base + 304 * PAGE), 0);

        // Pin pages 12..14 and page 17.
        assert_eq!(map.pin_range(base + 12 * PAGE, base + 14 * PAGE), 2);
        assert_eq!(map.pin_range(base + 17 * PAGE + 0x100, base + 17 * PAGE + 0x800), 1);

        let mut subruns = Vec::new();
        map.for_each_unpinned(10, 10, |start, count| {
            subruns.push((start, count));
            map.set_range(start, count, false);
        });
        assert_eq!(subruns, vec![(10, 2), (14, 3), (18, 2)]);

        // Unpinned pages were cleared; pinned pages stayed committed.
        assert_eq!(map.query(base + 10 * PAGE), None);
        assert_eq!(map.query(base + 12 * PAGE), Some((base, base + 12 * PAGE, 2 * PAGE)));
        assert_eq!(map.query(base + 14 * PAGE), None);
        assert_eq!(map.query(base + 17 * PAGE), Some((base, base + 17 * PAGE, PAGE)));
        assert_eq!(map.query(base + 18 * PAGE), None);
    }
}

/// What the pool has to know from others.
pub struct Asked {
    /// How much the engine should aim to have streamed in; nothing: as much as it wants to. (See [`super::aim`].)
    pub target: Option<u64>,
    /// Start at `target` and dynamically step up/down with live VRAM headroom.
    pub follows: bool,
    /// On 10+ GiB GPUs, start at full console stock and step down only under sustained VRAM exhaustion.
    pub falls: bool,
    /// Whether something is being read into these bytes.
    pub awaited: fn(usize, usize) -> bool,
}

fn pool() -> Option<MutexGuard<'static, Pool>> {
    Some(POOL.get()?.lock().unwrap_or_else(PoisonError::into_inner))
}

fn lock_pool(mutex: &Mutex<Pool>) -> MutexGuard<'_, Pool> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Coalesces contiguous page runs within one off-lock batch into single `VirtualAlloc`/`VirtualFree` calls.
fn page_runs(batch: &mut [(u32, u32)], join: bool) -> impl Iterator<Item = (u32, u32)> + '_ {
    let join = join && batch.windows(2).any(|pair| pair[0].0 + pair[0].1 >= pair[1].0);
    if join {
        batch.sort_unstable_by_key(|&(page, _)| page);
    }
    let mut runs = batch.iter().copied().peekable();
    std::iter::from_fn(move || {
        let (page, mut pages) = runs.next()?;
        if join {
            while let Some((_, n)) = runs.next_if(|&(next, _)| next == page + pages) {
                pages += n;
            }
        }
        Some((page, pages))
    })
}

/// Runs queued decommits outside the pool mutex while their pages stay excluded via `reserved`.
fn decommit<'a>(mutex: &'a Mutex<Pool>, mut pool: MutexGuard<'a, Pool>, mut empty: impl FnMut(usize, usize)) -> MutexGuard<'a, Pool> {
    if pool.evicted.is_empty() {
        return pool;
    }
    debug_assert!(pool.cold.is_empty(), "a pending list must take its commits before unlocking");
    let base = pool.at;
    let join = pool.smooth && pool.kept.coalesce;
    let mut runs = std::mem::take(&mut pool.evicted);
    drop(pool);
    let mut calls = 0;
    for (page, pages) in page_runs(&mut runs, join) {
        for_each_unpinned_pages(page, pages, |sub_page, sub_pages| {
            calls += 1;
            mark_committed_pages(sub_page, sub_pages, false);
            empty(base + sub_page as usize * PAGE, sub_pages as usize * PAGE);
        });
    }
    pool = lock_pool(mutex);
    pool.counts.decommits += calls;
    for (page, pages) in runs.drain(..) {
        let end = pool.reserved.remove(&page);
        debug_assert_eq!(end, Some(page + pages));
    }
    pool.evicted = runs;
    pool
}

/// Reserves chunks under the pool mutex and commits cold pages off-lock with rollback safety.
fn allocate(mutex: &Mutex<Pool>, list: List, commit: impl Fn(usize, usize) -> bool) -> (MutexGuard<'_, Pool>, bool) {
    let mut pool = lock_pool(mutex);
    let (landing, refused) = (pool.landing.len(), pool.counts.no_room);
    let mut ok = pool.hand_out(list);
    if !ok && pool.landing.len() < landing && !pool.evicted.is_empty() && pool.counts.no_room != refused {
        pool.counts.no_room = refused;
        pool = decommit(mutex, pool, memory::empty);
        ok = pool.hand_out(list);
    }
    if !ok || pool.cold.is_empty() {
        return (decommit(mutex, pool, memory::empty), ok);
    }
    pool.share_cold(false);
    let base = pool.at;
    let join = pool.smooth;
    let mut cold = std::mem::take(&mut pool.cold);
    drop(decommit(mutex, pool, memory::empty));
    let mut calls = 0;
    let committed = page_runs(&mut cold, join).all(|(page, pages)| {
        calls += 1;
        let ok = commit(base + page as usize * PAGE, pages as usize * PAGE);
        if ok {
            mark_committed_pages(page, pages, true);
        }
        ok
    });
    let mut pool = lock_pool(mutex);
    pool.counts.commits += calls;
    pool.cold = cold;
    if committed {
        pool.share_cold(true);
        pool.cold.clear();
        list.put_first();
        pool.counts.out += 1;
    } else {
        pool.counts.no_room += 1;
        pool.undo(list, list.count());
        pool = decommit(mutex, pool, memory::empty);
    }
    (pool, committed)
}

/// Ten contiguous per-kind `AtomicU64` words in the engine's `.data`.
fn of_kinds(rva: usize) -> [&'static AtomicU64; KINDS] {
    // SAFETY: ten adjacent 64-bit engine globals read/written atomically for process lifetime.
    std::array::from_fn(|i| unsafe { AtomicU64::from_ptr((super::base() + rva + 8 * i) as *mut u64) })
}

/// Sets the pool up, after the engine has set its budgets.
extern "system" fn begin(bytes: usize, _memory: usize) -> bool {
    let word = |rva: usize| (super::base() + rva) as *mut u64;
    // SAFETY: variables of the engine's, which this function sets; nobody reads them before it is done.
    let (there, aside) = unsafe { (word(place::RANGE[0]).read(), [word(place::ASIDE).read(), word(place::ASIDE_BYTES).read()]) };
    if there != 0 {
        return false;
    }
    let (at, bytes) = match aside {
        [at, aside] if at != 0 && aside != 0 => (at as usize, aside as usize),
        _ => match memory::range(bytes, 0, false) {
            Some(at) => (at, bytes),
            None => return false,
        },
    };
    // SAFETY: as above; the engine reads and writes its figures word by word.
    unsafe {
        place::RANGE.iter().for_each(|&rva| word(rva).write(at as u64));
        word(place::BYTES).write(bytes as u64);
        let figure = |rva: usize| AtomicU64::from_ptr(word(rva));
        let starved = AtomicU8::from_ptr(word(place::STARVED).cast());
        let figures = Figures { used: figure(place::USED), most: figure(place::MOST), budget: figure(place::BUDGET), starved };
        let asked = ASKED.get();
        let budget = figures.budget.load(Relaxed);
        // The engine shows less detail of what matters least of a kind that is over its budget. The pool itself stays as large as it is: what has to
        // be there, such as a map or a phone, comes out of it too, and has nobody to make room for it.
        if let Some((asked, target)) = asked.and_then(|asked| Some((asked, asked.target?))).filter(|&(_, target)| target < budget) {
            let shares = of_kinds(place::SHARES);
            let aim = Aim::new(shares.map(|share| share.load(Relaxed)), target, budget);
            shares.iter().zip(aim.now).for_each(|(share, now)| share.store(now, Relaxed));
            tracing::info!(
                "streamed memory: the engine aims for {} MiB, in a pool of {} MiB{}",
                target >> 20,
                budget >> 20,
                if asked.follows { ", and adapts to live VRAM headroom" } else { "" }
            );
            if asked.follows {
                *AIM.lock().unwrap_or_else(PoisonError::into_inner) = Some((aim, Instant::now()));
            }
        } else if asked.is_some_and(|asked| asked.falls && asked.target.is_none()) {
            let aim = Aim::falling(of_kinds(place::SHARES).map(|share| share.load(Relaxed)));
            *AIM.lock().unwrap_or_else(PoisonError::into_inner) = Some((aim, Instant::now()));
        }
        let awaited = asked.map_or((|_, _| false) as fn(usize, usize) -> bool, |asked| asked.awaited);
        let _ = COMMITTED_MAP.set(CommittedMap::new(at, bytes / PAGE));
        let mut pool = Pool::new(at, bytes, figures, awaited);
        if env_enabled("LARP_PC_STREAM_POOL_OPT") {
            pool.optimize(physical_memory(), std::env::var("LARP_PC_STREAM_KEPT_MB").ok().as_deref());
        }
        tracing::info!(
            off_lock = pool.off_lock,
            kept_mib = pool.kept.most as usize * PAGE >> 20,
            smooth = pool.smooth,
            "streamed memory: pool configuration"
        );
        POOL.set(Mutex::new(pool)).is_ok()
    }
}

/// Adjusts per-kind streaming budgets once per second to track live DXGI VRAM headroom.
pub(super) fn follow() {
    let mut aim = AIM.lock().unwrap_or_else(PoisonError::into_inner);
    let Some((aim, last)) = aim.as_mut().filter(|(_, last)| last.elapsed() >= Duration::from_secs(1)) else { return };
    *last = Instant::now();
    let left = if aim.falls() { crate::render::large_card_left() } else { crate::render::card_memory_left() };
    let (left, spare) = left.map_or((None, false), |(left, spare)| (Some(left), spare));
    let before = aim.end();
    if aim.step(of_kinds(place::OF_KINDS).map(|used| used.load(Relaxed)), left, spare) {
        of_kinds(place::SHARES).iter().zip(aim.now).for_each(|(share, now)| share.store(now, Relaxed));
        if let Some(most) = aim.end().filter(|_| before != aim.end()) {
            let what = if most { "the card has room: streaming budgets back at console stock" } else { "VRAM is tight: streaming budgets stepped down to prevent texture churn" };
            tracing::info!("streamed memory: {what}");
        }
    }
}

/// Current texture streaming share/usage and resolution scale, plus any other kind over budget.
fn kinds_line(used: [u64; KINDS], shares: [u64; KINDS], size: f32) -> String {
    let over = (0..KINDS).filter(|&i| i != TEXTURES && used[i] > shares[i]);
    let over: Vec<_> = over.map(|i| format!("kind {i} has {} of {} MiB", used[i] >> 20, shares[i] >> 20)).collect();
    let over = if over.is_empty() { String::new() } else { format!(", over their budget: {}", over.join(", ")) };
    format!("; textures have {} of {} MiB and {:.0}% of their size{over}", used[TEXTURES] >> 20, shares[TEXTURES] >> 20, size * 100.0)
}

/// The engine wants the memory of a list. (What it passes first are the console's orders for its page tables.)
extern "system" fn hand_out(_orders: usize, list: *mut u8) -> bool {
    let Some(mutex) = POOL.get() else { return false };
    // SAFETY: the engine's list, which is this call's.
    let (mut pool, ok) = allocate(mutex, unsafe { List::new(list) }, memory::commit);
    if ok {
        pool.refused_in_a_row = 0;
        return true;
    }
    pool.refused_in_a_row += 1;
    if pool.refused_in_a_row > PATIENCE {
        drop(CAME_BACK.wait_timeout(pool, MOMENT));
    }
    false
}

/// It is done with a list.
extern "system" fn give_back(_orders: usize, list: *mut u8) {
    // SAFETY: the engine's list, which is this call's.
    let list = unsafe { List::new(list) };
    // (The renderer hears first: as soon as the pool has the memory, somebody else can get it.)
    for i in 0..list.count() {
        let (stays, bytes) = (list.stays(i) as usize * SLOT, (list.bytes(i) as usize).max(1).next_multiple_of(SLOT));
        if stays < bytes {
            crate::render::memory_goes(list.address(i) + stays, bytes - stays);
        }
    }
    if let Some(mutex) = POOL.get() {
        let mut pool = lock_pool(mutex);
        pool.give_back(list);
        drop(decommit(mutex, pool, memory::empty));
    }
    CAME_BACK.notify_all();
}

/// Which of the console's pages lie behind an address: none do.
extern "system" fn no_pages(_address: usize, _bytes: usize) -> u32 {
    0
}

/// The engine writes the lines of the processor's cache that hold a list back to memory, if both processors have the same address for it. The
/// card gets what is streamed as a copy.
extern "system" fn nothing_to_write_back(_list: usize) {}

/// How it stands, for the log.
pub(super) fn line() -> String {
    let Some(mut pool) = pool() else { return "streamed memory: none yet".into() };
    let counts = std::mem::take(&mut pool.counts);
    let mb = |bytes: &AtomicU64| bytes.load(Relaxed) >> 20;
    let kinds = if super::base() != 0 {
        let used = of_kinds(place::OF_KINDS).map(|u| u.load(Relaxed));
        let shares = of_kinds(place::SHARES).map(|s| s.load(Relaxed));
        // SAFETY: live engine f32 global for texture resolution scale.
        let size = unsafe { ((super::base() + place::SIZE) as *const f32).read_volatile() };
        kinds_line(used, shares, if size.is_finite() { size } else { 1.0 })
    } else {
        String::new()
    };
    format!(
        "streamed memory: {} of {} MiB in use, {} at the most, {} MiB more kept; since the last line {} lists out, {} back, {} refused for the budget and {} for want \
         of room, {} blocks came back before their data had arrived{kinds}",
        mb(pool.figures.used),
        mb(pool.figures.budget),
        mb(pool.figures.most),
        pool.kept.pages as usize * PAGE >> 20,
        counts.out,
        counts.back,
        counts.over_budget,
        counts.no_room,
        counts.landed_late,
    )
}

/// # Safety
/// `base` is where the game's program is mapped, of the build this is for, and nothing of it runs yet.
pub(super) unsafe fn install(base: usize, asked: Asked) -> Result<(), String> {
    let _ = ASKED.set(asked);
    let replace = |what: &str, rva: usize, entry: &[u8], ours: usize| {
        // SAFETY: a function of the build's, compared with how it begins, and ours takes what it takes.
        unsafe { larp_loader::replace(base + rva, entry, ours) }.map_err(|e| format!("the pool of what is streamed, {what} at +{rva:x}: {e}"))
    };
    replace("its beginning", 0x1E6_C110, &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54], begin as *const () as usize)?;
    replace("a list out", 0x14_C640, &[0x41, 0x56, 0x56, 0x57, 0x53], hand_out as *const () as usize)?;
    replace("a list back", 0x4F8_ED40, &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55], give_back as *const () as usize)?;
    replace("the console's pages", 0x4FF_D920, &[0x41, 0x56, 0x56, 0x57, 0x53], no_pages as *const () as usize)?;
    replace("the cache's lines", 0x50F_75C0, &[0x48, 0x8B, 0x05, 0xF9, 0x64, 0xD2, 0x04], nothing_to_write_back as *const () as usize)
}

#[cfg(test)]
#[path = "streamed_tests.rs"]
mod tests;

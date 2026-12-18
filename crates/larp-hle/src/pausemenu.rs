//! Native GTA VI pause-menu list tracker and row-highlight synchronizer.
//!
//! Hooks the title's layout parser and widget attach functions (build 1.0.2.1,
//! verified byte-for-byte before patching, installed prior to `spawn_main`) to
//! record the 6-row main pause list container (`rage__fwuiStackPanel`) the
//! moment the game builds it. Reads the active row directly from its six
//! highlight widgets' style keys (`+0x12c`) and queues deselection/restoration
//! via the title's own style-refresh function (`0x669ef0`) on the game's
//! pad-reading thread, so only one row appears highlighted at a time.
//!
//! RVAs, widget layout, and style-key refresh protocol adapted from
//! `HexAbyss/vice-patch` (`src/shared/pausehook.cpp`, `src/shared/pausemenu.cpp`,
//! MIT, Copyright (c) 2026 Fernando F.).

use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};

const BUILD_1_0_2_1: &str = "b99f876b74d4a77f";

/// Number of native rows in GTA VI's main pause sidebar (`Map`..`Settings`).
pub const NATIVE_ROWS: usize = 6;

const RVA_PARSE: usize = 0x0406_2610;
const RVA_ATTACH: usize = 0x057e_5ab0;
const RVA_IS_PANEL: usize = 0x0059_3240;
const RVA_FIND_ATTR: usize = 0x0044_fdf0;
const RVA_REFRESH_STATE: usize = 0x0066_9ef0;

const RVA_ROW_VT: usize = 0x0631_0470;
const RVA_HIGHLIGHT_VT: usize = 0x061a_0f90;
const RVA_CONTENT_VT: usize = 0x0619_dba0;
const RVA_SPRITE_VT: usize = 0x061a_2c90;
const RVA_TEXT_DERIVED_VT: usize = 0x061a_38e0;

const SETTINGS_LABEL_HASH: u32 = 0x2226_fb22;
const OFF_LABEL_HASH: usize = 0x198;
const OFF_STYLE_KEY: usize = 0x12c;
const OFF_ROW_SHOWN: usize = 0x155;
const OFF_CHILD_COUNT: usize = 0x16c;
const OFF_CHILD_ARRAY: usize = 0x170;
const OFF_SOURCE_FIRST: usize = 0x48;
const OFF_SOURCE_NEXT: usize = 0x30;

const ATTACHES_TO_SCAN: i32 = 20;
const MAX_JOBS: usize = 24;

// Exact prologues verified against retail 1.0.2.1 `game_scarlett_master.exe`.
// Both `PARSE_PROLOGUE` (19 B) and `ATTACH_PROLOGUE` (18 B) end on exact
// instruction boundaries, exceed the 14-byte absolute jump size, and contain
// zero RIP-relative operands.
const PARSE_PROLOGUE: [u8; 19] = [
    0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x53, 0x48, 0x81, 0xec, 0xa8, 0x00, 0x00, 0x00,
];
const ATTACH_PROLOGUE: [u8; 18] = [
    0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x50, 0x80, 0xb9, 0x7e, 0x01, 0x00, 0x00, 0x00,
];
const IS_PANEL_PROLOGUE: [u8; 17] = [
    0x56, 0x57, 0x48, 0x83, 0xec, 0x28, 0x48, 0x8d, 0x7c, 0x24, 0x24, 0x48, 0x89, 0xce, 0x48, 0x89, 0xf9,
];
const FIND_ATTR_PROLOGUE: [u8; 5] = [0x48, 0x83, 0xc1, 0x08, 0xe9];
const REFRESH_PROLOGUE: [u8; 12] = [0x56, 0x53, 0x48, 0x83, 0xec, 0x28, 0x89, 0xd3, 0x48, 0x89, 0xce, 0xe8];

type ParseFn = unsafe extern "C" fn(usize, usize, usize);
type AttachFn = unsafe extern "C" fn(usize, usize, u8);
type IsPanelFn = unsafe extern "C" fn(usize) -> usize;
type FindAttrFn = unsafe extern "C" fn(usize, *const u8) -> usize;
type RefreshStateFn = unsafe extern "C" fn(usize, u8);

static BASE: AtomicUsize = AtomicUsize::new(0);
static IMAGE_END: AtomicUsize = AtomicUsize::new(0);
static ORIG_PARSE: AtomicUsize = AtomicUsize::new(0);
static ORIG_ATTACH: AtomicUsize = AtomicUsize::new(0);
static HOOKED: AtomicBool = AtomicBool::new(false);
static LOOKING: AtomicI32 = AtomicI32::new(0);
static PAUSE_LIST: AtomicUsize = AtomicUsize::new(0);
static HAS_JOBS: AtomicBool = AtomicBool::new(false);
static LOGGED_FIRST_KEYS: AtomicBool = AtomicBool::new(false);
static LOGGED_MISSING_LIST: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy)]
struct Job {
    widget: usize,
    key: u32,
}

struct JobQueue {
    list: usize,
    jobs: Vec<Job>,
    saved_list: usize,
    saved: Vec<Job>,
}

impl JobQueue {
    const fn new() -> Self {
        Self { list: 0, jobs: Vec::new(), saved_list: 0, saved: Vec::new() }
    }
}

static QUEUE: Mutex<JobQueue> = Mutex::new(JobQueue::new());

/// Returns whether the native pause-menu `Exit Game` feature is enabled
/// (`LARP_PAUSE_EXIT`, default on).
pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = !std::env::var("LARP_PAUSE_EXIT").is_ok_and(|v| {
            let t = v.trim();
            t == "0" || t.eq_ignore_ascii_case("off") || t.eq_ignore_ascii_case("false")
        });
        tracing::info!(on, "pausemenu: native Exit Game row (LARP_PAUSE_EXIT)");
        on
    })
}

/// Returns whether the `kParse` and `kAttach` hooks are installed for this session.
pub fn hooks_installed() -> bool {
    HOOKED.load(Ordering::Acquire)
}

/// Returns the last tracked pause-list container pointer (0 if not yet seen).
pub fn list_addr() -> usize {
    PAUSE_LIST.load(Ordering::Acquire)
}

/// Logs once if the pause menu has been open without capturing a pause list.
pub fn note_missing_list() {
    if !LOGGED_MISSING_LIST.swap(true, Ordering::Relaxed) {
        tracing::warn!(
            hooked = hooks_installed(),
            list = format_args!("{:#x}", list_addr()),
            looking = LOOKING.load(Ordering::Relaxed),
            "pausemenu: pause list not captured while pause HUD is visible"
        );
    }
}

#[inline]
fn plausible(p: usize) -> bool {
    p >= 0x1_0000 && (p >> 47) == 0 && (p & 7) == 0
}

#[inline]
fn in_image(p: usize, base: usize, end: usize) -> bool {
    p >= base && p < end
}

/// Per-call stack-allocated cache of committed virtual-memory regions returned
/// by `VirtualQuery`. Prevents repeated `VirtualQuery` syscalls (and contention
/// on the kernel's `AddressCreationLock`) when walking a widget tree, while
/// staying scoped to a single call so freed pages are never trusted later.
struct RegionCache {
    slots: [(usize, usize, bool); 16],
    len: usize,
    next: usize,
    queries: u32,
}

impl RegionCache {
    #[inline]
    fn new() -> Self {
        Self { slots: [(0, 0, false); 16], len: 0, next: 0, queries: 0 }
    }

    #[inline]
    fn contains(&self, addr: usize, end: usize, need_write: bool) -> bool {
        for &(lo, hi, wr) in &self.slots[..self.len] {
            if addr >= lo && end <= hi && (!need_write || wr) {
                return true;
            }
        }
        false
    }

    #[inline]
    fn record(&mut self, lo: usize, hi: usize, writable: bool) {
        if self.len < self.slots.len() {
            self.slots[self.len] = (lo, hi, writable);
            self.len += 1;
        } else {
            self.slots[self.next] = (lo, hi, writable);
            self.next = (self.next + 1) & (self.slots.len() - 1);
        }
    }

    #[inline]
    fn check(&mut self, addr: usize, len: usize, need_write: bool) -> bool {
        if addr < 0x1_0000 || len == 0 {
            return false;
        }
        let Some(end) = addr.checked_add(len) else {
            return false;
        };
        if self.contains(addr, end, need_write) {
            return true;
        }
        let Some((lo, hi, writable)) = query_region(addr) else {
            return false;
        };
        self.queries = self.queries.saturating_add(1);
        self.record(lo, hi, writable);
        end <= hi && (!need_write || writable)
    }

    #[inline]
    fn peek<T: Copy>(&mut self, addr: usize) -> Option<T> {
        if !self.check(addr, std::mem::size_of::<T>(), false) {
            return None;
        }
        // SAFETY: `check` confirmed `[addr, addr + size_of::<T>())` is committed and readable.
        Some(unsafe { (addr as *const T).read_unaligned() })
    }
}

#[cfg(windows)]
fn query_region(addr: usize) -> Option<(usize, usize, bool)> {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READWRITE, PAGE_EXECUTE_WRITECOPY, PAGE_GUARD,
        PAGE_NOACCESS, PAGE_READWRITE, PAGE_WRITECOPY, VirtualQuery,
    };
    let mut mbi: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    let got = unsafe { VirtualQuery(addr as *const _, &mut mbi, std::mem::size_of::<MEMORY_BASIC_INFORMATION>()) };
    if got == 0 || mbi.State != MEM_COMMIT {
        return None;
    }
    if (mbi.Protect & (PAGE_NOACCESS | PAGE_GUARD)) != 0 {
        return None;
    }
    let writable_mask = PAGE_READWRITE | PAGE_WRITECOPY | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY;
    let writable = (mbi.Protect & writable_mask) != 0;
    let lo = mbi.BaseAddress as usize;
    let hi = lo.saturating_add(mbi.RegionSize);
    (addr >= lo && addr < hi).then_some((lo, hi, writable))
}

#[cfg(not(windows))]
fn query_region(_addr: usize) -> Option<(usize, usize, bool)> {
    None
}

#[inline]
unsafe fn source_child_count(node: usize) -> usize {
    if !plausible(node) {
        return 0;
    }
    let mut n = 0usize;
    let mut c = unsafe { ((node + OFF_SOURCE_FIRST) as *const usize).read_unaligned() };
    while c != 0 && n < 8 {
        if !plausible(c) {
            return 0;
        }
        n += 1;
        c = unsafe { ((c + OFF_SOURCE_NEXT) as *const usize).read_unaligned() };
    }
    n
}

#[inline]
unsafe fn source_child_at(node: usize, index: usize) -> usize {
    let mut c = unsafe { ((node + OFF_SOURCE_FIRST) as *const usize).read_unaligned() };
    for _ in 0..index {
        if !plausible(c) {
            return 0;
        }
        c = unsafe { ((c + OFF_SOURCE_NEXT) as *const usize).read_unaligned() };
    }
    c
}

unsafe fn is_list_source(base: usize, element: usize, cache: &mut RegionCache) -> bool {
    for i in 0..NATIVE_ROWS {
        let row = unsafe { source_child_at(element, i) };
        if !plausible(row) || unsafe { source_child_count(row) } == 0 {
            return false;
        }
    }
    let stack = unsafe { source_child_at(element, 6) };
    if !plausible(stack) || unsafe { source_child_count(stack) } == 0 {
        return false;
    }
    let find_attr: FindAttrFn = unsafe { std::mem::transmute(base + RVA_FIND_ATTR) };
    let attr = unsafe { find_attr(stack, b"type\0".as_ptr()) };
    if !plausible(attr) || cache.peek::<u8>(attr + 0x10) != Some(0) {
        return false;
    }
    let Some(type_ptr) = cache.peek::<usize>(attr + 8) else {
        return false;
    };
    const WANT: &[u8] = b"rage__fwuiStackPanel\0";
    if !cache.check(type_ptr, WANT.len(), false) {
        return false;
    }
    let got = unsafe { std::slice::from_raw_parts(type_ptr as *const u8, WANT.len()) };
    got == WANT
}

unsafe fn holds_children(base: usize, node: usize) -> bool {
    if !plausible(node) {
        return false;
    }
    let is_panel: IsPanelFn = unsafe { std::mem::transmute(base + RVA_IS_PANEL) };
    unsafe { is_panel(node) != 0 }
}

unsafe fn find_settings_label(base: usize, node: usize, depth: usize, cache: &mut RegionCache) -> bool {
    if !plausible(node) || depth > 8 {
        return false;
    }
    let Some(vt) = cache.peek::<usize>(node) else {
        return false;
    };
    if (vt == base + RVA_SPRITE_VT || vt == base + RVA_TEXT_DERIVED_VT)
        && cache.peek::<u32>(node + OFF_LABEL_HASH) == Some(SETTINGS_LABEL_HASH)
    {
        return true;
    }
    if !unsafe { holds_children(base, node) } {
        return false;
    }
    let Some(count) = cache.peek::<u32>(node + OFF_CHILD_COUNT) else {
        return false;
    };
    let Some(children) = cache.peek::<usize>(node + OFF_CHILD_ARRAY) else {
        return false;
    };
    if count == 0 || count > 512 || !plausible(children) {
        return false;
    }
    for i in 0..count as usize {
        if let Some(child) = cache.peek::<usize>(children + i * 8)
            && unsafe { find_settings_label(base, child, depth + 1, cache) }
        {
            return true;
        }
    }
    false
}

unsafe fn walk_for_list(
    base: usize,
    node: usize,
    depth: usize,
    visited: &mut usize,
    cache: &mut RegionCache,
) -> usize {
    if !plausible(node) || depth > 32 || *visited >= 4096 {
        return 0;
    }
    *visited += 1;
    if !unsafe { holds_children(base, node) } {
        return 0;
    }
    let Some(count) = cache.peek::<u32>(node + OFF_CHILD_COUNT) else {
        return 0;
    };
    let Some(children) = cache.peek::<usize>(node + OFF_CHILD_ARRAY) else {
        return 0;
    };
    if count == 0 || count > 512 || !plausible(children) {
        return 0;
    }
    let mut rows = 0usize;
    let mut sixth = 0usize;
    for i in 0..count as usize {
        if let Some(child) = cache.peek::<usize>(children + i * 8)
            && plausible(child)
            && cache.peek::<usize>(child) == Some(base + RVA_ROW_VT)
        {
            rows += 1;
            if rows == NATIVE_ROWS {
                sixth = child;
            }
        }
    }
    if rows == NATIVE_ROWS && unsafe { find_settings_label(base, sixth, 0, cache) } {
        return node;
    }
    for i in 0..count as usize {
        if let Some(child) = cache.peek::<usize>(children + i * 8) {
            let found = unsafe { walk_for_list(base, child, depth + 1, visited, cache) };
            if found != 0 {
                return found;
            }
        }
    }
    0
}

unsafe extern "C" fn parse_detour(parser: usize, element: usize, dst: usize) {
    // Hot path: reject immediately unless the element has 7 children and the
    // native pause HUD is active (prevents arming scans on phone/other UIs).
    let base = BASE.load(Ordering::Relaxed);
    if HOOKED.load(Ordering::Relaxed)
        && base != 0
        && element != 0
        && unsafe { source_child_count(element) } == 7
        && crate::vehicle::is_pause_hud_visible()
    {
        let mut cache = RegionCache::new();
        if unsafe { is_list_source(base, element, &mut cache) } {
            LOOKING.store(ATTACHES_TO_SCAN, Ordering::Release);
        }
    }
    let orig: ParseFn = unsafe { std::mem::transmute(ORIG_PARSE.load(Ordering::Relaxed)) };
    unsafe { orig(parser, element, dst) };
}

unsafe extern "C" fn attach_detour(node: usize, root: usize, first: u8) {
    let rem = LOOKING.load(Ordering::Acquire);
    if rem > 0 && HOOKED.load(Ordering::Relaxed) {
        if !crate::vehicle::is_pause_hud_visible() {
            LOOKING.store(0, Ordering::Release);
        } else if root != 0 {
            let base = BASE.load(Ordering::Relaxed);
            if base != 0 {
                let mut visited = 0usize;
                let mut cache = RegionCache::new();
                let found = unsafe { walk_for_list(base, root, 0, &mut visited, &mut cache) };
                if found != 0 {
                    LOOKING.store(0, Ordering::Release);
                    PAUSE_LIST.store(found, Ordering::Release);
                    LOGGED_MISSING_LIST.store(false, Ordering::Relaxed);
                    tracing::info!(
                        list = format_args!("{found:#x}"),
                        visited,
                        vq_calls = cache.queries,
                        "pausemenu: captured native pause list as the game built it"
                    );
                } else {
                    let left = LOOKING.fetch_sub(1, Ordering::AcqRel) - 1;
                    if left <= 0 {
                        LOOKING.store(0, Ordering::Release);
                        static LOGGED_EXPIRED: AtomicBool = AtomicBool::new(false);
                        if !LOGGED_EXPIRED.swap(true, Ordering::Relaxed) {
                            tracing::info!(
                                visited,
                                vq_calls = cache.queries,
                                "pausemenu: pause list not found in attaches after source match (said once)"
                            );
                        }
                    }
                }
            }
        }
    }
    let orig: AttachFn = unsafe { std::mem::transmute(ORIG_ATTACH.load(Ordering::Relaxed)) };
    unsafe { orig(node, root, first) };
}

#[cfg(windows)]
fn abs_jmp(to: usize) -> [u8; 14] {
    let mut j = [0xff, 0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    j[6..].copy_from_slice(&(to as u64).to_le_bytes());
    j
}

#[cfg(windows)]
unsafe fn patch_function(target: usize, prologue: &[u8], detour: usize, tramp: *mut u8) -> bool {
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    let mut old = 0u32;
    if unsafe { VirtualProtect(target as *const _, prologue.len(), PAGE_EXECUTE_READWRITE, &mut old) } == 0 {
        return false;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(prologue.as_ptr(), tramp, prologue.len());
        let back = abs_jmp(target + prologue.len());
        std::ptr::copy_nonoverlapping(back.as_ptr(), tramp.add(prologue.len()), back.len());
        let entry = abs_jmp(detour);
        std::ptr::copy_nonoverlapping(entry.as_ptr(), target as *mut u8, entry.len());
        if prologue.len() > entry.len() {
            std::ptr::write_bytes((target as *mut u8).add(entry.len()), 0x90, prologue.len() - entry.len());
        }
        let mut _ignored = 0u32;
        let _ = VirtualProtect(target as *const _, prologue.len(), old, &mut _ignored);
        let proc = GetCurrentProcess();
        let _ = FlushInstructionCache(proc, tramp.cast(), 64);
        let _ = FlushInstructionCache(proc, target as *const _, prologue.len());
    }
    true
}

/// Installs the native pause-list hooks for validated build 1.0.2.1 before the
/// title begins executing. Respects `LARP_PAUSE_EXIT=0`.
#[cfg(windows)]
pub fn install_for(hash: &str, base: usize) {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc};

    if !enabled() || !hash.to_ascii_lowercase().starts_with(BUILD_1_0_2_1) || HOOKED.load(Ordering::Acquire) {
        return;
    }
    let size = crate::runtime::image_size(base);
    let end = base.saturating_add(size);
    let needed = [
        (RVA_PARSE, PARSE_PROLOGUE.as_slice()),
        (RVA_ATTACH, ATTACH_PROLOGUE.as_slice()),
        (RVA_IS_PANEL, IS_PANEL_PROLOGUE.as_slice()),
        (RVA_FIND_ATTR, FIND_ATTR_PROLOGUE.as_slice()),
        (RVA_REFRESH_STATE, REFRESH_PROLOGUE.as_slice()),
    ];
    for (rva, want) in needed {
        if rva + want.len() > size {
            tracing::warn!(rva = format_args!("{rva:#x}"), "pausemenu: RVA outside image; hooks skipped");
            return;
        }
        let got = unsafe { std::slice::from_raw_parts((base + rva) as *const u8, want.len()) };
        if got != want {
            tracing::warn!(
                rva = format_args!("{rva:#x}"),
                "pausemenu: unexpected prologue bytes; hooks skipped (different build?)"
            );
            return;
        }
    }
    let page = unsafe { VirtualAlloc(std::ptr::null(), 128, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) }.cast::<u8>();
    if page.is_null() {
        tracing::warn!("pausemenu: trampoline VirtualAlloc failed; hooks skipped");
        return;
    }
    let tramp_parse = page;
    let tramp_attach = unsafe { page.add(64) };
    BASE.store(base, Ordering::Release);
    IMAGE_END.store(end, Ordering::Release);
    ORIG_PARSE.store(tramp_parse as usize, Ordering::Release);
    ORIG_ATTACH.store(tramp_attach as usize, Ordering::Release);
    let ok_attach =
        unsafe { patch_function(base + RVA_ATTACH, &ATTACH_PROLOGUE, attach_detour as *const () as usize, tramp_attach) };
    let ok_parse = ok_attach
        && unsafe { patch_function(base + RVA_PARSE, &PARSE_PROLOGUE, parse_detour as *const () as usize, tramp_parse) };
    if ok_parse {
        HOOKED.store(true, Ordering::Release);
        tracing::info!(
            base = format_args!("{base:#x}"),
            "pausemenu: hooks installed (ready to track native pause list)"
        );
    } else {
        tracing::warn!("pausemenu: failed to patch pause-list hooks");
    }
}

#[cfg(not(windows))]
pub fn install_for(_hash: &str, _base: usize) {}

/// Extracts the 6 row widget pointers when `list` is a valid pause list.
fn read_rows(
    base: usize,
    end: usize,
    list: usize,
    need_shown: bool,
    cache: &mut RegionCache,
) -> Option<[usize; NATIVE_ROWS]> {
    if !plausible(list) {
        return None;
    }
    let vtbl = cache.peek::<usize>(list)?;
    if !in_image(vtbl, base, end) {
        return None;
    }
    let count = cache.peek::<i32>(list + OFF_CHILD_COUNT)?;
    if !(NATIVE_ROWS as i32..=64).contains(&count) {
        return None;
    }
    let children = cache.peek::<usize>(list + OFF_CHILD_ARRAY)?;
    if !plausible(children) {
        return None;
    }
    let mut out = [0usize; NATIVE_ROWS];
    let mut found = 0usize;
    for i in 0..count as usize {
        let Some(row) = cache.peek::<usize>(children + i * 8) else {
            continue;
        };
        if !plausible(row) || cache.peek::<usize>(row) != Some(base + RVA_ROW_VT) {
            continue;
        }
        let n = cache.peek::<i32>(row + OFF_CHILD_COUNT).unwrap_or(0);
        let kids = cache.peek::<usize>(row + OFF_CHILD_ARRAY).unwrap_or(0);
        if n < 1 || !plausible(kids) {
            continue;
        }
        let first = cache.peek::<usize>(kids).unwrap_or(0);
        if !plausible(first) || cache.peek::<usize>(first) != Some(base + RVA_HIGHLIGHT_VT) {
            continue;
        }
        if need_shown && cache.peek::<u8>(row + OFF_ROW_SHOWN) != Some(1) {
            continue;
        }
        if found < NATIVE_ROWS {
            out[found] = row;
        }
        found += 1;
    }
    (found == NATIVE_ROWS).then_some(out)
}

/// Returns `true` when the main 6-row pause list is currently visible on screen
/// (returns `false` inside submenus like `Game`, `Store`, `Settings`, etc.).
pub fn list_visible() -> bool {
    let base = BASE.load(Ordering::Acquire);
    let end = IMAGE_END.load(Ordering::Acquire);
    let list = PAUSE_LIST.load(Ordering::Acquire);
    if base == 0 || list == 0 {
        return false;
    }
    let mut cache = RegionCache::new();
    read_rows(base, end, list, true, &mut cache).is_some()
}

/// Finds the unique index `0..6` whose highlight style key differs from the
/// other 5 identical keys (returns `None` if all 6 match or during transitions).
pub(crate) fn unique_selected_key(keys: &[u32; NATIVE_ROWS]) -> Option<usize> {
    let mut unique: Option<usize> = None;
    for i in 0..NATIVE_ROWS {
        let same = keys.iter().filter(|&&k| k == keys[i]).count();
        if same == 1 {
            if unique.is_some() {
                return None;
            }
            unique = Some(i);
        } else if same != NATIVE_ROWS - 1 {
            return None;
        }
    }
    unique
}

/// Returns the currently highlighted native pause-menu row (`0..=5`), read
/// directly from each row's highlight child widget style key (`+0x12c`).
pub fn selected_row() -> Option<usize> {
    let base = BASE.load(Ordering::Acquire);
    let end = IMAGE_END.load(Ordering::Acquire);
    let list = PAUSE_LIST.load(Ordering::Acquire);
    if base == 0 || list == 0 {
        return None;
    }
    let mut cache = RegionCache::new();
    let rows = read_rows(base, end, list, true, &mut cache)?;
    let mut keys = [0u32; NATIVE_ROWS];
    for (i, &row) in rows.iter().enumerate() {
        let kids = cache.peek::<usize>(row + OFF_CHILD_ARRAY)?;
        let first = cache.peek::<usize>(kids)?;
        keys[i] = cache.peek::<u32>(first + OFF_STYLE_KEY)?;
    }
    let sel = unique_selected_key(&keys);
    if !LOGGED_FIRST_KEYS.swap(true, Ordering::Relaxed) {
        tracing::info!(
            keys = format_args!("{keys:#x?}"),
            selected = ?sel,
            "pausemenu: initial native row highlight style keys"
        );
    }
    sel
}

fn collect_style_pairs(
    base: usize,
    dst: usize,
    src: usize,
    depth: usize,
    cache: &mut RegionCache,
    jobs: &mut Vec<Job>,
    saved: &mut Vec<Job>,
) {
    if jobs.len() >= MAX_JOBS || !plausible(dst) || !plausible(src) {
        return;
    }
    let (Some(vd), Some(vs)) = (cache.peek::<usize>(dst), cache.peek::<usize>(src)) else {
        return;
    };
    if vd != vs || vd < base {
        return;
    }
    let rva = vd - base;
    if matches!(rva, RVA_HIGHLIGHT_VT | RVA_CONTENT_VT | RVA_SPRITE_VT)
        && let (Some(kd), Some(ks)) = (cache.peek::<u32>(dst + OFF_STYLE_KEY), cache.peek::<u32>(src + OFF_STYLE_KEY))
    {
        saved.push(Job { widget: dst, key: kd });
        jobs.push(Job { widget: dst, key: ks });
    }
    if depth >= 5 {
        return;
    }
    let (Some(cd), Some(cs)) = (cache.peek::<i32>(dst + OFF_CHILD_COUNT), cache.peek::<i32>(src + OFF_CHILD_COUNT))
    else {
        return;
    };
    if cd != cs || !(1..=16).contains(&cd) {
        return;
    }
    let (Some(kd), Some(ks)) = (cache.peek::<usize>(dst + OFF_CHILD_ARRAY), cache.peek::<usize>(src + OFF_CHILD_ARRAY))
    else {
        return;
    };
    if !plausible(kd) || !plausible(ks) {
        return;
    }
    for i in 0..cd as usize {
        if let (Some(d), Some(s)) = (cache.peek::<usize>(kd + i * 8), cache.peek::<usize>(ks + i * 8)) {
            collect_style_pairs(base, d, s, depth + 1, cache, jobs, saved);
        }
    }
}

/// Queues styling `row` (`0..=5`) as unselected using an unselected neighbor's
/// style keys. Applied on the next game-thread pad read via [`on_game_pad_read`].
pub fn queue_deselect(row: usize) -> bool {
    if row >= NATIVE_ROWS {
        return false;
    }
    let base = BASE.load(Ordering::Acquire);
    let end = IMAGE_END.load(Ordering::Acquire);
    let list = PAUSE_LIST.load(Ordering::Acquire);
    if base == 0 || list == 0 {
        return false;
    }
    let mut cache = RegionCache::new();
    let Some(rows) = read_rows(base, end, list, true, &mut cache) else {
        return false;
    };
    let ref_row = if row < NATIVE_ROWS - 1 { row + 1 } else { row - 1 };
    let mut jobs = Vec::with_capacity(MAX_JOBS);
    let mut saved = Vec::with_capacity(MAX_JOBS);
    collect_style_pairs(base, rows[row], rows[ref_row], 0, &mut cache, &mut jobs, &mut saved);
    if jobs.is_empty() {
        return false;
    }
    let mut q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    q.saved_list = list;
    q.saved = saved;
    q.list = list;
    q.jobs = jobs;
    HAS_JOBS.store(true, Ordering::Release);
    true
}

/// Queues restoring the last deselected native row's original style keys.
pub fn queue_restore() {
    let mut q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if q.saved.is_empty() {
        return;
    }
    q.list = q.saved_list;
    q.jobs = std::mem::take(&mut q.saved);
    q.saved_list = 0;
    HAS_JOBS.store(true, Ordering::Release);
}

/// Drops any saved/pending style keys without restoring them (used when the
/// pause menu closed or the game itself moved selection to another row).
pub fn clear_saved() {
    HAS_JOBS.store(false, Ordering::Release);
    let mut q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    q.saved.clear();
    q.saved_list = 0;
    q.jobs.clear();
    q.list = 0;
}

/// Executes queued widget style refreshes on the game's pad-reading thread
/// (the same thread that runs the game's UI focus updates).
pub fn on_game_pad_read() {
    if !HAS_JOBS.swap(false, Ordering::AcqRel) {
        return;
    }
    let (list, jobs) = {
        let mut q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        (q.list, std::mem::take(&mut q.jobs))
    };
    if list == 0 || jobs.is_empty() {
        return;
    }
    let base = BASE.load(Ordering::Acquire);
    let end = IMAGE_END.load(Ordering::Acquire);
    if base == 0 || PAUSE_LIST.load(Ordering::Acquire) != list {
        return;
    }
    let mut cache = RegionCache::new();
    // Verify the list container still holds 6 valid rows (visible or hidden).
    if read_rows(base, end, list, false, &mut cache).is_none() {
        return;
    }
    let refresh: RefreshStateFn = unsafe { std::mem::transmute(base + RVA_REFRESH_STATE) };
    for job in jobs {
        let Some(vt) = cache.peek::<usize>(job.widget) else {
            continue;
        };
        if vt < base || !matches!(vt - base, RVA_HIGHLIGHT_VT | RVA_CONTENT_VT | RVA_SPRITE_VT) {
            continue;
        }
        if !cache.check(job.widget + OFF_STYLE_KEY, 4, true) {
            continue;
        }
        // SAFETY: validated widget vtable, writable style key slot, running on
        // the game's pad-reading thread while the pause list is alive.
        unsafe {
            ((job.widget + OFF_STYLE_KEY) as *mut u32).write_unaligned(job.key);
            refresh(job.widget, 1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{RegionCache, unique_selected_key};

    #[test]
    fn unique_selected_key_identifies_single_highlighted_row() {
        assert_eq!(unique_selected_key(&[0xAA, 0x11, 0x11, 0x11, 0x11, 0x11]), Some(0));
        assert_eq!(unique_selected_key(&[0x11, 0x11, 0x11, 0x11, 0x11, 0xBB]), Some(5));
        assert_eq!(unique_selected_key(&[0, 0, 0x42, 0, 0, 0]), Some(2));
        assert_eq!(unique_selected_key(&[0x11, 0x11, 0x11, 0x11, 0x11, 0x11]), None);
        assert_eq!(unique_selected_key(&[0xAA, 0xBB, 0x11, 0x11, 0x11, 0x11]), None);
        assert_eq!(unique_selected_key(&[1, 2, 3, 4, 5, 6]), None);
    }

    #[test]
    fn region_cache_reuses_cached_range_without_requerying() {
        let mut cache = RegionCache::new();
        cache.record(0x10_0000, 0x20_0000, false);
        assert!(cache.contains(0x10_0000, 0x10_0008, false));
        assert!(!cache.contains(0x10_0000, 0x10_0008, true));
        assert!(!cache.contains(0x1F_FFFC, 0x20_0004, false));
        assert_eq!(cache.queries, 0);
        #[cfg(windows)]
        {
            let buf = [0x1122_3344u32, 0x5566_7788u32];
            let p = buf.as_ptr() as usize;
            assert_eq!(cache.peek::<u32>(p), Some(0x1122_3344));
            let after_first = cache.queries;
            assert_eq!(cache.peek::<u32>(p + 4), Some(0x5566_7788));
            assert_eq!(cache.queries, after_first);
        }
    }
}

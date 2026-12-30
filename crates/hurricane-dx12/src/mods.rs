//! Native mods: every `.dll` and `.asi` in the `mods` folder beside
//! the program (and in `LARP_MODS_DIR`, when set) is loaded before the title
//! starts. `LARP_NO_MODS=1` turns it off.
//!
//! The `.asi` files beside a plugin host ([`ASI_HOSTS`], ViceHook) are left
//! to that host, which loads them itself once it has loaded; if it fails to
//! load, they are loaded here as without it.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// Plugin hosts that load the `.asi` files beside them themselves.
const ASI_HOSTS: &[&str] = &["vicehook.dll"];

#[cfg(windows)]
mod vq_cache {
    use std::ffi::{CStr, c_void};
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

    const MEM_COMMIT: u32 = 0x1000;
    const MEM_FREE: u32 = 0x1_0000;
    const MEM_PRIVATE: u32 = 0x2_0000;
    const MEM_IMAGE: u32 = 0x100_0000;
    const PAGE_NOACCESS: u32 = 0x01;
    const PAGE_READWRITE: u32 = 0x04;
    const PAGE_EXECUTE_READ: u32 = 0x20;
    const PAGE_MASK: usize = !0xFFF;
    const MAX_USER_VA: usize = 0x0000_7FFF_FFFF_0000;
    const IMAGE_CACHE_SLOTS: usize = 2048;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct MemoryBasicInformation {
        base_address: *mut c_void,
        allocation_base: *mut c_void,
        allocation_protect: u32,
        partition_id: u16,
        _pad: u16,
        region_size: usize,
        state: u32,
        protect: u32,
        kind: u32,
        _pad2: u32,
    }

    const _: () = assert!(size_of::<MemoryBasicInformation>() == 48);

    #[derive(Clone, Copy)]
    struct ImageSpan {
        start: usize,
        end: usize,
        allocation_base: usize,
        allocation_protect: u32,
        state: u32,
        protect: u32,
        kind: u32,
    }

    /// Lock-free seqlock slot caching committed `MEM_IMAGE` regions (loaded PE modules) and
    /// immutable private `PAGE_EXECUTE_READ` trampoline/hook pages.
    struct ImageCacheSlot {
        seq: std::sync::atomic::AtomicU32,
        start: AtomicUsize,
        end: AtomicUsize,
        alloc_base: AtomicUsize,
        prot_packed: AtomicU64,
        kind: std::sync::atomic::AtomicU32,
    }

    impl ImageCacheSlot {
        const EMPTY: Self = Self {
            seq: std::sync::atomic::AtomicU32::new(0),
            start: AtomicUsize::new(0),
            end: AtomicUsize::new(0),
            alloc_base: AtomicUsize::new(0),
            prot_packed: AtomicU64::new(0),
            kind: std::sync::atomic::AtomicU32::new(0),
        };

        #[inline]
        fn lookup(&self, at: usize) -> Option<(usize, usize, u32, u32, u32)> {
            use std::sync::atomic::Ordering::Acquire;
            let s1 = self.seq.load(Acquire);
            if s1 == 0 || (s1 & 1) != 0 {
                return None;
            }
            let start = self.start.load(Relaxed);
            let end = self.end.load(Relaxed);
            if at < start || at >= end {
                return None;
            }
            let alloc_base = self.alloc_base.load(Relaxed);
            let packed = self.prot_packed.load(Relaxed);
            let kind = self.kind.load(Relaxed);
            std::sync::atomic::fence(Acquire);
            if self.seq.load(Relaxed) != s1 {
                return None;
            }
            Some((end, alloc_base, packed as u32, (packed >> 32) as u32, kind))
        }

        #[cold]
        fn store(&self, start: usize, end: usize, alloc_base: usize, alloc_prot: u32, prot: u32, kind: u32) {
            use std::sync::atomic::Ordering::{AcqRel, Release};
            let s = self.seq.load(Relaxed);
            if (s & 1) != 0 {
                return;
            }
            if self.seq.compare_exchange(s, s.wrapping_add(1), AcqRel, Relaxed).is_err() {
                return;
            }
            self.start.store(start, Relaxed);
            self.end.store(end, Relaxed);
            self.alloc_base.store(alloc_base, Relaxed);
            self.prot_packed.store(u64::from(alloc_prot) | (u64::from(prot) << 32), Relaxed);
            self.kind.store(kind, Relaxed);
            self.seq.store(s.wrapping_add(2), Release);
        }
    }

    static TITLE_IMAGE_RANGE: OnceLock<(usize, usize, Vec<ImageSpan>)> = OnceLock::new();
    static IMAGE_CACHE: [ImageCacheSlot; IMAGE_CACHE_SLOTS] = [ImageCacheSlot::EMPTY; IMAGE_CACHE_SLOTS];
    static FAST_HITS: AtomicU64 = AtomicU64::new(0);
    static SLOW_MISSES: AtomicU64 = AtomicU64::new(0);
    static MISSED_SAMPLES: [AtomicUsize; 8] = [const { AtomicUsize::new(0) }; 8];
    static GAMEPLAY_MISSED_SAMPLES: [AtomicUsize; 8] = [const { AtomicUsize::new(0) }; 8];

    unsafe fn kernel32_virtual_query(addr: *const c_void, out: *mut c_void, len: usize) -> usize {
        unsafe {
            windows_sys::Win32::System::Memory::VirtualQuery(
                addr,
                out.cast::<windows_sys::Win32::System::Memory::MEMORY_BASIC_INFORMATION>(),
                len,
            )
        }
    }

    unsafe fn kernel32_virtual_protect(
        addr: *const c_void,
        size: usize,
        new_protect: u32,
        old_protect: *mut u32,
    ) -> i32 {
        unsafe { windows_sys::Win32::System::Memory::VirtualProtect(addr, size, new_protect, old_protect) }
    }

    pub(super) fn enabled() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| {
            let on = !std::env::var("LARP_MOD_VQ_CACHE").is_ok_and(|v| {
                matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no")
            });
            tracing::info!(
                enabled = on,
                "mods: lock-free VirtualQuery fast path initialized (streamed bitmap + heap + title spans; LARP_MOD_VQ_CACHE=0 disables)"
            );
            on
        })
    }

    fn pe_size_of_image(base: usize) -> Option<usize> {
        // SAFETY: `base` is the live PE image base returned by `GetModuleHandleW(NULL)`.
        unsafe {
            let dos_magic = (base as *const u16).read_unaligned();
            if dos_magic != 0x5A4D {
                return None;
            }
            let pe_off = ((base + 0x3C) as *const u32).read_unaligned() as usize;
            if pe_off == 0 || pe_off > 0x1000 {
                return None;
            }
            let nt_sig = ((base + pe_off) as *const u32).read_unaligned();
            if nt_sig != 0x0000_4550 {
                return None;
            }
            // PE32+ OptionalHeader starts at `pe_off + 24`, `SizeOfImage` is at offset +56.
            let sz = ((base + pe_off + 24 + 56) as *const u32).read_unaligned() as usize;
            (sz >= 0x1000).then_some(sz)
        }
    }

    pub(super) fn register_title_image(base: usize, size: usize) {
        if base == 0 || !enabled() {
            return;
        }
        let size = pe_size_of_image(base).unwrap_or(size).max(size);
        if size == 0 {
            return;
        }
        let _ = TITLE_IMAGE_RANGE.get_or_init(|| {
            let end = base.saturating_add(size);
            let mut spans = Vec::new();
            let mut cur = base;
            while cur < end {
                let mut mbi = std::mem::MaybeUninit::<MemoryBasicInformation>::zeroed();
                // SAFETY: valid writable 48-byte `MemoryBasicInformation` buffer.
                let wrote = unsafe {
                    kernel32_virtual_query(
                        cur as *const c_void,
                        mbi.as_mut_ptr().cast(),
                        size_of::<MemoryBasicInformation>(),
                    )
                };
                if wrote < size_of::<MemoryBasicInformation>() {
                    break;
                }
                // SAFETY: `VirtualQuery` initialized all 48 bytes.
                let mbi = unsafe { mbi.assume_init() };
                if mbi.region_size == 0 {
                    break;
                }
                let r_start = (mbi.base_address as usize).max(base);
                let r_end = (mbi.base_address as usize)
                    .saturating_add(mbi.region_size)
                    .min(end);
                if mbi.state == MEM_COMMIT && r_end > r_start {
                    spans.push(ImageSpan {
                        start: r_start,
                        end: r_end,
                        allocation_base: mbi.allocation_base as usize,
                        allocation_protect: mbi.allocation_protect,
                        state: mbi.state,
                        protect: mbi.protect,
                        kind: mbi.kind,
                    });
                }
                let next = (mbi.base_address as usize).saturating_add(mbi.region_size);
                if next <= cur {
                    break;
                }
                cur = next;
            }
            tracing::info!(
                base = format_args!("{base:#x}"),
                size = format_args!("{size:#x}"),
                spans = spans.len(),
                "mods: snapshotted title image spans for lock-free VirtualQuery cache"
            );
            (base, end, spans)
        });
    }

    #[inline]
    fn note_fast_hit() {
        let n = FAST_HITS.fetch_add(1, Relaxed) + 1;
        if n == 1 || n == 10_000 || n == 100_000 || (n >= 1_000_000 && n % 1_000_000 == 0) {
            tracing::info!(
                fast_hits = n,
                slow_misses = SLOW_MISSES.load(Relaxed),
                "mods: VirtualQuery lock-free fast-path heartbeat"
            );
        }
    }

    #[cold]
    fn note_slow_miss(at: usize, out: *const MemoryBasicInformation, ret: usize) {
        let m = SLOW_MISSES.fetch_add(1, Relaxed) + 1;
        if m == 10_000 || m == 100_000 || (m >= 1_000_000 && m % 1_000_000 == 0) {
            tracing::info!(
                fast_hits = FAST_HITS.load(Relaxed),
                slow_misses = m,
                "mods: VirtualQuery slow-miss heartbeat"
            );
        }
        if ret < size_of::<MemoryBasicInformation>() || out.is_null() {
            return;
        }
        // SAFETY: `VirtualQuery` just succeeded and populated `out`.
        let mbi = unsafe { *out };
        let alloc_base = mbi.allocation_base as usize;
        let cacheable = mbi.state == MEM_COMMIT
            && mbi.region_size > 0
            && (mbi.kind == MEM_IMAGE || (mbi.kind == MEM_PRIVATE && mbi.protect == PAGE_EXECUTE_READ));
        if cacheable {
            let start = mbi.base_address as usize;
            let end = start.saturating_add(mbi.region_size);
            let slot = &IMAGE_CACHE[(at >> 16) & (IMAGE_CACHE_SLOTS - 1)];
            slot.store(start, end, alloc_base, mbi.allocation_protect, mbi.protect, mbi.kind);
        }
        let sample_key = if alloc_base != 0 { alloc_base } else { (at & !0xFFFF_FFFF) | 1 };
        let (table, tag) = if m >= 100_000 {
            (&GAMEPLAY_MISSED_SAMPLES, "mods: VirtualQuery gameplay slow-miss sample")
        } else {
            (&MISSED_SAMPLES, "mods: VirtualQuery slow-miss sample")
        };
        for slot in table {
            let cur = slot.load(Relaxed);
            if cur == sample_key {
                return;
            }
            if cur == 0
                && slot
                    .compare_exchange(
                        0,
                        sample_key,
                        std::sync::atomic::Ordering::AcqRel,
                        Relaxed,
                    )
                    .is_ok()
            {
                tracing::info!(
                    at = format_args!("{at:#x}"),
                    alloc_base = format_args!("{alloc_base:#x}"),
                    region_kb = mbi.region_size >> 10,
                    state = format_args!("{:#x}", mbi.state),
                    protect = format_args!("{:#x}", mbi.protect),
                    mem_type = format_args!("{:#x}", mbi.kind),
                    "{tag}"
                );
                return;
            }
        }
    }

    unsafe extern "system" fn fast_virtual_query(
        addr: *const c_void,
        out: *mut MemoryBasicInformation,
        len: usize,
    ) -> usize {
        let at = addr as usize;
        if !out.is_null() && len >= size_of::<MemoryBasicInformation>() {
            // 0. Kernel/non-canonical VA or NULL guard zone (exact Win32 x64 behavior, zero syscall).
            if at >= MAX_USER_VA {
                note_fast_hit();
                return 0;
            }
            let page = at & PAGE_MASK;
            if at < 0x1_0000 {
                // SAFETY: caller passed writable `out` of at least 48 bytes.
                unsafe {
                    out.write(MemoryBasicInformation {
                        base_address: page as *mut c_void,
                        allocation_base: std::ptr::null_mut(),
                        allocation_protect: 0,
                        partition_id: 0,
                        _pad: 0,
                        region_size: 0x1_0000 - page,
                        state: MEM_FREE,
                        protect: PAGE_NOACCESS,
                        kind: 0,
                        _pad2: 0,
                    });
                }
                note_fast_hit();
                return size_of::<MemoryBasicInformation>();
            }
            // 1. Hurricane-managed committed pools: 64 KiB streamed world bitmap +
            //    shared 16 MiB heap + permanent pieces & frame arenas.
            if let Some((alloc_base, start, size)) = crate::system::memory::query_committed(at) {
                let end = start.saturating_add(size);
                if page >= start && page < end {
                    // SAFETY: caller passed writable `out` of at least 48 bytes.
                    unsafe {
                        out.write(MemoryBasicInformation {
                            base_address: page as *mut c_void,
                            allocation_base: alloc_base as *mut c_void,
                            allocation_protect: PAGE_READWRITE,
                            partition_id: 0,
                            _pad: 0,
                            region_size: end - page,
                            state: MEM_COMMIT,
                            protect: PAGE_READWRITE,
                            kind: MEM_PRIVATE,
                            _pad2: 0,
                        });
                    }
                    note_fast_hit();
                    return size_of::<MemoryBasicInformation>();
                }
            }
            // 2. Snapshotted title PE image spans (globals, vtables, code).
            if let Some((img_base, img_end, spans)) = TITLE_IMAGE_RANGE.get()
                && at >= *img_base
                && at < *img_end
            {
                let idx = spans.partition_point(|s| s.end <= at);
                if let Some(span) = spans.get(idx)
                    && at >= span.start
                    && page >= span.start
                    && page < span.end
                {
                    // SAFETY: caller passed writable `out` of at least 48 bytes.
                    unsafe {
                        out.write(MemoryBasicInformation {
                            base_address: page as *mut c_void,
                            allocation_base: span.allocation_base as *mut c_void,
                            allocation_protect: span.allocation_protect,
                            partition_id: 0,
                            _pad: 0,
                            region_size: span.end - page,
                            state: span.state,
                            protect: span.protect,
                            kind: span.kind,
                            _pad2: 0,
                        });
                    }
                    note_fast_hit();
                    return size_of::<MemoryBasicInformation>();
                }
            }
            // 3. Direct-mapped lock-free cache of committed MEM_IMAGE regions and immutable private RX hook pages.
            let slot = &IMAGE_CACHE[(at >> 16) & (IMAGE_CACHE_SLOTS - 1)];
            if let Some((end, alloc_base, alloc_prot, prot, kind)) = slot.lookup(at)
                && page < end
            {
                // SAFETY: caller passed writable `out` of at least 48 bytes.
                unsafe {
                    out.write(MemoryBasicInformation {
                        base_address: page as *mut c_void,
                        allocation_base: alloc_base as *mut c_void,
                        allocation_protect: alloc_prot,
                        partition_id: 0,
                        _pad: 0,
                        region_size: end - page,
                        state: MEM_COMMIT,
                        protect: prot,
                        kind,
                        _pad2: 0,
                    });
                }
                note_fast_hit();
                return size_of::<MemoryBasicInformation>();
            }
        }
        // SAFETY: forward directly to kernel32!VirtualQuery.
        let ret = unsafe { kernel32_virtual_query(addr, out.cast(), len) };
        note_slow_miss(at, out, ret);
        ret
    }

    pub(super) fn patch_module_iat(module: *mut c_void, name: &str) {
        if module.is_null() || !enabled() {
            return;
        }
        let base = module as usize;
        // SAFETY: `module` is a live loaded PE64 HMODULE.
        unsafe {
            if *(base as *const u16) != 0x5A4D {
                return;
            }
            let e_lfanew = *((base + 0x3C) as *const u32) as usize;
            let nt = base + e_lfanew;
            if *(nt as *const u32) != 0x0000_4550 {
                return;
            }
            let opt = nt + 24;
            if *(opt as *const u16) != 0x020B {
                return;
            }
            let size_of_image = *((opt + 56) as *const u32) as usize;
            let num_rvas = *((opt + 108) as *const u32) as usize;
            if num_rvas <= 1 {
                return;
            }
            let imp_rva = *((opt + 120) as *const u32) as usize;
            if imp_rva == 0 || imp_rva + 20 > size_of_image {
                return;
            }
            let mut patched = 0usize;
            let mut desc = base + imp_rva;
            let end_limit = base + size_of_image;
            while desc + 20 <= end_limit {
                let orig_first_thunk = *(desc as *const u32) as usize;
                let name_rva = *((desc + 12) as *const u32) as usize;
                let first_thunk = *((desc + 16) as *const u32) as usize;
                if orig_first_thunk == 0 && name_rva == 0 && first_thunk == 0 {
                    break;
                }
                desc += 20;
                if orig_first_thunk == 0 || first_thunk == 0 {
                    continue;
                }
                let mut oft = base + orig_first_thunk;
                let mut ft = base + first_thunk;
                while oft + 8 <= end_limit && ft + 8 <= end_limit {
                    let thunk = *(oft as *const u64);
                    if thunk == 0 {
                        break;
                    }
                    if (thunk & (1u64 << 63)) == 0 {
                        let hint_rva = thunk as usize;
                        if hint_rva + 2 < size_of_image {
                            let fn_name_ptr = (base + hint_rva + 2) as *const std::ffi::c_char;
                            if CStr::from_ptr(fn_name_ptr).to_bytes() == b"VirtualQuery" {
                                let slot = ft as *mut usize;
                                let mut old_prot = 0u32;
                                if kernel32_virtual_protect(
                                    slot.cast(),
                                    size_of::<usize>(),
                                    PAGE_READWRITE,
                                    &mut old_prot,
                                ) != 0
                                {
                                    slot.write(fast_virtual_query as *const () as usize);
                                    let _ = kernel32_virtual_protect(
                                        slot.cast(),
                                        size_of::<usize>(),
                                        old_prot,
                                        &mut old_prot,
                                    );
                                    patched += 1;
                                }
                            }
                        }
                    }
                    oft += 8;
                    ft += 8;
                }
            }
            if patched > 0 {
                tracing::info!(
                    mod_name = name,
                    slots = patched,
                    "mods: patched VirtualQuery IAT -> lock-free cache"
                );
            }
        }
    }
}

/// Registers the mapped title image spans for the mod `VirtualQuery` cache.
pub fn register_title_image(base: usize, size: usize) {
    #[cfg(windows)]
    vq_cache::register_title_image(base, size);
    #[cfg(not(windows))]
    let _ = (base, size);
}

/// Patches the `VirtualQuery` IAT of an already-loaded module by filename (e.g. `vise_core.dll`).
pub fn patch_loaded_module(dll_name: &str) {
    #[cfg(windows)]
    {
        let wide: Vec<u16> = dll_name.encode_utf16().chain([0]).collect();
        // SAFETY: NUL-terminated UTF-16 DLL name; GetModuleHandleW takes no reference.
        let handle = unsafe {
            windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(wide.as_ptr())
        };
        if !handle.is_null() {
            vq_cache::patch_module_iat(handle.cast(), dll_name);
        }
    }
    #[cfg(not(windows))]
    let _ = dll_name;
}

/// Relaxes `vise_core.dll`'s exact `SizeOfImage == profile.pe_image_size` (`0x0B06D000`) gate
/// in memory to `SizeOfImage >= profile.pe_image_size` (`jne` -> `jb`) while keeping its COFF
/// timestamp and `script_tick` prologue checks intact. Prevents VISE from spinning millions of
/// `VirtualQuery` scans per session when running on the extended Hurricane Native DX12 PE image
/// (`.pcdata`/`.pctext` appended), and allows VISE plugins to attach cleanly on the first pass.
pub fn patch_vise_image_size_gate(live_size_of_image: u32) -> bool {
    #[cfg(windows)]
    {
        use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
        const ORIG_SIZE: u32 = 0x0B06_D000;
        static PATCHED: AtomicBool = AtomicBool::new(false);
        if live_size_of_image <= ORIG_SIZE || PATCHED.load(Relaxed) {
            return true;
        }
        let wide: Vec<u16> = "vise_core.dll".encode_utf16().chain([0]).collect();
        // SAFETY: NUL-terminated UTF-16 module name; GetModuleHandleW takes no ref.
        let handle = unsafe {
            windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(wide.as_ptr())
        };
        if handle.is_null() {
            return false;
        }
        let base = handle as usize;
        // SAFETY: `base` is a live loaded PE64 module in this process.
        let Some(img_size) = (unsafe {
            if (base as *const u16).read_unaligned() != 0x5A4D {
                None
            } else {
                let pe_off = ((base + 0x3C) as *const u32).read_unaligned() as usize;
                if pe_off == 0 || pe_off > 0x1000 || ((base + pe_off) as *const u32).read_unaligned() != 0x0000_4550 {
                    None
                } else {
                    let sz = ((base + pe_off + 24 + 56) as *const u32).read_unaligned() as usize;
                    (sz >= 0x1000).then_some(sz)
                }
            }
        }) else {
            return false;
        };
        // Limit scan to the code section (`.text` in vise_core.dll ends well within 4 MiB).
        let scan_len = img_size.min(0x40_0000);
        // 1. Virtual-memory scanner check:
        //    `mov eax, [r14+0x80]; cmp [rsp+0x24], eax; jne +0x21; mov eax, [r14+0x84]; cmp [rsp+0x28], eax`
        //    Patch opcode `0x75` (`jne`) -> `0x72` (`jb`, reject only if parsed SizeOfImage < profile).
        const NEEDLE_SCAN: [u8; 24] = [
            0x41, 0x8B, 0x86, 0x80, 0x00, 0x00, 0x00,
            0x39, 0x44, 0x24, 0x24,
            0x75, 0x21,
            0x41, 0x8B, 0x86, 0x84, 0x00, 0x00, 0x00,
            0x39, 0x44, 0x24, 0x28,
        ];
        // 2. Direct base+size validator check:
        //    `mov eax, [r9+0x80]; cmp r8, rax; jne rel32`
        //    Patch second opcode byte `0x85` (`jne`) -> `0x82` (`jb`).
        const NEEDLE_DIRECT: [u8; 12] = [
            0x41, 0x8B, 0x81, 0x80, 0x00, 0x00, 0x00,
            0x4C, 0x3B, 0xC0,
            0x0F, 0x85,
        ];
        // SAFETY: `base..base + scan_len` lies inside the mapped `vise_core.dll` image.
        let slice = unsafe { std::slice::from_raw_parts(base as *const u8, scan_len) };
        let scan_pos = slice.windows(NEEDLE_SCAN.len()).position(|w| w == NEEDLE_SCAN);
        let direct_pos = slice.windows(NEEDLE_DIRECT.len()).position(|w| w == NEEDLE_DIRECT);
        let patch_byte = |rva: usize, new_byte: u8| -> bool {
            let addr = (base + rva) as *mut u8;
            let mut old_prot: u32 = 0;
            // SAFETY: single-byte atomic opcode replacement (`Jcc rel8`/`Jcc rel32` same length)
            // inside `vise_core.dll`'s mapped `.text` section.
            unsafe {
                use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
                use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect};
                use windows_sys::Win32::System::Threading::GetCurrentProcess;
                if VirtualProtect(addr.cast(), 1, PAGE_EXECUTE_READWRITE, &mut old_prot) == 0 {
                    return false;
                }
                addr.write_volatile(new_byte);
                let mut _tmp = 0u32;
                let _ = VirtualProtect(addr.cast(), 1, old_prot, &mut _tmp);
                let _ = FlushInstructionCache(GetCurrentProcess(), addr.cast(), 1);
            }
            true
        };
        let mut ok_scan = false;
        let mut ok_direct = false;
        if let Some(pos) = scan_pos {
            ok_scan = patch_byte(pos + 11, 0x72);
        }
        if let Some(pos) = direct_pos {
            ok_direct = patch_byte(pos + 11, 0x82);
        }
        if ok_scan || ok_direct {
            PATCHED.store(true, Relaxed);
            tracing::info!(
                scan_rva = scan_pos.map(|p| format!("{p:#x}")).unwrap_or_else(|| "none".into()),
                direct_rva = direct_pos.map(|p| format!("{p:#x}")).unwrap_or_else(|| "none".into()),
                live_size = format_args!("{live_size_of_image:#x}"),
                "mods: aligned vise_core.dll SizeOfImage gate for Hurricane Native DX12 executable"
            );
            true
        } else {
            // Newer vise_core.dll builds already emit unsigned `<` (`jb`, 0x72 / 0x0F 0x82) checks
            // against 0x0B06D000 instead of exact `==` (`jne`), accepting extended images natively.
            let size_le = ORIG_SIZE.to_le_bytes();
            let already_relaxed = slice.windows(6).any(|w| {
                w[..4] == size_le && (w[4] == 0x72 || (w[4] == 0x0F && w[5] == 0x82))
            });
            if already_relaxed {
                PATCHED.store(true, Relaxed);
                tracing::info!(
                    live_size = format_args!("{live_size_of_image:#x}"),
                    "mods: vise_core.dll already accepts extended SizeOfImage natively"
                );
                true
            } else {
                tracing::warn!(
                    live_size = format_args!("{live_size_of_image:#x}"),
                    "mods: vise_core.dll loaded but SizeOfImage gate signatures were not found"
                );
                false
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = live_size_of_image;
        true
    }
}

/// What happened to one mod file in [`load_folders`].
#[derive(Debug, PartialEq, Eq)]
enum ModEvent {
    /// Loaded.
    Loaded(PathBuf),
    /// `LoadLibraryW` failed with this Windows error.
    Failed(PathBuf, u32),
    /// An `.asi` beside a plugin host that loaded: the host loads it. Loaded
    /// here as well, it would run twice, or fail with error 126 when it sorts
    /// before the host DLL it imports.
    LeftToHost { asi: PathBuf, host: PathBuf },
}

#[cfg(windows)]
type DirectModInitFn = unsafe extern "C" fn(usize, u32);

#[cfg(windows)]
static PENDING_DIRECT_INITS: std::sync::Mutex<Vec<(String, DirectModInitFn)>> = std::sync::Mutex::new(Vec::new());

/// Records any loaded mod exporting `bbc_mod_init(base, tls_index)` so runners that map the
/// title as the primary executable (without `LoadLibraryExW`) still invoke its entry point once
/// before the title starts executing.
#[cfg(windows)]
fn register_direct_init(handle: *mut std::ffi::c_void, name: &str) {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetProcAddress(module: *mut std::ffi::c_void, name: *const u8) -> *const std::ffi::c_void;
    }
    // SAFETY: `handle` is a live module loaded by `LoadLibraryW`; symbol name is NUL-terminated ASCII.
    let proc = unsafe { GetProcAddress(handle, b"bbc_mod_init\0".as_ptr()) };
    if proc.is_null() {
        return;
    }
    // SAFETY: exact exported C ABI `extern "C" fn(base: usize, tls_index: u32)`.
    let init_fn: DirectModInitFn = unsafe { std::mem::transmute(proc) };
    let mut list = PENDING_DIRECT_INITS.lock().unwrap_or_else(|e| e.into_inner());
    list.push((name.to_owned(), init_fn));
}

/// Runs any deferred `bbc_mod_init(base, tls_index)` exports captured during [`load_mods`].
/// Must be called on the title main thread before the title executes its first instruction.
pub fn run_deferred_inits(base: usize, tls_index: u32) {
    #[cfg(windows)]
    {
        if base == 0 {
            return;
        }
        let inits = std::mem::take(&mut *PENDING_DIRECT_INITS.lock().unwrap_or_else(|e| e.into_inner()));
        for (name, init_fn) in inits {
            tracing::info!(mod_name = %name, base = format_args!("{base:#x}"), tls_index, "mods: running direct init export");
            // SAFETY: title image is mapped at `base` with `tls_index`; single-threaded pre-entry.
            unsafe { init_fn(base, tls_index) };
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (base, tls_index);
    }
}

#[cfg(windows)]
fn load_library(path: &Path) -> Result<(), u32> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryW(name: *const u16) -> *mut std::ffi::c_void;
        fn GetLastError() -> u32;
    }
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    // SAFETY: a NUL-terminated UTF-16 path; the module stays loaded for the process.
    let handle = unsafe { LoadLibraryW(wide.as_ptr()) };
    if handle.is_null() {
        // SAFETY: plain query of this thread's last error.
        Err(unsafe { GetLastError() })
    } else {
        let name = path.file_name().map(|n| n.to_string_lossy()).unwrap_or_default();
        vq_cache::patch_module_iat(handle, &name);
        register_direct_init(handle, &name);
        Ok(())
    }
}

#[cfg(not(windows))]
fn load_library(_path: &Path) -> Result<(), u32> {
    Err(0)
}

fn has_ext(path: &Path, ext: &str) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case(ext))
}

fn file_stem(path: &Path) -> String {
    path.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

fn file_name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Mods loaded by [`load_mods`], for [`blamed`] if a later startup hook hits modified bytes.
static LOADED_MODS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

#[cfg(windows)]
fn module_loaded(name: &str) -> bool {
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
    // SAFETY: NUL-terminated UTF-16 module name; read-only query without ref-count change.
    unsafe { !GetModuleHandleW(wide.as_ptr()).is_null() }
}

#[cfg(not(windows))]
fn module_loaded(_name: &str) -> bool {
    false
}

/// What [`larp_loader::DetourError::OtherCode`] says: somebody patched that site before us.
const CHANGED_BEFORE: &str = "is not the code the hook was written for";

/// The `.dll` and `.asi` files of `dir` that are in this process (`there`) and that our own
/// loader did not bring: VISE, where it lies beside this program, loads what is in `bin\plugins`
/// by itself even when our mod loader is off. Skips VISE's own bundled plugins (`vise*`).
fn others_plugins(dir: &Path, ours: &[String], there: impl Fn(&str) -> bool) -> Vec<String> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => return Vec::new(),
    };
    let mut names: Vec<String> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && (has_ext(p, "dll") || has_ext(p, "asi")))
        .map(|p| file_name(&p))
        .collect();
    names.retain(|name| {
        !name.to_ascii_lowercase().starts_with("vise")
            && !ours.iter().any(|mine| mine.eq_ignore_ascii_case(name))
            && there(name)
    });
    names.sort_unstable();
    names
}

/// With such a plugin no start works until it is out of there, so the player sees it first.
fn with_plugins(why: String, plugins: &[String]) -> String {
    if plugins.is_empty() || !why.contains(CHANGED_BEFORE) {
        return why;
    }
    format!(
        "what lies in bin\\plugins ({}) has probably changed the game's code first. Disable it in the launcher's Mods page or move it out of there, and \
         start again. An .asi that does not need VISE belongs in the mods folder beside Hurricane.exe. What failed: {why}",
        plugins.join(", ")
    )
}

/// Annotates a startup error with any VISE plugin or loaded mod that may have patched code first.
pub fn blamed(why: String) -> String {
    let ours = LOADED_MODS.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let plugins = std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.join("plugins")))
        .map_or_else(Vec::new, |dir| others_plugins(&dir, &ours, module_loaded));
    let why = if !ours.is_empty() && why.contains(CHANGED_BEFORE) {
        format!("{why}. Loaded before failure (mods: {})", ours.join(", "))
    } else {
        why
    };
    with_plugins(why, &plugins)
}

/// Loads the mods of `folders` (each one's `.dll` and `.asi` files, the
/// folders in search order) with `load`, by file name within a folder, a file
/// name already seen in an earlier folder skipped, and tells `event` what
/// happened to each. In a folder with a plugin host, the `.asi` files wait
/// for the host's result: left to the host once it has loaded, else loaded
/// after it, as without a host.
fn load_folders(folders: Vec<Vec<PathBuf>>, mut load: impl FnMut(&Path) -> Result<(), u32>, mut event: impl FnMut(ModEvent)) {
    let lower = |p: &Path| p.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase());
    let mut seen: HashSet<String> = HashSet::new();
    let mut load_one = |path: PathBuf, event: &mut dyn FnMut(ModEvent)| -> bool {
        match load(&path) {
            Ok(()) => {
                event(ModEvent::Loaded(path));
                true
            }
            Err(code) => {
                event(ModEvent::Failed(path, code));
                false
            }
        }
    };
    for mut files in folders {
        files.sort();
        let host = files
            .iter()
            .find(|p| lower(p).is_some_and(|n| ASI_HOSTS.contains(&n.as_str()) && !seen.contains(&n)))
            .cloned();
        let mut waiting: Vec<PathBuf> = Vec::new();
        let mut host_loaded = false;
        for path in files {
            let Some(name) = lower(&path) else { continue };
            if !seen.insert(name) {
                continue;
            }
            if host.is_some() && has_ext(&path, "asi") {
                waiting.push(path);
            } else if host.as_ref() == Some(&path) {
                host_loaded = load_one(path, &mut event);
            } else {
                load_one(path, &mut event);
            }
        }
        for asi in waiting {
            match &host {
                Some(host) if host_loaded => event(ModEvent::LeftToHost { asi, host: host.clone() }),
                _ => {
                    load_one(asi, &mut event);
                }
            }
        }
    }
}

/// The folders mods are read from, in order: `LARP_MODS_DIR` when set, then
/// `mods` beside the executable.
fn mod_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(dir) = std::env::var_os("LARP_MODS_DIR").filter(|v| !v.is_empty()) {
        dirs.push(PathBuf::from(dir));
    }
    if let Some(dir) = std::env::current_exe().ok().and_then(|exe| exe.parent().map(|d| d.join("mods"))) {
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    dirs
}

const ERROR_MOD_NOT_FOUND: u32 = 126;

fn dependency_found(name: &str) -> bool {
    use windows_sys::Win32::Storage::FileSystem::SearchPathW;
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    let lower = name.to_ascii_lowercase();
    if lower.starts_with("api-ms-") || lower.starts_with("ext-ms-") {
        return true;
    }
    let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
    // SAFETY: NUL-terminated UTF-16 name; zero-length buffer queries existence only.
    unsafe {
        !GetModuleHandleW(wide.as_ptr()).is_null()
            || SearchPathW(std::ptr::null(), wide.as_ptr(), std::ptr::null(), 0, std::ptr::null_mut(), std::ptr::null_mut()) != 0
    }
}

fn missing_imports(data: &[u8], found: impl Fn(&str) -> bool) -> Option<Vec<String>> {
    let mut missing: Vec<String> = Vec::new();
    for needed in larp_pe::ImageInfo::parse(data).ok()?.imports {
        if !found(&needed.dll) && !missing.iter().any(|m| m.eq_ignore_ascii_case(&needed.dll)) {
            missing.push(needed.dll);
        }
    }
    Some(missing)
}

fn explain_missing_mod_deps(missing: Option<Vec<String>>) -> String {
    match missing {
        None => "the file is damaged, or is not a 64-bit DLL".into(),
        Some(names) if names.is_empty() => "all direct imports are present, but a transitive dependency is missing".into(),
        Some(names) => format!("missing required DLL(s): {}", names.join(", ")),
    }
}

/// Loads the `.dll` and `.asi` mods ([`mod_dirs`], [`load_folders`]), unless
/// `LARP_NO_MODS=1`.
pub fn load_mods() {
    if std::env::var("LARP_ULTRAWIDE").is_ok_and(|v| v.trim() == "1") {
        tracing::warn!("mods: pictures wider than 16:9 (LARP_ULTRAWIDE=1) are not there yet in this program");
    }
    if std::env::var("LARP_NO_MODS").is_ok_and(|v| v.trim() == "1") {
        tracing::info!("mods: off (LARP_NO_MODS=1)");
        return;
    }
    let folders: Vec<Vec<PathBuf>> = mod_dirs()
        .iter()
        .filter_map(|dir| std::fs::read_dir(dir).ok())
        .map(|entries| {
            entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_file() && (has_ext(p, "dll") || has_ext(p, "asi")))
                .collect()
        })
        .collect();
    load_folders(folders, load_library, |event| match event {
        ModEvent::Loaded(dll) => {
            let name = file_stem(&dll);
            LOADED_MODS.lock().unwrap_or_else(|e| e.into_inner()).push(file_name(&dll));
            tracing::info!(mod_name = %name, path = %dll.display(), "mod loaded");
        }
        ModEvent::Failed(dll, code @ ERROR_MOD_NOT_FOUND) if dll.is_file() => {
            let name = file_stem(&dll);
            let why = explain_missing_mod_deps(std::fs::read(&dll).ok().and_then(|data| missing_imports(&data, dependency_found)));
            tracing::warn!(mod_name = %name, path = %dll.display(), error = code, "mod failed to load: {why}");
        }
        ModEvent::Failed(dll, code) => {
            let name = file_stem(&dll);
            tracing::warn!(mod_name = %name, path = %dll.display(), error = code, "mod failed to load");
        }
        ModEvent::LeftToHost { asi, host } => {
            let name = file_stem(&asi);
            tracing::info!(mod_name = %name, path = %asi.display(), host = %host.display(), "mod left to its plugin host");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::{ModEvent, load_folders};
    use std::path::PathBuf;

    fn run(folders: Vec<Vec<&str>>, fail: &[&str]) -> Vec<ModEvent> {
        let folders = folders.into_iter().map(|f| f.into_iter().map(PathBuf::from).collect()).collect();
        let mut events = Vec::new();
        load_folders(
            folders,
            |p| if fail.iter().any(|f| p.ends_with(f)) { Err(126) } else { Ok(()) },
            |e| events.push(e),
        );
        events
    }

    #[test]
    fn loads_dlls_and_asis_and_skips_duplicate_names() {
        let events = run(vec![vec!["a/menu.dll", "a/trainer.asi"], vec!["b/MENU.dll", "b/other.dll"]], &[]);
        assert_eq!(
            events,
            vec![
                ModEvent::Loaded("a/menu.dll".into()),
                ModEvent::Loaded("a/trainer.asi".into()),
                ModEvent::Loaded("b/other.dll".into()),
            ]
        );
    }

    #[test]
    fn asis_beside_vicehook_are_left_to_it_unless_it_fails() {
        let events = run(vec![vec!["m/x.asi", "m/ViceHook.dll"]], &[]);
        assert_eq!(
            events,
            vec![
                ModEvent::Loaded("m/ViceHook.dll".into()),
                ModEvent::LeftToHost { asi: "m/x.asi".into(), host: "m/ViceHook.dll".into() },
            ]
        );
        let events = run(vec![vec!["m/x.asi", "m/ViceHook.dll"]], &["ViceHook.dll"]);
        assert_eq!(
            events,
            vec![ModEvent::Failed("m/ViceHook.dll".into(), 126), ModEvent::Loaded("m/x.asi".into())]
        );
    }

    #[test]
    fn a_plugin_that_changed_the_code_first_is_named_first() {
        let folder = std::env::temp_dir().join(format!("hurricane-others-plugins-{}", std::process::id()));
        std::fs::create_dir_all(folder.join("sub")).unwrap();
        for name in ["zebra.asi", "Alpha.asi", "VISE-luau.asi", "both.asi", "idle.asi", "Alpha.ini"] {
            std::fs::write(folder.join(name), "").unwrap();
        }
        // Not what comes with VISE, what our own loader brought, or what nobody loaded.
        let plugins = super::others_plugins(&folder, &["BOTH.asi".into()], |name| name != "idle.asi");
        std::fs::remove_dir_all(&folder).unwrap();
        assert_eq!(plugins, ["Alpha.asi", "zebra.asi"]);
        assert!(super::others_plugins(&folder, &[], |_| true).is_empty(), "there is no such folder");

        let other = format!("the game's files, paths at +11348f0: {}", larp_loader::DetourError::OtherCode(0x1_4113_48F0));
        let said = super::with_plugins(other.clone(), &plugins);
        assert!(said.starts_with("what lies in bin\\plugins (Alpha.asi, zebra.asi) has probably changed the game's code first."), "{said}");
        assert!(said.ends_with(&format!("What failed: {other}")), "{said}");
        // Without one of them, and for whatever else keeps the game from starting, all is as it was.
        assert_eq!(super::with_plugins(other.clone(), &[]), other);
        assert_eq!(super::with_plugins("there is no render.pack".into(), &plugins), "there is no render.pack");
    }
}

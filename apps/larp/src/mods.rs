//! Native mods: every `.dll` and `.asi` in the `mods` folder beside
//! `upstream.exe` (and in `LARP_MODS_DIR`, when set) is loaded before the title
//! starts. Ported from upstream's `apps/larp/src/mods.rs` (the `mods\`
//! loader; its MFG Unlocker, `winmm.dll` and host-name parts are not part of
//! this port). `LARP_NO_MODS=1` turns it off, and `LARP_MODS_DIR_ONLY=1`
//! restricts loading to `LARP_MODS_DIR` alone (skipping `mods\` beside the
//! executable).
//!
//! With Auto, `LARP_ULTRAWIDE=1` enables VI-Ultrawide by outcome
//! (github.com/outcome/VI-Ultrawide) with options from `ultrawide\uw-options.ini`.
//! Explicit sizes always bypass the ini and use patches only for unlisted sizes.
//!
//! The `.asi` files beside a plugin host ([`ASI_HOSTS`], ViceHook) are left
//! to that host, which loads them itself once it has loaded; if it fails to
//! load, they are loaded here as without it.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// Plugin hosts that load the `.asi` files beside them themselves.
const ASI_HOSTS: &[&str] = &["vicehook.dll"];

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
mod vq_cache {
    use std::ffi::{CStr, c_void};
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    const MEM_COMMIT: u32 = 0x1000;
    const MEM_PRIVATE: u32 = 0x2_0000;
    const PAGE_READWRITE: u32 = 0x04;
    const PAGE_MASK: usize = !0xFFF;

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

    static TITLE_IMAGE_RANGE: OnceLock<(usize, usize, Vec<ImageSpan>)> = OnceLock::new();
    static FAST_HITS: AtomicU64 = AtomicU64::new(0);
    static SLOW_MISSES: AtomicU64 = AtomicU64::new(0);
    static MISSED_SAMPLES: [std::sync::atomic::AtomicUsize; 8] =
        [const { std::sync::atomic::AtomicUsize::new(0) }; 8];

    #[link(name = "kernel32")]
    unsafe extern "system" {
        #[link_name = "VirtualQuery"]
        fn kernel32_virtual_query(addr: *const c_void, out: *mut c_void, len: usize) -> usize;
        #[link_name = "VirtualProtect"]
        fn kernel32_virtual_protect(addr: *const c_void, size: usize, new_protect: u32, old_protect: *mut u32) -> i32;
    }

    pub(super) fn enabled() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| {
            let on = !std::env::var("LARP_MOD_VQ_CACHE").is_ok_and(|v| {
                matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no")
            });
            tracing::info!(
                enabled = on,
                "mods: lock-free VirtualQuery fast path initialized (LARP_MOD_VQ_CACHE=0 disables)"
            );
            on
        })
    }

    /// Snapshots the committed OS memory regions of the loaded title PE image
    /// once (right before title execution starts) so mod `VirtualQuery` probes
    /// against title globals/vtables/code stay 100% lock-free and exact.
    pub(super) fn register_title_image(base: usize, size: usize) {
        if base == 0 || size == 0 || !enabled() {
            return;
        }
        let _ = TITLE_IMAGE_RANGE.get_or_init(|| {
            let end = base.saturating_add(size);
            let mut spans = Vec::new();
            let mut cur = base;
            while cur < end {
                let mut mbi = std::mem::MaybeUninit::<MemoryBasicInformation>::zeroed();
                // SAFETY: valid writable `MemoryBasicInformation` buffer.
                let wrote = unsafe {
                    kernel32_virtual_query(cur as *const c_void, mbi.as_mut_ptr().cast(), size_of::<MemoryBasicInformation>())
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
        if alloc_base == 0 {
            return;
        }
        for slot in &MISSED_SAMPLES {
            let cur = slot.load(Relaxed);
            if cur == alloc_base {
                return;
            }
            if cur == 0
                && slot
                    .compare_exchange(
                        0,
                        alloc_base,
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
                    "mods: VirtualQuery slow-miss sample"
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
        if !out.is_null() && len >= size_of::<MemoryBasicInformation>() && at >= 0x1_0000 {
            let page = at & PAGE_MASK;
            // 1. Permanent committed title heaps (memtypes 0, 4, 5; excludes wcdemand).
            if let Some((base, size)) = larp_gpu::committed_heap_span(at) {
                let end = base.saturating_add(size);
                if page >= base && page < end {
                    // SAFETY: caller passed writable `out` of at least 48 bytes.
                    unsafe {
                        out.write(MemoryBasicInformation {
                            base_address: page as *mut c_void,
                            allocation_base: base as *mut c_void,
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
        }
        // SAFETY: forward directly to kernel32!VirtualQuery.
        let ret = unsafe { kernel32_virtual_query(addr, out.cast(), len) };
        note_slow_miss(at, out, ret);
        ret
    }

    /// Walks a loaded 64-bit PE module's Import Address Table and redirects any
    /// `VirtualQuery` import slot to [`fast_virtual_query`].
    pub(super) fn patch_module_iat(module: *mut c_void, name: &str) {
        if module.is_null() || !enabled() {
            return;
        }
        let base = module as usize;
        // SAFETY: `module` is a live HMODULE returned by `LoadLibraryW`.
        unsafe {
            if *(base as *const u16) != 0x5A4D {
                return; // not MZ
            }
            let e_lfanew = *((base + 0x3C) as *const u32) as usize;
            let nt = base + e_lfanew;
            if *(nt as *const u32) != 0x0000_4550 {
                return; // not PE\0\0
            }
            let opt = nt + 24;
            if *(opt as *const u16) != 0x020B {
                return; // not PE32+ (x64)
            }
            let size_of_image = *((opt + 56) as *const u32) as usize;
            let num_rvas = *((opt + 108) as *const u32) as usize;
            if num_rvas <= 1 {
                return;
            }
            // DataDirectory[1] = IMAGE_DIRECTORY_ENTRY_IMPORT (at opt + 112 + 8).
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
                    // Skip ordinal imports (bit 63 set).
                    if (thunk & (1u64 << 63)) == 0 {
                        let hint_rva = thunk as usize;
                        if hint_rva + 2 < size_of_image {
                            let fn_name_ptr = (base + hint_rva + 2) as *const std::ffi::c_char;
                            if CStr::from_ptr(fn_name_ptr).to_bytes() == b"VirtualQuery" {
                                let slot = ft as *mut usize;
                                let mut old_prot = 0u32;
                                if kernel32_virtual_protect(slot.cast(), size_of::<usize>(), PAGE_READWRITE, &mut old_prot) != 0 {
                                    slot.write(fast_virtual_query as *const () as usize);
                                    let _ = kernel32_virtual_protect(slot.cast(), size_of::<usize>(), old_prot, &mut old_prot);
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

fn mod_dirs() -> Vec<PathBuf> {
    mod_dirs_from(
        std::env::var_os("LARP_MODS_DIR").map(PathBuf::from),
        std::env::var("LARP_MODS_DIR_ONLY").is_ok_and(|v| v.trim() == "1"),
        std::env::current_exe().ok().and_then(|exe| exe.parent().map(|d| d.join("mods"))),
    )
}

/// Search the configured folder first. Exclusive mode needs a nonempty
/// override, otherwise keep loading mods beside the executable.
fn mod_dirs_from(env_dir: Option<PathBuf>, only: bool, exe_mods: Option<PathBuf>) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(dir) = env_dir.filter(|dir| !dir.as_os_str().is_empty()) {
        dirs.push(dir);
        if only {
            return dirs;
        }
    }
    if let Some(dir) = exe_mods {
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    dirs
}

/// Pending resolution patches. The title can still report a listed size
/// when the mod renders to a different output and UI target.
#[derive(Clone, Copy)]
pub struct UltrawideTarget {
    pub output: (u32, u32),
    pub ui: (u32, u32),
    pub hosted: bool,
}

static ULTRAWIDE_TARGET: std::sync::OnceLock<UltrawideTarget> = std::sync::OnceLock::new();

pub fn ultrawide_target() -> Option<UltrawideTarget> {
    ULTRAWIDE_TARGET.get().copied()
}

#[derive(Debug, PartialEq, Eq)]
enum ResolutionPath {
    Title,
    Hosted((u32, u32)),
    Ini,
}

fn resolution_path(requested: Option<(u32, u32)>, toggled: bool) -> ResolutionPath {
    match requested {
        Some((w, h)) if larp_game::settings::title_lists(w, h) => {
            if toggled {
                tracing::info!("explicit {w}x{h}: Ultrawide toggle ignored");
            }
            ResolutionPath::Title
        }
        Some(size) => ResolutionPath::Hosted(size),
        None if toggled => ResolutionPath::Ini,
        None => ResolutionPath::Title,
    }
}

/// Start only the patches needed by the selected output. Hosted sizes leave
/// heap, page pool and back-buffer sizing to the runtime.
pub fn start_ultrawide(game_dir: Option<&Path>) {
    let toggled = std::env::var("LARP_ULTRAWIDE").is_ok_and(|v| v.trim() == "1");
    let custom = match resolution_path(requested_resolution(game_dir), toggled) {
        ResolutionPath::Title => return,
        ResolutionPath::Hosted(size) => Some(size),
        ResolutionPath::Ini => None,
    };
    let Some(dir) = std::env::current_exe().ok().and_then(|exe| exe.parent().map(|d| d.join("ultrawide"))) else {
        return;
    };
    let started = larp_ultrawide::start_at(dir, game_dir.map(Path::to_path_buf), custom);
    if started.patching
        && let Some(output) = started.res
    {
        let _ = ULTRAWIDE_TARGET.set(UltrawideTarget {
            output,
            ui: started.ui.unwrap_or(output),
            hosted: started.hosted,
        });
        larp_hle::settings::any_size_patches(larp_ultrawide::settle);
    }
    let res = started.res.map_or("the title's own".to_string(), |(w, h)| format!("{w}x{h}"));
    tracing::info!(res = %res, patching = started.patching, toggled, hosted = started.hosted, "ultrawide on");
    match custom {
        Some(_) => eprintln!(
            "Resolution {res} requests the built-in VI-Ultrawide patches by outcome. This preset ignores uw-options.ini."
        ),
        None => eprintln!(
            "Ultrawide on (VI-Ultrawide by outcome): {res} resolution; options in {}.",
            started.ini.display()
        ),
    }
}

fn requested_resolution(game_dir: Option<&Path>) -> Option<(u32, u32)> {
    if let Ok(env) = std::env::var("LARP_RESOLUTION") {
        return larp_game::settings::output_choice(&env);
    }
    read_settings_ini_resolution(game_dir)
}

fn read_settings_ini_resolution(game_dir: Option<&Path>) -> Option<(u32, u32)> {
    let cfg = larp_core::Config::load().ok()?;
    let title_dir = game_dir.and_then(|dir| {
        let text = std::fs::read_to_string(dir.join("MicrosoftGame.config")).ok()?;
        let start = text.find("<TitleId>")? + "<TitleId>".len();
        let end = start + text[start..].find("</TitleId>")?;
        let id = u32::from_str_radix(text[start..end].trim(), 16).ok()?;
        Some(cfg.data_dir.join(format!("{id:08X}")))
    });
    let ini_path = title_dir
        .map(|d| d.join("settings.ini"))
        .filter(|p| p.is_file())
        .or_else(|| {
            std::fs::read_dir(&cfg.data_dir)
                .ok()?
                .flatten()
                .map(|e| e.path().join("settings.ini"))
                .find(|p| p.is_file())
        })?;
    let text = std::fs::read_to_string(ini_path).ok()?;
    for line in text.lines() {
        let clean = line.split([';', '#']).next().unwrap_or_default().trim();
        if let Some((k, v)) = clean.split_once('=')
            && k.trim().eq_ignore_ascii_case("resolution")
        {
            let v = v.trim();
            if v.eq_ignore_ascii_case("default") {
                return None;
            }
            return larp_game::settings::output_choice(v);
        }
    }
    None
}

/// Loads the `.dll` and `.asi` mods ([`mod_dirs`], [`load_folders`]), unless
/// `LARP_NO_MODS=1`.
pub fn load_mods() {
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
            tracing::info!(mod_name = %name, path = %dll.display(), "mod loaded");
            eprintln!("Mod {name} loaded ({}).", dll.display());
        }
        ModEvent::Failed(dll, code) => {
            let name = file_stem(&dll);
            tracing::warn!(mod_name = %name, path = %dll.display(), error = code, "mod failed to load");
            eprintln!("Mod {name} did not load (Windows error {code}): running without it.");
        }
        ModEvent::LeftToHost { asi, host } => {
            let name = file_stem(&asi);
            let host_file = host.file_name().unwrap_or_default().to_string_lossy();
            tracing::info!(mod_name = %name, path = %asi.display(), host = %host.display(), "mod left to its plugin host");
            eprintln!("Mod {name}: left to {host_file}, which loads the .asi files beside it.");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::{ModEvent, load_folders, mod_dirs_from};
    use std::path::PathBuf;

    #[test]
    fn explicit_resolution_takes_precedence_over_ultrawide_options() {
        use super::{ResolutionPath::*, resolution_path};
        for toggled in [false, true] {
            assert_eq!(resolution_path(Some((2560, 1440)), toggled), Title);
            for size in [(3440, 1440), (2560, 1080)] {
                assert_eq!(resolution_path(Some(size), toggled), Hosted(size));
            }
        }
        assert_eq!(resolution_path(None, true), Ini);
        assert_eq!(resolution_path(None, false), Title);
    }

    #[test]
    fn configured_mods_precede_executable_mods_without_duplicates() {
        let dirs = |dir: &str| mod_dirs_from(Some(dir.into()), false, Some("mods".into()));
        assert_eq!(dirs("custom"), [PathBuf::from("custom"), PathBuf::from("mods")]);
        assert_eq!(dirs("mods"), [PathBuf::from("mods")]);
    }

    #[test]
    fn exclusive_mods_skip_executable_mods() {
        assert_eq!(mod_dirs_from(Some("custom".into()), true, Some("mods".into())), [PathBuf::from("custom")]);
    }

    #[test]
    fn exclusive_mods_need_a_nonempty_override() {
        for dir in [None, Some(PathBuf::new())] {
            assert_eq!(mod_dirs_from(dir, true, Some("mods".into())), [PathBuf::from("mods")]);
        }
        assert!(mod_dirs_from(None, true, None).is_empty());
    }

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
}

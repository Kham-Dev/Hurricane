//! Runtime integration for bundled or external `TrueKeys` native PC controls.
//!
//! When `bin\truekeys\truekeys.dll` loads (or an external install is present in
//! the game folder), built-in `mnk`/`mouselook`/`vehicle`/`native_actions` yield
//! gameplay control to TrueKeys while this overlay guard suspends TrueKeys's
//! Win32 cursor lock whenever F10 (or `F6` cursor unlock) opens.

use std::cell::Cell;
#[cfg(all(windows, not(test)))]
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
#[cfg(all(windows, not(test)))]
use std::sync::atomic::AtomicI32;
#[cfg(all(windows, not(test)))]
use std::sync::Mutex;
use std::sync::OnceLock;

static NATIVE_CONTROLS: AtomicBool = AtomicBool::new(false);
static OVERLAY_GUARD_INSTALLED: AtomicBool = AtomicBool::new(false);
static TRACKED_HWND: AtomicUsize = AtomicUsize::new(0);
static TK_SUSPEND_STATE: AtomicU8 = AtomicU8::new(0);
static PAUSE_OPEN: AtomicBool = AtomicBool::new(false);
static PAD_ACTIVE: AtomicBool = AtomicBool::new(false);
static MOD_MENU_UNLOCK: AtomicBool = AtomicBool::new(false);
static MANUAL_UNLOCK: AtomicBool = AtomicBool::new(false);
static TK_IMAGE_BASE: AtomicUsize = AtomicUsize::new(0);
static TK_PATCH_ACTIVE: AtomicBool = AtomicBool::new(false);
static TK_FN_NOTIFY_PAD: AtomicUsize = AtomicUsize::new(0);
static TK_FN_CLEAR_COOLDOWN: AtomicUsize = AtomicUsize::new(0);
static TK_FN_IS_MAP_OPEN: AtomicUsize = AtomicUsize::new(0);

#[cfg(all(windows, not(test)))]
fn find_pe_export(base: usize, size: usize, target: &[u8]) -> Option<usize> {
    if base == 0 || size < 0x100 {
        return None;
    }
    // SAFETY: bounds-checked reads inside the mapped PE image `base..base + size`.
    unsafe {
        if (base as *const u16).read_unaligned() != 0x5A4D {
            return None;
        }
        let pe = ((base + 0x3C) as *const u32).read_unaligned() as usize;
        if pe.checked_add(0x90)? > size || ((base + pe) as *const u32).read_unaligned() != 0x0000_4550 {
            return None;
        }
        let magic = ((base + pe + 0x18) as *const u16).read_unaligned();
        let data_dir_off = if magic == 0x20B { 0x88 } else { 0x78 };
        let exp_rva = ((base + pe + data_dir_off) as *const u32).read_unaligned() as usize;
        let exp_size = ((base + pe + data_dir_off + 4) as *const u32).read_unaligned() as usize;
        if exp_rva == 0 || exp_size < 40 || exp_rva.checked_add(40)? > size {
            return None;
        }
        let exp = base + exp_rva;
        let num_names = ((exp + 24) as *const u32).read_unaligned() as usize;
        let funcs_rva = ((exp + 28) as *const u32).read_unaligned() as usize;
        let names_rva = ((exp + 32) as *const u32).read_unaligned() as usize;
        let ords_rva = ((exp + 36) as *const u32).read_unaligned() as usize;
        if names_rva.checked_add(num_names.checked_mul(4)?)? > size
            || ords_rva.checked_add(num_names.checked_mul(2)?)? > size
        {
            return None;
        }
        for i in 0..num_names {
            let name_rva = ((base + names_rva + i * 4) as *const u32).read_unaligned() as usize;
            if name_rva == 0 || name_rva >= size {
                continue;
            }
            let max_len = (size - name_rva).min(256);
            let raw = std::slice::from_raw_parts((base + name_rva) as *const u8, max_len);
            let len = raw.iter().position(|&b| b == 0)?;
            if &raw[..len] == target {
                let ord = ((base + ords_rva + i * 2) as *const u16).read_unaligned() as usize;
                let fn_off = funcs_rva.checked_add(ord.checked_mul(4)?)?;
                if fn_off.checked_add(4)? > size {
                    return None;
                }
                let fn_rva = ((base + fn_off) as *const u32).read_unaligned() as usize;
                if fn_rva == 0 || fn_rva >= size || (fn_rva >= exp_rva && fn_rva < exp_rva + exp_size) {
                    return None;
                }
                return Some(base + fn_rva);
            }
        }
        None
    }
}
#[cfg(all(windows, not(test)))]
static SYNC_POSTED: AtomicBool = AtomicBool::new(false);
#[cfg(all(windows, not(test)))]
const WM_TK_SYNC: u32 = windows_sys::Win32::UI::WindowsAndMessaging::WM_APP + 0x55;

// Verified RIP-relative RVAs and exact instruction signatures for `truekeys.dll` v0.5.2
// (`SizeOfImage = 0x2b2000`, `ImageBase = 0x180000000`). Any mismatch cleanly skips patching.
const TK_V052_MIN_IMAGE_SIZE: usize = 0x2b2000;
const TK_V052_HOST_PAD_RVA: usize = 0x2917c6;
const TK_V052_LAST_KBM_MS_RVA: usize = 0x2919d0;
const TK_V052_MOUSE_WIN_MS_RVA: usize = 0x2919d8;
const TK_V052_MOUSE_ACCUM_RVA: usize = 0x2919e0;
const TK_V052_CUR_IS_CTRL_RVA: usize = 0x2919e4;
const TK_V052_WHEEL_UP_UNTIL_RVA: usize = 0x291ba0;
const TK_V052_WHEEL_DN_UNTIL_RVA: usize = 0x291ba8;
const TK_V052_FLAG_CC6_RVA: usize = 0x291cc6;
const TK_V052_FLAG_CC7_RVA: usize = 0x291cc7;
const TK_V052_WARNED_ONCE_RVA: usize = 0x291cfe;
const TK_V052_WHEEL_ACCUM_RVA: usize = 0x294b68;
const TK_V052_DROP_HOST_PAD_RVA: usize = 0x295b14;
const TK_V052_PAD_ACTIVE_RVA: usize = 0x295b18;
const TK_V052_FOCUS_BYTE_RVA: usize = 0x2adca0;
const TK_V052_MOUSE_MOVED_RVA: usize = 0x2adce8;
const TK_V052_MOUSE_BTNS_RVA: usize = 0x2add78;
const TK_V052_GAME_BASE_RVA: usize = 0x2ae6a0;
const TK_V052_WINE_FLAG_RVA: usize = 0x2ae8d8;
const TK_V052_GAME_SIG_RVA: usize = 0x97c37c;
const TK_V052_GAME_SIG_BYTES: [u8; 7] = [0x80, 0x3d, 0xce, 0xed, 0x1f, 0x0a, 0x01];
const TK_V052_GAME_KBD_BUF_RVA: usize = 0x9ab17e8;
const TK_V052_GAME_KBD_IDX_RVA: usize = 0x9ab1ae8;

const TK_V052_SIGNATURES: &[(usize, &[u8])] = &[
    // `xchg [PAD_ACTIVE], edi; xor r12d, r12d; xchg [MOUSE_MOVED], r12d`
    (
        0x54dbf,
        &[
            0x87, 0x3d, 0x53, 0x0d, 0x24, 0x00, 0x45, 0x31, 0xe4, 0x44, 0x87, 0x25, 0x19, 0x8f,
            0x25, 0x00,
        ],
    ),
    // `movzx eax, byte ptr [CUR_IS_CTRL]; test al, al; je 0x551d7`
    (
        0x5508a,
        &[
            0x0f, 0xb6, 0x05, 0x53, 0xc9, 0x23, 0x00, 0x84, 0xc0, 0x0f, 0x84, 0x3e, 0x01, 0x00,
            0x00,
        ],
    ),
    // `and cl, byte ptr [rsp+0x150]; je 0x5583e`
    (0x55814, &[0x22, 0x8c, 0x24, 0x50, 0x01, 0x00, 0x00, 0x74, 0x21]),
    // `cmp rdx, 0x190; jae 0x551f4`
    (
        0x55831,
        &[0x48, 0x81, 0xfa, 0x90, 0x01, 0x00, 0x00, 0x0f, 0x83, 0xb6, 0xf9, 0xff, 0xff],
    ),
    // `mov [DROP_HOST_PAD], eax`
    (0x6f9c8, &[0x89, 0x05, 0x46, 0x61, 0x22, 0x00]),
];

// `(rva, original_bytes, patched_bytes)` for `truekeys.dll` v0.5.2.
const TK_V052_PATCHES: &[(usize, &[u8], &[u8])] = &[
    // Share controller mode's 40-count / 300 ms mouse accumulator in KBM mode so 1-count
    // high-DPI desk jitter stops resetting `last_kbm_ms` and blocking controller switch.
    (0x55093, &[0x0f, 0x84, 0x3e, 0x01, 0x00, 0x00], &[0x90; 6]),
    // `and cl, [rsp+0x150]` -> `test cl, cl; 5x nop` so KBM -> controller switches while
    // the game window is visible on another monitor without OS foreground focus.
    (
        0x55814,
        &[0x22, 0x8c, 0x24, 0x50, 0x01, 0x00, 0x00],
        &[0x84, 0xc9, 0x90, 0x90, 0x90, 0x90, 0x90],
    ),
    // Shorten post-KBM switch cooldown from 400 ms (`0x190`) to 80 ms (`0x50`).
    (0x55834, &[0x90, 0x01, 0x00, 0x00], &[0x50, 0x00, 0x00, 0x00]),
];

thread_local! {
    static IN_SYNTHETIC_TK_MSG: Cell<bool> = const { Cell::new(false) };
    static OVERLAY_IN_FLIGHT: std::cell::RefCell<Vec<(usize, u32, usize, isize, usize)>> =
        const { std::cell::RefCell::new(Vec::new()) };
    #[cfg(all(windows, not(test)))]
    static PAD_CURSOR_HIDES: Cell<i32> = const { Cell::new(0) };
    #[cfg(all(windows, not(test)))]
    static PAD_LAST_MOUSE: Cell<Option<(i16, i16)>> = const { Cell::new(None) };
    #[cfg(all(windows, not(test)))]
    static PAD_MOUSE_ACCUM: Cell<u32> = const { Cell::new(0) };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum TkSuspend {
    Active = 0,
    MenuLoop = 1,
    Full = 2,
}

impl TkSuspend {
    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::MenuLoop,
            2 => Self::Full,
            _ => Self::Active,
        }
    }
}

/// Enables or disables runtime native controls handoff (`truekeys.dll` active).
pub fn set_native_controls_active(active: bool) {
    NATIVE_CONTROLS.store(active, Ordering::Release);
    if !active {
        TK_SUSPEND_STATE.store(TkSuspend::Active as u8, Ordering::Release);
        PAUSE_OPEN.store(false, Ordering::Release);
        PAD_ACTIVE.store(false, Ordering::Release);
        MOD_MENU_UNLOCK.store(false, Ordering::Release);
        MANUAL_UNLOCK.store(false, Ordering::Release);
        TK_IMAGE_BASE.store(0, Ordering::Release);
        TK_PATCH_ACTIVE.store(false, Ordering::Release);
        #[cfg(all(windows, not(test)))]
        SYNC_POSTED.store(false, Ordering::Release);
    }
}

/// Whether native action-table controls (`truekeys.dll`) own gameplay input.
pub fn native_controls() -> bool {
    NATIVE_CONTROLS.load(Ordering::Acquire)
}

fn find_truekeys_in_names(names: &[&str]) -> Option<String> {
    names
        .iter()
        .find(|&&name| {
            let low = name.to_ascii_lowercase();
            low.contains("truekeys") && (low.ends_with(".dll") || low.ends_with(".asi"))
        })
        .map(|&name| name.to_owned())
}

/// Detects third-party `truekeys*.dll`/`.asi` mods inside `mods/` folders.
#[allow(dead_code)]
pub(crate) fn truekeys_detected() -> Option<&'static str> {
    static FOUND: OnceLock<Option<String>> = OnceLock::new();
    FOUND
        .get_or_init(|| {
            if larp_core::switch::on("LARP_NO_MODS") {
                return None;
            }
            let mut dirs = Vec::new();
            if let Ok(exe) = std::env::current_exe()
                && let Some(dir) = exe.parent()
            {
                dirs.push(dir.join("mods"));
                if let Some(parent) = dir.parent() {
                    dirs.push(parent.join("mods"));
                }
            }
            if let Some(local) = std::env::var_os("LOCALAPPDATA") {
                dirs.push(PathBuf::from(local).join("larp").join("mods"));
            }
            for dir in dirs {
                let Ok(entries) = std::fs::read_dir(&dir) else {
                    continue;
                };
                let file_names: Vec<String> = entries
                    .flatten()
                    .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
                    .filter_map(|e| e.file_name().into_string().ok())
                    .collect();
                let refs: Vec<&str> = file_names.iter().map(String::as_str).collect();
                if let Some(hit) = find_truekeys_in_names(&refs) {
                    tracing::info!(
                        file = %hit,
                        "controls: third-party truekeys mod detected; external hooks may override built-in key bindings"
                    );
                    return Some(hit);
                }
            }
            None
        })
        .as_deref()
}

/// Current TrueKeys guard state for diagnostics (`(state_name, pad_active)`).
pub(crate) fn debug_state() -> (&'static str, bool) {
    let state = match TkSuspend::from_u8(TK_SUSPEND_STATE.load(Ordering::Acquire)) {
        TkSuspend::Active => "Active",
        TkSuspend::MenuLoop => "MenuLoop",
        TkSuspend::Full => "Full",
    };
    (state, PAD_ACTIVE.load(Ordering::Acquire))
}

#[allow(dead_code)]
fn pad_patch_allowed(value: Option<&str>) -> bool {
    !value.is_some_and(|v| {
        matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no")
    })
}

#[allow(dead_code)]
fn v052_signatures_match<F: Fn(usize, &[u8]) -> bool>(size: usize, matches_at: F) -> bool {
    if size < TK_V052_MIN_IMAGE_SIZE {
        return false;
    }
    TK_V052_SIGNATURES
        .iter()
        .all(|&(rva, expected)| rva.checked_add(expected.len()).is_some_and(|end| end <= size) && matches_at(rva, expected))
}

#[cfg(all(windows, not(test)))]
unsafe fn write_code_patch(ptr: *mut u8, bytes: &[u8]) -> bool {
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    let mut old_protect = 0u32;
    // SAFETY: caller guarantees `ptr..ptr + bytes.len()` lies inside a mapped, live code image
    // before its worker threads execute it.
    unsafe {
        if VirtualProtect(ptr.cast(), bytes.len(), PAGE_EXECUTE_READWRITE, &mut old_protect) == 0 {
            return false;
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
        let mut _ignored = 0u32;
        let _ = VirtualProtect(ptr.cast(), bytes.len(), old_protect, &mut _ignored);
        let _ = FlushInstructionCache(GetCurrentProcess(), ptr.cast(), bytes.len());
    }
    true
}

/// Returns `true` when bundled `truekeys.dll` reports the full-screen World Map is open.
pub fn is_map_open() -> bool {
    #[cfg(all(windows, not(test)))]
    {
        if !native_controls() {
            return false;
        }
        let map_fn = TK_FN_IS_MAP_OPEN.load(Ordering::Acquire);
        if map_fn != 0 {
            // SAFETY: validated PE export `extern "C" fn() -> u32` inside mapped `truekeys.dll`.
            let f: unsafe extern "C" fn() -> u32 = unsafe { std::mem::transmute(map_fn) };
            return unsafe { f() != 0 };
        }
    }
    false
}

/// Registers a mapped `truekeys.dll` (or external proxy DLL) image before `truekeys_start`
/// runs. Prefers clean Hurricane C-ABI exports on bundled `v0.6.3+` builds, falling back to
/// the `v0.5.2` byte-signature patches for older external DLLs (opt-out via `LARP_TRUEKEYS_PAD_PATCH=0`).
pub fn register_runtime_image(base: usize, size: usize) {
    #[cfg(all(windows, not(test)))]
    {
        if base == 0 || size < 0x1000 {
            return;
        }
        if let (Some(notify_fn), Some(clear_fn)) = (
            find_pe_export(base, size, b"hurricane_truekeys_notify_pad_input"),
            find_pe_export(base, size, b"hurricane_truekeys_clear_kbm_cooldown"),
        ) {
            TK_FN_NOTIFY_PAD.store(notify_fn, Ordering::Release);
            TK_FN_CLEAR_COOLDOWN.store(clear_fn, Ordering::Release);
            if let Some(map_fn) = find_pe_export(base, size, b"hurricane_truekeys_is_map_open") {
                TK_FN_IS_MAP_OPEN.store(map_fn, Ordering::Release);
            }
            TK_PATCH_ACTIVE.store(true, Ordering::Release);
            static ABI_HB: AtomicBool = AtomicBool::new(false);
            if !ABI_HB.swap(true, Ordering::Relaxed) {
                tracing::info!(
                    base = format_args!("{base:#x}"),
                    "truekeys: bound C-ABI seamless controller-switch exports (built-in 40-count mouse filter + live pad bridge)"
                );
            }
            return;
        }
        if size < TK_V052_MIN_IMAGE_SIZE {
            return;
        }
        // SAFETY: `base..base + size` is the mapped PE image owned by `larp-loader`,
        // checked to be `>= TK_V052_MIN_IMAGE_SIZE`, before `truekeys_start` spawns.
        let matched = v052_signatures_match(size, |rva, expected| unsafe {
            std::slice::from_raw_parts((base + rva) as *const u8, expected.len()) == expected
        });
        if !matched {
            tracing::info!(
                base = format_args!("{base:#x}"),
                size = format_args!("{size:#x}"),
                "truekeys: runtime image did not match v0.5.2 signature; skipping seamless-switch patches"
            );
            return;
        }
        TK_IMAGE_BASE.store(base, Ordering::Release);
        let asked = std::env::var_os("LARP_TRUEKEYS_PAD_PATCH");
        let asked_str = asked.as_deref().map(|v| v.to_string_lossy());
        if !pad_patch_allowed(asked_str.as_deref()) {
            tracing::info!(
                "truekeys: seamless controller-switch patches disabled via LARP_TRUEKEYS_PAD_PATCH={}",
                asked_str.as_deref().unwrap_or_default().trim()
            );
            return;
        }
        let mut applied = 0usize;
        for &(rva, _orig, patch) in TK_V052_PATCHES {
            // SAFETY: signature-verified `.text` offset inside the mapped `truekeys.dll` image.
            if !unsafe { write_code_patch((base + rva) as *mut u8, patch) } {
                tracing::warn!(
                    rva = format_args!("{rva:#x}"),
                    "truekeys: VirtualProtect failed while applying seamless-switch patch; reverting"
                );
                for &(rev_rva, orig, _) in &TK_V052_PATCHES[..applied] {
                    // SAFETY: reverting bytes just written above.
                    let _ = unsafe { write_code_patch((base + rev_rva) as *mut u8, orig) };
                }
                return;
            }
            applied += 1;
        }
        TK_PATCH_ACTIVE.store(true, Ordering::Release);
        static PATCH_HB: AtomicBool = AtomicBool::new(false);
        if !PATCH_HB.swap(true, Ordering::Relaxed) {
            tracing::info!(
                base = format_args!("{base:#x}"),
                "truekeys: applied v0.5.2 seamless controller-switch patches (40-count mouse jitter filter, unfocused-visible switch, 80ms cooldown)"
            );
        }
    }
    #[cfg(not(all(windows, not(test))))]
    let _ = (base, size);
}

/// Backdates TrueKeys `v0.5.2`'s `last_kbm_ms` when a phantom/stuck keyboard key is
/// suppressed during a deliberate controller input, so TrueKeys transitions to controller
/// on the very next frame instead of waiting behind the stale held-key timestamp.
pub(crate) fn clear_kbm_cooldown_for_stuck_key() {
    #[cfg(all(windows, not(test)))]
    {
        use std::sync::atomic::AtomicU64;
        if !native_controls() {
            return;
        }
        let clear_fn = TK_FN_CLEAR_COOLDOWN.load(Ordering::Acquire);
        if clear_fn != 0 {
            // SAFETY: validated PE export `extern "C" fn()` inside mapped `truekeys.dll`.
            let f: unsafe extern "C" fn() = unsafe { std::mem::transmute(clear_fn) };
            unsafe { f() };
            return;
        }
        let base = TK_IMAGE_BASE.load(Ordering::Acquire);
        if base == 0 {
            return;
        }
        // SAFETY: `base` passed full `v0.5.2` signature verification; `TK_V052_LAST_KBM_MS_RVA`
        // (`0x2919d0`) is an 8-byte aligned `u64` millisecond timestamp.
        unsafe {
            let cell = AtomicU64::from_ptr((base + TK_V052_LAST_KBM_MS_RVA) as *mut u64);
            let cur = cell.load(Ordering::Acquire);
            cell.store(cur.saturating_sub(1000), Ordering::Release);
        }
    }
}

/// Signals TrueKeys's pad-active flag on live controller input (while the game window is not
/// minimized) so light stick nudges (`0.25..0.50`) and reconnected pads trigger prompt/control
/// switching reliably without waiting for TrueKeys's 0.50 threshold.
pub(crate) fn notify_pad_input(buttons: u32, max_axis: f32, host_vks: &[u8]) {
    #[cfg(all(windows, not(test)))]
    {
        use std::sync::atomic::{AtomicU32, AtomicU64};
        if !native_controls() {
            return;
        }
        let notify_fn = TK_FN_NOTIFY_PAD.load(Ordering::Acquire);
        if notify_fn != 0 {
            let hwnd = TRACKED_HWND.load(Ordering::Acquire) as windows_sys::Win32::Foundation::HWND;
            // SAFETY: `hwnd` is the tracked top-level game window (or null before creation).
            if !hwnd.is_null() && unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsIconic(hwnd) } != 0 {
                return;
            }
            // SAFETY: validated PE export `extern "C" fn()` inside mapped `truekeys.dll`.
            let f: unsafe extern "C" fn() = unsafe { std::mem::transmute(notify_fn) };
            unsafe { f() };
            static ABI_NUDGE_HB: AtomicBool = AtomicBool::new(false);
            if !ABI_NUDGE_HB.swap(true, Ordering::Relaxed) {
                tracing::info!(
                    buttons = format_args!("{buttons:#x}"),
                    max_axis,
                    "truekeys: signaled C-ABI pad-active export on live controller input (first)"
                );
            }
            return;
        }
        let base = TK_IMAGE_BASE.load(Ordering::Acquire);
        if base == 0 {
            return;
        }
        let hwnd = TRACKED_HWND.load(Ordering::Acquire) as windows_sys::Win32::Foundation::HWND;
        // SAFETY: `hwnd` is the tracked top-level game window (or null before creation).
        if !hwnd.is_null() && unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsIconic(hwnd) } != 0 {
            return;
        }
        // SAFETY: `base` passed full `v0.5.2` signature verification; `TK_V052_PAD_ACTIVE_RVA`
        // is the 4-byte aligned `i32` flag cleared each frame via `xchg`.
        let prev_pad_flag = unsafe {
            AtomicI32::from_ptr((base + TK_V052_PAD_ACTIVE_RVA) as *mut i32)
                .swap(1, Ordering::AcqRel)
        };
        static NUDGE_HB: AtomicBool = AtomicBool::new(false);
        if !NUDGE_HB.swap(true, Ordering::Relaxed) {
            tracing::info!("truekeys: nudged v0.5.2 pad-active flag on live controller input (first)");
        }
        let cur = unsafe {
            AtomicU8::from_ptr((base + TK_V052_CUR_IS_CTRL_RVA) as *mut u8).load(Ordering::Acquire)
        };
        if cur != 0 {
            return;
        }
        static LAST_LOG_MS: AtomicU64 = AtomicU64::new(0);
        static LOG_COUNT: AtomicU32 = AtomicU32::new(0);
        if LOG_COUNT.load(Ordering::Relaxed) >= 8 {
            return;
        }
        static EPOCH: OnceLock<std::time::Instant> = OnceLock::new();
        let elapsed_ms = EPOCH.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64 + 1;
        let prev_ms = LAST_LOG_MS.load(Ordering::Relaxed);
        if prev_ms != 0 && elapsed_ms.saturating_sub(prev_ms) < 1000 {
            return;
        }
        if LAST_LOG_MS
            .compare_exchange(prev_ms, elapsed_ms, Ordering::AcqRel, Ordering::Relaxed)
            .is_err()
        {
            return;
        }
        let sample = LOG_COUNT.fetch_add(1, Ordering::Relaxed) + 1;
        // SAFETY: `base` passed full `v0.5.2` signature verification; all offsets verified in PE.
        unsafe {
            let rd_u8 = |rva: usize| ((base + rva) as *const u8).read_volatile();
            let rd_u32 = |rva: usize| ((base + rva) as *const u32).read_unaligned();
            let rd_u64 = |rva: usize| ((base + rva) as *const u64).read_unaligned();
            let host_pad = rd_u8(TK_V052_HOST_PAD_RVA);
            let cc6 = rd_u8(TK_V052_FLAG_CC6_RVA);
            let cc7 = rd_u8(TK_V052_FLAG_CC7_RVA);
            let warned = rd_u8(TK_V052_WARNED_ONCE_RVA);
            let drop_pad = rd_u32(TK_V052_DROP_HOST_PAD_RVA) as i32;
            let mouse_moved = rd_u32(TK_V052_MOUSE_MOVED_RVA) as i32;
            let mouse_accum = rd_u32(TK_V052_MOUSE_ACCUM_RVA);
            let last_kbm_ms = rd_u64(TK_V052_LAST_KBM_MS_RVA);
            let mouse_win_ms = rd_u64(TK_V052_MOUSE_WIN_MS_RVA);
            let wheel = rd_u64(TK_V052_WHEEL_ACCUM_RVA);
            let wheel_up = rd_u64(TK_V052_WHEEL_UP_UNTIL_RVA);
            let wheel_dn = rd_u64(TK_V052_WHEEL_DN_UNTIL_RVA);
            let mouse_btns = rd_u32(TK_V052_MOUSE_BTNS_RVA);
            let focus_byte = rd_u8(TK_V052_FOCUS_BYTE_RVA);
            let wine_flag = rd_u8(TK_V052_WINE_FLAG_RVA);
            let patch_bytes = [rd_u8(0x55093), rd_u8(0x55814), rd_u8(0x55834)];
            let game_base = rd_u64(TK_V052_GAME_BASE_RVA) as usize;
            let mut game_sig_ok = false;
            let mut io_kbd_down = Vec::new();
            if game_base != 0 {
                let sig = std::slice::from_raw_parts((game_base + TK_V052_GAME_SIG_RVA) as *const u8, 7);
                game_sig_ok = sig == TK_V052_GAME_SIG_BYTES;
                let idx = ((game_base + TK_V052_GAME_KBD_IDX_RVA) as *const u32).read_volatile() & 1;
                let buf = std::slice::from_raw_parts(
                    (game_base + TK_V052_GAME_KBD_BUF_RVA + (idx as usize) * 256) as *const u8,
                    256,
                );
                for (k, &b) in buf.iter().enumerate() {
                    if b & 0x80 != 0 {
                        io_kbd_down.push(k);
                    }
                }
            }
            let mut async_mouse = 0u8;
            for vk in 1..=6i32 {
                if windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(vk) < 0 {
                    async_mouse |= 1 << vk;
                }
            }
            tracing::info!(
                sample,
                elapsed_ms,
                buttons = format_args!("{buttons:#x}"),
                max_axis,
                host_vks = format_args!("{host_vks:#04x?}"),
                prev_pad_flag,
                cur_is_ctrl = cur,
                drop_pad,
                host_pad,
                cc6,
                cc7,
                warned,
                game_sig_ok,
                focus_byte,
                wine_flag,
                mouse_moved,
                mouse_accum,
                last_kbm_ms,
                mouse_win_ms,
                wheel,
                wheel_up,
                wheel_dn,
                mouse_btns = format_args!("{mouse_btns:#x}"),
                async_mouse = format_args!("{async_mouse:#x}"),
                io_kbd_down = ?io_kbd_down,
                patch_bytes = format_args!("{patch_bytes:#04x?}"),
                "truekeys: controller input seen while still in KBM mode (arbitrator snapshot)"
            );
        }
    }
    #[cfg(not(all(windows, not(test))))]
    let _ = (
        buttons,
        max_axis,
        host_vks,
        TK_V052_HOST_PAD_RVA,
        TK_V052_LAST_KBM_MS_RVA,
        TK_V052_MOUSE_WIN_MS_RVA,
        TK_V052_MOUSE_ACCUM_RVA,
        TK_V052_WHEEL_UP_UNTIL_RVA,
        TK_V052_WHEEL_DN_UNTIL_RVA,
        TK_V052_FLAG_CC6_RVA,
        TK_V052_FLAG_CC7_RVA,
        TK_V052_WARNED_ONCE_RVA,
        TK_V052_WHEEL_ACCUM_RVA,
        TK_V052_FOCUS_BYTE_RVA,
        TK_V052_MOUSE_BTNS_RVA,
        TK_V052_GAME_BASE_RVA,
        TK_V052_WINE_FLAG_RVA,
        TK_V052_GAME_SIG_RVA,
        TK_V052_GAME_SIG_BYTES,
        TK_V052_GAME_KBD_BUF_RVA,
        TK_V052_GAME_KBD_IDX_RVA,
    );
}

/// Reads TrueKeys `v0.5.2` runtime arbitrator state for diagnostics:
/// `(cur_is_controller, drop_host_pad, pad_active_flag, mouse_moved)`.
pub(crate) fn runtime_debug_state() -> Option<(bool, i32, i32, i32)> {
    #[cfg(all(windows, not(test)))]
    {
        let base = TK_IMAGE_BASE.load(Ordering::Acquire);
        if base == 0 {
            return None;
        }
        // SAFETY: `base` passed full `v0.5.2` signature verification; offsets are aligned globals
        // within `TK_V052_MIN_IMAGE_SIZE`.
        unsafe {
            let cur = AtomicU8::from_ptr((base + TK_V052_CUR_IS_CTRL_RVA) as *mut u8)
                .load(Ordering::Acquire)
                != 0;
            let drop_pad = AtomicI32::from_ptr((base + TK_V052_DROP_HOST_PAD_RVA) as *mut i32)
                .load(Ordering::Acquire);
            let pad_flag = AtomicI32::from_ptr((base + TK_V052_PAD_ACTIVE_RVA) as *mut i32)
                .load(Ordering::Acquire);
            let mouse_moved = AtomicI32::from_ptr((base + TK_V052_MOUSE_MOVED_RVA) as *mut i32)
                .load(Ordering::Acquire);
            Some((cur, drop_pad, pad_flag, mouse_moved))
        }
    }
    #[cfg(not(all(windows, not(test))))]
    {
        let _ = (
            TK_V052_CUR_IS_CTRL_RVA,
            TK_V052_DROP_HOST_PAD_RVA,
            TK_V052_PAD_ACTIVE_RVA,
            TK_V052_MOUSE_MOVED_RVA,
        );
        None
    }
}

/// Whether the `v0.5.2` seamless controller-switch patches are currently active.
pub(crate) fn runtime_patch_active() -> bool {
    TK_PATCH_ACTIVE.load(Ordering::Acquire)
}

fn desired_tk_suspend(
    native: bool,
    menu_open: bool,
    pause_open: bool,
    pad_active: bool,
    holding: bool,
    mod_menu_unlock: bool,
    manual_unlock: bool,
) -> TkSuspend {
    if !native {
        TkSuspend::Active
    } else if menu_open || mod_menu_unlock || manual_unlock {
        TkSuspend::Full
    } else if (pause_open && !pad_active) || holding {
        TkSuspend::MenuLoop
    } else {
        TkSuspend::Active
    }
}

/// Pure helper deciding whether a UI-thread `WM_MOUSEMOVE` delta represents
/// deliberate mouse movement (exiting controller cursor-hide mode) vs desk
/// vibration or cursor warp.
fn deliberate_mouse_move(
    prev: Option<(i16, i16)>,
    accum: u32,
    pos: (i16, i16),
) -> (Option<(i16, i16)>, u32, bool) {
    const WAKE_PX: u32 = 12;
    const MAX_STEP_PX: u32 = 400;
    let Some((px, py)) = prev else {
        return (Some(pos), accum, false);
    };
    let dx = (i32::from(pos.0) - i32::from(px)).unsigned_abs();
    let dy = (i32::from(pos.1) - i32::from(py)).unsigned_abs();
    let step = dx.saturating_add(dy);
    if step == 0 || step > MAX_STEP_PX {
        return (Some(pos), accum, false);
    }
    let next = accum.saturating_add(step);
    if next >= WAKE_PX {
        (Some(pos), 0, true)
    } else {
        (Some(pos), next, false)
    }
}

#[cfg(all(windows, not(test)))]
fn overlay_stacks() -> &'static Mutex<HashMap<usize, Vec<isize>>> {
    static STACKS: OnceLock<Mutex<HashMap<usize, Vec<isize>>>> = OnceLock::new();
    STACKS.get_or_init(|| Mutex::new(HashMap::new()))
}

#[cfg(all(windows, not(test)))]
struct SynthGuard(bool);
#[cfg(all(windows, not(test)))]
impl SynthGuard {
    fn enter() -> Self {
        let prev = IN_SYNTHETIC_TK_MSG.with(|c| {
            let old = c.get();
            c.set(true);
            old
        });
        Self(prev)
    }
}
#[cfg(all(windows, not(test)))]
impl Drop for SynthGuard {
    fn drop(&mut self) {
        IN_SYNTHETIC_TK_MSG.with(|c| c.set(self.0));
    }
}

#[cfg(all(windows, not(test)))]
struct InFlightGuard;
#[cfg(all(windows, not(test)))]
impl InFlightGuard {
    fn push(entry: (usize, u32, usize, isize, usize)) -> Self {
        OVERLAY_IN_FLIGHT.with(|c| c.borrow_mut().push(entry));
        Self
    }
}
#[cfg(all(windows, not(test)))]
impl Drop for InFlightGuard {
    fn drop(&mut self) {
        OVERLAY_IN_FLIGHT.with(|c| {
            c.borrow_mut().pop();
        });
    }
}

#[cfg(all(windows, not(test)))]
fn forward_overlay_chain(
    hwnd: windows_sys::Win32::Foundation::HWND,
    message: u32,
    wparam: usize,
    lparam: isize,
    start_idx: Option<usize>,
) -> windows_sys::Win32::Foundation::LRESULT {
    use windows_sys::Win32::UI::WindowsAndMessaging as wm;

    let key = hwnd as usize;
    let in_synth = IN_SYNTHETIC_TK_MSG.with(Cell::get);
    let stack = {
        let stacks = overlay_stacks().lock().unwrap_or_else(|e| e.into_inner());
        stacks.get(&key).cloned().unwrap_or_default()
    };
    if stack.is_empty() {
        // SAFETY: valid WndProc arguments passed through by OS.
        return unsafe { wm::DefWindowProcW(hwnd, message, wparam, lparam) };
    }
    let idx = match start_idx {
        Some(i) if i < stack.len() => i,
        Some(_) => stack.len() - 1,
        None => {
            let reentered = OVERLAY_IN_FLIGHT.with(|cell| {
                cell.borrow()
                    .last()
                    .copied()
                    .filter(|&(h, m, w, l, _)| h == key && m == message && w == wparam && l == lparam)
                    .map(|(_, _, _, _, prev_idx)| prev_idx)
            });
            match reentered {
                Some(0) => {
                    // SAFETY: bottom of stack reached without a non-self target.
                    return unsafe { wm::DefWindowProcW(hwnd, message, wparam, lparam) };
                }
                Some(prev_idx) => prev_idx - 1,
                None => stack.len() - 1,
            }
        }
    };
    let target = stack[idx];
    let is_top = idx == stack.len() - 1;
    let res = {
        let _guard = InFlightGuard::push((key, message, wparam, lparam, idx));
        // SAFETY: `target` is a previous `GWLP_WNDPROC` token captured by `ensure_overlay_guard`.
        unsafe {
            let proc = std::mem::transmute::<isize, wm::WNDPROC>(target);
            wm::CallWindowProcW(proc, hwnd, message, wparam, lparam)
        }
    };
    if message == wm::WM_NCDESTROY && is_top && !in_synth {
        overlay_stacks()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&key);
        TK_SUSPEND_STATE.store(TkSuspend::Active as u8, Ordering::Release);
    }
    res
}

#[cfg(all(windows, not(test)))]
fn hide_cursor_for_pad() {
    use windows_sys::Win32::UI::WindowsAndMessaging as wm;
    // SAFETY: runs only on the game window's UI thread; tracks exact ShowCursor decrements.
    unsafe {
        wm::SetCursor(std::ptr::null_mut());
        let mut ci: wm::CURSORINFO = std::mem::zeroed();
        ci.cbSize = std::mem::size_of::<wm::CURSORINFO>() as u32;
        if wm::GetCursorInfo(&mut ci) != 0 && (ci.flags & wm::CURSOR_SHOWING) != 0 {
            let mut hides = 0i32;
            for _ in 0..16 {
                hides += 1;
                if wm::ShowCursor(0) < 0 {
                    break;
                }
            }
            PAD_CURSOR_HIDES.with(|c| c.set(c.get() + hides));
            static PAD_HIDE_HB: AtomicBool = AtomicBool::new(false);
            if !PAD_HIDE_HB.swap(true, Ordering::Relaxed) {
                tracing::info!("truekeys: hid mouse cursor while controller is active in menu/map (first)");
            }
        }
    }
}

#[cfg(all(windows, not(test)))]
fn restore_cursor_for_pad(set_arrow: bool) {
    use windows_sys::Win32::UI::WindowsAndMessaging as wm;
    let hides = PAD_CURSOR_HIDES.with(|c| c.replace(0));
    PAD_LAST_MOUSE.with(|c| c.set(None));
    PAD_MOUSE_ACCUM.with(|c| c.set(0));
    // SAFETY: runs only on the game window's UI thread; restores exact ShowCursor count.
    unsafe {
        for _ in 0..hides {
            wm::ShowCursor(1);
        }
        if set_arrow {
            wm::SetCursor(wm::LoadCursorW(std::ptr::null_mut(), wm::IDC_ARROW));
        }
    }
}

#[cfg(all(windows, not(test)))]
fn unclip_and_show_cursor() {
    restore_cursor_for_pad(false);
    use windows_sys::Win32::UI::WindowsAndMessaging as wm;
    // SAFETY: plain cursor unclip, display-count restore, and standard arrow display.
    unsafe {
        let _ = wm::ClipCursor(std::ptr::null());
        let mut ci: wm::CURSORINFO = std::mem::zeroed();
        ci.cbSize = std::mem::size_of::<wm::CURSORINFO>() as u32;
        if wm::GetCursorInfo(&mut ci) != 0 && (ci.flags & wm::CURSOR_SHOWING) == 0 {
            for _ in 0..16 {
                if wm::ShowCursor(1) >= 0 {
                    break;
                }
            }
        }
        wm::SetCursor(wm::LoadCursorW(std::ptr::null_mut(), wm::IDC_ARROW));
    }
}

#[cfg(all(windows, not(test)))]
fn ensure_cursor_unclipped_and_visible() {
    use windows_sys::Win32::UI::WindowsAndMessaging as wm;
    // SAFETY: releases any stale cursor clip and restores visibility if hidden on the UI thread.
    unsafe {
        let _ = wm::ClipCursor(std::ptr::null());
        let mut ci: wm::CURSORINFO = std::mem::zeroed();
        ci.cbSize = std::mem::size_of::<wm::CURSORINFO>() as u32;
        if wm::GetCursorInfo(&mut ci) != 0
            && ((ci.flags & wm::CURSOR_SHOWING) == 0 || ci.hCursor.is_null())
        {
            unclip_and_show_cursor();
        }
    }
}

#[cfg(all(windows, not(test)))]
fn sync_truekeys_suspend(hwnd: windows_sys::Win32::Foundation::HWND, desired: TkSuspend) {
    use windows_sys::Win32::UI::WindowsAndMessaging as wm;

    if hwnd.is_null() || !OVERLAY_GUARD_INSTALLED.load(Ordering::Acquire) {
        return;
    }
    let prev = TkSuspend::from_u8(TK_SUSPEND_STATE.load(Ordering::Acquire));
    if prev == desired {
        return;
    }
    // `stack[0]` is TrueKeys's own subclass (loaded before later mod hooks such as
    // ScriptHookVI/ViceHook). Targeting index 0 suspends TrueKeys's lock & raw-input
    // thread (`WM_ACTIVATE(WA_INACTIVE)` clears BOTH `lost_focus` and `raw-thread`
    // `focus`, whereas `WM_KILLFOCUS` leaves `raw-thread` spinning the camera) without
    // sending synthetic deactivation to mod menus sitting above it.
    let has_tk = {
        let stacks = overlay_stacks().lock().unwrap_or_else(|e| e.into_inner());
        stacks.get(&(hwnd as usize)).is_some_and(|s| !s.is_empty())
    };
    if !has_tk {
        return;
    }
    TK_SUSPEND_STATE.store(desired as u8, Ordering::Release);
    {
        let _synth = SynthGuard::enter();
        match (prev, desired) {
            (TkSuspend::Active, TkSuspend::MenuLoop) => {
                let _ = forward_overlay_chain(hwnd, wm::WM_ENTERMENULOOP, 0, 0, Some(0));
            }
            (TkSuspend::Active, TkSuspend::Full) => {
                let _ = forward_overlay_chain(hwnd, wm::WM_ENTERMENULOOP, 0, 0, Some(0));
                let _ = forward_overlay_chain(
                    hwnd,
                    wm::WM_ACTIVATE,
                    wm::WA_INACTIVE as usize,
                    0,
                    Some(0),
                );
            }
            (TkSuspend::MenuLoop, TkSuspend::Full) => {
                let _ = forward_overlay_chain(
                    hwnd,
                    wm::WM_ACTIVATE,
                    wm::WA_INACTIVE as usize,
                    0,
                    Some(0),
                );
            }
            (TkSuspend::Full, TkSuspend::MenuLoop) => {
                if unsafe { wm::GetForegroundWindow() } == hwnd {
                    let _ = forward_overlay_chain(
                        hwnd,
                        wm::WM_ACTIVATE,
                        wm::WA_ACTIVE as usize,
                        0,
                        Some(0),
                    );
                }
            }
            (TkSuspend::Full, TkSuspend::Active) => {
                if unsafe { wm::GetForegroundWindow() } == hwnd {
                    let _ = forward_overlay_chain(
                        hwnd,
                        wm::WM_ACTIVATE,
                        wm::WA_ACTIVE as usize,
                        0,
                        Some(0),
                    );
                }
                let _ = forward_overlay_chain(hwnd, wm::WM_EXITMENULOOP, 0, 0, Some(0));
            }
            (TkSuspend::MenuLoop, TkSuspend::Active) => {
                let _ = forward_overlay_chain(hwnd, wm::WM_EXITMENULOOP, 0, 0, Some(0));
            }
            _ => {}
        }
    }
    tracing::info!(from = ?prev, to = ?desired, "truekeys: cursor lock state changed");
    if desired != TkSuspend::Active {
        unclip_and_show_cursor();
        static SUSPEND_HB: AtomicBool = AtomicBool::new(false);
        if !SUSPEND_HB.swap(true, Ordering::Relaxed) {
            tracing::info!(
                state = ?desired,
                "truekeys: suspended external WndProc cursor lock (first)"
            );
        }
    } else {
        static RESUME_HB: AtomicBool = AtomicBool::new(false);
        if !RESUME_HB.swap(true, Ordering::Relaxed) {
            tracing::info!("truekeys: resumed external WndProc cursor lock (first)");
        }
    }
}

#[cfg(all(windows, not(test)))]
extern "system" fn overlay_guard_proc(
    hwnd: windows_sys::Win32::Foundation::HWND,
    message: u32,
    wparam: windows_sys::Win32::Foundation::WPARAM,
    lparam: windows_sys::Win32::Foundation::LPARAM,
) -> windows_sys::Win32::Foundation::LRESULT {
    use windows_sys::Win32::UI::WindowsAndMessaging as wm;

    if IN_SYNTHETIC_TK_MSG.with(Cell::get) {
        return forward_overlay_chain(hwnd, message, wparam, lparam, None);
    }
    let key = hwnd as usize;
    let is_fresh_entry = OVERLAY_IN_FLIGHT.with(|cell| {
        cell.borrow()
            .last()
            .copied()
            .is_none_or(|(h, m, w, l, _)| !(h == key && m == message && w == wparam && l == lparam))
    });
    if !is_fresh_entry {
        return forward_overlay_chain(hwnd, message, wparam, lparam, None);
    }

    if message == WM_TK_SYNC {
        SYNC_POSTED.store(false, Ordering::Release);
        let menu_open = super::f10_open();
        let pad_active = PAD_ACTIVE.load(Ordering::Acquire);
        let desired = desired_tk_suspend(
            native_controls(),
            menu_open,
            PAUSE_OPEN.load(Ordering::Acquire),
            pad_active,
            larp_gpu::pipeline::holding_input(),
            MOD_MENU_UNLOCK.load(Ordering::Acquire),
            MANUAL_UNLOCK.load(Ordering::Acquire),
        );
        sync_truekeys_suspend(hwnd, desired);
        if desired == TkSuspend::Active && !menu_open {
            if pad_active && unsafe { wm::GetForegroundWindow() } == hwnd {
                hide_cursor_for_pad();
            } else if !pad_active {
                restore_cursor_for_pad(false);
            }
        }
        return 0;
    }

    let menu_open = super::f10_open();
    let pause_open = PAUSE_OPEN.load(Ordering::Acquire);
    let holding = larp_gpu::pipeline::holding_input();
    let key_fresh_down = message == wm::WM_KEYDOWN && (lparam & (1 << 30)) == 0;

    // Restore OS cursor cleanly on focus loss / window teardown.
    if message == wm::WM_KILLFOCUS
        || message == wm::WM_NCDESTROY
        || (message == wm::WM_ACTIVATE && (wparam & 0xFFFF) == wm::WA_INACTIVE as usize)
    {
        restore_cursor_for_pad(false);
    }

    // Deliberate KBM activity immediately exits controller cursor-hide mode so
    // the map, pause menu, and mod menus show the mouse cursor right away.
    if !menu_open && native_controls() && PAD_ACTIVE.load(Ordering::Acquire) {
        let kbm_wake = match message {
            wm::WM_LBUTTONDOWN
            | wm::WM_RBUTTONDOWN
            | wm::WM_MBUTTONDOWN
            | wm::WM_XBUTTONDOWN
            | wm::WM_MOUSEWHEEL => true,
            wm::WM_KEYDOWN | wm::WM_SYSKEYDOWN => (lparam & (1 << 30)) == 0,
            wm::WM_MOUSEMOVE => {
                let pos = ((lparam & 0xFFFF) as i16, ((lparam >> 16) & 0xFFFF) as i16);
                let prev = PAD_LAST_MOUSE.with(Cell::get);
                let accum = PAD_MOUSE_ACCUM.with(Cell::get);
                let (next_pos, next_accum, woke) = deliberate_mouse_move(prev, accum, pos);
                PAD_LAST_MOUSE.with(|c| c.set(next_pos));
                PAD_MOUSE_ACCUM.with(|c| c.set(next_accum));
                woke
            }
            _ => false,
        };
        if kbm_wake {
            PAD_ACTIVE.store(false, Ordering::Release);
            restore_cursor_for_pad(true);
        }
    }

    let pad_active = PAD_ACTIVE.load(Ordering::Acquire);
    if !menu_open && native_controls() && key_fresh_down {
        if wparam == 0x74 /* VK_F5 */ {
            let unlocked = !MOD_MENU_UNLOCK.fetch_xor(true, Ordering::AcqRel);
            tracing::info!(unlocked, "truekeys: mod-menu cursor unlock toggled (F5)");
        } else if wparam == 0x75 /* VK_F6 */ {
            let unlocked = !MANUAL_UNLOCK.fetch_xor(true, Ordering::AcqRel);
            let desired = desired_tk_suspend(
                true,
                false,
                pause_open,
                pad_active,
                holding,
                MOD_MENU_UNLOCK.load(Ordering::Acquire),
                unlocked,
            );
            sync_truekeys_suspend(hwnd, desired);
            tracing::info!(unlocked, "truekeys: cursor unlock toggled (F6)");
            return 0;
        }
    }

    let desired = desired_tk_suspend(
        native_controls(),
        menu_open,
        pause_open,
        pad_active,
        holding,
        MOD_MENU_UNLOCK.load(Ordering::Acquire),
        MANUAL_UNLOCK.load(Ordering::Acquire),
    );
    if !(message == wm::WM_INPUT && TK_SUSPEND_STATE.load(Ordering::Acquire) == desired as u8) {
        sync_truekeys_suspend(hwnd, desired);
    }

    let cur_state = TkSuspend::from_u8(TK_SUSPEND_STATE.load(Ordering::Acquire));
    if menu_open {
        if let Some(res) = super::mnk::settings_message(hwnd, message, wparam, lparam) {
            return res;
        }
    }
    if menu_open {
        match message {
            wm::WM_INPUT => {
                // SAFETY: default raw input cleanup without forwarding to TrueKeys.
                return unsafe { wm::DefWindowProcW(hwnd, message, wparam, lparam) };
            }
            wm::WM_ACTIVATE if (wparam & 0xFFFF) != wm::WA_INACTIVE as usize => {
                // Keep borderless Z-order / fullscreen state synced without letting
                // TrueKeys re-lock the cursor while F10 is open.
                larp_gpu::alt_enter(hwnd.cast(), message, wparam, lparam);
                // SAFETY: valid WndProc arguments passed through by OS.
                return unsafe { wm::DefWindowProcW(hwnd, message, wparam, lparam) };
            }
            wm::WM_SETFOCUS => {
                larp_gpu::alt_enter(hwnd.cast(), message, wparam, lparam);
                return 0;
            }
            _ => {}
        }
    } else if cur_state != TkSuspend::Active {
        match message {
            wm::WM_MOUSEACTIVATE => {
                return wm::MA_ACTIVATE as isize;
            }
            wm::WM_MOUSEMOVE => {
                // Keep cursor free and visible for ESC pause menu & mod menus while letting
                // mouse coordinates reach downstream menu hooks.
                ensure_cursor_unclipped_and_visible();
            }
            wm::WM_SETCURSOR if (lparam & 0xFFFF) as u16 == wm::HTCLIENT as u16 => {
                unclip_and_show_cursor();
                return 1;
            }
            wm::WM_INPUT if cur_state == TkSuspend::Full => {
                // SAFETY: default raw input cleanup so camera stays still while using a mod menu.
                return unsafe { wm::DefWindowProcW(hwnd, message, wparam, lparam) };
            }
            wm::WM_ACTIVATE
                if cur_state == TkSuspend::Full
                    && (wparam & 0xFFFF) != wm::WA_INACTIVE as usize =>
            {
                larp_gpu::alt_enter(hwnd.cast(), message, wparam, lparam);
                // SAFETY: valid WndProc arguments passed through by OS.
                return unsafe { wm::DefWindowProcW(hwnd, message, wparam, lparam) };
            }
            wm::WM_SETFOCUS if cur_state == TkSuspend::Full => {
                larp_gpu::alt_enter(hwnd.cast(), message, wparam, lparam);
                return 0;
            }
            _ => {}
        }
    } else if native_controls() && pad_active {
        if message == wm::WM_SETCURSOR && (lparam & 0xFFFF) as u16 == wm::HTCLIENT as u16 {
            hide_cursor_for_pad();
            return 1;
        }
    }

    let res = forward_overlay_chain(hwnd, message, wparam, lparam, None);
    // TrueKeys v0.5.2 unconditionally un-hides the arrow on `state == "menu"`
    // (map / pause) via `WM_APP_SYNC_CURSOR` without checking controller mode.
    // Re-hide immediately after forwarding while the controller owns input.
    if native_controls()
        && !menu_open
        && PAD_ACTIVE.load(Ordering::Acquire)
        && TkSuspend::from_u8(TK_SUSPEND_STATE.load(Ordering::Acquire)) == TkSuspend::Active
        && !matches!(message, wm::WM_KILLFOCUS | wm::WM_NCDESTROY)
        && !(message == wm::WM_ACTIVATE && (wparam & 0xFFFF) == wm::WA_INACTIVE as usize)
        && unsafe { wm::GetForegroundWindow() } == hwnd
    {
        hide_cursor_for_pad();
    }
    res
}

/// Ensures our overlay WndProc guard sits on top of TrueKeys's subclass so F10
/// and F6 can suspend TrueKeys's cursor clip/lock cleanly.
pub(crate) fn ensure_overlay_guard(hwnd: *mut std::ffi::c_void) {
    #[cfg(all(windows, not(test)))]
    {
        use windows_sys::Win32::Foundation::{GetLastError, HWND, SetLastError};
        use windows_sys::Win32::UI::WindowsAndMessaging as wm;

        let hwnd = hwnd as HWND;
        if hwnd.is_null() || !native_controls() {
            return;
        }
        TRACKED_HWND.store(hwnd as usize, Ordering::Release);
        let ours = overlay_guard_proc as *const () as isize;
        let presenter_base = larp_gpu::presenter_window_proc_addr() as isize;
        let hle_base = crate::modules::lifecycle::window_proc_addr() as isize;
        // SAFETY: `hwnd` is a live window on this UI thread.
        let current = unsafe { wm::GetWindowLongPtrW(hwnd, wm::GWLP_WNDPROC) };
        if current == 0 || current == ours || current == presenter_base || current == hle_base {
            return;
        }
        let key = hwnd as usize;
        let depth = {
            let mut stacks = overlay_stacks().lock().unwrap_or_else(|e| e.into_inner());
            let stack = stacks.entry(key).or_default();
            if stack.contains(&current) {
                return;
            }
            stack.push(current);
            // SAFETY: installs our `extern "system"` callback `ours` above the external hook.
            let replaced = unsafe {
                SetLastError(0);
                wm::SetWindowLongPtrW(hwnd, wm::GWLP_WNDPROC, ours)
            };
            if replaced == 0 && unsafe { GetLastError() } != 0 {
                stack.pop();
                return;
            }
            if replaced != 0 && replaced != current && replaced != ours
                && let Some(last) = stack.last_mut()
            {
                *last = replaced;
            }
            stack.len()
        };
        OVERLAY_GUARD_INSTALLED.store(true, Ordering::Release);
        static GUARD_HB: AtomicBool = AtomicBool::new(false);
        if !GUARD_HB.swap(true, Ordering::Relaxed) {
            tracing::info!(
                hwnd = format_args!("{key:#x}"),
                depth,
                "truekeys: installed overlay WndProc guard above external subclass (first)"
            );
        }
    }
    #[cfg(not(all(windows, not(test))))]
    let _ = hwnd;
}

#[cfg(all(windows, not(test)))]
fn post_sync(hwnd: windows_sys::Win32::Foundation::HWND) {
    if !hwnd.is_null() && !SYNC_POSTED.swap(true, Ordering::AcqRel) {
        // SAFETY: `PostMessageW` is thread-safe; `overlay_guard_proc` runs on the UI thread.
        if unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(hwnd, WM_TK_SYNC, 0, 0)
        } == 0
        {
            SYNC_POSTED.store(false, Ordering::Release);
        }
    }
}

/// Called when a host controller connects (boot, late hot-plug, or reconnect after
/// disconnect). For reconnects or late connects after the window exists, marks controller
/// mode active and asks the UI thread to leave `MenuLoop` and hide any lingering
/// pause/map cursor. Boot-time connects leave `PAD_ACTIVE` unset until actual pad input.
pub(crate) fn note_pad_connected(reconnected: bool) {
    #[cfg(all(windows, not(test)))]
    {
        let hwnd = TRACKED_HWND.load(Ordering::Acquire) as windows_sys::Win32::Foundation::HWND;
        if reconnected || !hwnd.is_null() {
            PAD_ACTIVE.store(true, Ordering::Release);
            if native_controls() {
                post_sync(hwnd);
            }
        }
    }
    #[cfg(not(all(windows, not(test))))]
    if reconnected {
        PAD_ACTIVE.store(true, Ordering::Release);
    }
}

/// Syncs TrueKeys cursor suspension from the input poll thread (F10 settings
/// menu, pipeline compile hold, or native ESC pause menu). Always marshals the
/// Win32 cursor/WndProc transition onto the window UI thread via `WM_TK_SYNC`
/// because `ShowCursor` display counts are per-thread on Windows.
pub(crate) fn sync_menu_state(menu_open: bool, pause_open: bool, pad_pressed: bool, key_pressed: bool) {
    let prev_pause = PAUSE_OPEN.swap(pause_open, Ordering::AcqRel);
    let prev_pad = PAD_ACTIVE.load(Ordering::Acquire);
    let pad_active = if pad_pressed {
        PAD_ACTIVE.store(true, Ordering::Release);
        true
    } else if key_pressed {
        PAD_ACTIVE.store(false, Ordering::Release);
        false
    } else {
        prev_pad
    };
    #[cfg(all(windows, not(test)))]
    {
        if !native_controls() {
            return;
        }
        let hwnd = TRACKED_HWND.load(Ordering::Acquire) as windows_sys::Win32::Foundation::HWND;
        if hwnd.is_null() {
            return;
        }
        let holding = larp_gpu::pipeline::holding_input();
        let desired = desired_tk_suspend(
            true,
            menu_open,
            pause_open,
            pad_active,
            holding,
            MOD_MENU_UNLOCK.load(Ordering::Acquire),
            MANUAL_UNLOCK.load(Ordering::Acquire),
        );
        if holding && desired == TkSuspend::MenuLoop {
            static HOLD_UNLOCK_HB: AtomicBool = AtomicBool::new(false);
            if !HOLD_UNLOCK_HB.swap(true, Ordering::Relaxed) {
                tracing::info!("truekeys: unlocked cursor while compiling pipelines (MenuLoop)");
            }
        }
        if pause_open && desired == TkSuspend::MenuLoop {
            static PAUSE_UNLOCK_HB: AtomicBool = AtomicBool::new(false);
            if !PAUSE_UNLOCK_HB.swap(true, Ordering::Relaxed) {
                tracing::info!("truekeys: unlocked cursor for ESC pause menu / mod menus (MenuLoop)");
            }
        }
        let cursor_sync_needed = desired as u8 != TK_SUSPEND_STATE.load(Ordering::Acquire)
            || pad_active != prev_pad
            || (pause_open && !prev_pause && pad_active);
        if cursor_sync_needed {
            post_sync(hwnd);
        }
    }
    #[cfg(not(all(windows, not(test))))]
    let _ = (menu_open, prev_pause, pad_active);
}

/// Handles `F6` manual cursor unlock while TrueKeys owns gameplay controls.
pub(crate) fn toggle_f6_unlock(hwnd: *mut std::ffi::c_void) -> bool {
    #[cfg(all(windows, not(test)))]
    {
        if !native_controls() {
            return false;
        }
        let unlocked = !MANUAL_UNLOCK.fetch_xor(true, Ordering::AcqRel);
        let desired = desired_tk_suspend(
            true,
            super::f10_open(),
            PAUSE_OPEN.load(Ordering::Acquire),
            PAD_ACTIVE.load(Ordering::Acquire),
            larp_gpu::pipeline::holding_input(),
            MOD_MENU_UNLOCK.load(Ordering::Acquire),
            unlocked,
        );
        sync_truekeys_suspend(hwnd as windows_sys::Win32::Foundation::HWND, desired);
        tracing::info!(unlocked, "truekeys: cursor unlock toggled (F6)");
        true
    }
    #[cfg(not(all(windows, not(test))))]
    {
        let _ = hwnd;
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truekeys_name_detection_matches_dll_or_asi() {
        assert_eq!(find_truekeys_in_names(&["other.dll", "truekeys.ini"]), None);
        assert_eq!(
            find_truekeys_in_names(&["foo.dll", "TrueKeys.asi"]),
            Some("TrueKeys.asi".to_owned())
        );
        assert_eq!(
            find_truekeys_in_names(&["truekeys.dll"]),
            Some("truekeys.dll".to_owned())
        );
    }

    #[test]
    fn suspend_state_prioritizes_menu_mod_manual_then_kbm_pause_or_hold() {
        assert_eq!(desired_tk_suspend(false, true, true, false, true, true, true), TkSuspend::Active);
        assert_eq!(desired_tk_suspend(true, true, false, true, false, false, false), TkSuspend::Full);
        assert_eq!(desired_tk_suspend(true, true, true, true, true, true, true), TkSuspend::Full);
        assert_eq!(desired_tk_suspend(true, false, false, true, false, true, false), TkSuspend::Full);
        assert_eq!(desired_tk_suspend(true, false, false, true, false, false, true), TkSuspend::Full);
        // Pause/map opens MenuLoop for KBM, but stays Active when controller owns input.
        assert_eq!(desired_tk_suspend(true, false, true, false, false, false, false), TkSuspend::MenuLoop);
        assert_eq!(desired_tk_suspend(true, false, true, true, false, false, false), TkSuspend::Active);
        assert_eq!(desired_tk_suspend(true, false, false, true, true, false, false), TkSuspend::MenuLoop);
        assert_eq!(desired_tk_suspend(true, false, false, false, false, false, false), TkSuspend::Active);
    }

    #[test]
    fn deliberate_mouse_move_ignores_desk_vibration_and_warps_but_wakes_on_real_motion() {
        let (p, a, woke) = deliberate_mouse_move(None, 0, (500, 500));
        assert!(!woke && p == Some((500, 500)) && a == 0);
        // Tiny 2px desk jitter stays in controller mode.
        let (p, a, woke) = deliberate_mouse_move(p, a, (501, 501));
        assert!(!woke && a == 2);
        // Large center warp (> 400px) is ignored.
        let (p, a, woke) = deliberate_mouse_move(p, a, (1280, 720));
        assert!(!woke && a == 2);
        // Real mouse move crosses threshold and wakes KBM cursor.
        let (_p, a, woke) = deliberate_mouse_move(p, a, (1292, 720));
        assert!(woke && a == 0);
    }

    #[test]
    fn v052_patch_table_matches_signatures_and_opt_out_parses() {
        assert!(pad_patch_allowed(None));
        assert!(pad_patch_allowed(Some("1")));
        assert!(pad_patch_allowed(Some("true")));
        assert!(!pad_patch_allowed(Some("0")));
        assert!(!pad_patch_allowed(Some(" off ")));
        assert!(!pad_patch_allowed(Some("FALSE")));
        assert!(!pad_patch_allowed(Some("no")));

        let mut buf = vec![0u8; TK_V052_MIN_IMAGE_SIZE];
        for &(rva, bytes) in TK_V052_SIGNATURES {
            buf[rva..rva + bytes.len()].copy_from_slice(bytes);
        }
        assert!(v052_signatures_match(buf.len(), |rva, exp| &buf[rva..rva + exp.len()] == exp));
        assert!(!v052_signatures_match(buf.len() - 1, |rva, exp| &buf[rva..rva + exp.len()] == exp));

        // Every patch's original bytes must match the synthetic signature buffer and preserve length.
        for &(rva, orig, patch) in TK_V052_PATCHES {
            assert_eq!(orig.len(), patch.len());
            assert_eq!(&buf[rva..rva + orig.len()], orig);
        }
        // Flipping one signature byte rejects the image.
        buf[0x55834] ^= 0x01;
        assert!(!v052_signatures_match(buf.len(), |rva, exp| &buf[rva..rva + exp.len()] == exp));

        // Runtime globals stay 4-byte aligned where read as AtomicI32.
        assert_eq!(TK_V052_DROP_HOST_PAD_RVA % 4, 0);
        assert_eq!(TK_V052_PAD_ACTIVE_RVA % 4, 0);
        assert_eq!(TK_V052_MOUSE_MOVED_RVA % 4, 0);
        assert!(TK_V052_MOUSE_MOVED_RVA + 4 <= TK_V052_MIN_IMAGE_SIZE);
    }
}

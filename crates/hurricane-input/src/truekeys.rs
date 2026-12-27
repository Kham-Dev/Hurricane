//! Runtime controller-switch integration for bundled `truekeys.dll` (`v0.6.2`).
//!
//! In `truekeys.dll` v0.6.2, controller mode filters mouse jitter with a 40-count / 300 ms
//! accumulator, but KB+M mode still treats any 2-count mouse jitter as active KB+M input and
//! resets `last_kbm_ms`, leaving `DROP_HOST_PAD = 1` on high-DPI mice. Signature-verifying the
//! mapped image and sharing the 40-count filter across both modes plus nudging `PAD_ACTIVE` on
//! live physical controller input makes KB+M <-> controller switching seamless in Native DX12.

use std::sync::atomic::{AtomicBool, AtomicUsize};
#[cfg(all(windows, not(test)))]
use std::sync::atomic::{AtomicI32, AtomicU8, AtomicU32, AtomicU64, Ordering};
#[cfg(all(windows, not(test)))]
use std::sync::OnceLock;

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

// Verified RIP-relative RVAs and exact instruction signatures for `truekeys.dll` v0.6.2
// (`SizeOfImage = 0x2be000`, `ImageBase = 0x180000000`). Any mismatch cleanly skips patching.
const TK_V062_MIN_IMAGE_SIZE: usize = 0x2be000;
const TK_V062_HOST_PAD_RVA: usize = 0x29d7e7;
const TK_V062_LAST_KBM_MS_RVA: usize = 0x29da20;
const TK_V062_MOUSE_WIN_MS_RVA: usize = 0x29da28;
const TK_V062_MOUSE_ACCUM_RVA: usize = 0x29da30;
const TK_V062_CUR_IS_CTRL_RVA: usize = 0x29da34;
const TK_V062_FLAG_PAD_HOOKS_RVA: usize = 0x29dd36;
const TK_V062_FLAG_INPUT_UPDATE_RVA: usize = 0x29dd37;
const TK_V062_WARNED_ONCE_RVA: usize = 0x29dd72;
const TK_V062_DROP_HOST_PAD_RVA: usize = 0x29fbe4;
const TK_V062_PAD_ACTIVE_RVA: usize = 0x29fbe8;
const TK_V062_GAME_BASE_RVA: usize = 0x29fd98;
const TK_V062_MOUSE_MOVED_RVA: usize = 0x2b7db8;
const TK_GAME_SIG_RVA: usize = 0x97c37c;
const TK_GAME_SIG_BYTES: [u8; 7] = [0x80, 0x3d, 0xce, 0xed, 0x1f, 0x0a, 0x01];
const TK_GAME_KBD_BUF_RVA: usize = 0x9ab17e8;
const TK_GAME_KBD_IDX_RVA: usize = 0x9ab1ae8;

const TK_V062_SIGNATURES: &[(usize, &[u8])] = &[
    // `mov esi, 0; xchg [PAD_ACTIVE], esi; xor r15d, r15d; xchg [MOUSE_MOVED], r15d`
    (
        0x5757a,
        &[
            0xbe, 0x00, 0x00, 0x00, 0x00, 0x87, 0x35, 0x63, 0x86, 0x24, 0x00, 0x45, 0x31, 0xff,
            0x44, 0x87, 0x3d, 0x29, 0x08, 0x26, 0x00,
        ],
    ),
    // `movzx eax, byte ptr [CUR_IS_CTRL]; test al, al; je 0x57737`
    (
        0x5769d,
        &[
            0x0f, 0xb6, 0x05, 0x90, 0x63, 0x24, 0x00, 0x84, 0xc0, 0x0f, 0x84, 0x8b, 0x00, 0x00,
            0x00,
        ],
    ),
    // `cmp r15d, 2; jmp 0x578d1`
    (0x57737, &[0x41, 0x83, 0xff, 0x02, 0xe9, 0x91, 0x01, 0x00, 0x00]),
    // 40-count (`0x28`) mouse movement accumulator in `MOUSE_ACCUM`.
    (
        0x578b6,
        &[
            0x44, 0x03, 0x3d, 0x73, 0x61, 0x24, 0x00, 0xb9, 0xff, 0xff, 0xff, 0xff, 0x44, 0x0f,
            0x42, 0xf9, 0x44, 0x89, 0x3d, 0x63, 0x61, 0x24, 0x00, 0x41, 0x83, 0xff, 0x28, 0x0f,
            0x93, 0xc1,
        ],
    ),
    // `mov [DROP_HOST_PAD], eax`
    (0x742ca, &[0x89, 0x05, 0x14, 0xb9, 0x22, 0x00]),
];

// `(rva, original_bytes, patched_bytes)` for `truekeys.dll` v0.6.2.
// NOPs `je 0x57737` so KB+M mode shares controller mode's 40-count / 300 ms mouse filter
// without clobbering `al` (previous `CUR_IS_CTRL`).
const TK_V062_PATCH: (usize, &[u8], &[u8]) =
    (0x576a6, &[0x0f, 0x84, 0x8b, 0x00, 0x00, 0x00], &[0x90; 6]);

fn pad_patch_allowed(value: Option<&str>) -> bool {
    !value.is_some_and(|v| {
        matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no")
    })
}

fn v062_signatures_match<F: Fn(usize, &[u8]) -> bool>(size: usize, matches_at: F) -> bool {
    if size < TK_V062_MIN_IMAGE_SIZE {
        return false;
    }
    TK_V062_SIGNATURES.iter().all(|&(rva, expected)| {
        rva.checked_add(expected.len()).is_some_and(|end| end <= size) && matches_at(rva, expected)
    })
}

#[cfg(all(windows, not(test)))]
unsafe fn write_code_patch(ptr: *mut u8, bytes: &[u8]) -> bool {
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    let mut old_protect = 0u32;
    // SAFETY: caller guarantees `ptr..ptr + bytes.len()` lies inside the mapped `truekeys.dll`
    // image before its DllMain / worker threads execute.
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

/// Registers a mapped `bin\truekeys\truekeys.dll` image before `DllMain` runs.
/// Prefers the clean Hurricane C-ABI exports on bundled `v0.6.3+` builds (which already include
/// the 40-count mouse jitter filter in KB+M mode), and falls back to the `v0.6.2` byte-signature
/// patch for external stock DLLs (opt-out via `LARP_TRUEKEYS_PAD_PATCH=0`).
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
        if size < TK_V062_MIN_IMAGE_SIZE {
            return;
        }
        // SAFETY: `base..base + size` is the freshly mapped `truekeys.dll` image owned by the host.
        let matched = v062_signatures_match(size, |rva, expected| unsafe {
            std::slice::from_raw_parts((base + rva) as *const u8, expected.len()) == expected
        });
        if !matched {
            tracing::info!(
                base = format_args!("{base:#x}"),
                size = format_args!("{size:#x}"),
                "truekeys: runtime image did not match v0.6.2 signature; skipping seamless-switch patch"
            );
            return;
        }
        TK_IMAGE_BASE.store(base, Ordering::Release);
        let asked = std::env::var_os("LARP_TRUEKEYS_PAD_PATCH");
        let asked_str = asked.as_deref().map(|v| v.to_string_lossy());
        if !pad_patch_allowed(asked_str.as_deref()) {
            tracing::info!(
                "truekeys: seamless controller-switch patch disabled via LARP_TRUEKEYS_PAD_PATCH={}",
                asked_str.as_deref().unwrap_or_default().trim()
            );
            return;
        }
        let (rva, _orig, patch) = TK_V062_PATCH;
        // SAFETY: signature-verified `.text` offset inside the mapped `truekeys.dll` image.
        if !unsafe { write_code_patch((base + rva) as *mut u8, patch) } {
            tracing::warn!(
                rva = format_args!("{rva:#x}"),
                "truekeys: VirtualProtect failed while applying v0.6.2 seamless-switch patch"
            );
            return;
        }
        TK_PATCH_ACTIVE.store(true, Ordering::Release);
        static PATCH_HB: AtomicBool = AtomicBool::new(false);
        if !PATCH_HB.swap(true, Ordering::Relaxed) {
            tracing::info!(
                base = format_args!("{base:#x}"),
                "truekeys: applied v0.6.2 seamless controller-switch patch (40-count mouse jitter filter in KB+M mode)"
            );
        }
    }
    #[cfg(not(all(windows, not(test))))]
    let _ = (base, size);
}

/// Returns `true` when bundled `truekeys.dll` reports the full-screen World Map is open.
pub(crate) fn is_map_open() -> bool {
    #[cfg(all(windows, not(test)))]
    {
        if !crate::native_controls() {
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

/// Backdates TrueKeys `v0.6.2`'s `last_kbm_ms` (`0x29da20`) when a phantom/stuck keyboard key
/// is suppressed during deliberate controller input so TrueKeys switches to controller on the
/// very next frame instead of waiting behind the stale held-key timestamp.
pub(crate) fn clear_kbm_cooldown_for_stuck_key() {
    #[cfg(all(windows, not(test)))]
    {
        if !crate::native_controls() {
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
        // SAFETY: `base` passed full `v0.6.2` signature verification; `TK_V062_LAST_KBM_MS_RVA`
        // (`0x29da20`) is an 8-byte aligned `u64` millisecond timestamp.
        unsafe {
            let cell = AtomicU64::from_ptr((base + TK_V062_LAST_KBM_MS_RVA) as *mut u64);
            let cur = cell.load(Ordering::Acquire);
            cell.store(cur.saturating_sub(1000), Ordering::Release);
        }
    }
}

/// Nudges TrueKeys's pad-active flag on live physical gamepad input (including light
/// stick/trigger deflection `>= 0.25`) so controller prompts and input ownership switch
/// reliably without waiting for TrueKeys's 0.50 axis threshold.
pub(crate) fn notify_pad_input(buttons: u32, max_axis: f32) {
    #[cfg(all(windows, not(test)))]
    {
        if !crate::native_controls() {
            return;
        }
        let notify_fn = TK_FN_NOTIFY_PAD.load(Ordering::Acquire);
        if notify_fn != 0 {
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
        // SAFETY: `base` passed full `v0.6.2` signature verification; `TK_V062_PAD_ACTIVE_RVA`
        // (`0x29fbe8`) is the 4-byte aligned `i32` flag atomically swapped each frame by TrueKeys.
        let prev_pad_flag = unsafe {
            AtomicI32::from_ptr((base + TK_V062_PAD_ACTIVE_RVA) as *mut i32)
                .swap(1, Ordering::AcqRel)
        };
        static NUDGE_HB: AtomicBool = AtomicBool::new(false);
        if !NUDGE_HB.swap(true, Ordering::Relaxed) {
            tracing::info!(
                patch_active = TK_PATCH_ACTIVE.load(Ordering::Acquire),
                "truekeys: nudged v0.6.2 pad-active flag on live controller input (first)"
            );
        }
        // SAFETY: `TK_V062_CUR_IS_CTRL_RVA` (`0x29da34`) is a 1-byte global inside the verified image.
        let cur = unsafe {
            AtomicU8::from_ptr((base + TK_V062_CUR_IS_CTRL_RVA) as *mut u8).load(Ordering::Acquire)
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
        // SAFETY: `base` passed full `v0.6.2` signature verification; all RVAs verified against PE.
        unsafe {
            let rd_u8 = |rva: usize| ((base + rva) as *const u8).read_volatile();
            let rd_u32 = |rva: usize| ((base + rva) as *const u32).read_unaligned();
            let rd_u64 = |rva: usize| ((base + rva) as *const u64).read_unaligned();
            let host_pad = rd_u8(TK_V062_HOST_PAD_RVA);
            let flag_pad_hooks = rd_u8(TK_V062_FLAG_PAD_HOOKS_RVA);
            let flag_input_update = rd_u8(TK_V062_FLAG_INPUT_UPDATE_RVA);
            let warned_once = rd_u8(TK_V062_WARNED_ONCE_RVA);
            let drop_pad = rd_u32(TK_V062_DROP_HOST_PAD_RVA) as i32;
            let mouse_moved = rd_u32(TK_V062_MOUSE_MOVED_RVA) as i32;
            let mouse_accum = rd_u32(TK_V062_MOUSE_ACCUM_RVA);
            let last_kbm_ms = rd_u64(TK_V062_LAST_KBM_MS_RVA);
            let mouse_win_ms = rd_u64(TK_V062_MOUSE_WIN_MS_RVA);
            let patch_byte = rd_u8(TK_V062_PATCH.0);
            let game_base = rd_u64(TK_V062_GAME_BASE_RVA) as usize;
            let mut game_sig_ok = false;
            let mut io_kbd_down = Vec::new();
            if game_base != 0 {
                let sig = std::slice::from_raw_parts((game_base + TK_GAME_SIG_RVA) as *const u8, 7);
                game_sig_ok = sig == TK_GAME_SIG_BYTES;
                let idx = ((game_base + TK_GAME_KBD_IDX_RVA) as *const u32).read_volatile() & 1;
                let buf = std::slice::from_raw_parts(
                    (game_base + TK_GAME_KBD_BUF_RVA + (idx as usize) * 256) as *const u8,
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
                prev_pad_flag,
                cur_is_ctrl = cur,
                drop_pad,
                host_pad,
                flag_pad_hooks,
                flag_input_update,
                warned_once,
                game_sig_ok,
                mouse_moved,
                mouse_accum,
                last_kbm_ms,
                mouse_win_ms,
                async_mouse = format_args!("{async_mouse:#x}"),
                io_kbd_down = ?io_kbd_down,
                patch_byte = format_args!("{patch_byte:#04x}"),
                "truekeys: controller input seen while still in KBM mode (v0.6.2 arbitrator snapshot)"
            );
        }
    }
    #[cfg(not(all(windows, not(test))))]
    let _ = (
        buttons,
        max_axis,
        &TK_IMAGE_BASE,
        &TK_PATCH_ACTIVE,
        &TK_FN_NOTIFY_PAD,
        &TK_FN_CLEAR_COOLDOWN,
        TK_V062_HOST_PAD_RVA,
        TK_V062_LAST_KBM_MS_RVA,
        TK_V062_MOUSE_WIN_MS_RVA,
        TK_V062_MOUSE_ACCUM_RVA,
        TK_V062_CUR_IS_CTRL_RVA,
        TK_V062_FLAG_PAD_HOOKS_RVA,
        TK_V062_FLAG_INPUT_UPDATE_RVA,
        TK_V062_WARNED_ONCE_RVA,
        TK_V062_DROP_HOST_PAD_RVA,
        TK_V062_PAD_ACTIVE_RVA,
        TK_V062_GAME_BASE_RVA,
        TK_V062_MOUSE_MOVED_RVA,
        TK_GAME_SIG_RVA,
        TK_GAME_SIG_BYTES,
        TK_GAME_KBD_BUF_RVA,
        TK_GAME_KBD_IDX_RVA,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v062_signature_check_and_opt_out() {
        assert!(pad_patch_allowed(None));
        assert!(pad_patch_allowed(Some("1")));
        assert!(pad_patch_allowed(Some("on")));
        assert!(!pad_patch_allowed(Some("0")));
        assert!(!pad_patch_allowed(Some("off")));
        assert!(!pad_patch_allowed(Some(" false ")));

        let mut img = vec![0u8; TK_V062_MIN_IMAGE_SIZE];
        for &(rva, bytes) in TK_V062_SIGNATURES {
            img[rva..rva + bytes.len()].copy_from_slice(bytes);
        }
        assert!(v062_signatures_match(img.len(), |rva, exp| &img[rva..rva + exp.len()] == exp));
        assert!(!v062_signatures_match(TK_V062_MIN_IMAGE_SIZE - 1, |rva, exp| &img[rva..rva + exp.len()] == exp));

        // Corrupting any signature byte cleanly rejects patching.
        img[TK_V062_PATCH.0] ^= 0xff;
        assert!(!v062_signatures_match(img.len(), |rva, exp| &img[rva..rva + exp.len()] == exp));
    }

    #[test]
    fn v062_patch_bytes_align_with_signature() {
        let (rva, orig, patch) = TK_V062_PATCH;
        assert_eq!(orig.len(), patch.len());
        assert_eq!(patch, &[0x90; 6]);
        let (sig_rva, sig_bytes) = TK_V062_SIGNATURES[1];
        let offset = rva - sig_rva;
        assert_eq!(&sig_bytes[offset..offset + orig.len()], orig);
    }
}

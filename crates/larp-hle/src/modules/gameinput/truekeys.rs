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
use std::sync::Mutex;
use std::sync::OnceLock;

static NATIVE_CONTROLS: AtomicBool = AtomicBool::new(false);
static OVERLAY_GUARD_INSTALLED: AtomicBool = AtomicBool::new(false);
static TRACKED_HWND: AtomicUsize = AtomicUsize::new(0);
static TK_SUSPEND_STATE: AtomicU8 = AtomicU8::new(0);
static PAUSE_OPEN: AtomicBool = AtomicBool::new(false);
static MOD_MENU_UNLOCK: AtomicBool = AtomicBool::new(false);
static MANUAL_UNLOCK: AtomicBool = AtomicBool::new(false);
#[cfg(all(windows, not(test)))]
static SYNC_POSTED: AtomicBool = AtomicBool::new(false);
#[cfg(all(windows, not(test)))]
const WM_TK_SYNC: u32 = windows_sys::Win32::UI::WindowsAndMessaging::WM_APP + 0x55;

thread_local! {
    static IN_SYNTHETIC_TK_MSG: Cell<bool> = const { Cell::new(false) };
    static OVERLAY_IN_FLIGHT: std::cell::RefCell<Vec<(usize, u32, usize, isize, usize)>> =
        const { std::cell::RefCell::new(Vec::new()) };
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
        MOD_MENU_UNLOCK.store(false, Ordering::Release);
        MANUAL_UNLOCK.store(false, Ordering::Release);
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

fn desired_tk_suspend(
    native: bool,
    menu_open: bool,
    pause_open: bool,
    holding: bool,
    mod_menu_unlock: bool,
    manual_unlock: bool,
) -> TkSuspend {
    if !native {
        TkSuspend::Active
    } else if menu_open || mod_menu_unlock || manual_unlock {
        TkSuspend::Full
    } else if pause_open || holding {
        TkSuspend::MenuLoop
    } else {
        TkSuspend::Active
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
fn unclip_and_show_cursor() {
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
        let desired = desired_tk_suspend(
            native_controls(),
            super::f10_open(),
            PAUSE_OPEN.load(Ordering::Acquire),
            larp_gpu::pipeline::holding_input(),
            MOD_MENU_UNLOCK.load(Ordering::Acquire),
            MANUAL_UNLOCK.load(Ordering::Acquire),
        );
        sync_truekeys_suspend(hwnd, desired);
        return 0;
    }

    let menu_open = super::f10_open();
    let pause_open = PAUSE_OPEN.load(Ordering::Acquire);
    let holding = larp_gpu::pipeline::holding_input();
    let key_fresh_down = message == wm::WM_KEYDOWN && (lparam & (1 << 30)) == 0;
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
        holding,
        MOD_MENU_UNLOCK.load(Ordering::Acquire),
        MANUAL_UNLOCK.load(Ordering::Acquire),
    );
    if !(message == wm::WM_INPUT && TK_SUSPEND_STATE.load(Ordering::Acquire) == desired as u8) {
        sync_truekeys_suspend(hwnd, desired);
    }

    let cur_state = TkSuspend::from_u8(TK_SUSPEND_STATE.load(Ordering::Acquire));
    if menu_open || larp_gpu::overlay::pause_dock_visible() {
        if let Some(res) = super::mnk::handle_f10_pointer_message(hwnd.cast(), message, wparam, lparam) {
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
                return 0;
            }
            _ => {}
        }
    }

    forward_overlay_chain(hwnd, message, wparam, lparam, None)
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
        let presenter_base = larp_gpu::presenter_window_proc_addr();
        let hle_base = crate::modules::lifecycle::window_proc_addr();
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

/// Syncs TrueKeys cursor suspension from the input poll thread (F10 settings
/// menu, pipeline compile hold, or native ESC pause menu). Always marshals the
/// Win32 cursor/WndProc transition onto the window UI thread via `WM_TK_SYNC`
/// because `ShowCursor` display counts are per-thread on Windows.
pub(crate) fn sync_menu_state(menu_open: bool, pause_open: bool) {
    PAUSE_OPEN.store(pause_open, Ordering::Release);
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
        if desired as u8 != TK_SUSPEND_STATE.load(Ordering::Acquire)
            && !SYNC_POSTED.swap(true, Ordering::AcqRel)
        {
            // SAFETY: `PostMessageW` is thread-safe; `overlay_guard_proc` runs on the UI thread.
            if unsafe {
                windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(hwnd, WM_TK_SYNC, 0, 0)
            } == 0
            {
                SYNC_POSTED.store(false, Ordering::Release);
            }
        }
    }
    #[cfg(not(all(windows, not(test))))]
    let _ = menu_open;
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
    fn suspend_state_prioritizes_menu_mod_manual_then_pause_or_hold() {
        assert_eq!(desired_tk_suspend(false, true, true, true, true, true), TkSuspend::Active);
        assert_eq!(desired_tk_suspend(true, true, false, false, false, false), TkSuspend::Full);
        assert_eq!(desired_tk_suspend(true, true, true, true, true, true), TkSuspend::Full);
        assert_eq!(desired_tk_suspend(true, false, false, false, true, false), TkSuspend::Full);
        assert_eq!(desired_tk_suspend(true, false, false, false, false, true), TkSuspend::Full);
        assert_eq!(desired_tk_suspend(true, false, true, false, false, false), TkSuspend::MenuLoop);
        assert_eq!(desired_tk_suspend(true, false, false, true, false, false), TkSuspend::MenuLoop);
        assert_eq!(desired_tk_suspend(true, false, false, false, false, false), TkSuspend::Active);
    }
}

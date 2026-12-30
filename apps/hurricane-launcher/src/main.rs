//! `Hurricane.exe`: Native zero-bloat Vice-styled desktop launcher.
//! Zero Electron, zero PowerShell console flash, DPI-aware Win32/GDI UI.

#![cfg_attr(not(test), windows_subsystem = "windows")]

// Export DirectX 12 Agility SDK 1.620 from Hurricane.exe so our startup GPU/ReBAR probe
// (`D3D12_FEATURE_D3D12_OPTIONS12` / `OPTIONS16`) reads exact hardware capabilities on all Windows builds.
#[repr(transparent)]
pub struct D3d12SdkPath(*const std::ffi::c_char);
// SAFETY: points to a static NUL-terminated ASCII string literal.
unsafe impl Sync for D3d12SdkPath {}

#[unsafe(no_mangle)]
#[used]
pub static D3D12SDKVersion: u32 = 620;

#[unsafe(no_mangle)]
#[used]
pub static D3D12SDKPath: D3d12SdkPath = D3d12SdkPath(c".\\bin\\D3D12\\".as_ptr());

mod config;
mod hw;
mod mods;
mod render;
mod rpc;
mod setup;
mod shaders;
mod thumbs;
mod updater;
mod zipio;

use std::ffi::{OsString, c_void};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
use windows_sys::Win32::Graphics::Gdi::{BeginPaint, EndPaint, InvalidateRect, PAINTSTRUCT, UpdateWindow};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Shell::{DragAcceptFiles, DragFinish, DragQueryFileW, HDROP};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, CS_HREDRAW, CS_VREDRAW, CW_USEDEFAULT, ChangeWindowMessageFilterEx, CreateWindowExW,
    DefWindowProcW, DispatchMessageW, GetClientRect, GetMessageW, GetSystemMetrics, GetWindowLongPtrW, GWLP_USERDATA,
    ICON_BIG, ICON_SMALL, IDC_ARROW, IDC_HAND, IDYES, IMAGE_ICON, IsIconic, KillTimer, LR_DEFAULTSIZE, LR_SHARED,
    LoadCursorW, LoadImageW, MB_ICONINFORMATION, MB_SETFOREGROUND, MB_YESNO, MINMAXINFO, MSG, MSGFLT_ALLOW,
    MessageBoxW, PostMessageW, PostQuitMessage, RegisterClassW, SIZE_MINIMIZED, SM_CXICON, SM_CXSCREEN, SM_CXSMICON,
    SM_CYICON, SM_CYSCREEN, SM_CYSMICON, SW_HIDE, SW_MINIMIZE, SW_RESTORE, SW_SHOW, SWP_NOACTIVATE, SWP_NOZORDER,
    SendMessageW, SetCursor, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow, TranslateMessage, WM_APP, WM_CHAR,
    WM_CREATE, WM_DESTROY, WM_DPICHANGED, WM_DROPFILES, WM_ERASEBKGND, WM_EXITSIZEMOVE, WM_GETMINMAXINFO, WM_KEYDOWN,
    WM_LBUTTONDOWN, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_SETCURSOR, WM_SETICON, WM_SIZE, WM_TIMER, WNDCLASSW,
    WS_CAPTION, WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_SYSMENU, WS_THICKFRAME,
};

use config::{BUILD_TAG, GraphicsPreset, LauncherConfig, restore_pgo_binary};
use hw::{HardwareInfo, HeapStatus, detect_hardware, probe_nvidia_heap};
use render::{
    Action, BASE_H, BASE_W, Canvas, HitRect, PICKER_VISIBLE_ROWS, PendingShaderChange, PickerState, RowId, RowKind,
    SetupGuideState, Tab, UiState, apply_inline_choice, apply_picker_index, apply_row_action, apply_row_id_action,
    apply_toggle_setting, picker_meta, reset_settings_subtab, reset_single_setting, rows_for_tab_all, rows_for_tab_full,
};
use updater::{ApplyResult, CheckOutcome, ReleaseInfo, UpdateState};

const WM_APP_REFRESH: u32 = WM_APP + 1;
const TIMER_DL_WATCH: usize = 101;
const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;
const DWMWA_CAPTION_COLOR: u32 = 35;
const WINDOW_STYLE: u32 = WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_MAXIMIZEBOX | WS_THICKFRAME;
const MIN_CLIENT_W: f32 = 760.0;
const MIN_CLIENT_H: f32 = 480.0;

#[link(name = "user32")]
unsafe extern "system" {
    fn AllowSetForegroundWindow(dw_process_id: u32) -> i32;
    fn SetProcessDpiAwarenessContext(value: isize) -> i32;
    fn GetDpiForWindow(hwnd: HWND) -> u32;
    fn AdjustWindowRectExForDpi(lprect: *mut RECT, dwstyle: u32, bmenu: i32, dwexstyle: u32, dpi: u32) -> i32;
}

#[link(name = "shell32")]
unsafe extern "system" {
    fn ShellExecuteW(
        hwnd: HWND,
        operation: *const u16,
        file: *const u16,
        parameters: *const u16,
        directory: *const u16,
        show_cmd: i32,
    ) -> isize;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn WaitForSingleObject(h_handle: *mut c_void, dw_milliseconds: u32) -> u32;
    fn GetExitCodeProcess(h_process: *mut c_void, lp_exit_code: *mut u32) -> i32;
    fn CloseHandle(h_object: *mut c_void) -> i32;
}

fn recommended_nv_heap_mb(vram_mb: u64) -> u32 {
    if vram_mb < 11_000 { 1024 } else { 2048 }
}

#[derive(Default)]
struct AsyncUpdates {
    heap_status: Option<HeapStatus>,
    heap_fix_outcome: Option<(HeapStatus, bool)>,
    setup_fix_result: Option<(String, bool, Option<RowId>)>,
    child_exit: Option<i32>,
    update_check: Option<(CheckOutcome, bool)>,
    update_progress: Option<String>,
    update_applied: Option<Result<ApplyResult, String>>,
    mod_catalog: Option<Vec<mods::CatalogMod>>,
    mod_remote_res: Option<(u64, Result<Vec<mods::BrowseMod>, String>)>,
    mod_thumbs: Vec<(String, thumbs::ThumbImage)>,
    mod_progress: Option<String>,
    mod_done: Option<Result<String, String>>,
    truekeys_done: Option<(Result<usize, String>, bool)>,
    shader_events: Vec<shaders::ShaderPrepEvent>,
}

struct App {
    hwnd: HWND,
    cfg: LauncherConfig,
    hw: HardwareInfo,
    ui: UiState,
    canvas: Canvas,
    hits: Vec<HitRect>,
    updates: Arc<Mutex<AsyncUpdates>>,
    nv_heap_prompted: bool,
    mod_fetch_gen: u64,
    mod_watching: Option<(String, String, std::time::SystemTime)>,
    rpc_stop: Option<Arc<AtomicBool>>,
    shader_prep_handle: Option<shaders::ShaderPrepHandle>,
    native_relaunch_pending: bool,
}

impl Drop for App {
    fn drop(&mut self) {
        if let Some(stop) = self.rpc_stop.take() {
            stop.store(true, Ordering::Release);
        }
        if let Some(handle) = self.shader_prep_handle.take() {
            handle.cancel();
        }
    }
}

fn has_standalone_rpc_mod(mods_dir: &Path) -> bool {
    let Ok(rd) = std::fs::read_dir(mods_dir) else {
        return false;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_file() {
            if p.file_name().and_then(|s| s.to_str()).is_some_and(|n| n.eq_ignore_ascii_case("vi_rpc.asi")) {
                return true;
            }
        } else if p.is_dir() {
            if let Ok(sub) = std::fs::read_dir(&p) {
                for e in sub.flatten() {
                    let sp = e.path();
                    if sp.is_file()
                        && sp.file_name().and_then(|s| s.to_str()).is_some_and(|n| n.eq_ignore_ascii_case("vi_rpc.asi"))
                    {
                        return true;
                    }
                }
            }
        }
    }
    false
}

impl App {
    fn spawn_and_watch_game(&mut self, allow_amd_cache_relaunch: bool) {
        let (resolved_eng, engine_note) = self.cfg.resolved_engine(&self.hw);
        match self.cfg.spawn_game_with_relaunch(&self.hw, allow_amd_cache_relaunch) {
            Ok((mut child, swapped_pgo)) => {
                let pid = child.id();
                self.ui.running_pid = Some(pid);
                self.ui.status_text = if swapped_pgo {
                    format!("Running PGO-Gen capture (PID {pid}) — close game after 2–3 min to flush")
                } else if resolved_eng == crate::config::ResolvedEngine::NativeDx12 {
                    format!("Running {BUILD_TAG} · Native DX12 Core (PID {pid}) — logging to logs\\play.log")
                } else if let Some(note) = engine_note {
                    format!("Running {BUILD_TAG} · Classic Core (PID {pid}) — {note}")
                } else {
                    format!("Running {BUILD_TAG} · Classic Core (PID {pid}) — logging to logs\\play.log")
                };
                self.ui.status_is_error = false;
                self.repaint();
                unsafe {
                    AllowSetForegroundWindow(pid);
                    ShowWindow(self.hwnd, SW_MINIMIZE);
                }

                let stop_rpc = Arc::new(AtomicBool::new(false));
                if let Some(prev) = self.rpc_stop.replace(Arc::clone(&stop_rpc)) {
                    prev.store(true, Ordering::Release);
                }
                if self.cfg.discord_rpc && !has_standalone_rpc_mod(&self.cfg.mods_dir()) {
                    rpc::spawn(pid, self.cfg.logs_dir(), Arc::clone(&stop_rpc));
                }

                let hwnd_raw = self.hwnd as usize;
                let updates = Arc::clone(&self.updates);
                let root = self.cfg.root_dir.clone();
                std::thread::spawn(move || {
                    let code = child.wait().ok().and_then(|s| s.code()).unwrap_or(-1);
                    stop_rpc.store(true, Ordering::Release);
                    if swapped_pgo {
                        restore_pgo_binary(&root);
                    }
                    {
                        let mut u = updates.lock().unwrap_or_else(|e| e.into_inner());
                        u.child_exit = Some(code);
                    }
                    unsafe {
                        PostMessageW(hwnd_raw as HWND, WM_APP_REFRESH, 0, 0);
                    }
                });
            }
            Err(e) => {
                self.ui.status_text = e;
                self.ui.status_is_error = true;
                self.repaint();
            }
        }
    }

    fn repaint(&mut self) {
        self.hits = self.canvas.paint(&self.cfg, &self.hw, &self.ui);
        unsafe {
            InvalidateRect(self.hwnd, std::ptr::null(), 0);
        }
    }

    fn resize_canvas(&mut self, w: u32, h: u32) {
        if w == 0 || h == 0 {
            return;
        }
        if self.canvas.size() == (w, h) {
            return;
        }
        if self.canvas.resize(w, h) {
            self.repaint();
        } else if let Some(fresh) = Canvas::new(w, h) {
            self.canvas = fresh;
            self.repaint();
        }
    }

    fn sync_canvas_to_client(&mut self) {
        if unsafe { IsIconic(self.hwnd) } != 0 {
            return;
        }
        let mut client = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        unsafe {
            GetClientRect(self.hwnd, &mut client);
        }
        let cw = (client.right - client.left).max(0) as u32;
        let ch = (client.bottom - client.top).max(0) as u32;
        if cw > 0 && ch > 0 && self.canvas.size() != (cw, ch) {
            self.resize_canvas(cw, ch);
        }
    }

    fn ensure_list_visible(&mut self) {
        let vis = self.canvas.list_visible_rows.max(1);
        if self.ui.selected < self.ui.list_scroll {
            self.ui.list_scroll = self.ui.selected;
        } else if self.ui.selected >= self.ui.list_scroll + vis {
            self.ui.list_scroll = self.ui.selected + 1 - vis;
        }
        self.ui.list_scroll = self.ui.list_scroll.min(self.canvas.list_max_scroll);
    }

    fn start_local_import(&mut self, picked: PathBuf) {
        if mods::is_mod_drop(&picked) {
            self.start_local_mod_install(picked);
            return;
        }
        if self.ui.running_pid.is_some() {
            self.ui.status_text = "Close the running game before importing an update".to_owned();
            self.ui.status_is_error = true;
            self.repaint();
            return;
        }
        if matches!(self.ui.update_state, UpdateState::Downloading(_)) {
            self.ui.status_text = "An update is already in progress — please wait".to_owned();
            self.ui.status_is_error = true;
            self.repaint();
            return;
        }
        let name = picked.file_name().and_then(|n| n.to_str()).unwrap_or("update").to_owned();
        self.ui.update_popup_open = false;
        self.ui.picker = None;
        self.ui.update_state = UpdateState::Downloading(format!("Importing {name}..."));
        self.ui.status_text = format!("Importing {name}...");
        self.ui.status_is_error = false;
        self.repaint();
        spawn_local_import(self.hwnd, self.cfg.root_dir.clone(), picked, Arc::clone(&self.updates));
    }

    fn start_local_mod_install(&mut self, picked: PathBuf) {
        if self.ui.running_pid.is_some() {
            self.ui.status_text = "Close the running game before installing mods".to_owned();
            self.ui.status_is_error = true;
            self.repaint();
            return;
        }
        if self.ui.mod_busy.is_some() {
            self.ui.status_text = "A mod install is already in progress — please wait".to_owned();
            self.ui.status_is_error = true;
            self.repaint();
            return;
        }
        let name = picked.file_name().and_then(|n| n.to_str()).unwrap_or("mod").to_owned();
        self.ui.update_popup_open = false;
        self.ui.picker = None;
        self.ui.tab = Tab::Mods;
        self.ui.selected = 0;
        self.ui.list_scroll = 0;
        let msg = format!("Installing {name}...");
        self.ui.mod_busy = Some(msg.clone());
        self.ui.status_text = msg;
        self.ui.status_is_error = false;
        self.repaint();
        spawn_local_mod_install(
            self.hwnd,
            self.cfg.root_dir.clone(),
            picked,
            self.ui.mod_catalog.clone(),
            Arc::clone(&self.updates),
        );
    }

    fn start_catalog_mod_install(&mut self, cidx: usize) {
        if self.ui.running_pid.is_some() {
            self.ui.status_text = "Close the running game before installing mods".to_owned();
            self.ui.status_is_error = true;
            self.repaint();
            return;
        }
        if self.ui.mod_busy.is_some() {
            self.ui.status_text = "A mod install is already in progress — please wait".to_owned();
            self.ui.status_is_error = true;
            self.repaint();
            return;
        }
        let Some(item) = self.ui.mod_catalog.get(cidx).cloned() else {
            return;
        };
        let msg = format!("Installing {}...", item.name);
        self.ui.mod_busy = Some(msg.clone());
        self.ui.status_text = msg;
        self.ui.status_is_error = false;
        self.repaint();
        spawn_catalog_mod_install(
            self.hwnd,
            self.cfg.root_dir.clone(),
            self.ui.mod_catalog.clone(),
            item.id,
            Arc::clone(&self.updates),
        );
    }

    fn start_fix_missing_mod_deps(&mut self) {
        if self.ui.running_pid.is_some() {
            self.ui.status_text = "Close the running game before installing mod dependencies".to_owned();
            self.ui.status_is_error = true;
            self.repaint();
            return;
        }
        if self.ui.mod_busy.is_some() {
            self.ui.status_text = "A mod install is already in progress — please wait".to_owned();
            self.ui.status_is_error = true;
            self.repaint();
            return;
        }
        let missing = self.cfg.missing_mod_deps();
        if missing.is_empty() {
            self.ui.status_text = "All installed mod dependencies are already present".to_owned();
            self.ui.status_is_error = false;
            self.repaint();
            return;
        }
        let msg = "Installing missing mod runtime(s)...".to_owned();
        self.ui.mod_busy = Some(msg.clone());
        self.ui.status_text = msg;
        self.ui.status_is_error = false;
        self.repaint();
        spawn_fix_mod_deps(
            self.hwnd,
            self.cfg.root_dir.clone(),
            self.ui.mod_catalog.clone(),
            missing,
            Arc::clone(&self.updates),
        );
    }

    fn start_uninstall_mod(&mut self, mod_name: String) {
        if self.ui.running_pid.is_some() {
            self.ui.status_text = "Close the running game before removing mods".to_owned();
            self.ui.status_is_error = true;
            self.repaint();
            return;
        }
        if self.ui.mod_busy.is_some() {
            self.ui.status_text = "A mod action is already in progress — please wait".to_owned();
            self.ui.status_is_error = true;
            self.repaint();
            return;
        }
        let msg = format!("Running uninstaller for {mod_name}...");
        self.ui.mod_busy = Some(msg.clone());
        self.ui.status_text = msg;
        self.ui.status_is_error = false;
        self.repaint();
        spawn_uninstall_mod(
            self.hwnd,
            self.cfg.root_dir.clone(),
            mod_name,
            Arc::clone(&self.updates),
        );
    }

    fn start_truekeys_restore(&mut self, manual: bool) {
        if manual {
            if self.ui.running_pid.is_some() {
                self.ui.status_text = "Close the running game before restoring TrueKeys files".to_owned();
                self.ui.status_is_error = true;
                self.repaint();
                return;
            }
            self.ui.status_text = "Restoring bin\\truekeys\\ from GitHub release...".to_owned();
            self.ui.status_is_error = false;
            self.repaint();
        }
        spawn_truekeys_restore(self.hwnd, self.cfg.root_dir.clone(), manual, Arc::clone(&self.updates));
    }

    fn start_remote_mods_fetch(&mut self) {
        self.mod_fetch_gen = self.mod_fetch_gen.wrapping_add(1);
        let fetch_gen = self.mod_fetch_gen;
        self.ui.mod_remote_loading = true;
        self.ui.mod_remote_error = None;
        self.ui.mod_remote_fetched = true;
        let search = self.ui.mod_search.clone();
        let filter = self.ui.mod_filter;
        let page = self.ui.mod_remote_page;
        let catalog = self.ui.mod_catalog.clone();
        let root_dir = self.cfg.root_dir.clone();
        // Also warm 1-click catalog preview thumbnails in parallel.
        let cat_urls: Vec<String> = mods::catalog_as_browse_mods(&catalog)
            .into_iter()
            .filter(|m| !m.thumb_url.is_empty() && !self.ui.mod_thumbs.contains_key(&m.thumb_url))
            .map(|m| m.thumb_url)
            .collect();
        if !cat_urls.is_empty() {
            spawn_thumbs_fetch(self.hwnd, root_dir.clone(), cat_urls, Arc::clone(&self.updates));
        }
        spawn_remote_mods_fetch(
            self.hwnd,
            fetch_gen,
            search,
            filter,
            page,
            catalog,
            root_dir,
            Arc::clone(&self.updates),
        );
    }

    fn poll_downloads_watcher(&mut self) {
        let Some((title, expected, since)) = self.mod_watching.clone() else {
            unsafe {
                KillTimer(self.hwnd, TIMER_DL_WATCH);
            }
            return;
        };
        if since.elapsed().unwrap_or_default() > std::time::Duration::from_secs(180) {
            self.mod_watching = None;
            unsafe {
                KillTimer(self.hwnd, TIMER_DL_WATCH);
            }
            return;
        }
        if let Some(found) = mods::find_recent_mod_download(&expected, since) {
            self.mod_watching = None;
            unsafe {
                KillTimer(self.hwnd, TIMER_DL_WATCH);
            }
            let fname = found
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("mod archive")
                .to_owned();
            self.ui.mod_detected_download = Some((title.clone(), found));
            self.ui.status_text = format!("Detected {fname} in Downloads — scan it, then click Install Now");
            self.ui.status_is_error = false;
            self.repaint();
        }
    }

    fn drain_updates(&mut self) {
        let mut changed = false;
        let (heap, heap_fix, setup_fix, exit_code, upd_check, upd_prog, upd_done, mod_cat, mod_rem, new_thumbs, mod_prog, mod_done, tk_done, shader_evs) = {
            let mut u = self.updates.lock().unwrap_or_else(|e| e.into_inner());
            (
                u.heap_status.take(),
                u.heap_fix_outcome.take(),
                u.setup_fix_result.take(),
                u.child_exit.take(),
                u.update_check.take(),
                u.update_progress.take(),
                u.update_applied.take(),
                u.mod_catalog.take(),
                u.mod_remote_res.take(),
                std::mem::take(&mut u.mod_thumbs),
                u.mod_progress.take(),
                u.mod_done.take(),
                u.truekeys_done.take(),
                std::mem::take(&mut u.shader_events),
            )
        };
        if !shader_evs.is_empty() {
            for ev in shader_evs {
                match ev {
                    shaders::ShaderPrepEvent::Scanning { files, unique, processed, elapsed_secs } => {
                        self.ui.shader_prep.scanned_files = files;
                        self.ui.shader_prep.unique_shaders = unique;
                        self.ui.shader_prep.elapsed_secs = elapsed_secs;
                        self.ui.shader_prep.phase_text = format!(
                            "Scanning game archives ({} files · {} unique shaders · {} processed)...",
                            shaders::fmt_commas(files),
                            shaders::fmt_commas(unique),
                            shaders::fmt_commas(processed)
                        );
                    }
                    shaders::ShaderPrepEvent::Progress { done, total, rate_per_sec, elapsed_secs } => {
                        self.ui.shader_prep.done = done;
                        self.ui.shader_prep.total = total;
                        self.ui.shader_prep.rate_per_sec = rate_per_sec;
                        self.ui.shader_prep.elapsed_secs = elapsed_secs;
                        self.ui.shader_prep.phase_text = format!(
                            "Pre-loading shaders & GPU pipelines ({} mode)...",
                            self.ui.shader_prep.mode.label()
                        );
                    }
                    shaders::ShaderPrepEvent::Summary { done, total, hits, misses, pipelines, skipped, elapsed_secs } => {
                        self.ui.shader_prep.done = done;
                        self.ui.shader_prep.total = total;
                        self.ui.shader_prep.hits = hits;
                        self.ui.shader_prep.misses = misses;
                        self.ui.shader_prep.pipelines = pipelines;
                        self.ui.shader_prep.skipped = skipped;
                        self.ui.shader_prep.elapsed_secs = elapsed_secs;
                    }
                    shaders::ShaderPrepEvent::Phase { text, elapsed_secs } => {
                        self.ui.shader_prep.phase_text = text;
                        self.ui.shader_prep.elapsed_secs = elapsed_secs;
                    }
                    shaders::ShaderPrepEvent::ErrorCount(n) => {
                        self.ui.shader_prep.errors = n;
                    }
                    shaders::ShaderPrepEvent::Finished { ok, cancelled, message, elapsed_secs } => {
                        self.shader_prep_handle = None;
                        self.ui.shader_prep.elapsed_secs = elapsed_secs;
                        if cancelled {
                            self.ui.shader_prep.run_state = shaders::PrepRunState::Paused;
                            self.ui.shader_prep.phase_text = message.clone();
                            self.ui.status_text = message;
                            self.ui.status_is_error = false;
                        } else if ok {
                            self.ui.shader_prep.run_state = shaders::PrepRunState::Completed;
                            self.ui.shader_prep.needs_rewarm = false;
                            self.ui.shader_prep.rewarm_reason = None;
                            self.ui.shader_prep.last_error = None;
                            self.ui.shader_prep.phase_text = message.clone();
                            self.cfg.scan_cache();
                            shaders::probe_shader_cache(&self.cfg, &mut self.ui.shader_prep);
                            self.ui.status_text = message;
                            self.ui.status_is_error = false;
                        } else {
                            self.ui.shader_prep.run_state = shaders::PrepRunState::Failed;
                            self.ui.shader_prep.last_error = Some(message.clone());
                            self.ui.shader_prep.phase_text = message.clone();
                            self.ui.status_text = message;
                            self.ui.status_is_error = true;
                        }
                    }
                }
            }
            changed = true;
        }
        if let Some(cat) = mod_cat {
            self.ui.mod_catalog = cat;
            changed = true;
        }
        if let Some((fetch_gen, res)) = mod_rem
            && fetch_gen == self.mod_fetch_gen
        {
            self.ui.mod_remote_loading = false;
            match res {
                Ok(list) => {
                    let urls: Vec<String> = list
                        .iter()
                        .filter(|m| !m.thumb_url.is_empty() && !self.ui.mod_thumbs.contains_key(&m.thumb_url))
                        .map(|m| m.thumb_url.clone())
                        .collect();
                    self.ui.mod_remote = list;
                    self.ui.mod_remote_error = None;
                    if !urls.is_empty() {
                        spawn_thumbs_fetch(self.hwnd, self.cfg.root_dir.clone(), urls, Arc::clone(&self.updates));
                    }
                }
                Err(e) => {
                    self.ui.mod_remote_error = Some(e);
                }
            }
            changed = true;
        }
        if !new_thumbs.is_empty() {
            for (url, img) in new_thumbs {
                self.ui.mod_thumbs.insert(url, img);
            }
            changed = true;
        }
        if let Some(prog) = mod_prog {
            self.ui.mod_busy = Some(prog.clone());
            self.ui.status_text = prog;
            self.ui.status_is_error = false;
            changed = true;
        }
        if let Some(done) = mod_done {
            self.ui.mod_busy = None;
            self.cfg.scan_mods();
            match done {
                Ok(msg) => {
                    self.ui.status_text = msg;
                    self.ui.status_is_error = false;
                }
                Err(e) => {
                    self.ui.status_text = format!("Mods: {e}");
                    self.ui.status_is_error = true;
                }
            }
            changed = true;
        }
        if let Some((res, manual)) = tk_done {
            self.ui.setup_report = setup::PcSetupReport::scan(&self.cfg, &self.hw);
            match res {
                Ok(n) if n > 0 => {
                    self.ui.status_text = format!("Restored bin\\truekeys\\ ({n} file(s)) — Native PC Controls ready");
                    self.ui.status_is_error = false;
                }
                Ok(_) if manual => {
                    self.ui.status_text = "bin\\truekeys\\ is already intact — Native PC Controls ready".to_owned();
                    self.ui.status_is_error = false;
                }
                Err(e) if manual => {
                    self.ui.status_text = format!("TrueKeys restore failed: {e}");
                    self.ui.status_is_error = true;
                }
                _ => {}
            }
            changed = true;
        }
        if let Some(h) = heap {
            self.ui.heap_status = h;
            changed = true;
        }
        if let Some((status, ran)) = heap_fix {
            self.ui.heap_status = status;
            match status {
                HeapStatus::Ok(mb) => {
                    self.ui.status_text = format!("NVIDIA shader heap updated to {mb} MiB — you're all set!");
                    self.ui.status_is_error = false;
                    if self.ui.setup_guide.as_ref().is_some_and(|g| g.row_id == RowId::SetupVendorRuntime) {
                        self.ui.setup_guide = None;
                    }
                }
                _ => {
                    let note = if ran {
                        "The automatic fix ran, but NVIDIA's driver profile did not update. Try right-clicking Hurricane.exe → Run as administrator, or follow the steps below."
                    } else {
                        "The Windows Admin popup was cancelled or blocked, so nothing was changed. Click Fix Automatically again and choose Yes, or follow the steps below."
                    };
                    self.ui.status_text = note.to_owned();
                    self.ui.status_is_error = ran;
                    self.ui.setup_guide = Some(SetupGuideState {
                        row_id: RowId::SetupVendorRuntime,
                        error_note: Some(note.to_owned()),
                    });
                }
            }
            changed = true;
        }
        if let Some((msg, is_err, row_id)) = setup_fix {
            self.hw = detect_hardware();
            self.ui.setup_report = setup::PcSetupReport::scan(&self.cfg, &self.hw);
            self.ui.status_text = msg.clone();
            self.ui.status_is_error = is_err;
            if let Some(rid) = row_id {
                if is_err || msg.contains("cancelled") {
                    self.ui.setup_guide = Some(SetupGuideState {
                        row_id: rid,
                        error_note: Some(msg),
                    });
                } else if self.ui.setup_guide.as_ref().is_some_and(|g| g.row_id == rid) {
                    self.ui.setup_guide = None;
                }
            }
            changed = true;
        }
        if let Some((outcome, manual)) = upd_check {
            match outcome {
                CheckOutcome::UpdateAvailable(rel) => {
                    let tag = crate::updater::display_tag(&rel.tag);
                    self.ui.update_state = UpdateState::Available(rel);
                    self.ui.update_popup_open = true;
                    self.ui.update_popup_scroll = 0;
                    self.ui.status_text = format!("Update available on GitHub: {tag} — review patch notes or click UPDATE NOW");
                    self.ui.status_is_error = false;
                }
                CheckOutcome::RepairNeeded(rel, reason) => {
                    if self.ui.running_pid.is_none() {
                        let tag = crate::updater::display_tag(&rel.tag);
                        self.ui.update_popup_open = false;
                        self.ui.update_state = UpdateState::Downloading(format!("Auto-repairing ({tag})..."));
                        self.ui.status_text = format!("{reason} — auto-repairing install to {tag}...");
                        self.ui.status_is_error = false;
                        spawn_update_install(self.hwnd, self.cfg.root_dir.clone(), rel, Arc::clone(&self.updates));
                    } else {
                        self.ui.update_state = UpdateState::Available(rel);
                        self.ui.status_text = format!("{reason} — close the game and click UPDATE NOW to repair");
                        self.ui.status_is_error = true;
                    }
                }
                CheckOutcome::InstallBrokenOffline(reason) => {
                    self.ui.update_state = UpdateState::Error(reason.clone());
                    self.ui.status_text = format!("{reason} — drop the full Hurricane update ZIP onto this window to repair");
                    self.ui.status_is_error = true;
                }
                CheckOutcome::UpToDate(tag) => {
                    let shown = crate::updater::display_tag(&tag);
                    self.ui.update_state = UpdateState::UpToDate(shown.clone());
                    if manual {
                        self.ui.status_text = format!("Up to date — running {BUILD_TAG} (latest on GitHub: {shown})");
                        self.ui.status_is_error = false;
                    }
                }
                CheckOutcome::Unavailable(msg) => {
                    if manual {
                        self.ui.update_state = UpdateState::Error(msg.clone());
                        self.ui.status_text = format!("Update check: {msg}");
                        self.ui.status_is_error = true;
                    } else {
                        self.ui.update_state = UpdateState::Idle;
                    }
                }
            }
            changed = true;
        }
        if let Some(prog) = upd_prog {
            self.ui.update_state = UpdateState::Downloading(prog.clone());
            self.ui.status_text = prog;
            self.ui.status_is_error = false;
            changed = true;
        }
        if let Some(applied) = upd_done {
            match applied {
                Ok(res) => {
                    if let Some(relaunch) = res.relaunch_exe {
                        self.ui.update_state = UpdateState::Installed(res.message.clone());
                        self.ui.status_text = res.message;
                        self.ui.status_is_error = false;
                        let _ = std::process::Command::new(&relaunch).spawn();
                        unsafe {
                            PostQuitMessage(0);
                        }
                        return;
                    }
                    // Engine / runtime / shader-only update (no launcher exe swap):
                    // run local self-repair, reload migrated config, and rescan PC Setup so
                    // the UI immediately reflects the updated installation.
                    let drv = setup::query_gpu_driver_version(self.hw.vendor, &self.hw.gpu_name);
                    let _ = updater::auto_repair_local_install(&self.cfg.root_dir, drv.as_deref());
                    let root = self.cfg.root_dir.clone();
                    self.cfg = LauncherConfig::load(root, &self.hw);
                    let _ = self.cfg.auto_detect_game_dir();
                    self.ui.setup_report = setup::PcSetupReport::scan(&self.cfg, &self.hw);
                    self.ui.update_state = UpdateState::Installed(res.message.clone());
                    self.ui.status_text = res.message;
                    self.ui.status_is_error = false;
                }
                Err(e) => {
                    self.ui.update_state = UpdateState::Error(e.clone());
                    self.ui.status_text = format!("Update failed: {e}");
                    self.ui.status_is_error = true;
                }
            }
            changed = true;
        }
        if let Some(code) = exit_code {
            self.ui.running_pid = None;
            // Native DX12 exits with 75 after AMD shader-cache precompilation so the fresh
            // process loads the newly written driver `.parc` files cleanly on the first frame.
            if code == 75 && !self.native_relaunch_pending {
                self.native_relaunch_pending = true;
                self.ui.status_text = "AMD shader cache refreshed — relaunching Hurricane…".to_owned();
                self.ui.status_is_error = false;
                self.repaint();
                self.spawn_and_watch_game(false);
                return;
            }
            self.native_relaunch_pending = false;
            if code == 0 {
                if let Some(advisory) = config::check_last_session_advisory(&self.cfg.logs_dir()) {
                    self.ui.status_text = advisory;
                    self.ui.status_is_error = true;
                } else {
                    self.ui.status_text = format!("{BUILD_TAG} exited cleanly (0) — ready to launch again");
                    self.ui.status_is_error = false;
                }
            } else {
                self.ui.status_text = config::diagnose_exit_log(&self.cfg.logs_dir(), code);
                self.ui.status_is_error = true;
            }
            unsafe {
                if IsIconic(self.hwnd) != 0 {
                    ShowWindow(self.hwnd, SW_RESTORE);
                }
            }
            changed = true;
        }
        if changed {
            self.repaint();
        }
    }

    fn handle_action(&mut self, action: Action) {
        match action {
            Action::SelectTab(tab) => {
                self.ui.picker = None;
                self.ui.mod_search_focused = false;
                self.ui.settings_search_focused = false;
                if self.ui.tab != tab {
                    self.ui.tab = tab;
                    self.ui.selected = 0;
                    self.ui.list_scroll = 0;
                    self.ui.hover_row = None;
                    if tab == Tab::System {
                        self.ui.setup_report = setup::PcSetupReport::scan(&self.cfg, &self.hw);
                        self.cfg.scan_builds();
                    } else if tab == Tab::Shaders {
                        self.cfg.scan_cache();
                        shaders::probe_shader_cache(&self.cfg, &mut self.ui.shader_prep);
                    } else if tab == Tab::Saves {
                        self.cfg.scan_saves();
                        self.cfg.scan_save_backups();
                        self.cfg.scan_xml_clock();
                    } else if tab == Tab::Mods {
                        self.cfg.scan_mods();
                    } else if tab == Tab::Settings {
                        self.cfg.scan_bindings();
                    }
                    self.repaint();
                }
            }
            Action::RowClick(row, delta) => {
                self.ui.selected = row;
                match apply_row_action(self.ui.tab, row, delta, &mut self.cfg, &self.hw) {
                    Ok(Some(msg)) => {
                        self.ui.status_text = msg;
                        self.ui.status_is_error = false;
                    }
                    Ok(None) => {}
                    Err(e) => {
                        self.ui.status_text = e;
                        self.ui.status_is_error = true;
                    }
                }
                self.repaint();
            }
            Action::OpenPicker(row_id, row_idx) => {
                self.ui.selected = row_idx;
                if row_id == RowId::SelectArchivedBuild {
                    self.cfg.scan_builds();
                } else if row_id == RowId::SelectSaveBackup {
                    self.cfg.scan_save_backups();
                }
                if let Some(meta) = picker_meta(row_id, &self.cfg, &self.hw) {
                    self.ui.picker = Some(PickerState::new(row_id, meta.current, meta.options.len()));
                    self.ui.hover_action = None;
                    self.repaint();
                }
            }
            Action::ClosePicker => {
                if self.ui.picker.take().is_some() {
                    self.ui.hover_action = None;
                    self.repaint();
                }
            }
            Action::PickerScroll(delta) => {
                if delta != 0
                    && let Some(mut picker) = self.ui.picker
                    && let Some(meta) = picker_meta(picker.row_id, &self.cfg, &self.hw)
                {
                    picker.scroll_by(delta, meta.options.len());
                    self.ui.picker = Some(picker);
                    self.repaint();
                }
            }
            Action::PickerPick(idx) => {
                let Some(mut picker) = self.ui.picker else {
                    return;
                };
                picker.focused = idx;
                let row_id = picker.row_id;
                match apply_picker_index(row_id, idx, &mut self.cfg, &self.hw) {
                    Ok((close, msg)) => {
                        if let Some(m) = msg {
                            self.ui.status_text = m;
                            self.ui.status_is_error = false;
                        }
                        if close {
                            self.ui.picker = None;
                            self.ui.hover_action = None;
                        } else {
                            if let Some(meta) = picker_meta(row_id, &self.cfg, &self.hw) {
                                picker.ensure_visible(meta.options.len());
                            }
                            self.ui.picker = Some(picker);
                        }
                    }
                    Err(e) => {
                        self.ui.status_text = e;
                        self.ui.status_is_error = true;
                    }
                }
                self.repaint();
            }
            Action::PickerConfirm => {
                let Some(picker) = self.ui.picker else {
                    return;
                };
                match picker.row_id {
                    RowId::SelectArchivedBuild => {
                        if picker.focused < self.cfg.archived_builds.len() {
                            self.cfg.selected_build = picker.focused;
                        }
                        self.ui.picker = None;
                        self.ui.hover_action = None;
                        self.handle_action(Action::SwitchArchivedBuild);
                    }
                    RowId::SelectSaveBackup => {
                        if picker.focused < self.cfg.save_backups.len() {
                            self.cfg.selected_backup = picker.focused;
                        }
                        self.ui.picker = None;
                        self.ui.hover_action = None;
                        self.handle_action(Action::RestoreSaveBackup);
                    }
                    _ => {
                        self.handle_action(Action::PickerPick(picker.focused));
                    }
                }
            }
            Action::BrowseGameDir => {
                let start = (!self.cfg.game_dir.trim().is_empty()).then(|| PathBuf::from(self.cfg.game_dir.trim()));
                if let Some(picked) = pick_folder(
                    self.hwnd,
                    start.as_deref(),
                    "Select Game Folder (or parent folder containing game_scarlett_master.exe)",
                ) {
                    let resolved = config::resolve_game_dir_in(&picked, 3).unwrap_or(picked);
                    self.cfg.game_dir = resolved.to_string_lossy().into_owned();
                    let _ = self.cfg.save_all();
                    self.ui.setup_report = setup::PcSetupReport::scan(&self.cfg, &self.hw);
                    if self.cfg.game_dir_valid() {
                        if let Some(snatched) = self.cfg.auto_snatch_if_empty() {
                            self.ui.status_text = format!("Game folder verified · {snatched}");
                        } else {
                            self.ui.status_text = format!(
                                "Game folder verified: {}",
                                config::redact_user_path(&self.cfg.game_dir)
                            );
                        }
                        self.ui.status_is_error = false;
                    } else {
                        self.ui.status_text = "Selected folder (and subfolders) is missing game_scarlett_master.exe".to_owned();
                        self.ui.status_is_error = true;
                    }
                    self.repaint();
                }
            }
            Action::SnatchSavesAuto => {
                match self.cfg.snatch_saves_auto() {
                    Ok(msg) => {
                        self.ui.status_text = msg;
                        self.ui.status_is_error = false;
                    }
                    Err(e) => {
                        self.ui.status_text = e;
                        self.ui.status_is_error = true;
                    }
                }
                self.repaint();
            }
            Action::ImportSavesFolder => {
                let start = self.cfg.root_dir.parent().map(Path::to_path_buf);
                if let Some(picked) = pick_folder(
                    self.hwnd,
                    start.as_deref(),
                    "Select Other Build Folder or Saves Folder",
                ) {
                    match self.cfg.import_saves_from(&picked) {
                        Ok(msg) => {
                            self.cfg.scan_save_backups();
                            self.ui.status_text = msg;
                            self.ui.status_is_error = false;
                        }
                        Err(e) => {
                            self.ui.status_text = e;
                            self.ui.status_is_error = true;
                        }
                    }
                    self.repaint();
                }
            }
            Action::ImportBuildFile => {
                if self.ui.running_pid.is_some() {
                    self.ui.status_text = "Close the running game before importing a build".to_owned();
                    self.ui.status_is_error = true;
                    self.repaint();
                    return;
                }
                let start = self.cfg.root_dir.parent().map(Path::to_path_buf);
                if let Some(picked) = pick_build_file(
                    self.hwnd,
                    start.as_deref(),
                    "Select Release .zip, Hurricane.exe, or Engine Binary (.exe)",
                ) {
                    self.start_local_import(picked);
                }
            }
            Action::SwitchArchivedBuild => {
                if self.ui.running_pid.is_some() {
                    self.ui.status_text = "Close the running game before switching builds".to_owned();
                    self.ui.status_is_error = true;
                    self.repaint();
                    return;
                }
                match self.cfg.switch_to_selected_build() {
                    Ok(msg) => {
                        self.ui.status_text = msg;
                        self.ui.status_is_error = false;
                    }
                    Err(e) => {
                        self.ui.status_text = e;
                        self.ui.status_is_error = true;
                    }
                }
                self.repaint();
            }
            Action::BackupSavesNow => {
                match self.cfg.backup_saves_now() {
                    Ok(msg) => {
                        self.ui.status_text = msg;
                        self.ui.status_is_error = false;
                    }
                    Err(e) => {
                        self.ui.status_text = e;
                        self.ui.status_is_error = true;
                    }
                }
                self.repaint();
            }
            Action::RestoreSaveBackup => {
                if self.ui.running_pid.is_some() {
                    self.ui.status_text = "Close the running game before restoring saves".to_owned();
                    self.ui.status_is_error = true;
                    self.repaint();
                    return;
                }
                match self.cfg.restore_selected_backup() {
                    Ok(msg) => {
                        self.ui.status_text = msg;
                        self.ui.status_is_error = false;
                    }
                    Err(e) => {
                        self.ui.status_text = e;
                        self.ui.status_is_error = true;
                    }
                }
                self.repaint();
            }
            Action::ExportSavesZip => {
                let start = self.cfg.root_dir.parent().map(Path::to_path_buf);
                if let Some(dest) = save_zip_file(
                    self.hwnd,
                    start.as_deref(),
                    "Export Game Saves Backup (.zip)",
                    "Hurricane-Saves.zip",
                ) {
                    match self.cfg.export_saves_zip(&dest) {
                        Ok(msg) => {
                            self.ui.status_text = msg;
                            self.ui.status_is_error = false;
                        }
                        Err(e) => {
                            self.ui.status_text = e;
                            self.ui.status_is_error = true;
                        }
                    }
                    self.repaint();
                }
            }
            Action::ClearShaderCache => {
                self.ui.shader_cache_modal_open = false;
                self.ui.hover_action = None;
                if self.ui.running_pid.is_some() {
                    self.ui.status_text = "Close the running game before resetting the shader cache".to_owned();
                    self.ui.status_is_error = true;
                    self.repaint();
                    return;
                }
                match self.cfg.clear_shader_pipeline_cache() {
                    Ok(msg) => {
                        self.ui.setup_report = setup::PcSetupReport::scan(&self.cfg, &self.hw);
                        self.ui.shader_prep.done = 0;
                        self.ui.shader_prep.total = 0;
                        self.ui.shader_prep.run_state = shaders::PrepRunState::Idle;
                        shaders::probe_shader_cache(&self.cfg, &mut self.ui.shader_prep);
                        self.ui.status_text = msg;
                        self.ui.status_is_error = false;
                    }
                    Err(e) => {
                        self.ui.status_text = e;
                        self.ui.status_is_error = true;
                    }
                }
                self.repaint();
            }
            Action::ClearGameAndDriverCache => {
                self.ui.shader_cache_modal_open = false;
                self.ui.hover_action = None;
                if self.ui.running_pid.is_some() {
                    self.ui.status_text = "Close the running game before resetting the shader cache".to_owned();
                    self.ui.status_is_error = true;
                    self.repaint();
                    return;
                }
                let game_res = self.cfg.clear_shader_pipeline_cache();
                let drv_res = setup::clear_gpu_driver_shader_cache(self.hw.vendor);
                self.ui.setup_report = setup::PcSetupReport::scan(&self.cfg, &self.hw);
                self.ui.shader_prep.done = 0;
                self.ui.shader_prep.total = 0;
                self.ui.shader_prep.run_state = shaders::PrepRunState::Idle;
                shaders::probe_shader_cache(&self.cfg, &mut self.ui.shader_prep);
                match (game_res, drv_res) {
                    (Ok(_), Ok(rep)) => {
                        let mb = rep.bytes_removed as f64 / (1024.0 * 1024.0);
                        let skip_note = if rep.files_skipped > 0 {
                            format!(" ({} in-use driver file(s) skipped — close other apps if needed)", rep.files_skipped)
                        } else {
                            String::new()
                        };
                        self.ui.status_text = format!(
                            "Cleared Hurricane + {} driver shader cache ({} files, {:.1} MB){skip_note}. Saves & settings untouched.",
                            self.hw.vendor.label(),
                            rep.files_removed,
                            mb
                        );
                        self.ui.status_is_error = false;
                    }
                    (Err(e), _) => {
                        self.ui.status_text = e;
                        self.ui.status_is_error = true;
                    }
                    (Ok(gmsg), Err(e)) => {
                        self.ui.status_text = format!("{gmsg}; driver cache skipped ({e})");
                        self.ui.status_is_error = true;
                    }
                }
                self.repaint();
            }
            Action::ResetConsoleDefaults => {
                if self.ui.running_pid.is_some() {
                    self.ui.status_text = "Close the running game before resetting console graphics defaults".to_owned();
                    self.ui.status_is_error = true;
                    self.repaint();
                    return;
                }
                match self.cfg.reset_graphics_to_console_standard() {
                    Ok(msg) => {
                        self.ui.status_text = msg;
                        self.ui.status_is_error = false;
                    }
                    Err(e) => {
                        self.ui.status_text = e;
                        self.ui.status_is_error = true;
                    }
                }
                self.repaint();
            }
            Action::Launch => {
                if self.ui.running_pid.is_some() {
                    return;
                }
                if self.ui.shader_prep.is_running() {
                    self.ui.status_text = "Pause or finish the Shader Pre-Loader before launching the game".to_owned();
                    self.ui.status_is_error = true;
                    self.repaint();
                    return;
                }
                if self.ui.mod_busy.is_some() {
                    self.ui.status_text = "Finish or close the running mod installer before launching the game".to_owned();
                    self.ui.status_is_error = true;
                    self.repaint();
                    return;
                }
                let (resolved_eng, _) = self.cfg.resolved_engine(&self.hw);
                if resolved_eng == crate::config::ResolvedEngine::NativeDx12
                    && !hurricane_builder::is_up_to_date(&self.cfg.bin_native_exe(), crate::config::NATIVE_BUILDER_ABI_TAG)
                {
                    self.ui.status_text = "Building Native DX12 executable locally (first launch)...".to_owned();
                    self.ui.status_is_error = false;
                    self.repaint();
                }
                self.maybe_auto_fix_nvidia_heap();
                self.native_relaunch_pending = false;
                self.spawn_and_watch_game(true);
            }
            Action::OpenMods => {
                let d = self.cfg.mods_dir();
                let _ = std::fs::create_dir_all(&d);
                shell_open(self.hwnd, &d);
            }
            Action::OpenRoot => {
                shell_open(self.hwnd, &self.cfg.root_dir);
            }
            Action::ViewPlayLog => {
                let log = self.cfg.logs_dir().join("play.log");
                if log.is_file() {
                    shell_open(self.hwnd, &log);
                } else {
                    self.ui.status_text = "No logs\\play.log yet — launch the game first".to_owned();
                    self.ui.status_is_error = false;
                    self.repaint();
                }
            }
            Action::FixNvidiaHeap => {
                let exe = self.cfg.bin_larp_exe();
                if exe.is_file() {
                    let mb = recommended_nv_heap_mb(self.hw.vram_mb);
                    let args = format!("nv-profile --mb {mb} --exe hurricane-native.exe");
                    self.ui.status_text = format!("Waiting for Windows Admin prompt to set NVIDIA {mb} MiB shader heap…");
                    self.ui.status_is_error = false;
                    self.ui.heap_status = HeapStatus::Checking;
                    self.repaint();
                    let hwnd_raw = self.hwnd as usize;
                    let vendor = self.hw.vendor;
                    let updates = Arc::clone(&self.updates);
                    std::thread::spawn(move || {
                        let ran = shell_runas_wait(hwnd_raw as HWND, &exe, &args);
                        let status = probe_nvidia_heap(&exe, vendor);
                        {
                            let mut u = updates.lock().unwrap_or_else(|e| e.into_inner());
                            u.heap_fix_outcome = Some((status, ran));
                        }
                        unsafe {
                            PostMessageW(hwnd_raw as HWND, WM_APP_REFRESH, 0, 0);
                        }
                    });
                }
            }
            Action::RefreshMods => {
                self.cfg.scan_mods();
                spawn_catalog_fetch(self.hwnd, Arc::clone(&self.updates));
                if self.ui.mod_warning_accepted {
                    self.start_remote_mods_fetch();
                }
                let missing = self.cfg.missing_mod_deps();
                self.ui.status_text = if missing.is_empty() {
                    format!("Refreshed local mods · {} local .asi mod(s) verified", self.cfg.mods.len())
                } else {
                    format!(
                        "Found {} .asi mod(s) — missing {} (click FIX DEPS)",
                        self.cfg.mods.len(),
                        missing.iter().map(|d| mods::runtime_label(d)).collect::<Vec<_>>().join(", ")
                    )
                };
                self.ui.status_is_error = !missing.is_empty();
                self.repaint();
            }
            Action::InstallModFile => {
                if self.ui.running_pid.is_some() {
                    self.ui.status_text = "Close the running game before installing mods".to_owned();
                    self.ui.status_is_error = true;
                    self.repaint();
                    return;
                }
                let start = self.cfg.root_dir.parent().map(Path::to_path_buf);
                if let Some(picked) = pick_mod_file(
                    self.hwnd,
                    start.as_deref(),
                    "Select Mod Archive (.zip / .7z / .rar), Binary (.asi / .dll), or Script (.lua / .luau)",
                ) {
                    self.start_local_mod_install(picked);
                }
            }
            Action::InstallCatalogMod(cidx) => {
                self.start_catalog_mod_install(cidx);
            }
            Action::FixMissingModDeps => {
                self.start_fix_missing_mod_deps();
            }
            Action::UninstallMod(idx) => {
                if self.ui.running_pid.is_some() {
                    self.ui.status_text = "Close the running game before removing mods".to_owned();
                    self.ui.status_is_error = true;
                    self.repaint();
                    return;
                }
                if self.ui.mod_busy.is_some() {
                    self.ui.status_text = "A mod action is already in progress — please wait".to_owned();
                    self.ui.status_is_error = true;
                    self.repaint();
                    return;
                }
                if let Some(entry) = self.cfg.mods.get(idx).cloned() {
                    if entry.installer_dir.is_some() {
                        self.start_uninstall_mod(entry.name);
                    } else {
                        match mods::uninstall_grouped_mod(&self.cfg.root_dir, &entry) {
                            Ok(msg) => {
                                self.cfg.scan_mods();
                                self.ui.status_text = msg;
                                self.ui.status_is_error = false;
                            }
                            Err(e) => {
                                self.ui.status_text = e;
                                self.ui.status_is_error = true;
                            }
                        }
                        self.repaint();
                    }
                }
            }
            Action::RestoreTrueKeys => {
                self.start_truekeys_restore(true);
            }
            Action::ListScroll(delta) => {
                if delta == 0 || self.canvas.list_max_scroll == 0 {
                    return;
                }
                let max_s = self.canvas.list_max_scroll;
                let cur = self.ui.list_scroll.min(max_s) as i32;
                let next = (cur + delta).clamp(0, max_s as i32) as usize;
                if next != self.ui.list_scroll {
                    self.ui.list_scroll = next;
                    self.repaint();
                }
            }
            Action::RescanPcSetup => {
                let found_game = self.cfg.auto_detect_game_dir();
                self.ui.setup_report = setup::PcSetupReport::scan(&self.cfg, &self.hw);
                if self.hw.vendor == hw::GpuVendor::Nvidia {
                    self.ui.heap_status = HeapStatus::Checking;
                    spawn_heap_probe(self.hwnd, self.cfg.bin_larp_exe(), self.hw.vendor, Arc::clone(&self.updates), 0);
                }
                let (_, ok_n, tot_n) = self.ui.setup_report.overall_summary(&self.cfg, &self.hw, self.ui.heap_status);
                self.ui.status_text = if let Some(msg) = found_game {
                    format!("{msg} · PC Setup {ok_n}/{tot_n} checks passed")
                } else {
                    format!("PC Setup re-scanned — {ok_n}/{tot_n} checks passed")
                };
                self.ui.status_is_error = false;
                self.repaint();
            }
            Action::OpenPagefileSettings => {
                shell_open_url(self.hwnd, "SystemPropertiesPerformance.exe");
                self.ui.status_text = "Opened Windows Performance Options -> Advanced -> Virtual Memory".to_owned();
                self.ui.status_is_error = false;
                self.repaint();
            }
            Action::JumpToSetupRow(target_id) => {
                self.ui.picker = None;
                self.ui.tab = Tab::System;
                self.ui.list_scroll = 0;
                self.ui.hover_row = None;
                self.ui.setup_report = setup::PcSetupReport::scan(&self.cfg, &self.hw);
                let rows = rows_for_tab_full(
                    Tab::System,
                    &self.cfg,
                    &self.hw,
                    &self.ui.update_state,
                    self.ui.heap_status,
                    &self.ui.setup_report,
                );
                self.ui.selected = rows.iter().position(|r| r.id == target_id).unwrap_or(0);
                self.ui.hover_action = None;
                self.ui.setup_guide = Some(SetupGuideState {
                    row_id: target_id,
                    error_note: None,
                });
                self.repaint();
            }
            Action::FixPagefileAuto => {
                self.run_elevated_setup_fix(
                    Some(RowId::SetupPagefile),
                    "Hurricane — Automatic Windows Pagefile Fix",
                    "Windows Virtual Memory is currently capped below 48 GB.\n\n\
                     Hurricane can switch your Windows Pagefile to System Managed automatically (one-time Windows Admin prompt), then reboot your PC once to apply.\n\n\
                     Switch Virtual Memory to System Managed now?",
                    "--fix-pagefile-auto",
                    "Waiting for Windows Admin prompt to set Virtual Memory to System Managed…",
                    "Windows Virtual Memory set to System Managed — reboot your PC once to apply.",
                    "Admin prompt cancelled — nothing was changed. Try again or use Windows Settings below.",
                    "Could not update Windows Pagefile automatically — use Windows Settings below to adjust it manually.",
                );
            }
            Action::FixHagsEnable => {
                self.run_elevated_setup_fix(
                    Some(RowId::SetupHags),
                    "Hurricane — Enable GPU Scheduling (HAGS)",
                    "Hardware-Accelerated GPU Scheduling is currently Off (required for NVIDIA DLSS Frame Generation).\n\n\
                     Hurricane can enable it in Windows automatically (one-time Windows Admin prompt), then reboot your PC once to activate.\n\n\
                     Enable Hardware-Accelerated GPU Scheduling now?",
                    "--fix-hags-on",
                    "Waiting for Windows Admin prompt to enable GPU Scheduling (HAGS)…",
                    "Hardware-Accelerated GPU Scheduling enabled — reboot your PC once for DLSS Frame Generation.",
                    "Admin prompt cancelled — nothing was changed. Try again or use Windows Settings below.",
                    "Could not enable HAGS automatically — use Windows Settings below to turn it on manually.",
                );
            }
            Action::FixRtssExclude => {
                match setup::apply_rtss_exclude() {
                    Ok(()) => {
                        self.ui.setup_report = setup::PcSetupReport::scan(&self.cfg, &self.hw);
                        self.ui.status_text = "Excluded Hurricane in RivaTuner (RTSS) — no more overlay hook stutter.".to_owned();
                        self.ui.status_is_error = false;
                        if self.ui.setup_guide.as_ref().is_some_and(|g| g.row_id == RowId::SetupRtss) {
                            self.ui.setup_guide = None;
                        }
                        self.repaint();
                    }
                    Err(_) if self.ui.setup_report.rtss_profiles_dir.is_some() => {
                        self.run_elevated_setup_fix(
                            Some(RowId::SetupRtss),
                            "Hurricane — Exclude in RivaTuner (RTSS)",
                            "RivaTuner Statistics Server (MSI Afterburner overlay) is currently hooking into the game, which causes Frame Generation stutters and frame drops.\n\n\
                             Hurricane can add an automatic exclusion profile (EnableHooking=0) for larp-hurricane.exe in RTSS (one-time Windows Admin prompt because RTSS is in Program Files).\n\n\
                             Exclude Hurricane from RivaTuner hooking now?",
                            "--fix-rtss-exclude",
                            "Waiting for Windows Admin prompt to exclude Hurricane in RivaTuner (RTSS)…",
                            "Excluded Hurricane in RivaTuner (RTSS) — restart RTSS if it was already hooked, then launch cleanly.",
                            "Admin prompt cancelled — nothing was changed. Try again or exclude larp-hurricane.exe manually in RTSS.",
                            "Could not write the RTSS exclusion profile automatically — open RivaTuner and set Application detection level to None for larp-hurricane.exe.",
                        );
                    }
                    Err(e) => {
                        self.ui.status_text = e.clone();
                        self.ui.status_is_error = true;
                        self.ui.setup_guide = Some(SetupGuideState {
                            row_id: RowId::SetupRtss,
                            error_note: Some(e),
                        });
                        self.repaint();
                    }
                }
            }
            Action::CleanShaderDefines => {
                match setup::clean_stale_shader_defines(&self.cfg.root_dir) {
                    Ok(()) => {
                        self.ui.setup_report = setup::PcSetupReport::scan(&self.cfg, &self.hw);
                        self.ui.status_text = "Removed stale bin\\shader-replace\\shader-replace.defines".to_owned();
                        self.ui.status_is_error = false;
                        if self.ui.setup_guide.as_ref().is_some_and(|g| g.row_id == RowId::SetupShaders) {
                            self.ui.setup_guide = None;
                        }
                    }
                    Err(e) => {
                        self.ui.status_text = e.clone();
                        self.ui.status_is_error = true;
                        self.ui.setup_guide = Some(SetupGuideState {
                            row_id: RowId::SetupShaders,
                            error_note: Some(e),
                        });
                    }
                }
                self.repaint();
            }
            Action::OpenSetupGuide(row_id) => {
                self.ui.picker = None;
                self.ui.shader_cache_modal_open = false;
                self.ui.hover_action = None;
                self.ui.setup_guide = Some(SetupGuideState {
                    row_id,
                    error_note: None,
                });
                self.repaint();
            }
            Action::CloseSetupGuide => {
                if self.ui.setup_guide.take().is_some() {
                    self.ui.hover_action = None;
                    self.repaint();
                }
            }
            Action::OpenShaderCacheModal => {
                self.ui.picker = None;
                self.ui.setup_guide = None;
                self.ui.hover_action = None;
                self.ui.shader_cache_modal_open = true;
                self.repaint();
            }
            Action::CloseShaderCacheModal => {
                if self.ui.shader_cache_modal_open {
                    self.ui.shader_cache_modal_open = false;
                    self.ui.hover_action = None;
                    self.repaint();
                }
            }
            Action::OpenShadersFolder => {
                let sr = self.cfg.root_dir.join("bin").join("shader-replace");
                if sr.is_dir() {
                    shell_open(self.hwnd, &sr);
                } else {
                    shell_open(self.hwnd, &self.cfg.root_dir.join("bin"));
                }
            }
            Action::OpenWindowsPagefile => {
                let _ = std::process::Command::new("rundll32.exe")
                    .args(["shell32.dll,Control_RunDLL", "sysdm.cpl,,3"])
                    .spawn();
                self.ui.status_text = "Opened Windows System Properties — click Settings under Performance → Advanced → Virtual Memory → Change".to_owned();
                self.ui.status_is_error = false;
                self.repaint();
            }
            Action::OpenWindowsGraphics => {
                shell_open_url(self.hwnd, "ms-settings:display-advancedgraphics");
                self.ui.status_text = "Opened Windows Graphics Settings".to_owned();
                self.ui.status_is_error = false;
                self.repaint();
            }
            Action::OpenGpuDriverPage => {
                let url = match self.hw.vendor {
                    hw::GpuVendor::Amd => "https://www.amd.com/en/support/download/drivers.html",
                    hw::GpuVendor::Nvidia => "https://www.nvidia.com/en-us/drivers/",
                    hw::GpuVendor::Intel => "https://www.intel.com/content/www/us/en/download-center/home.html",
                    hw::GpuVendor::Other => "https://www.amd.com/en/support/download/drivers.html",
                };
                shell_open_url(self.hwnd, url);
                self.ui.status_text = format!("Opened {url}");
                self.ui.status_is_error = false;
                self.repaint();
            }
            Action::OpenUpdateTab => {
                self.ui.picker = None;
                self.ui.tab = Tab::System;
                self.ui.selected = 0;
                self.ui.list_scroll = 0;
                self.ui.hover_row = None;
                if matches!(self.ui.update_state, UpdateState::Available(_)) {
                    self.ui.update_popup_open = true;
                    self.ui.update_popup_scroll = 0;
                }
                self.cfg.scan_builds();
                self.cfg.scan_saves();
                self.cfg.scan_save_backups();
                self.cfg.scan_cache();
                self.repaint();
            }
            Action::CloseUpdatePopup => {
                self.ui.update_popup_open = false;
                self.ui.hover_action = None;
                self.repaint();
            }
            Action::UpdatePopupScroll(delta) => {
                if delta == 0 || !self.ui.update_popup_open {
                    return;
                }
                let max_s = self.canvas.update_popup_max_scroll;
                let cur = self.ui.update_popup_scroll.min(max_s) as i32;
                let next = (cur + delta).clamp(0, max_s as i32) as usize;
                if next != self.ui.update_popup_scroll {
                    self.ui.update_popup_scroll = next;
                    self.repaint();
                }
            }
            Action::OpenReleasePage => {
                let url = match &self.ui.update_state {
                    UpdateState::Available(rel) if !rel.html_url.is_empty() => rel.html_url.clone(),
                    _ => format!("https://github.com/{}/{}/releases", updater::GITHUB_OWNER, updater::GITHUB_REPO),
                };
                shell_open_url(self.hwnd, &url);
                self.ui.status_text = format!("Opened {url}");
                self.ui.status_is_error = false;
                self.repaint();
            }
            Action::CheckUpdates => {
                if matches!(self.ui.update_state, UpdateState::Checking | UpdateState::Downloading(_)) {
                    return;
                }
                self.ui.update_state = UpdateState::Checking;
                self.ui.status_text = format!(
                    "Checking github.com/{}/{} for newer releases...",
                    updater::GITHUB_OWNER,
                    updater::GITHUB_REPO
                );
                self.ui.status_is_error = false;
                self.repaint();
                spawn_update_check(
                    self.hwnd,
                    self.cfg.root_dir.clone(),
                    self.hw.vendor,
                    Arc::clone(&self.updates),
                    true,
                );
            }
            Action::InstallUpdate => {
                if self.ui.running_pid.is_some() {
                    self.ui.status_text = "Close the running game before installing updates".to_owned();
                    self.ui.status_is_error = true;
                    self.repaint();
                    return;
                }
                let UpdateState::Available(rel) = self.ui.update_state.clone() else {
                    return;
                };
                self.ui.update_popup_open = false;
                self.ui.picker = None;
                self.ui.tab = Tab::System;
                self.ui.selected = 0;
                let shown = crate::updater::display_tag(&rel.tag);
                self.ui.update_state = UpdateState::Downloading(format!("Downloading {shown}..."));
                self.ui.status_text = format!("Downloading {shown} from GitHub Releases...");
                self.ui.status_is_error = false;
                self.repaint();
                spawn_update_install(self.hwnd, self.cfg.root_dir.clone(), rel, Arc::clone(&self.updates));
            }
            Action::OpenSupport => {
                shell_open_url(self.hwnd, mods::FLUXER_SUPPORT_URL);
                self.ui.status_text = format!("Opened Hurricane Support ({})", mods::FLUXER_SUPPORT_URL);
                self.ui.status_is_error = false;
                self.repaint();
            }
            Action::OpenHurricaneGitHub => {
                let url = format!("https://github.com/{}/{}", updater::GITHUB_OWNER, updater::GITHUB_REPO);
                shell_open_url(self.hwnd, &url);
                self.ui.status_text = format!("Opened {url}");
                self.ui.status_is_error = false;
                self.repaint();
            }
            Action::SetGraphicsMode(mode) => {
                if mode == self.cfg.graphics_mode {
                    return;
                }
                match self.cfg.apply_graphics_mode(mode) {
                    Ok(msg) => {
                        self.ui.status_text = msg;
                        self.ui.status_is_error = false;
                    }
                    Err(e) => {
                        self.ui.status_text = e;
                        self.ui.status_is_error = true;
                    }
                }
                self.repaint();
            }
            Action::SetEngineMode(mode) => {
                if self.cfg.engine_mode != mode {
                    self.cfg.engine_mode = mode;
                    match self.cfg.save_all() {
                        Ok(()) => {
                            let label = match mode {
                                config::EngineMode::NativeDx12 => "Native DX12 Core",
                                config::EngineMode::Classic => "Classic Core",
                                config::EngineMode::Auto => "Auto (Native DX12)",
                            };
                            self.ui.status_text = format!("Graphics engine set to {label}");
                            self.ui.status_is_error = false;
                        }
                        Err(e) => {
                            self.ui.status_text = e;
                            self.ui.status_is_error = true;
                        }
                    }
                    self.repaint();
                }
            }
            Action::ResetRecommendedPreset => {
                let (name, preset) = render::recommended_preset_for_hw(&self.hw);
                match self.cfg.apply_graphics_preset(preset) {
                    Ok(()) => {
                        self.ui.status_text = format!("Applied recommended preset for your GPU: {name}");
                        self.ui.status_is_error = false;
                    }
                    Err(e) => {
                        self.ui.status_text = e;
                        self.ui.status_is_error = true;
                    }
                }
                self.repaint();
            }
            Action::SetCustomTier(preset) => {
                if preset == GraphicsPreset::Custom || preset == self.cfg.graphics_preset {
                    return;
                }
                match self.cfg.apply_graphics_preset(preset) {
                    Ok(()) => {
                        self.ui.status_text = format!("Graphics preset set to {}", preset.label());
                        self.ui.status_is_error = false;
                    }
                    Err(e) => {
                        self.ui.status_text = e;
                        self.ui.status_is_error = true;
                    }
                }
                self.repaint();
            }
            Action::CycleSetting(row_id, delta) => {
                self.ui.selected_inspect = Some(row_id);
                if row_id == RowId::DepthOfField {
                    self.ui.pending_shader_warning = Some(PendingShaderChange::ToggleDepthOfField {
                        target_on: !self.cfg.depth_of_field,
                    });
                    self.ui.hover_action = None;
                    self.repaint();
                    return;
                }
                match apply_row_id_action(row_id, delta, &mut self.cfg, &self.hw) {
                    Ok(Some(msg)) => {
                        self.ui.status_text = msg;
                        self.ui.status_is_error = false;
                    }
                    Ok(None) => {}
                    Err(e) => {
                        self.ui.status_text = e;
                        self.ui.status_is_error = true;
                    }
                }
                self.repaint();
            }
            Action::ConfirmShaderWarning => {
                let Some(pending) = self.ui.pending_shader_warning.take() else {
                    return;
                };
                self.ui.hover_action = None;
                let res = match pending {
                    PendingShaderChange::GraphicsMode(mode) => self.cfg.apply_graphics_mode(mode).map(Some),
                    PendingShaderChange::CustomTier(preset) => self
                        .cfg
                        .apply_graphics_preset(preset)
                        .map(|()| Some(format!("Custom graphics preset set to {}", preset.label()))),
                    PendingShaderChange::ToggleDepthOfField { .. } => {
                        let r = apply_row_id_action(RowId::DepthOfField, 1, &mut self.cfg, &self.hw);
                        if r.is_ok() {
                            shaders::mark_needs_rewarm(
                                &mut self.ui.shader_prep,
                                "Depth of Field changed — open Shaders to pre-warm your updated shader cache.",
                            );
                            shaders::probe_shader_cache(&self.cfg, &mut self.ui.shader_prep);
                        }
                        r
                    }
                };
                match res {
                    Ok(Some(msg)) => {
                        self.ui.status_text = msg;
                        self.ui.status_is_error = false;
                    }
                    Ok(None) => {}
                    Err(e) => {
                        self.ui.status_text = e;
                        self.ui.status_is_error = true;
                    }
                }
                self.repaint();
            }
            Action::CancelShaderWarning => {
                if self.ui.pending_shader_warning.take().is_some() {
                    self.ui.hover_action = None;
                    self.repaint();
                }
            }
            Action::AcceptModWarning => {
                self.ui.mod_warning_accepted = true;
                self.ui.status_text = "Mods ready — drag & drop any .zip / .asi / .dll onto Hurricane to install".to_owned();
                self.ui.status_is_error = false;
                self.repaint();
            }
            Action::DeclineModWarning => {
                self.ui.tab = Tab::Settings;
                self.ui.selected = 0;
                self.ui.list_scroll = 0;
                self.ui.hover_action = None;
                self.repaint();
            }
            Action::DisableAllMods => {
                if self.ui.running_pid.is_some() {
                    self.ui.status_text = "Close the running game before toggling mods".to_owned();
                    self.ui.status_is_error = true;
                    self.repaint();
                    return;
                }
                match mods::disable_all_installed_mods(&self.cfg.root_dir) {
                    Ok(n) => {
                        self.cfg.scan_mods();
                        self.ui.status_text = if n == 0 {
                            "All mods are already disabled — ready for a clean support play.log".to_owned()
                        } else {
                            format!("Disabled {n} mod(s) — launch now for a clean unmodded play.log")
                        };
                        self.ui.status_is_error = false;
                    }
                    Err(e) => {
                        self.ui.status_text = e;
                        self.ui.status_is_error = true;
                    }
                }
                self.repaint();
            }
            Action::ToggleViseLoader => {
                if self.ui.running_pid.is_some() {
                    self.ui.status_text = "Close the running game before toggling VISE Loader".to_owned();
                    self.ui.status_is_error = true;
                    self.repaint();
                    return;
                }
                match mods::toggle_vise_loader(&self.cfg.root_dir) {
                    Ok(msg) => {
                        self.cfg.scan_mods();
                        self.ui.status_text = msg;
                        self.ui.status_is_error = false;
                    }
                    Err(e) => {
                        self.ui.status_text = e;
                        self.ui.status_is_error = true;
                    }
                }
                self.repaint();
            }
            Action::SetModFilter(filter) => {
                if self.ui.mod_filter != filter {
                    self.ui.mod_filter = filter;
                    self.ui.mod_remote_page = 1;
                    self.ui.list_scroll = 0;
                    if !matches!(filter, mods::ModBrowseFilter::OneClick | mods::ModBrowseFilter::Installed) {
                        self.start_remote_mods_fetch();
                    }
                    self.repaint();
                }
            }
            Action::FocusModSearch => {
                self.ui.mod_search_focused = true;
                self.repaint();
            }
            Action::ClearModSearch => {
                self.ui.mod_search.clear();
                self.ui.mod_remote_page = 1;
                self.ui.list_scroll = 0;
                if !matches!(self.ui.mod_filter, mods::ModBrowseFilter::OneClick | mods::ModBrowseFilter::Installed) {
                    self.start_remote_mods_fetch();
                }
                self.repaint();
            }
            Action::RunModSearch => {
                self.ui.mod_remote_page = 1;
                self.ui.list_scroll = 0;
                if matches!(self.ui.mod_filter, mods::ModBrowseFilter::OneClick | mods::ModBrowseFilter::Installed) {
                    self.ui.mod_filter = mods::ModBrowseFilter::All;
                }
                self.start_remote_mods_fetch();
                self.repaint();
            }
            Action::ModPagePrev => {
                if self.ui.mod_remote_page > 1 {
                    self.ui.mod_remote_page -= 1;
                    self.ui.list_scroll = 0;
                    self.start_remote_mods_fetch();
                    self.repaint();
                }
            }
            Action::ModPageNext => {
                if !self.ui.mod_remote_loading {
                    self.ui.mod_remote_page = self.ui.mod_remote_page.saturating_add(1);
                    self.ui.list_scroll = 0;
                    self.start_remote_mods_fetch();
                    self.repaint();
                }
            }
            Action::DownloadRemoteMod(idx) => {
                let Some(item) = self.ui.mod_remote.get(idx).cloned() else {
                    return;
                };
                if let Some(cidx) = item.catalog_idx {
                    self.start_catalog_mod_install(cidx);
                    return;
                }
                shell_open_url(self.hwnd, &item.page_url);
                let since = std::time::SystemTime::now();
                self.mod_watching = Some((item.title.clone(), item.file_name.clone(), since));
                self.ui.mod_detected_download = None;
                unsafe {
                    SetTimer(self.hwnd, TIMER_DL_WATCH, 1500, None);
                }
                self.ui.status_text = format!(
                    "Opened {} — watching Downloads folder to auto-detect archive",
                    item.title
                );
                self.ui.status_is_error = false;
                self.repaint();
            }
            Action::ToggleInstalledMod(midx) => {
                if self.ui.running_pid.is_some() {
                    self.ui.status_text = "Close the running game before toggling mods".to_owned();
                    self.ui.status_is_error = true;
                    self.repaint();
                    return;
                }
                match self.cfg.toggle_mod(midx) {
                    Ok(msg) => {
                        self.ui.status_text = msg;
                        self.ui.status_is_error = false;
                    }
                    Err(e) => {
                        self.ui.status_text = e;
                        self.ui.status_is_error = true;
                    }
                }
                self.repaint();
            }
            Action::InstallDetectedMod => {
                if let Some((_, path)) = self.ui.mod_detected_download.take() {
                    self.start_local_mod_install(path);
                }
            }
            Action::DismissDetectedMod => {
                self.ui.mod_detected_download = None;
                self.repaint();
            }
            Action::SelectSubTab(sub) => {
                self.ui.picker = None;
                self.ui.settings_search_focused = false;
                self.ui.settings_search.clear();
                self.ui.filter_modified_only = false;
                if self.ui.tab != Tab::Settings || self.ui.sub_tab != sub || self.ui.list_scroll != 0 {
                    self.ui.tab = Tab::Settings;
                    self.ui.sub_tab = sub;
                    self.ui.list_scroll = 0;
                    self.ui.selected_inspect = None;
                    if sub == render::SettingsSubTab::Controls {
                        self.cfg.scan_bindings();
                    }
                    self.repaint();
                }
            }
            Action::SelectSystemSubTab(sub) => {
                self.ui.picker = None;
                if self.ui.tab != Tab::System || self.ui.system_sub_tab != sub || self.ui.list_scroll != 0 {
                    self.ui.tab = Tab::System;
                    self.ui.system_sub_tab = sub;
                    self.ui.list_scroll = 0;
                    if sub == render::SystemSubTab::Updates {
                        self.cfg.scan_builds();
                    }
                    self.repaint();
                }
            }
            Action::ResetSection => {
                match reset_settings_subtab(self.ui.sub_tab, &mut self.cfg, &self.hw) {
                    Ok(msg) => {
                        self.ui.status_text = msg;
                        self.ui.status_is_error = false;
                    }
                    Err(e) => {
                        self.ui.status_text = e;
                        self.ui.status_is_error = true;
                    }
                }
                self.repaint();
            }
            Action::ResetSingleSetting(id) => {
                match reset_single_setting(id, &mut self.cfg, &self.hw) {
                    Ok(Some(msg)) => {
                        self.ui.status_text = msg;
                        self.ui.status_is_error = false;
                    }
                    Ok(None) => {}
                    Err(e) => {
                        self.ui.status_text = e;
                        self.ui.status_is_error = true;
                    }
                }
                self.repaint();
            }
            Action::TogglePlayMenu => {
                self.ui.play_menu_open = !self.ui.play_menu_open;
                self.ui.hover_action = None;
                self.repaint();
            }
            Action::FocusSettingsSearch => {
                self.ui.settings_search_focused = true;
                self.repaint();
            }
            Action::ClearSettingsSearch => {
                self.ui.settings_search.clear();
                self.ui.list_scroll = 0;
                self.repaint();
            }
            Action::ToggleModifiedFilter => {
                self.ui.filter_modified_only = !self.ui.filter_modified_only;
                self.ui.list_scroll = 0;
                self.repaint();
            }
            Action::InspectSetting(id) => {
                self.ui.selected_inspect = Some(id);
                self.repaint();
            }
            Action::SetInlineChoice(id, opt_idx) => {
                self.ui.selected_inspect = Some(id);
                match apply_inline_choice(id, opt_idx, &mut self.cfg, &self.hw) {
                    Ok(Some(msg)) => {
                        self.ui.status_text = msg;
                        self.ui.status_is_error = false;
                    }
                    Ok(None) => {}
                    Err(e) => {
                        self.ui.status_text = e;
                        self.ui.status_is_error = true;
                    }
                }
                self.repaint();
            }
            Action::ToggleSetting(id) => {
                self.ui.selected_inspect = Some(id);
                if id == RowId::DepthOfField {
                    self.ui.pending_shader_warning = Some(PendingShaderChange::ToggleDepthOfField {
                        target_on: !self.cfg.depth_of_field,
                    });
                    self.ui.hover_action = None;
                    self.repaint();
                    return;
                }
                match apply_toggle_setting(id, &mut self.cfg) {
                    Ok(Some(msg)) => {
                        self.ui.status_text = msg;
                        self.ui.status_is_error = false;
                    }
                    Ok(None) => {}
                    Err(e) => {
                        self.ui.status_text = e;
                        self.ui.status_is_error = true;
                    }
                }
                self.repaint();
            }
            Action::SelectPrepareMode(mode) => {
                if !self.ui.shader_prep.is_running() && self.ui.shader_prep.mode != mode {
                    self.ui.shader_prep.mode = mode;
                    self.ui.status_text = format!("Shader pre-load depth set to {} ({})", mode.label(), mode.eta_hint());
                    self.ui.status_is_error = false;
                    self.repaint();
                }
            }
            Action::StartShaderPrep => {
                if self.ui.running_pid.is_some() {
                    self.ui.status_text = "Close the running game before pre-loading shaders".to_owned();
                    self.ui.status_is_error = true;
                    self.repaint();
                    return;
                }
                if self.ui.shader_prep.is_running() {
                    return;
                }
                let mode = self.ui.shader_prep.mode;
                let hwnd_raw = self.hwnd as usize;
                let updates = Arc::clone(&self.updates);
                match shaders::spawn_prepare_shaders(&self.cfg, &self.hw, mode, move |ev| {
                    {
                        let mut u = updates.lock().unwrap_or_else(|e| e.into_inner());
                        u.shader_events.push(ev);
                    }
                    unsafe {
                        PostMessageW(hwnd_raw as HWND, WM_APP_REFRESH, 0, 0);
                    }
                }) {
                    Ok(handle) => {
                        self.shader_prep_handle = Some(handle);
                        self.ui.shader_prep.run_state = shaders::PrepRunState::Running;
                        self.ui.shader_prep.done = 0;
                        self.ui.shader_prep.total = 0;
                        self.ui.shader_prep.scanned_files = 0;
                        self.ui.shader_prep.unique_shaders = 0;
                        self.ui.shader_prep.errors = 0;
                        self.ui.shader_prep.rate_per_sec = 0.0;
                        self.ui.shader_prep.elapsed_secs = 0;
                        self.ui.shader_prep.phase_text = format!(
                            "Starting offline shader pre-loader ({} mode, {} threads)...",
                            mode.label(),
                            self.cfg.effective_preload_threads(&self.hw)
                        );
                        self.ui.status_text = format!("Pre-loading shaders ({} mode) — safe to pause anytime", mode.label());
                        self.ui.status_is_error = false;
                    }
                    Err(e) => {
                        self.ui.shader_prep.run_state = shaders::PrepRunState::Failed;
                        self.ui.shader_prep.phase_text = e.clone();
                        self.ui.status_text = e;
                        self.ui.status_is_error = true;
                    }
                }
                self.repaint();
            }
            Action::PauseShaderPrep => {
                if let Some(handle) = self.shader_prep_handle.take() {
                    handle.cancel();
                    self.ui.shader_prep.run_state = shaders::PrepRunState::Paused;
                    self.ui.shader_prep.phase_text = "Pausing cleanly and saving resume journal...".to_owned();
                    self.ui.status_text = "Paused shader pre-loader cleanly — progress saved on disk".to_owned();
                    self.ui.status_is_error = false;
                    self.repaint();
                }
            }
            Action::VerifySettingsXml => {
                let target_xml_limit = if self.cfg.frame_rate.parse::<u32>().is_ok_and(|n| n > 120) { 240 } else { 120 };
                let changed = updater::sanitize_title_settings_xml(&self.cfg.root_dir, target_xml_limit);
                self.cfg.scan_xml_clock();
                self.ui.status_text = if changed {
                    format!("Refreshed settings.xml cleanly (desiredFPS=60, frameRateLimit={target_xml_limit})")
                } else {
                    "settings.xml clock is already healthy (desiredFPS=60, frameRateLimit>=120)".to_owned()
                };
                self.ui.status_is_error = false;
                self.repaint();
            }
            Action::OpenSavesFolder => {
                let d = self.cfg.saves_dir();
                let _ = std::fs::create_dir_all(&d);
                shell_open(self.hwnd, &d);
            }
            Action::OpenBindingsIni => {
                let p = self.cfg.bindings_path();
                if !p.is_file() {
                    let _ = self.cfg.save_bindings_ini();
                }
                shell_open(self.hwnd, &p);
            }
            Action::RunAutoRepair => {
                let drv = setup::query_gpu_driver_version(self.hw.vendor, &self.hw.gpu_name);
                let rep = updater::auto_repair_local_install(&self.cfg.root_dir, drv.as_deref());
                let root = self.cfg.root_dir.clone();
                self.cfg = LauncherConfig::load(root, &self.hw);
                let _ = self.cfg.auto_detect_game_dir();
                self.ui.setup_report = setup::PcSetupReport::scan(&self.cfg, &self.hw);
                shaders::probe_shader_cache(&self.cfg, &mut self.ui.shader_prep);
                self.ui.status_text = if let Some(sum) = rep.summary() {
                    format!("Auto-repair fixed: {sum}")
                } else {
                    "Auto-repair check complete — all runtime files, shaders & settings.xml are healthy".to_owned()
                };
                self.ui.status_is_error = false;
                self.repaint();
            }
            Action::RestoreBackupIndex(idx) => {
                if idx < self.cfg.save_backups.len() {
                    self.cfg.selected_backup = idx;
                    self.handle_action(Action::RestoreSaveBackup);
                }
            }
        }
    }

    /// Automatic one-time NVIDIA driver shader-heap setup on Launch:
    /// if the user has an NVIDIA GPU still on the 512 MiB driver default, prompt once
    /// in plain English, run elevated `nv-profile --mb <1024|2048>` silently, wait for
    /// completion, verify the upgraded heap, and proceed directly into launching the game.
    fn maybe_auto_fix_nvidia_heap(&mut self) {
        if self.hw.vendor != hw::GpuVendor::Nvidia || self.nv_heap_prompted {
            return;
        }
        if !self.cfg.game_dir_valid() || !self.cfg.larp_exe_valid() {
            return;
        }
        let exe = self.cfg.bin_larp_exe();
        if self.ui.heap_status == HeapStatus::Checking {
            self.ui.heap_status = probe_nvidia_heap(&exe, self.hw.vendor);
            self.repaint();
        }
        let HeapStatus::Low(cur_mb) = self.ui.heap_status else {
            return;
        };
        self.nv_heap_prompted = true;
        let target_mb = recommended_nv_heap_mb(self.hw.vram_mb);
        let title = wide("Hurricane — One-Time NVIDIA Stability Setup");
        let body = wide(&format!(
            "Your NVIDIA driver shader heap is currently at {cur_mb} MiB (driver default), which can cause random Device Lost (0x887A0005) crashes in-game.\n\n\
             Hurricane can automatically raise it to {target_mb} MiB right now (one-time Windows Admin prompt), then launch the game.\n\n\
             Apply automatic fix and launch?"
        ));
        let answer = unsafe {
            MessageBoxW(
                self.hwnd,
                body.as_ptr(),
                title.as_ptr(),
                MB_YESNO | MB_ICONINFORMATION | MB_SETFOREGROUND,
            )
        };
        if answer != IDYES {
            self.ui.status_text = "Skipped NVIDIA heap fix — launching Hurricane…".to_owned();
            self.ui.status_is_error = false;
            self.repaint();
            return;
        }
        self.ui.status_text = format!("Applying one-time NVIDIA {target_mb} MiB shader-heap fix (Admin prompt)…");
        self.ui.status_is_error = false;
        self.ui.heap_status = HeapStatus::Checking;
        self.repaint();

        let args = format!("nv-profile --mb {target_mb} --exe hurricane-native.exe");
        let ran = shell_runas_wait(self.hwnd, &exe, &args);
        self.ui.heap_status = probe_nvidia_heap(&exe, self.hw.vendor);
        match self.ui.heap_status {
            HeapStatus::Ok(got) => {
                self.ui.status_text = format!("NVIDIA shader heap upgraded to {got} MiB — launching Hurricane!");
                self.ui.status_is_error = false;
            }
            _ => {
                self.ui.status_text = if ran {
                    "NVIDIA heap did not update — launching Hurricane anyway…".to_owned()
                } else {
                    "Admin prompt cancelled — launching Hurricane anyway…".to_owned()
                };
                self.ui.status_is_error = false;
            }
        }
        self.repaint();
    }

    fn run_elevated_setup_fix(
        &mut self,
        row_id: Option<RowId>,
        prompt_title: &str,
        prompt_body: &str,
        cli_flag: &'static str,
        pending_status: &str,
        ok_msg: &'static str,
        cancel_msg: &'static str,
        fail_msg: &'static str,
    ) {
        let Ok(exe) = std::env::current_exe() else {
            self.ui.status_text = "Could not locate Hurricane.exe path for elevated setup helper.".to_owned();
            self.ui.status_is_error = true;
            self.repaint();
            return;
        };
        let title_w = wide(prompt_title);
        let body_w = wide(prompt_body);
        let answer = unsafe {
            MessageBoxW(
                self.hwnd,
                body_w.as_ptr(),
                title_w.as_ptr(),
                MB_YESNO | MB_ICONINFORMATION | MB_SETFOREGROUND,
            )
        };
        if answer != IDYES {
            self.ui.status_text = cancel_msg.to_owned();
            self.ui.status_is_error = false;
            self.repaint();
            return;
        }
        self.ui.status_text = pending_status.to_owned();
        self.ui.status_is_error = false;
        self.repaint();

        let hwnd_raw = self.hwnd as usize;
        let updates = Arc::clone(&self.updates);
        std::thread::spawn(move || {
            let outcome = match shell_runas_wait_code(hwnd_raw as HWND, &exe, cli_flag) {
                Some(0) => (ok_msg.to_owned(), false, row_id),
                Some(_) => (fail_msg.to_owned(), true, row_id),
                None => (cancel_msg.to_owned(), false, row_id),
            };
            {
                let mut u = updates.lock().unwrap_or_else(|e| e.into_inner());
                u.setup_fix_result = Some(outcome);
            }
            unsafe {
                PostMessageW(hwnd_raw as HWND, WM_APP_REFRESH, 0, 0);
            }
        });
    }
}

fn spawn_catalog_fetch(hwnd: HWND, updates: Arc<Mutex<AsyncUpdates>>) {
    let hwnd_raw = hwnd as usize;
    std::thread::spawn(move || {
        let catalog = mods::fetch_remote_catalog();
        {
            let mut u = updates.lock().unwrap_or_else(|e| e.into_inner());
            u.mod_catalog = Some(catalog);
        }
        unsafe {
            PostMessageW(hwnd_raw as HWND, WM_APP_REFRESH, 0, 0);
        }
    });
}

fn spawn_local_mod_install(
    hwnd: HWND,
    root_dir: PathBuf,
    picked: PathBuf,
    catalog: Vec<mods::CatalogMod>,
    updates: Arc<Mutex<AsyncUpdates>>,
) {
    let hwnd_raw = hwnd as usize;
    std::thread::spawn(move || {
        let res = mods::install_local_mod(&root_dir, &picked, &catalog, |msg| {
            {
                let mut u = updates.lock().unwrap_or_else(|e| e.into_inner());
                u.mod_progress = Some(msg);
            }
            unsafe {
                PostMessageW(hwnd_raw as HWND, WM_APP_REFRESH, 0, 0);
            }
        })
        .map(|o| o.message);
        {
            let mut u = updates.lock().unwrap_or_else(|e| e.into_inner());
            u.mod_progress = None;
            u.mod_done = Some(res);
        }
        unsafe {
            PostMessageW(hwnd_raw as HWND, WM_APP_REFRESH, 0, 0);
        }
    });
}

fn spawn_catalog_mod_install(
    hwnd: HWND,
    root_dir: PathBuf,
    catalog: Vec<mods::CatalogMod>,
    mod_id: String,
    updates: Arc<Mutex<AsyncUpdates>>,
) {
    let hwnd_raw = hwnd as usize;
    std::thread::spawn(move || {
        let res = mods::install_catalog_mod(&root_dir, &catalog, &mod_id, false, |msg| {
            {
                let mut u = updates.lock().unwrap_or_else(|e| e.into_inner());
                u.mod_progress = Some(msg);
            }
            unsafe {
                PostMessageW(hwnd_raw as HWND, WM_APP_REFRESH, 0, 0);
            }
        })
        .map(|o| o.message);
        {
            let mut u = updates.lock().unwrap_or_else(|e| e.into_inner());
            u.mod_progress = None;
            u.mod_done = Some(res);
        }
        unsafe {
            PostMessageW(hwnd_raw as HWND, WM_APP_REFRESH, 0, 0);
        }
    });
}

fn spawn_fix_mod_deps(
    hwnd: HWND,
    root_dir: PathBuf,
    catalog: Vec<mods::CatalogMod>,
    missing: Vec<String>,
    updates: Arc<Mutex<AsyncUpdates>>,
) {
    let hwnd_raw = hwnd as usize;
    std::thread::spawn(move || {
        let res = mods::install_missing_deps(&root_dir, &catalog, &missing, |msg| {
            {
                let mut u = updates.lock().unwrap_or_else(|e| e.into_inner());
                u.mod_progress = Some(msg);
            }
            unsafe {
                PostMessageW(hwnd_raw as HWND, WM_APP_REFRESH, 0, 0);
            }
        });
        {
            let mut u = updates.lock().unwrap_or_else(|e| e.into_inner());
            u.mod_progress = None;
            u.mod_done = Some(res);
        }
        unsafe {
            PostMessageW(hwnd_raw as HWND, WM_APP_REFRESH, 0, 0);
        }
    });
}

fn spawn_uninstall_mod(
    hwnd: HWND,
    root_dir: PathBuf,
    mod_name: String,
    updates: Arc<Mutex<AsyncUpdates>>,
) {
    let hwnd_raw = hwnd as usize;
    std::thread::spawn(move || {
        let res = mods::uninstall_mod_with_progress(&root_dir, &mod_name, |msg| {
            {
                let mut u = updates.lock().unwrap_or_else(|e| e.into_inner());
                u.mod_progress = Some(msg);
            }
            unsafe {
                PostMessageW(hwnd_raw as HWND, WM_APP_REFRESH, 0, 0);
            }
        });
        {
            let mut u = updates.lock().unwrap_or_else(|e| e.into_inner());
            u.mod_progress = None;
            u.mod_done = Some(res);
        }
        unsafe {
            PostMessageW(hwnd_raw as HWND, WM_APP_REFRESH, 0, 0);
        }
    });
}

fn spawn_truekeys_restore(hwnd: HWND, root_dir: PathBuf, manual: bool, updates: Arc<Mutex<AsyncUpdates>>) {
    let hwnd_raw = hwnd as usize;
    std::thread::spawn(move || {
        let res = updater::ensure_truekeys_runtime(&root_dir);
        {
            let mut u = updates.lock().unwrap_or_else(|e| e.into_inner());
            u.truekeys_done = Some((res, manual));
        }
        unsafe {
            PostMessageW(hwnd_raw as HWND, WM_APP_REFRESH, 0, 0);
        }
    });
}

fn spawn_update_check(
    hwnd: HWND,
    root_dir: PathBuf,
    vendor: hw::GpuVendor,
    updates: Arc<Mutex<AsyncUpdates>>,
    manual: bool,
) {
    let hwnd_raw = hwnd as usize;
    std::thread::spawn(move || {
        let outcome = updater::check_latest_release_for_install(&root_dir, BUILD_TAG, vendor);
        {
            let mut u = updates.lock().unwrap_or_else(|e| e.into_inner());
            u.update_check = Some((outcome, manual));
        }
        unsafe {
            PostMessageW(hwnd_raw as HWND, WM_APP_REFRESH, 0, 0);
        }
    });
}

fn spawn_local_import(hwnd: HWND, root_dir: PathBuf, picked: PathBuf, updates: Arc<Mutex<AsyncUpdates>>) {
    let hwnd_raw = hwnd as usize;
    std::thread::spawn(move || {
        let result = updater::apply_local_import(&root_dir, &picked, |msg| {
            {
                let mut u = updates.lock().unwrap_or_else(|e| e.into_inner());
                u.update_progress = Some(msg);
            }
            unsafe {
                PostMessageW(hwnd_raw as HWND, WM_APP_REFRESH, 0, 0);
            }
        });
        {
            let mut u = updates.lock().unwrap_or_else(|e| e.into_inner());
            u.update_progress = None;
            u.update_applied = Some(result);
        }
        unsafe {
            PostMessageW(hwnd_raw as HWND, WM_APP_REFRESH, 0, 0);
        }
    });
}

fn spawn_update_install(hwnd: HWND, root_dir: PathBuf, rel: ReleaseInfo, updates: Arc<Mutex<AsyncUpdates>>) {
    let hwnd_raw = hwnd as usize;
    std::thread::spawn(move || {
        let result = updater::download_and_apply_update(&root_dir, &rel, |msg| {
            {
                let mut u = updates.lock().unwrap_or_else(|e| e.into_inner());
                u.update_progress = Some(msg);
            }
            unsafe {
                PostMessageW(hwnd_raw as HWND, WM_APP_REFRESH, 0, 0);
            }
        });
        {
            let mut u = updates.lock().unwrap_or_else(|e| e.into_inner());
            u.update_progress = None;
            u.update_applied = Some(result);
        }
        unsafe {
            PostMessageW(hwnd_raw as HWND, WM_APP_REFRESH, 0, 0);
        }
    });
}

fn spawn_remote_mods_fetch(
    hwnd: HWND,
    fetch_gen: u64,
    search: String,
    filter: mods::ModBrowseFilter,
    page: u32,
    catalog: Vec<mods::CatalogMod>,
    _root_dir: PathBuf,
    updates: Arc<Mutex<AsyncUpdates>>,
) {
    let hwnd_raw = hwnd as usize;
    std::thread::spawn(move || {
        let res = mods::fetch_remote_mods(&search, filter, page, 9, &catalog);
        {
            let mut u = updates.lock().unwrap_or_else(|e| e.into_inner());
            u.mod_remote_res = Some((fetch_gen, res));
        }
        unsafe {
            PostMessageW(hwnd_raw as HWND, WM_APP_REFRESH, 0, 0);
        }
    });
}

fn spawn_thumbs_fetch(hwnd: HWND, root_dir: PathBuf, urls: Vec<String>, updates: Arc<Mutex<AsyncUpdates>>) {
    let hwnd_raw = hwnd as usize;
    std::thread::spawn(move || {
        std::thread::scope(|s| {
            for url in urls.into_iter().take(12) {
                let root = root_dir.clone();
                let updates = Arc::clone(&updates);
                s.spawn(move || {
                    if let Some(img) = thumbs::fetch_and_decode_thumb(&root, &url, 320, 180) {
                        {
                            let mut u = updates.lock().unwrap_or_else(|e| e.into_inner());
                            u.mod_thumbs.push((url, img));
                        }
                        unsafe {
                            PostMessageW(hwnd_raw as HWND, WM_APP_REFRESH, 0, 0);
                        }
                    }
                });
            }
        });
    });
}

fn spawn_heap_probe(hwnd: HWND, larp_exe: PathBuf, vendor: hw::GpuVendor, updates: Arc<Mutex<AsyncUpdates>>, delay_ms: u64) {
    let hwnd_raw = hwnd as usize;
    std::thread::spawn(move || {
        if delay_ms > 0 {
            std::thread::sleep(std::time::Duration::from_millis(delay_ms));
        }
        let status = probe_nvidia_heap(&larp_exe, vendor);
        {
            let mut u = updates.lock().unwrap_or_else(|e| e.into_inner());
            u.heap_status = Some(status);
        }
        unsafe {
            PostMessageW(hwnd_raw as HWND, WM_APP_REFRESH, 0, 0);
        }
    });
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn shell_open(hwnd: HWND, path: &Path) {
    let op = wide("open");
    let file: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    unsafe {
        ShellExecuteW(hwnd, op.as_ptr(), file.as_ptr(), std::ptr::null(), std::ptr::null(), SW_SHOW);
    }
}

fn shell_open_url(hwnd: HWND, url: &str) {
    let op = wide("open");
    let target = wide(url);
    unsafe {
        ShellExecuteW(hwnd, op.as_ptr(), target.as_ptr(), std::ptr::null(), std::ptr::null(), SW_SHOW);
    }
}

/// Launches `exe` with `args` elevated via UAC (`runas`), hidden console window,
/// and waits up to 15 seconds for the helper to exit before returning `true`.
fn shell_runas_wait_code(hwnd: HWND, exe: &Path, args: &str) -> Option<u32> {
    use windows::Win32::Foundation::HWND as WinHwnd;
    use windows::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
    use windows::core::PCWSTR;

    let op = wide("runas");
    let file: Vec<u16> = exe.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let params = wide(args);
    let mut sei: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    sei.cbSize = size_of::<SHELLEXECUTEINFOW>() as u32;
    sei.fMask = SEE_MASK_NOCLOSEPROCESS;
    sei.hwnd = WinHwnd(hwnd);
    sei.lpVerb = PCWSTR(op.as_ptr());
    sei.lpFile = PCWSTR(file.as_ptr());
    sei.lpParameters = PCWSTR(params.as_ptr());
    sei.nShow = SW_HIDE;

    if unsafe { ShellExecuteExW(&mut sei) }.is_err() {
        return None;
    }
    let mut code = 0u32;
    if !sei.hProcess.is_invalid() && !sei.hProcess.0.is_null() {
        unsafe {
            WaitForSingleObject(sei.hProcess.0, 15_000);
            let _ = GetExitCodeProcess(sei.hProcess.0, &mut code);
            CloseHandle(sei.hProcess.0);
        }
    }
    Some(code)
}

fn shell_runas_wait(hwnd: HWND, exe: &Path, args: &str) -> bool {
    shell_runas_wait_code(hwnd, exe, args).is_some()
}

fn pick_folder(owner: HWND, start: Option<&Path>, title: &str) -> Option<PathBuf> {
    use windows::Win32::Foundation::HWND as WinHwnd;
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize,
    };
    use windows::Win32::UI::Shell::{
        FOS_FORCEFILESYSTEM, FOS_NOCHANGEDIR, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog, IShellItem,
        SHCreateItemFromParsingName, SIGDN_FILESYSPATH,
    };
    use windows::core::PCWSTR;

    unsafe {
        let init = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let picked = (|| -> windows::core::Result<PathBuf> {
            let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
            let opts = dialog.GetOptions()?;
            dialog.SetOptions(opts | FOS_FORCEFILESYSTEM | FOS_PICKFOLDERS | FOS_PATHMUSTEXIST | FOS_NOCHANGEDIR)?;
            let wtitle = wide(title);
            dialog.SetTitle(PCWSTR(wtitle.as_ptr()))?;
            if let Some(st) = start
                && st.is_dir()
            {
                let wpath: Vec<u16> = st.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
                if let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(wpath.as_ptr()), None) {
                    let _ = dialog.SetFolder(&item);
                }
            }
            let parent = (!owner.is_null()).then_some(WinHwnd(owner));
            dialog.Show(parent)?;
            let item = dialog.GetResult()?;
            let name = item.GetDisplayName(SIGDN_FILESYSPATH)?;
            let path = PathBuf::from(OsString::from_wide(name.as_wide()));
            CoTaskMemFree(Some(name.0 as *const c_void));
            Ok(path)
        })()
        .ok();
        if init.is_ok() {
            CoUninitialize();
        }
        picked
    }
}

fn pick_build_file(owner: HWND, start: Option<&Path>, title: &str) -> Option<PathBuf> {
    use windows::Win32::Foundation::HWND as WinHwnd;
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize,
    };
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{
        FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_NOCHANGEDIR, FileOpenDialog, IFileOpenDialog, IShellItem,
        SHCreateItemFromParsingName, SIGDN_FILESYSPATH,
    };
    use windows::core::PCWSTR;

    unsafe {
        let init = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let picked = (|| -> windows::core::Result<PathBuf> {
            let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
            let opts = dialog.GetOptions()?;
            dialog.SetOptions(opts | FOS_FORCEFILESYSTEM | FOS_FILEMUSTEXIST | FOS_NOCHANGEDIR)?;
            let wtitle = wide(title);
            dialog.SetTitle(PCWSTR(wtitle.as_ptr()))?;
            let f_name = wide("Build Packages & Binaries (*.zip; *.exe)");
            let f_spec = wide("*.zip;*.exe");
            let filters = [COMDLG_FILTERSPEC {
                pszName: PCWSTR(f_name.as_ptr()),
                pszSpec: PCWSTR(f_spec.as_ptr()),
            }];
            let _ = dialog.SetFileTypes(&filters);
            if let Some(st) = start
                && st.is_dir()
            {
                let wpath: Vec<u16> = st.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
                if let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(wpath.as_ptr()), None) {
                    let _ = dialog.SetFolder(&item);
                }
            }
            let parent = (!owner.is_null()).then_some(WinHwnd(owner));
            dialog.Show(parent)?;
            let item = dialog.GetResult()?;
            let name = item.GetDisplayName(SIGDN_FILESYSPATH)?;
            let path = PathBuf::from(OsString::from_wide(name.as_wide()));
            CoTaskMemFree(Some(name.0 as *const c_void));
            Ok(path)
        })()
        .ok();
        if init.is_ok() {
            CoUninitialize();
        }
        picked
    }
}

fn pick_mod_file(owner: HWND, start: Option<&Path>, title: &str) -> Option<PathBuf> {
    use windows::Win32::Foundation::HWND as WinHwnd;
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize,
    };
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{
        FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_NOCHANGEDIR, FileOpenDialog, IFileOpenDialog, IShellItem,
        SHCreateItemFromParsingName, SIGDN_FILESYSPATH,
    };
    use windows::core::PCWSTR;

    unsafe {
        let init = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let picked = (|| -> windows::core::Result<PathBuf> {
            let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
            let opts = dialog.GetOptions()?;
            dialog.SetOptions(opts | FOS_FORCEFILESYSTEM | FOS_FILEMUSTEXIST | FOS_NOCHANGEDIR)?;
            let wtitle = wide(title);
            dialog.SetTitle(PCWSTR(wtitle.as_ptr()))?;
            let f_name = wide("Mod Archives, Binaries & Scripts (*.zip; *.7z; *.rar; *.asi; *.dll; *.lua; *.luau)");
            let f_spec = wide("*.zip;*.7z;*.rar;*.asi;*.dll;*.lua;*.luau");
            let filters = [COMDLG_FILTERSPEC {
                pszName: PCWSTR(f_name.as_ptr()),
                pszSpec: PCWSTR(f_spec.as_ptr()),
            }];
            let _ = dialog.SetFileTypes(&filters);
            if let Some(st) = start
                && st.is_dir()
            {
                let wpath: Vec<u16> = st.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
                if let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(wpath.as_ptr()), None) {
                    let _ = dialog.SetFolder(&item);
                }
            }
            let parent = (!owner.is_null()).then_some(WinHwnd(owner));
            dialog.Show(parent)?;
            let item = dialog.GetResult()?;
            let name = item.GetDisplayName(SIGDN_FILESYSPATH)?;
            let path = PathBuf::from(OsString::from_wide(name.as_wide()));
            CoTaskMemFree(Some(name.0 as *const c_void));
            Ok(path)
        })()
        .ok();
        if init.is_ok() {
            CoUninitialize();
        }
        picked
    }
}

fn save_zip_file(owner: HWND, start: Option<&Path>, title: &str, default_name: &str) -> Option<PathBuf> {
    use windows::Win32::Foundation::HWND as WinHwnd;
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize,
    };
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{
        FOS_FORCEFILESYSTEM, FOS_NOCHANGEDIR, FOS_OVERWRITEPROMPT, FileSaveDialog, IFileSaveDialog, IShellItem,
        SHCreateItemFromParsingName, SIGDN_FILESYSPATH,
    };
    use windows::core::PCWSTR;

    unsafe {
        let init = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let picked = (|| -> windows::core::Result<PathBuf> {
            let dialog: IFileSaveDialog = CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER)?;
            let opts = dialog.GetOptions()?;
            dialog.SetOptions(opts | FOS_FORCEFILESYSTEM | FOS_OVERWRITEPROMPT | FOS_NOCHANGEDIR)?;
            let wtitle = wide(title);
            dialog.SetTitle(PCWSTR(wtitle.as_ptr()))?;
            let wname = wide(default_name);
            let _ = dialog.SetFileName(PCWSTR(wname.as_ptr()));
            let wext = wide("zip");
            let _ = dialog.SetDefaultExtension(PCWSTR(wext.as_ptr()));
            let f_name = wide("ZIP Archive (*.zip)");
            let f_spec = wide("*.zip");
            let filters = [COMDLG_FILTERSPEC {
                pszName: PCWSTR(f_name.as_ptr()),
                pszSpec: PCWSTR(f_spec.as_ptr()),
            }];
            let _ = dialog.SetFileTypes(&filters);
            if let Some(st) = start
                && st.is_dir()
            {
                let wpath: Vec<u16> = st.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
                if let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(wpath.as_ptr()), None) {
                    let _ = dialog.SetFolder(&item);
                }
            }
            let parent = (!owner.is_null()).then_some(WinHwnd(owner));
            dialog.Show(parent)?;
            let item = dialog.GetResult()?;
            let name = item.GetDisplayName(SIGDN_FILESYSPATH)?;
            let path = PathBuf::from(OsString::from_wide(name.as_wide()));
            CoTaskMemFree(Some(name.0 as *const c_void));
            Ok(path)
        })()
        .ok();
        if init.is_ok() {
            CoUninitialize();
        }
        picked
    }
}

fn extract_dropped_path(wparam: WPARAM) -> Option<PathBuf> {
    let hdrop = wparam as HDROP;
    // SAFETY: `hdrop` is the valid HDROP handle delivered with WM_DROPFILES.
    unsafe {
        let len = DragQueryFileW(hdrop, 0, std::ptr::null_mut(), 0);
        if len == 0 {
            DragFinish(hdrop);
            return None;
        }
        let mut buf = vec![0u16; len as usize + 1];
        let copied = DragQueryFileW(hdrop, 0, buf.as_mut_ptr(), buf.len() as u32);
        DragFinish(hdrop);
        if copied == 0 {
            return None;
        }
        buf.truncate(copied as usize);
        Some(PathBuf::from(OsString::from_wide(&buf)))
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let app_ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App };
    match msg {
        WM_CREATE => 0,
        WM_DROPFILES => {
            if let Some(picked) = extract_dropped_path(wparam)
                && !app_ptr.is_null()
            {
                unsafe { (*app_ptr).start_local_import(picked) };
            }
            0
        }
        WM_ERASEBKGND => 1,
        WM_GETMINMAXINFO => {
            if lparam != 0 {
                let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
                let scale = (dpi as f32 / 96.0).clamp(1.0, 2.5);
                let mut rc = RECT {
                    left: 0,
                    top: 0,
                    right: (MIN_CLIENT_W * scale).round() as i32,
                    bottom: (MIN_CLIENT_H * scale).round() as i32,
                };
                unsafe {
                    if AdjustWindowRectExForDpi(&mut rc, WINDOW_STYLE, 0, 0, dpi) == 0 {
                        AdjustWindowRectEx(&mut rc, WINDOW_STYLE, 0, 0);
                    }
                    let mmi = &mut *(lparam as *mut MINMAXINFO);
                    mmi.ptMinTrackSize.x = rc.right - rc.left;
                    mmi.ptMinTrackSize.y = rc.bottom - rc.top;
                }
            }
            0
        }
        WM_DPICHANGED => {
            // Per-Monitor V2 DPI change when dragging between monitors with
            // different scale factors: apply Windows' suggested window rect so
            // WM_SIZE re-creates the backing canvas cleanly with zero clipping.
            if lparam != 0 {
                let suggested = unsafe { &*(lparam as *const RECT) };
                unsafe {
                    SetWindowPos(
                        hwnd,
                        std::ptr::null_mut(),
                        suggested.left,
                        suggested.top,
                        (suggested.right - suggested.left).max(320),
                        (suggested.bottom - suggested.top).max(240),
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
            if !app_ptr.is_null() {
                unsafe { (*app_ptr).sync_canvas_to_client() };
            }
            0
        }
        WM_SIZE => {
            if !app_ptr.is_null() && wparam as u32 != SIZE_MINIMIZED {
                let cw = (lparam & 0xFFFF) as u32;
                let ch = ((lparam >> 16) & 0xFFFF) as u32;
                if cw > 0 && ch > 0 {
                    unsafe {
                        (*app_ptr).resize_canvas(cw, ch);
                        UpdateWindow(hwnd);
                    }
                } else {
                    unsafe { (*app_ptr).sync_canvas_to_client() };
                }
            }
            0
        }
        WM_EXITSIZEMOVE => {
            if !app_ptr.is_null() {
                unsafe {
                    (*app_ptr).sync_canvas_to_client();
                    UpdateWindow(hwnd);
                }
            }
            0
        }
        WM_PAINT => {
            if !app_ptr.is_null() {
                unsafe { (*app_ptr).sync_canvas_to_client() };
            }
            let mut ps: PAINTSTRUCT = unsafe { std::mem::zeroed() };
            let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
            if !app_ptr.is_null() {
                let app = unsafe { &*app_ptr };
                app.canvas.blit_to(hdc);
            }
            unsafe { EndPaint(hwnd, &ps) };
            0
        }
        WM_MOUSEMOVE => {
            if !app_ptr.is_null() {
                let app = unsafe { &mut *app_ptr };
                app.sync_canvas_to_client();
                let x = (lparam & 0xFFFF) as i16 as f32;
                let y = ((lparam >> 16) & 0xFFFF) as i16 as f32;
                let hit = app.hits.iter().find(|h| h.contains(x, y));
                let next_act = hit.map(|h| h.action);
                let next_row = hit.and_then(|h| h.row_idx);
                let next_inspect = hit.and_then(|h| h.inspect_id());
                if next_act != app.ui.hover_action || next_row != app.ui.hover_row || next_inspect != app.ui.hover_inspect {
                    app.ui.hover_action = next_act;
                    app.ui.hover_row = next_row;
                    app.ui.hover_inspect = next_inspect;
                    app.repaint();
                }
            }
            0
        }
        WM_SETCURSOR => {
            if !app_ptr.is_null() && (lparam & 0xFFFF) == 1 {
                let app = unsafe { &*app_ptr };
                let id = if app.ui.hover_action.is_some() { IDC_HAND } else { IDC_ARROW };
                unsafe {
                    SetCursor(LoadCursorW(std::ptr::null_mut(), id));
                }
                return 1;
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_LBUTTONDOWN => {
            if !app_ptr.is_null() {
                let app = unsafe { &mut *app_ptr };
                app.sync_canvas_to_client();
                let x = (lparam & 0xFFFF) as i16 as f32;
                let y = ((lparam >> 16) & 0xFFFF) as i16 as f32;
                if let Some(act) = app.hits.iter().find(|h| h.contains(x, y)).map(|h| h.action) {
                    if act != Action::TogglePlayMenu && app.ui.play_menu_open {
                        app.ui.play_menu_open = false;
                    }
                    if act != Action::FocusModSearch && app.ui.mod_search_focused {
                        app.ui.mod_search_focused = false;
                    }
                    if act != Action::FocusSettingsSearch && app.ui.settings_search_focused {
                        app.ui.settings_search_focused = false;
                    }
                    app.handle_action(act);
                } else if app.ui.mod_search_focused || app.ui.settings_search_focused || app.ui.play_menu_open {
                    app.ui.mod_search_focused = false;
                    app.ui.settings_search_focused = false;
                    app.ui.play_menu_open = false;
                    app.repaint();
                }
            }
            0
        }
        WM_CHAR => {
            if !app_ptr.is_null() {
                let app = unsafe { &mut *app_ptr };
                if app.ui.tab == Tab::Settings && app.ui.settings_search_focused {
                    let ch = wparam as u32;
                    match ch {
                        0x08 => {
                            app.ui.settings_search.pop();
                            app.ui.list_scroll = 0;
                            app.repaint();
                        }
                        0x1B | 0x0D => {
                            app.ui.settings_search_focused = false;
                            app.repaint();
                        }
                        _ if (0x20..=0x7E).contains(&ch) && app.ui.settings_search.len() < 40 => {
                            if let Some(c) = char::from_u32(ch) {
                                app.ui.settings_search.push(c);
                                app.ui.list_scroll = 0;
                                app.repaint();
                            }
                        }
                        _ => {}
                    }
                    return 0;
                }
                if app.ui.tab == Tab::Mods && app.ui.mod_warning_accepted && app.ui.mod_search_focused {
                    let ch = wparam as u32;
                    match ch {
                        0x08 => {
                            // Backspace
                            app.ui.mod_search.pop();
                            app.repaint();
                        }
                        0x0D => {
                            // Enter: run search on the title-mods.fr
                            app.handle_action(Action::RunModSearch);
                        }
                        0x1B => {
                            // Escape: unfocus search
                            app.ui.mod_search_focused = false;
                            app.repaint();
                        }
                        _ if (0x20..=0x7E).contains(&ch) && app.ui.mod_search.len() < 48 => {
                            if let Some(c) = char::from_u32(ch) {
                                app.ui.mod_search.push(c);
                                app.repaint();
                            }
                        }
                        _ => {}
                    }
                    return 0;
                }
            }
            0
        }
        WM_TIMER => {
            if !app_ptr.is_null() && wparam == TIMER_DL_WATCH {
                unsafe { (*app_ptr).poll_downloads_watcher() };
            }
            0
        }
        WM_MOUSEWHEEL => {
            if !app_ptr.is_null() {
                let app = unsafe { &mut *app_ptr };
                let wheel_delta = ((wparam >> 16) & 0xFFFF) as u16 as i16;
                let step = if wheel_delta > 0 { -3 } else { 3 };
                if app.ui.pending_shader_warning.is_some()
                    || app.ui.setup_guide.is_some()
                    || app.ui.shader_cache_modal_open
                {
                    return 0;
                }
                if app.ui.picker.is_some() {
                    app.handle_action(Action::PickerScroll(step));
                } else if app.ui.update_popup_open {
                    app.handle_action(Action::UpdatePopupScroll(step));
                } else {
                    let list_step = if wheel_delta > 0 { -2 } else { 2 };
                    app.handle_action(Action::ListScroll(list_step));
                }
            }
            0
        }
        WM_KEYDOWN => {
            if !app_ptr.is_null() {
                let app = unsafe { &mut *app_ptr };
                let vk = wparam as u32;
                if app.ui.play_menu_open {
                    if vk == 0x1B {
                        app.ui.play_menu_open = false;
                        app.repaint();
                    }
                    return 0;
                }
                if app.ui.setup_guide.is_some() {
                    if vk == 0x1B {
                        app.handle_action(Action::CloseSetupGuide);
                    }
                    return 0;
                }
                if app.ui.shader_cache_modal_open {
                    if vk == 0x1B {
                        app.handle_action(Action::CloseShaderCacheModal);
                    }
                    return 0;
                }
                if app.ui.pending_shader_warning.is_some() {
                    match vk {
                        0x1B => app.handle_action(Action::CancelShaderWarning), // VK_ESCAPE
                        0x0D => app.handle_action(Action::ConfirmShaderWarning), // VK_RETURN
                        _ => {}
                    }
                    return 0;
                }
                if let Some(mut picker) = app.ui.picker {
                    let total = picker_meta(picker.row_id, &app.cfg, &app.hw)
                        .map(|m| m.options.len())
                        .unwrap_or(0);
                    let page = (PICKER_VISIBLE_ROWS as i32 - 1).max(1);
                    match vk {
                        0x1B => app.handle_action(Action::ClosePicker), // VK_ESCAPE
                        0x26 => {
                            // VK_UP
                            picker.move_focus(-1, total);
                            app.ui.picker = Some(picker);
                            app.repaint();
                        }
                        0x28 => {
                            // VK_DOWN
                            picker.move_focus(1, total);
                            app.ui.picker = Some(picker);
                            app.repaint();
                        }
                        0x21 => {
                            // VK_PRIOR (PgUp)
                            picker.move_focus(-page, total);
                            app.ui.picker = Some(picker);
                            app.repaint();
                        }
                        0x22 => {
                            // VK_NEXT (PgDn)
                            picker.move_focus(page, total);
                            app.ui.picker = Some(picker);
                            app.repaint();
                        }
                        0x0D => app.handle_action(Action::PickerConfirm), // VK_RETURN
                        _ => {}
                    }
                    return 0;
                }
                if app.ui.update_popup_open {
                    match vk {
                        0x1B => app.handle_action(Action::CloseUpdatePopup),     // VK_ESCAPE
                        0x26 => app.handle_action(Action::UpdatePopupScroll(-1)), // VK_UP
                        0x28 => app.handle_action(Action::UpdatePopupScroll(1)),  // VK_DOWN
                        0x21 => app.handle_action(Action::UpdatePopupScroll(-8)), // VK_PRIOR (PgUp)
                        0x22 => app.handle_action(Action::UpdatePopupScroll(8)),  // VK_NEXT (PgDn)
                        0x0D => app.handle_action(Action::InstallUpdate),         // VK_RETURN
                        _ => {}
                    }
                    return 0;
                }
                if app.ui.tab == Tab::Settings && app.ui.settings_search_focused {
                    return 0;
                }
                if app.ui.tab == Tab::Mods && app.ui.mod_warning_accepted && app.ui.mod_search_focused {
                    return 0;
                }
                if app.ui.tab == Tab::Mods && !app.ui.mod_warning_accepted {
                    match vk {
                        0x1B => app.handle_action(Action::DeclineModWarning),
                        0x0D => app.handle_action(Action::AcceptModWarning),
                        _ => {}
                    }
                    return 0;
                }
                let rows = rows_for_tab_all(
                    app.ui.tab,
                    &app.cfg,
                    &app.hw,
                    &app.ui.update_state,
                    app.ui.heap_status,
                    &app.ui.setup_report,
                    &app.ui.mod_catalog,
                    app.ui.mod_busy.as_deref(),
                );
                let row_count = rows.len().max(1);
                match vk {
                    0x26 => {
                        // VK_UP
                        app.ui.selected = (app.ui.selected + row_count - 1) % row_count;
                        app.ensure_list_visible();
                        app.repaint();
                    }
                    0x28 => {
                        // VK_DOWN
                        app.ui.selected = (app.ui.selected + 1) % row_count;
                        app.ensure_list_visible();
                        app.repaint();
                    }
                    0x25 => app.handle_action(Action::RowClick(app.ui.selected, -1)), // VK_LEFT
                    0x27 => app.handle_action(Action::RowClick(app.ui.selected, 1)),  // VK_RIGHT
                    0x0D => {
                        // VK_RETURN: dispatch cleanly by RowKind
                        if let Some(row) = rows.get(app.ui.selected) {
                            match &row.kind {
                                RowKind::Picker { count, .. } if *count > 0 => {
                                    app.handle_action(Action::OpenPicker(row.id, app.ui.selected));
                                }
                                RowKind::Path { .. } => app.handle_action(Action::BrowseGameDir),
                                RowKind::ActionButton { action, .. } => app.handle_action(*action),
                                RowKind::HealthCheck { action: Some((_, act)), .. } => app.handle_action(*act),
                                _ => app.handle_action(Action::RowClick(app.ui.selected, 1)),
                            }
                        }
                    }
                    0x09 => {
                        // VK_TAB
                        let tabs = Tab::visible_tabs(app.cfg.advanced_info);
                        let cur = tabs.iter().position(|&t| t == app.ui.tab).unwrap_or(0);
                        let next = (cur + 1) % tabs.len();
                        app.handle_action(Action::SelectTab(tabs[next]));
                    }
                    _ => {}
                }
            }
            0
        }
        WM_APP_REFRESH => {
            if !app_ptr.is_null() {
                unsafe { (*app_ptr).drain_updates() };
            }
            0
        }
        WM_DESTROY => {
            if !app_ptr.is_null() {
                unsafe {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    drop(Box::from_raw(app_ptr));
                }
                updater::terminate_hurricane_engine_processes();
            }
            unsafe { PostQuitMessage(0) };
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn main() {
    // Process-local dynamic DLL search guard: restrict LoadLibrary* calls inside
    // Hurricane.exe to System32 so stray mod/overlay DLLs in the install folder
    // cannot hijack the launcher UI. Intentionally avoids SetDllDirectoryW so
    // child larp-hurricane.exe processes keep their normal DLL search order.
    unsafe {
        let _ = windows_sys::Win32::System::LibraryLoader::SetDefaultDllDirectories(
            windows_sys::Win32::System::LibraryLoader::LOAD_LIBRARY_SEARCH_SYSTEM32,
        );
    }

    match std::env::args().nth(1).as_deref() {
        Some("--fix-pagefile-auto") => {
            let code = i32::from(setup::apply_pagefile_system_managed().is_err());
            std::process::exit(code);
        }
        Some("--fix-hags-on") => {
            let code = i32::from(setup::apply_hags_enable().is_err());
            std::process::exit(code);
        }
        Some("--fix-rtss-exclude") => {
            let code = i32::from(setup::apply_rtss_exclude().is_err());
            std::process::exit(code);
        }
        _ => {}
    }

    // Per-Monitor V2 DPI awareness (-4) so typography is crisp on 1440p/4K displays.
    unsafe {
        SetProcessDpiAwarenessContext(-4isize);
    }

    let root = LauncherConfig::resolve_root();
    updater::cleanup_old_launcher(&root);
    let hw = detect_hardware();
    let driver_ver = setup::query_gpu_driver_version(hw.vendor, &hw.gpu_name);
    let startup_repair = updater::auto_repair_local_install(&root, driver_ver.as_deref());
    let mut cfg = LauncherConfig::load(root, &hw);
    let auto_game = cfg.auto_detect_game_dir();
    let auto_snatched = cfg.auto_snatch_if_empty();
    let mut ui = UiState::new(&cfg, &hw);
    if let Some(repair_msg) = startup_repair.summary() {
        if !ui.status_is_error {
            ui.status_text = format!("Auto-repaired: {repair_msg} · Ready to launch {BUILD_TAG}");
        }
    } else if let Some(msg) = auto_snatched {
        if !ui.status_is_error {
            ui.status_text = format!("{msg} · Ready to launch {BUILD_TAG}");
        } else {
            ui.status_text = format!("{msg} — select your game folder to play");
        }
    } else if let Some(msg) = auto_game {
        if !ui.status_is_error {
            ui.status_text = format!("{msg} · Ready to launch {BUILD_TAG}");
        }
    } else if !ui.status_is_error
        && let Some(advisory) = config::check_last_session_advisory(&cfg.logs_dir())
    {
        ui.status_text = advisory;
        ui.status_is_error = true;
    }

    let class_name = wide("HurricaneLauncherWindow");
    let title = wide(&format!("Hurricane | Vice DX12  —  {BUILD_TAG}"));
    let hinstance = unsafe { GetModuleHandleW(std::ptr::null()) };
    let icon_big = unsafe {
        LoadImageW(
            hinstance,
            1usize as *const u16,
            IMAGE_ICON,
            GetSystemMetrics(SM_CXICON),
            GetSystemMetrics(SM_CYICON),
            LR_DEFAULTSIZE | LR_SHARED,
        )
    };
    let icon_small = unsafe {
        LoadImageW(
            hinstance,
            1usize as *const u16,
            IMAGE_ICON,
            GetSystemMetrics(SM_CXSMICON),
            GetSystemMetrics(SM_CYSMICON),
            LR_DEFAULTSIZE | LR_SHARED,
        )
    };

    let wc = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(wnd_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinstance,
        hIcon: icon_big,
        hCursor: unsafe { LoadCursorW(std::ptr::null_mut(), IDC_ARROW) },
        hbrBackground: std::ptr::null_mut(),
        lpszMenuName: std::ptr::null(),
        lpszClassName: class_name.as_ptr(),
    };
    unsafe {
        RegisterClassW(&wc);
    }

    let style = WINDOW_STYLE;
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class_name.as_ptr(),
            title.as_ptr(),
            style,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            BASE_W as i32,
            BASE_H as i32,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinstance,
            std::ptr::null(),
        )
    };
    if hwnd.is_null() {
        return;
    }
    const WM_COPYGLOBALDATA: u32 = 0x0049;
    unsafe {
        DragAcceptFiles(hwnd, 1);
        let _ = ChangeWindowMessageFilterEx(hwnd, WM_DROPFILES, MSGFLT_ALLOW, std::ptr::null_mut());
        let _ = ChangeWindowMessageFilterEx(hwnd, WM_COPYGLOBALDATA, MSGFLT_ALLOW, std::ptr::null_mut());
        if !icon_big.is_null() {
            SendMessageW(hwnd, WM_SETICON, ICON_BIG as usize, icon_big as isize);
        }
        if !icon_small.is_null() {
            SendMessageW(hwnd, WM_SETICON, ICON_SMALL as usize, icon_small as isize);
        }
    }

    // Scale window cleanly to monitor DPI and center on screen.
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
    let scale = (dpi as f32 / 96.0).clamp(1.0, 2.0);
    let cw = (BASE_W as f32 * scale).round() as i32;
    let ch = (BASE_H as f32 * scale).round() as i32;
    let mut rc = RECT { left: 0, top: 0, right: cw, bottom: ch };
    unsafe {
        if AdjustWindowRectExForDpi(&mut rc, style, 0, 0, dpi) == 0 {
            AdjustWindowRectEx(&mut rc, style, 0, 0);
        }
        let win_w = rc.right - rc.left;
        let win_h = rc.bottom - rc.top;
        let sx = GetSystemMetrics(SM_CXSCREEN);
        let sy = GetSystemMetrics(SM_CYSCREEN);
        let x = ((sx - win_w) / 2).max(20);
        let y = ((sy - win_h) / 2).max(20);
        windows_sys::Win32::UI::WindowsAndMessaging::SetWindowPos(hwnd, std::ptr::null_mut(), x, y, win_w, win_h, 0x0004);

        // Native dark Sunset Dusk rail title bar (#090611 in COLORREF 0x00BBGGRR, Windows 11 22H2+).
        let dark: u32 = 1;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, (&dark as *const u32).cast(), size_of::<u32>() as u32);
        let caption_bgr: u32 = 0x0011_0609;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_CAPTION_COLOR, (&caption_bgr as *const u32).cast(), size_of::<u32>() as u32);
    }

    let mut client = RECT { left: 0, top: 0, right: cw, bottom: ch };
    unsafe {
        GetClientRect(hwnd, &mut client);
    }
    let real_w = (client.right - client.left).max(320) as u32;
    let real_h = (client.bottom - client.top).max(240) as u32;
    let Some(canvas) = Canvas::new(real_w, real_h) else {
        return;
    };

    let updates = Arc::new(Mutex::new(AsyncUpdates::default()));
    let larp_exe = cfg.bin_larp_exe();
    let xess_root = cfg.root_dir.clone();
    let tk_root = cfg.root_dir.clone();
    let tk_needs_restore = false;
    let vendor = hw.vendor;
    let mut app = Box::new(App {
        hwnd,
        cfg,
        hw,
        ui,
        canvas,
        hits: Vec::new(),
        updates: Arc::clone(&updates),
        nv_heap_prompted: false,
        mod_fetch_gen: 0,
        mod_watching: None,
        rpc_stop: None,
        shader_prep_handle: None,
        native_relaunch_pending: false,
    });
    app.repaint();
    let ptr = Box::into_raw(app);
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
        ShowWindow(hwnd, SW_SHOW);
    }

    let upd_root = xess_root.clone();
    if vendor == hw::GpuVendor::Nvidia {
        spawn_heap_probe(hwnd, larp_exe, vendor, Arc::clone(&updates), 0);
    }
    spawn_update_check(hwnd, upd_root, vendor, Arc::clone(&updates), false);
    spawn_catalog_fetch(hwnd, Arc::clone(&updates));
    if tk_needs_restore {
        spawn_truekeys_restore(hwnd, tk_root, false, Arc::clone(&updates));
    }
    if !updater::xess_runtime_ready(&xess_root) {
        let _ = std::thread::Builder::new()
            .name("hurricane-xess-fetch".into())
            .spawn(move || {
                let _ = updater::ensure_xess_runtime(&xess_root);
            });
    }

    let mut msg: MSG = unsafe { std::mem::zeroed() };
    unsafe {
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recommended_nv_heap_scales_safely_by_vram() {
        assert_eq!(recommended_nv_heap_mb(8_192), 1024);
        assert_eq!(recommended_nv_heap_mb(10_240), 1024);
        assert_eq!(recommended_nv_heap_mb(12_288), 2048);
        assert_eq!(recommended_nv_heap_mb(24_576), 2048);
    }

    #[test]
    fn win32_window_resize_updates_canvas_and_hits() {
        let dpi_res = unsafe { SetProcessDpiAwarenessContext(-4isize) };
        let class_name = wide("HurricaneResizeProbeWin");
        let hinstance = unsafe { GetModuleHandleW(std::ptr::null()) };
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: std::ptr::null_mut(),
            hCursor: unsafe { LoadCursorW(std::ptr::null_mut(), IDC_ARROW) },
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: class_name.as_ptr(),
        };
        unsafe { RegisterClassW(&wc); }
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class_name.as_ptr(),
                wide("probe").as_ptr(),
                WINDOW_STYLE,
                0,
                0,
                1180,
                720,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                hinstance,
                std::ptr::null(),
            )
        };
        assert!(!hwnd.is_null());
        let dpi = unsafe { GetDpiForWindow(hwnd) };
        let mut client = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        unsafe { GetClientRect(hwnd, &mut client); }
        let cw = (client.right - client.left).max(320) as u32;
        let ch = (client.bottom - client.top).max(240) as u32;
        eprintln!("INIT: dpi_res={dpi_res} dpi={dpi} client={cw}x{ch}");
        let hw = hw::HardwareInfo {
            gpu_name: "NVIDIA GeForce RTX 4090".into(),
            vendor: hw::GpuVendor::Nvidia,
            device_id: 0,
            vram_mb: 24_564,
            shared_vram_mb: 0,
            cpu_threads: 20,
            ram_gb: 32,
            commit_gb: 80,
            monitor_w: 2560,
            monitor_h: 1440,
            native_dx12: Default::default(),
        };
        let root = std::env::temp_dir().join(format!("hurricane_win32_resize_{}", std::process::id()));
        let mut cfg = LauncherConfig::load(root.clone(), &hw);
        cfg.game_dir = r"C:\Games\HurricaneDemo\game".into();
        let ui = UiState::new(&cfg, &hw);
        let canvas = Canvas::new(cw, ch).expect("canvas");
        let mut app = Box::new(App {
            hwnd,
            cfg,
            hw,
            ui,
            canvas,
            hits: Vec::new(),
            updates: Arc::new(Mutex::new(AsyncUpdates::default())),
            nv_heap_prompted: false,
            mod_fetch_gen: 0,
            mod_watching: None,
            rpc_stop: None,
            shader_prep_handle: None,
            native_relaunch_pending: false,
        });
        app.repaint();
        let ptr = Box::into_raw(app);
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize); }

        #[link(name = "user32")]
        unsafe extern "system" {
            fn GetGuiResources(hprocess: *mut c_void, uiflags: u32) -> u32;
        }
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetCurrentProcess() -> *mut c_void;
        }
        let gdi_before = unsafe { GetGuiResources(GetCurrentProcess(), 0) };

        // Simulate a 40-tick live border drag across multiple DPI/aspect sizes.
        for step in 0..40 {
            let tw = 960 + (step * 36);
            let th = 600 + (step * 18);
            unsafe {
                SetWindowPos(hwnd, std::ptr::null_mut(), 0, 0, tw, th, SWP_NOZORDER | SWP_NOACTIVATE);
            }
        }
        let gdi_after_drag = unsafe { GetGuiResources(GetCurrentProcess(), 0) };
        eprintln!("GDI handles: before={gdi_before} after_40_resizes={gdi_after_drag}");
        assert!(
            gdi_after_drag <= gdi_before + 80,
            "GDI handle leak during resize drag: before={gdi_before} after={gdi_after_drag}"
        );

        for (tw, th) in [(1600, 960), (960, 620), (2200, 1280)] {
            unsafe {
                SetWindowPos(hwnd, std::ptr::null_mut(), 0, 0, tw, th, SWP_NOZORDER | SWP_NOACTIVATE);
                GetClientRect(hwnd, &mut client);
            }
            let rcw = (client.right - client.left) as u32;
            let rch = (client.bottom - client.top) as u32;
            let app_ref = unsafe { &*ptr };
            eprintln!("AFTER SetWindowPos({tw}x{th}): client={rcw}x{rch} canvas={:?} hits={}", app_ref.canvas.size(), app_ref.hits.len());
            assert_eq!(app_ref.canvas.size(), (rcw, rch));

            // Click Mods sidebar button
            let mods_hit = app_ref.hits.iter().find(|h| h.action == Action::SelectTab(Tab::Mods)).expect("mods hit");
            let mx = ((mods_hit.x0 + mods_hit.x1) * 0.5).round() as i32;
            let my = ((mods_hit.y0 + mods_hit.y1) * 0.5).round() as i32;
            unsafe { SendMessageW(hwnd, WM_LBUTTONDOWN, 1, ((my as isize & 0xFFFF) << 16) | (mx as isize & 0xFFFF)); }
            let app_ref2 = unsafe { &*ptr };
            assert_eq!(app_ref2.ui.tab, Tab::Mods, "click Mods failed at {tw}x{th}");

            // Click Graphics sidebar button
            let gfx_hit = app_ref2.hits.iter().find(|h| h.action == Action::SelectSubTab(render::SettingsSubTab::Graphics)).expect("gfx hit");
            let gx = ((gfx_hit.x0 + gfx_hit.x1) * 0.5).round() as i32;
            let gy = ((gfx_hit.y0 + gfx_hit.y1) * 0.5).round() as i32;
            unsafe { SendMessageW(hwnd, WM_LBUTTONDOWN, 1, ((gy as isize & 0xFFFF) << 16) | (gx as isize & 0xFFFF)); }
            let app_ref3 = unsafe { &*ptr };
            assert_eq!(app_ref3.ui.tab, Tab::Settings, "click Graphics failed at {tw}x{th}");

            // Click a toggle (Ray Reconstruction) and verify state flips
            let rr_before = app_ref3.cfg.ray_reconstruction;
            let rr_hit = app_ref3.hits.iter().find(|h| h.action == Action::ToggleSetting(RowId::RayReconstruction)).expect("rr hit");
            let rx = ((rr_hit.x0 + rr_hit.x1) * 0.5).round() as i32;
            let ry = ((rr_hit.y0 + rr_hit.y1) * 0.5).round() as i32;
            unsafe { SendMessageW(hwnd, WM_LBUTTONDOWN, 1, ((ry as isize & 0xFFFF) << 16) | (rx as isize & 0xFFFF)); }
            let app_ref4 = unsafe { &*ptr };
            assert_ne!(app_ref4.cfg.ray_reconstruction, rr_before, "toggle Ray Reconstruction failed at {tw}x{th}");
        }
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow(hwnd);
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}

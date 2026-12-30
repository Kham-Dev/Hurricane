//! NVIDIA's Reflex and DLSS frame generation, through Streamline.
//!
//! Reflex holds the engine's update back until the card can take what it makes, so what the player does is read as late as can be. Frame generation
//! shows pictures between two of the engine's: it takes over the window's buffers ([`factory`]), and wants with each picture how far away everything
//! in it is and where it moved ([`describe`]), which is said where DLSS is given the same. Both know a frame by its number, which has to come along
//! from the engine's update to the present ([`numbers`]).
//!
//! `settings.ini` (F10 Picture): `reflex=off|on|boost`, `frame_generation=off|2x|3x|4x`; the same may be given as `LARP_REFLEX` and
//! `LARP_FRAME_GENERATION` in the environment. NVIDIA's libraries lie in the folder `streamline` beside the program. Whatever is
//! missing: the game goes without, and the log says why.
//!
//! After proxy work in Hurricane Classic (`larp-gpu`'s `slfg.rs`, `reflex.rs` and `dlssfg.rs`, GPL-3.0-or-later; Hurricane Classic and those it credits).
//! Other than there, the library takes its copies of depth and motion in the list DLSS is in, and none are made of ours.
pub(crate) mod abi;
pub(crate) mod mfg;
mod numbers;
mod proxy_fg;

use std::ffi::{CStr, c_char, c_void};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::IDXGIFactory2;
use windows::core::Interface;

use larp_game::settings::Target;

pub(crate) use numbers::{built, drawn, posted, ticked, ticks};

const INTERPOSER: &str = "sl.interposer.dll";
/// Frame generation knows one picture.
const VIEW: abi::ViewportHandle = abi::ViewportHandle::new(0);

/// What the player wants.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Wish {
    /// 0: no Reflex, 1: Reflex, 2: with the card at its highest clock.
    reflex: u32,
    /// Pictures made between two of the engine's.
    between: u32,
    /// Frame generation goes through Proxy own proxy swap chain and device queue.
    proxy_fg: bool,
}

impl Wish {
    /// What the player chose in the settings (or the environment over them).
    fn now() -> Wish {
        let between = if larp_core::optiscaler::holds_fg() {
            0
        } else {
            crate::settings::wanted(Target::FrameGeneration).map_or(0, |v| v.round().clamp(0.0, 5.0) as u32)
        };
        let reflex = reflex_chosen();
        // (There is no frame generation without it.)
        let reflex = if between > 0 && reflex == 0 { 1 } else { reflex };
        // (The generator is chosen before start and stays for the whole run; frame generation itself switches live.)
        let proxy_fg = crate::settings::wanted(Target::FrameGenerator).is_some_and(|v| (v - 5.0).abs() < 0.5);
        Wish { reflex, between, proxy_fg }
    }

    #[cfg(test)]
    fn of(reflex: Option<&str>, generation: Option<&str>) -> Wish {
        let word = |v: Option<&str>| v.map(|v| v.trim().to_ascii_lowercase()).unwrap_or_default();
        let between = match word(generation).as_str() {
            "2x" => 1,
            "3x" => 2,
            "4x" => 3,
            _ => 0,
        };
        let reflex = match word(reflex).as_str() {
            "on" | "1" => 1,
            "boost" | "2" => 2,
            // (There is no frame generation without it.)
            _ => u32::from(between > 0),
        };
        Wish { reflex, between, proxy_fg: false }
    }
}

/// The library's own functions.
struct Library {
    set_device: abi::SlSetD3DDevice,
    function: abi::SlGetFeatureFunction,
    token: abi::SlGetNewFrameToken,
    constants: abi::SlSetConstants,
    tag: abi::SlSetTagForFrame,
    upgrade: abi::SlUpgradeInterface,
}

/// Those of its parts.
struct Parts {
    options: abi::SlDlssgSetOptions,
    state: abi::SlDlssgGetState,
    reflex: abi::SlReflexSetOptions,
    reflex_state: Option<abi::SlReflexGetState>,
    sleep: abi::SlReflexSleep,
    mark: abi::SlPclSetMarker,
}

static CPU_BOUND_BYPASS: AtomicBool = AtomicBool::new(false);
static CPU_WATCH: Mutex<crate::render::cpubound::Watch> = Mutex::new(crate::render::cpubound::Watch::new());

fn reflex_cpu_bound_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| !std::env::var("LARP_REFLEX_CPU_BOUND").is_ok_and(|v| matches!(v.trim(), "0" | "off" | "false")))
}

static WISH: OnceLock<Wish> = OnceLock::new();
static LIBRARY: OnceLock<Library> = OnceLock::new();
static PARTS: OnceLock<Parts> = OnceLock::new();
/// Pictures between the engine's now (0 off), and the Reflex choice now (0 off, 1 on, 2 boost).
static BETWEEN: AtomicU32 = AtomicU32::new(0);
static REFLEX_WANTED: AtomicU32 = AtomicU32::new(0);

fn reflex_chosen() -> u32 {
    crate::settings::wanted(Target::Reflex).map_or(0, |v| v.round().clamp(0.0, 2.0) as u32)
}

fn between_now() -> u32 {
    BETWEEN.load(Relaxed)
}

/// Frame generation needs Reflex, so Reflex is at least on while it is.
fn effective_reflex() -> u32 {
    let wanted = REFLEX_WANTED.load(Relaxed);
    if between_now() > 0 && wanted == 0 { 1 } else { wanted }
}

/// Applies a changed `frame_generation` choice without restarting.
pub(crate) fn set_frame_generation(between: u32) {
    let effective = if larp_core::optiscaler::holds_fg() { 0 } else { between.min(5) };
    BETWEEN.store(effective, Relaxed);
    apply_reflex();
}

/// Applies a changed `reflex` choice without restarting.
pub(crate) fn set_reflex(wanted: u32) {
    REFLEX_WANTED.store(wanted.min(2), Relaxed);
    apply_reflex();
}

fn apply_reflex() {
    let mode = effective_reflex();
    if proxy_fg_mode() {
        proxy_fg::set_reflex(mode);
    } else if let Some(parts) = PARTS.get() {
        let options = abi::ReflexOptions {
            base: abi::BaseStructure::new(abi::REFLEX_OPTIONS, 1),
            mode,
            frame_limit_us: 0,
            use_markers_to_optimize: false,
            virtual_key: 0,
            id_thread: 0,
        };
        // SAFETY: the library's function, and options that live for the call.
        let code = unsafe { (parts.reflex)(&options) };
        tracing::info!(mode, code, result = abi::result_name(code), "Streamline: Reflex switched");
    }
}

/// Whether Reflex is there in this run. It is from the start or never.
pub(crate) fn there() -> bool {
    if proxy_fg_mode() {
        proxy_fg::reflex_ready()
    } else {
        PARTS.get().is_some()
    }
}

fn proxy_fg_mode() -> bool {
    WISH.get().is_some_and(|w| w.proxy_fg)
}

fn generates() -> bool {
    !larp_core::optiscaler::holds_fg() && !crate::fsrfg::explicitly_requested() && there() && between_now() > 0
}

/// Whether DLSS Frame Generation is currently enabled and active for this run.
pub(crate) fn generates_now() -> bool {
    generates()
}

/// Swap-chain buffer count: `3` by default so DWM, OBS, and streaming capture hooks never
/// starve behind DLSS-G's optical-flow pacing (matches NVIDIA's triple-buffered flip-discard
/// cadence). `LARP_SL_BUFFERS` overrides within `2..=8` for diagnostics.
pub(crate) fn swap_chain_buffers() -> u32 {
    if there() {
        static SL_BUFFERS: OnceLock<u32> = OnceLock::new();
        *SL_BUFFERS.get_or_init(|| {
            std::env::var("LARP_SL_BUFFERS")
                .ok()
                .and_then(|s| s.trim().parse::<u32>().ok())
                .map(|n| n.clamp(2, 8))
                .unwrap_or(3)
        })
    } else {
        3
    }
}

static OVERLAY_HOOK_DETECTED: AtomicBool = AtomicBool::new(false);

/// One-time diagnostic check for external overlay injectors known to fight DLSS Frame Generation
/// pacing or force 1.00x fallback.
fn warn_conflicting_overlays() {
    static CHECKED: std::sync::Once = std::sync::Once::new();
    CHECKED.call_once(|| {
        for dll in ["DiscordHook64.dll", "RTSSHooks64.dll"] {
            let wide: Vec<u16> = dll.encode_utf16().chain([0]).collect();
            // SAFETY: NUL-terminated UTF-16 module name; GetModuleHandleW takes no ref.
            let loaded = unsafe {
                windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(wide.as_ptr())
            };
            if !loaded.is_null() {
                OVERLAY_HOOK_DETECTED.store(true, Relaxed);
                tracing::warn!(
                    module = dll,
                    "Streamline: detected external overlay hook that can interfere with DLSS Frame Generation pacing"
                );
            }
        }
    });
}

fn has_nvidia_adapter() -> bool {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
    // SAFETY: plain read-only DXGI adapter enumeration before Streamline hooks anything.
    unsafe {
        let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else {
            return true;
        };
        let mut i = 0u32;
        while let Ok(adapter) = factory.EnumAdapters1(i) {
            if let Ok(desc) = adapter.GetDesc1()
                && desc.VendorId == 0x10DE
            {
                return true;
            }
            i += 1;
        }
        false
    }
}

/// Loads the library before there is a device. It is loaded even when Reflex and frame generation start off, so both can be
/// switched on from the F10 menu later without a restart. Skipped on non-NVIDIA systems (unless ProxyFG is selected)
/// to avoid noisy `kFeatureDLSS_G` errors and ~150 ms startup delay on AMD/Intel GPUs.
pub(crate) fn start(program: &Path) {
    let wish = Wish::now();
    BETWEEN.store(wish.between, Relaxed);
    REFLEX_WANTED.store(reflex_chosen(), Relaxed);
    if wish.proxy_fg {
        let _ = WISH.set(wish);
        proxy_fg::start(program, effective_reflex());
    } else if !has_nvidia_adapter() {
        let _ = WISH.set(wish);
        tracing::info!("Streamline: skipped on non-NVIDIA GPU");
    } else {
        begin(program, wish);
    }
}

fn begin(program: &Path, wish: Wish) {
    let _ = WISH.set(wish);
    if let Err(why) = load(program) {
        tracing::warn!("Streamline: no Reflex and no frame generation in this run: {why}");
    }
}

fn wide(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide().chain([0]).collect()
}

fn load(program: &Path) -> Result<(), String> {
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
    let folder = std::path::absolute(program.join("streamline")).map_err(|e| e.to_string())?;
    let file = folder.join(INTERPOSER);
    if !file.is_file() {
        return Err(format!("there is no {}", file.display()));
    }
    // SAFETY: a whole path; its own folder and the system's are looked in for what it needs, and no others.
    let library = unsafe { LoadLibraryExW(wide(&file).as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32) };
    if library.is_null() {
        return Err(format!("{}: {}", file.display(), std::io::Error::last_os_error()));
    }
    // SAFETY: a library that stays, and whole names.
    let find = |name: &CStr| unsafe { GetProcAddress(library, name.as_ptr().cast()) }.map(|f| f as usize).ok_or_else(|| format!("{INTERPOSER} has no {}", name.to_string_lossy()));
    // SAFETY: the library's functions, with the signatures of its headers.
    let (init, all) = unsafe {
        (
            std::mem::transmute::<usize, abi::SlInit>(find(c"slInit")?),
            Library {
                set_device: std::mem::transmute::<usize, abi::SlSetD3DDevice>(find(c"slSetD3DDevice")?),
                function: std::mem::transmute::<usize, abi::SlGetFeatureFunction>(find(c"slGetFeatureFunction")?),
                token: std::mem::transmute::<usize, abi::SlGetNewFrameToken>(find(c"slGetNewFrameToken")?),
                constants: std::mem::transmute::<usize, abi::SlSetConstants>(find(c"slSetConstants")?),
                tag: std::mem::transmute::<usize, abi::SlSetTagForFrame>(find(c"slSetTagForFrame")?),
                upgrade: std::mem::transmute::<usize, abi::SlUpgradeInterface>(find(c"slUpgradeInterface")?),
            },
        )
    };
    let features = [abi::FEATURE_DLSS_G, abi::FEATURE_REFLEX, abi::FEATURE_PCL];
    // (NGX is there once for all of us, and looks for DLSS too only where it is told to when it starts, which is here: [`crate::dlss`] finds none otherwise.)
    let dlss = std::path::absolute(program.join("dlss")).map_err(|e| e.to_string())?;
    let folders = [wide(&folder), wide(&dlss)];
    let folders = folders.each_ref().map(|f| f.as_ptr());
    let preferences = abi::Preferences {
        base: abi::BaseStructure::new(abi::PREFERENCES, 1),
        show_console: false,
        log_level: abi::LOG_DEFAULT,
        paths_to_plugins: folders.as_ptr(),
        num_paths_to_plugins: folders.len() as u32,
        path_to_logs_and_data: std::ptr::null(),
        allocate_callback: std::ptr::null(),
        release_callback: std::ptr::null(),
        log_message_callback: Some(said),
        // (The device and the queue stay as they are; only the window's buffers become the library's.)
        flags: abi::DISABLE_CL_STATE_TRACKING | abi::USE_MANUAL_HOOKING | abi::USE_FRAME_BASED_RESOURCE_TAGGING | abi::DISABLE_DEBUG_TEXT,
        features_to_load: features.as_ptr(),
        num_features_to_load: features.len() as u32,
        application_id: 0,
        engine: abi::ENGINE_CUSTOM,
        engine_version: c"1.0".as_ptr(),
        project_id: c"0b6c8f0e-6f0f-4c39-8f5e-6a4b7f1d2c93".as_ptr(),
        render_api: abi::RENDER_API_D3D12,
    };
    // SAFETY: the library's function; what it is given lives for the call.
    checked(unsafe { init(&preferences, abi::SDK_VERSION) }, "it does not start")?;
    let _ = LIBRARY.set(all);
    Ok(())
}

fn checked(code: i32, what: &str) -> Result<(), String> {
    if code == 0 { Ok(()) } else { Err(format!("{what} ({}, {code})", abi::result_name(code))) }
}

/// Set whenever Streamline's `flipMetering.cpp` reports `FC feedback: 1` (present-queue /
/// flip-metering stall), expediting automatic OFF -> ON recovery if DLSS-G drops to 1.00x.
static FLIP_FEEDBACK_STALL: AtomicBool = AtomicBool::new(false);

/// What the library says of itself.
unsafe extern "C" fn said(kind: u32, message: *const c_char) {
    static TIMES: AtomicU64 = AtomicU64::new(0);
    if message.is_null() || kind == abi::LOG_INFO {
        return;
    }
    // SAFETY: a whole text for as long as the call takes.
    let text = unsafe { CStr::from_ptr(message) }.to_string_lossy();
    if text.contains("FC feedback: 1") {
        FLIP_FEEDBACK_STALL.store(true, Relaxed);
    }
    // (It has more parts than were asked for, and says so of each; and what it does not like it says with every frame.)
    if !text.contains("not requested by the host") && TIMES.fetch_add(1, Relaxed) < 60 {
        tracing::warn!("Streamline says: {}", text.trim_end());
    }
}

/// Makes the graphics queue for the device: through Proxy proxy when that frame generator is chosen.
pub(crate) fn device_made(device: &ID3D12Device) -> Option<ID3D12CommandQueue> {
    if proxy_fg_mode() {
        proxy_fg::device_made(device)
    } else {
        None
    }
}

/// The device everything is drawn with is made.
pub(crate) fn device(device: &ID3D12Device) {
    // SAFETY: plain query of the live D3D12 device's adapter LUID.
    mfg::set_device_adapter(unsafe { device.GetAdapterLuid() });
    if proxy_fg_mode() {
        return;
    }
    let Some(library) = LIBRARY.get() else { return };
    let mode = effective_reflex();
    let started_between = between_now();
    let done = (|| {
        // SAFETY: the library's functions, and a device that lives as long as the program.
        unsafe {
            // Patch Ada MFG gates synchronously during `slSetD3DDevice` before NGX caches `MultiFrameCountMax`.
            let _dll_guard = mfg::watch_dlssg_loads();
            let set_res = (library.set_device)(device.as_raw());
            drop(_dll_guard);
            mfg::flush_load_logs();
            checked(set_res, "it does not take the card")?;
            mfg::try_unlock_loaded_providers();
            if let Some(note) = mfg::status_note() {
                tracing::info!("Streamline: {note}");
            }
            let find = |feature: u32, name: &CStr| {
                let mut f = std::ptr::null_mut();
                checked((library.function)(feature, name.as_ptr(), &mut f), &format!("there is no {}", name.to_string_lossy()))?;
                if f.is_null() { Err(format!("there is no {}", name.to_string_lossy())) } else { Ok(f) }
            };
            let parts = Parts {
                options: std::mem::transmute::<*mut c_void, abi::SlDlssgSetOptions>(find(abi::FEATURE_DLSS_G, c"slDLSSGSetOptions")?),
                state: std::mem::transmute::<*mut c_void, abi::SlDlssgGetState>(find(abi::FEATURE_DLSS_G, c"slDLSSGGetState")?),
                reflex: std::mem::transmute::<*mut c_void, abi::SlReflexSetOptions>(find(abi::FEATURE_REFLEX, c"slReflexSetOptions")?),
                reflex_state: find(abi::FEATURE_REFLEX, c"slReflexGetState")
                    .ok()
                    .map(|p| std::mem::transmute::<*mut c_void, abi::SlReflexGetState>(p)),
                sleep: std::mem::transmute::<*mut c_void, abi::SlReflexSleep>(find(abi::FEATURE_REFLEX, c"slReflexSleep")?),
                mark: std::mem::transmute::<*mut c_void, abi::SlPclSetMarker>(find(abi::FEATURE_PCL, c"slPCLSetMarker")?),
            };
            if mode != 0 {
                let options = abi::ReflexOptions {
                    base: abi::BaseStructure::new(abi::REFLEX_OPTIONS, 1),
                    mode,
                    frame_limit_us: 0,
                    use_markers_to_optimize: false,
                    virtual_key: 0,
                    id_thread: 0,
                };
                checked((parts.reflex)(&options), "Reflex does not start")?;
            }
            let _ = PARTS.set(parts);
        }
        Ok::<(), String>(())
    })();
    match done {
        Ok(()) => tracing::info!("Streamline: Reflex is there{}; frame generation: {}", if mode == 2 { " with boost" } else { "" }, match started_between {
            0 => "not wanted".to_owned(),
            n => format!("{}x", n + 1),
        }),
        Err(why) => tracing::warn!("Streamline: no Reflex and no frame generation in this run: {why}"),
    }
}

/// The factory and queue for the window's buffers: Proxy proxy factory and queue when it runs, else the usual factory with the
/// host's queue. The flag says whether the factory is Streamline's proxy.
pub(crate) fn window_factory(usual: &IDXGIFactory2, queue: &ID3D12CommandQueue) -> (IDXGIFactory2, ID3D12CommandQueue, bool) {
    if crate::fsrfg::explicitly_requested() {
        return (usual.clone(), queue.clone(), false);
    }
    if proxy_fg_mode() {
        if let Some((factory, proxy_queue)) = proxy_fg::swap_chain_factory(usual) {
            return (factory, proxy_queue, true);
        }
        return (usual.clone(), queue.clone(), false);
    }
    (factory(usual).unwrap_or_else(|| usual.clone()), queue.clone(), false)
}

/// The window's swap chain was made: ProxyFG learns whether it went through the proxy.
pub(crate) fn swap_chain_made(proxied: bool, error: Option<&windows::core::Error>) {
    if proxy_fg_mode() {
        proxy_fg::swap_chain_made(proxied, error);
    }
}

/// The window's buffers are about to be made again (`ResizeBuffers`).
pub(crate) fn resizing() {
    if proxy_fg_mode() {
        proxy_fg::resizing();
        return;
    }
    *EARLIER_CAMERA.lock().unwrap_or_else(PoisonError::into_inner) = None;
    if let Some(parts) = PARTS.get() {
        let mut guard = NOW.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(now) = guard.as_mut()
            && now.on
        {
            let opts = now.options(false, now.between.max(1), now.formats);
            // SAFETY: turning DLSS-G off cleanly before `IDXGISwapChain::ResizeBuffers`.
            let code = unsafe { (parts.options)(&VIEW, &opts) };
            now.on = false;
            now.between = 0;
            now.row = 0;
            now.consecutive_1x = 0;
            ACTIVE_RATIO_X100.store(0, Relaxed);
            tracing::info!(code, result = abi::result_name(code), "Streamline: paused frame generation for swap-chain resize");
        }
    }
}

/// Set when `reset_sizes()` rebuilds render targets live (e.g. `upscaler_mode` change in F10)
/// so DLSS-G cycles cleanly OFF -> ON after the rebuild instead of holding stale optical-flow state.
static RENDER_RESET_PENDING: AtomicBool = AtomicBool::new(false);

pub(crate) fn on_render_reset() {
    *EARLIER_CAMERA.lock().unwrap_or_else(PoisonError::into_inner) = None;
    RENDER_RESET_PENDING.store(true, Relaxed);
}

/// What makes the window's buffers, so that pictures can be put between those shown. `None`: the usual does.
fn factory(usual: &IDXGIFactory2) -> Option<IDXGIFactory2> {
    // (The proxy is made even when frame generation starts off, so it can be switched on from F10 later.)
    let library = LIBRARY.get()?;
    let mut raw = usual.clone().into_raw();
    // SAFETY: the library puts an object of its own there, which has the count of the one it was given.
    let code = unsafe { (library.upgrade)(&mut raw) };
    // SAFETY: as above.
    let ours = (!raw.is_null()).then(|| unsafe { IDXGIFactory2::from_raw(raw) });
    if code != 0 {
        tracing::warn!("Streamline: no frame generation: it does not take the window ({}, {code})", abi::result_name(code));
        return None;
    }
    ours
}

fn token(n: u64) -> Option<*mut abi::FrameToken> {
    let mut token = std::ptr::null_mut();
    // (It takes 0 for no number.)
    let index = (n as u32).max(1);
    // SAFETY: the library's function, with places that live for the call.
    let code = unsafe { (LIBRARY.get()?.token)(&mut token, &index) };
    (code == 0 && !token.is_null()).then_some(token)
}

/// Frame `n` is at this place of its way.
fn mark(n: u64, place: u32) {
    if proxy_fg_mode() {
        proxy_fg::reflex_marker(n, place);
        return;
    }
    if let (Some(parts), Some(token)) = (PARTS.get(), token(n)) {
        // SAFETY: the library's function and a number of its.
        unsafe { (parts.mark)(place, token) };
    }
}

/// Waits until it is time for the update of frame `n`.
fn sleep(n: u64) {
    if proxy_fg_mode() {
        let began = Instant::now();
        proxy_fg::reflex_sleep(n);
        crate::render::slow::spent(crate::render::slow::On::Reflex, began.elapsed());
        return;
    }
    if !generates() && CPU_BOUND_BYPASS.load(Relaxed) {
        return;
    }
    if let (Some(parts), Some(token)) = (PARTS.get(), token(n)) {
        let began = Instant::now();
        // SAFETY: as above.
        unsafe { (parts.sleep)(token) };
        crate::render::slow::spent(crate::render::slow::On::Reflex, began.elapsed());
    }
}

/// The title's per-frame camera read from `g_frame_viewports_q` on the recording thread.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Camera {
    pub(crate) matrix: [[f32; 4]; 4],
    pub(crate) near: f32,
    pub(crate) far: f32,
    pub(crate) fov_degrees: f32,
    pub(crate) aspect: f32,
}

impl Camera {
    /// Extracts `[right, up, forward, position]` unit camera axes + world position.
    pub(crate) fn axes(&self) -> [[f32; 3]; 4] {
        let norm = |v: [f32; 3]| {
            let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
            if l.is_finite() && l > 1e-4 { [v[0] / l, v[1] / l, v[2] / l] } else { [0.0, 0.0, 0.0] }
        };
        let row = |i: usize| [self.matrix[i][0], self.matrix[i][1], self.matrix[i][2]];
        let right = norm(row(0));
        let up = norm(row(1));
        let back = norm(row(2));
        let forward = [-back[0], -back[1], -back[2]];
        let pos = row(3);
        [right, up, forward, pos]
    }
}

static VIEWPORTS: OnceLock<(larp_game::hooks::Viewports, usize, u32)> = OnceLock::new();

/// Registers the title's viewport table so Streamline receives live world camera transforms
/// (`clipToPrevClip`, `prevClipToClip`, `cameraPos/Up/Right/Fwd`) instead of static identity.
pub(crate) fn set_camera_source(build_hex: &str, base: usize) {
    let Some(viewports) = larp_game::hooks::hooks(build_hex).and_then(|h| h.viewports) else {
        return;
    };
    let tls_index = larp_loader::title_tls_index().unwrap_or(0);
    let _ = VIEWPORTS.set((viewports, base, tls_index));
    tracing::info!(tls_index, "Streamline: registered live title viewport camera source");
}

/// Reads the live camera of the frame currently being recorded on this engine thread.
pub(crate) fn read_camera() -> Option<Camera> {
    let (v, base, tls_index) = VIEWPORTS.get()?;
    let array: usize;
    // SAFETY: reads the TEB's pointer to the calling thread's TLS array.
    unsafe { std::arch::asm!("mov {}, gs:[0x58]", out(reg) array, options(nostack, readonly, preserves_flags)) };
    if array == 0 {
        return None;
    }
    // SAFETY: the calling thread is the title's recording thread; `index` is bounds-checked
    // against the 16-entry `g_frame_viewports_q` table in the mapped title image.
    unsafe {
        let block = ((array + 8 * *tls_index as usize) as *const usize).read();
        if block == 0 {
            return None;
        }
        let flags = ((block + v.thread_flags) as *const u32).read_unaligned();
        let index = ((base + v.index[usize::from(flags & v.thread_mask != 0)]) as *const i32).read_volatile();
        if !(0..16).contains(&index) {
            return None;
        }
        let record = base + v.table + index as usize * v.record;
        let matrix = ((record + v.camera) as *const [[f32; 4]; 4]).read_volatile();
        let [near, far, fov_degrees, aspect] = ((record + v.perspective) as *const [f32; 4]).read_volatile();
        Some(Camera { matrix, near, far, fov_degrees, aspect })
    }
}

/// What frame generation wants to know of a picture.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Scene {
    /// The size it was drawn in.
    pub(crate) drawn: [u32; 2],
    pub(crate) jitter: [f32; 2],
    /// From what the motion texture says to pixels of that size.
    pub(crate) motion_scale: [f32; 2],
    /// The nearest and the farthest that is seen, in either order.
    pub(crate) planes: [f32; 2],
    /// How far one sees from top to bottom, in radians.
    pub(crate) angle: f32,
    pub(crate) depth_inverted: bool,
    pub(crate) motion_jittered: bool,
    /// Nothing of the pictures before is of use.
    pub(crate) reset: bool,
    /// Live title camera sampled during `ffxDispatch` (`None` in synthetic tests or cutscenes).
    pub(crate) camera: Option<Camera>,
}

type Matrix = [[f32; 4]; 4];
type M4 = [[f64; 4]; 4];
const STILL: Matrix = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]];

fn mul4(a: &M4, b: &M4) -> M4 {
    let mut out = [[0.0; 4]; 4];
    for (i, row) in out.iter_mut().enumerate() {
        for (j, v) in row.iter_mut().enumerate() {
            *v = (0..4).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    out
}

fn single4(m: &M4) -> Matrix {
    m.map(|row| row.map(|v| v as f32))
}

/// Validated right-handed camera view (matching Hurricane Classic `dlssfg::View`),
/// providing exact `clipToPrevClip` / `prevClipToClip` reprojection across frames.
#[derive(Clone, Copy)]
struct View {
    to_world: M4,
    from_world: M4,
    to_clip: M4,
    from_clip: M4,
    near: f32,
    far: f32,
    fov: f32,
    aspect: f32,
}

impl View {
    fn of(camera: &Camera, scene: &Scene) -> Option<View> {
        let m = camera.matrix;
        let axis = |i: usize| [f64::from(m[i][0]), f64::from(m[i][1]), f64::from(m[i][2])];
        let (right, up, back, at) = (axis(0), axis(1), axis(2), axis(3));
        let dot = |a: [f64; 3], b: [f64; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        if ![right, up, back, at].iter().flatten().all(|v| v.is_finite()) {
            return None;
        }
        let unit = |a: [f64; 3]| (dot(a, a) - 1.0).abs() < 0.02;
        let square = |a: [f64; 3], b: [f64; 3]| dot(a, b).abs() < 0.02;
        if !(unit(right) && unit(up) && unit(back) && square(right, up) && square(up, back) && square(back, right)) {
            return None;
        }
        let (near, far) = (f64::from(camera.near.min(camera.far)), f64::from(camera.near.max(camera.far)));
        let fov = f64::from(camera.fov_degrees).to_radians();
        let aspect = f64::from(camera.aspect);
        if !(near > 0.0 && far > near && far.is_finite() && fov > 0.01 && fov < 3.1 && aspect > 0.1 && aspect < 10.0) {
            return None;
        }
        let (least, most) = (f64::from(scene.planes[0].min(scene.planes[1])), f64::from(scene.planes[0].max(scene.planes[1])));
        let close = |a: f64, b: f64| (a - b).abs() <= 1e-3 * a.abs().max(b.abs());
        if !(close(near, least) && close(far, most) && close(fov, f64::from(scene.angle))) {
            return None;
        }
        let to_world = [
            [right[0], right[1], right[2], 0.0],
            [up[0], up[1], up[2], 0.0],
            [back[0], back[1], back[2], 0.0],
            [at[0], at[1], at[2], 1.0],
        ];
        let from_world = [
            [right[0], up[0], back[0], 0.0],
            [right[1], up[1], back[1], 0.0],
            [right[2], up[2], back[2], 0.0],
            [-dot(at, right), -dot(at, up), -dot(at, back), 1.0],
        ];
        // Right-handed camera looking down -Z (matching the title's projection).
        let (sx, sy) = (1.0 / ((fov / 2.0).tan() * aspect), 1.0 / (fov / 2.0).tan());
        let (a, b) = if scene.depth_inverted {
            (near / (far - near), near * far / (far - near))
        } else {
            (far / (near - far), near * far / (near - far))
        };
        let to_clip = [[sx, 0.0, 0.0, 0.0], [0.0, sy, 0.0, 0.0], [0.0, 0.0, a, -1.0], [0.0, 0.0, b, 0.0]];
        let from_clip = [[1.0 / sx, 0.0, 0.0, 0.0], [0.0, 1.0 / sy, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0 / b], [0.0, 0.0, -1.0, a / b]];
        Some(View { to_world, from_world, to_clip, from_clip, near: near as f32, far: far as f32, fov: fov as f32, aspect: aspect as f32 })
    }

    fn clip_to_clip_of(&self, other: &View) -> M4 {
        mul4(&mul4(&mul4(&self.from_clip, &self.to_world), &other.from_world), &other.to_clip)
    }

    fn axes(&self) -> [[f32; 3]; 4] {
        let row = |i: usize, sign: f64| [0, 1, 2].map(|j| (self.to_world[i][j] * sign) as f32);
        [row(0, 1.0), row(1, 1.0), row(2, -1.0), row(3, 1.0)]
    }
}

/// Right-handed fallback projection (camera looks down -Z) when no live title camera is present.
fn projection([a, b]: [f32; 2], angle: f32, [width, height]: [u32; 2], inverted: bool) -> Option<(Matrix, Matrix, f32)> {
    const ENDLESS: f64 = 1e30;
    let (near, far) = (f64::from(a.min(b)), f64::from(a.max(b)));
    let aspect = f64::from(width) / f64::from(height.max(1));
    let angle = f64::from(angle);
    if !(near.is_finite() && !far.is_nan() && near > 0.0 && near < far.min(ENDLESS) && angle > 0.01 && angle < 3.1 && aspect > 0.1 && aspect < 10.0) {
        return None;
    }
    let y = 1.0 / (angle * 0.5).tan();
    let x = y / aspect;
    let (p, q) = match (far >= ENDLESS, inverted) {
        (false, false) => (far / (near - far), near * far / (near - far)),
        (false, true) => (near / (far - near), near * far / (far - near)),
        (true, false) => (-1.0, -near),
        (true, true) => (0.0, near),
    };
    let to = [[x, 0.0, 0.0, 0.0], [0.0, y, 0.0, 0.0], [0.0, 0.0, p, -1.0], [0.0, 0.0, q, 0.0]];
    let from = [[1.0 / x, 0.0, 0.0, 0.0], [0.0, 1.0 / y, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0 / q], [0.0, 0.0, -1.0, p / q]];
    Some((single4(&to), single4(&from), far.min(ENDLESS) as f32))
}

struct EarlierCamera {
    view: View,
    drawn: [u32; 2],
    at: Instant,
    usual: Option<Duration>,
}

/// Previous described frame's camera for `clipToPrevClip` / `prevClipToClip` and gap resets.
static EARLIER_CAMERA: Mutex<Option<EarlierCamera>> = Mutex::new(None);
/// Packed `(mvec_fmt: u32) | ((depth_fmt: u32) << 32)` observed from the latest tagged inputs.
static LAST_INPUT_FORMATS: AtomicU64 = AtomicU64::new(0);
/// The number of the last frame that was described.
static DESCRIBED: AtomicU64 = AtomicU64::new(0);
/// Diagnostic counters printed on periodic Streamline frame-generation reports.
static TEL_LIVE_CAM: AtomicU64 = AtomicU64::new(0);
static TEL_FALLBACK_CAM: AtomicU64 = AtomicU64::new(0);
static TEL_RESETS: AtomicU64 = AtomicU64::new(0);
static TEL_SKIPPED_N: AtomicU64 = AtomicU64::new(0);

fn history_gap(usual: &mut Option<Duration>, dt: Duration) -> bool {
    const FLOOR: Duration = Duration::from_millis(120);
    let threshold = usual.map_or(FLOOR, |u| (u.saturating_mul(4)).max(FLOOR));
    if dt > threshold {
        return true;
    }
    *usual = Some(match *usual {
        Some(prev) => Duration::from_micros(((prev.as_micros() * 7 + dt.as_micros()) / 8) as u64),
        None => dt,
    });
    false
}

/// Normalizes typeless DXGI formats to concrete typed formats for `DlssgOptions`
/// (matching Hurricane Classic `streamline::normalize_dlssg_formats`).
pub(crate) fn normalize_dlssg_formats(color: DXGI_FORMAT, mvec: DXGI_FORMAT, depth: DXGI_FORMAT, has_hudless: bool) -> abi::DlssgFormats {
    let color = match color {
        DXGI_FORMAT_R16G16B16A16_TYPELESS => DXGI_FORMAT_R16G16B16A16_FLOAT,
        DXGI_FORMAT_R10G10B10A2_TYPELESS => DXGI_FORMAT_R10G10B10A2_UNORM,
        DXGI_FORMAT_B8G8R8A8_TYPELESS => DXGI_FORMAT_B8G8R8A8_UNORM,
        DXGI_FORMAT_R8G8B8A8_TYPELESS => DXGI_FORMAT_R8G8B8A8_UNORM,
        other if other.0 > 0 => other,
        _ => DXGI_FORMAT_R8G8B8A8_UNORM,
    };
    let mvec = match mvec {
        DXGI_FORMAT_R32G32_TYPELESS => DXGI_FORMAT_R32G32_FLOAT,
        DXGI_FORMAT_R16G16B16A16_TYPELESS => DXGI_FORMAT_R16G16B16A16_FLOAT,
        DXGI_FORMAT_R32G32B32A32_TYPELESS => DXGI_FORMAT_R32G32B32A32_FLOAT,
        DXGI_FORMAT_R16G16_TYPELESS => DXGI_FORMAT_R16G16_FLOAT,
        other if other.0 > 0 => other,
        _ => DXGI_FORMAT_R16G16_FLOAT,
    };
    let depth = match depth {
        DXGI_FORMAT_R32_TYPELESS => DXGI_FORMAT_R32_FLOAT,
        DXGI_FORMAT_R32G8X24_TYPELESS | DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS => DXGI_FORMAT_D32_FLOAT_S8X24_UINT,
        DXGI_FORMAT_R24G8_TYPELESS | DXGI_FORMAT_R24_UNORM_X8_TYPELESS => DXGI_FORMAT_D24_UNORM_S8_UINT,
        DXGI_FORMAT_R16_TYPELESS => DXGI_FORMAT_D16_UNORM,
        other if other.0 > 0 => other,
        _ => DXGI_FORMAT_D32_FLOAT,
    };
    abi::DlssgFormats {
        color: color.0 as u32,
        mvec: mvec.0 as u32,
        depth: depth.0 as u32,
        hudless: if has_hudless { color.0 as u32 } else { 0 },
        ui: DXGI_FORMAT_R8G8B8A8_UNORM.0 as u32,
    }
}

/// Says of the frame being drawn how far away everything is and where it moved. The library copies both textures in `list`; they are in the layout
/// `COMMON` before and after it.
pub(crate) fn describe(list: &ID3D12GraphicsCommandList7, depth: &ID3D12Resource, motion: &ID3D12Resource, scene: &Scene) {
    if proxy_fg_mode() {
        if generates() {
            proxy_fg::describe(list, depth, motion, scene);
        }
        return;
    }
    let n = drawn();
    if !generates() || n == 0 {
        return;
    }
    if let Err(why) = tell(n, list, depth, motion, scene) {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::warn!("Streamline: a frame without frame generation: {why}; {scene:?}"));
    }
}

fn tell(n: u64, list: &ID3D12GraphicsCommandList7, depth: &ID3D12Resource, motion: &ID3D12Resource, scene: &Scene) -> Result<(), String> {
    let library = LIBRARY.get().ok_or("it is not there")?;
    let token = token(n).ok_or("there is no number for it")?;
    let prev_n = DESCRIBED.load(Relaxed);
    let skipped_n = prev_n != 0 && prev_n + 1 != n;
    if skipped_n {
        TEL_SKIPPED_N.fetch_add(1, Relaxed);
    }
    let now = Instant::now();
    let live_view = scene.camera.as_ref().and_then(|cam| View::of(cam, scene));
    let (
        to_clip,
        from_clip,
        clip_to_prev,
        prev_to_clip,
        [camera_right, camera_up, camera_fwd, camera_pos],
        near,
        far,
        fov,
        aspect,
        reset,
    ) = if let Some(view) = live_view {
        TEL_LIVE_CAM.fetch_add(1, Relaxed);
        static LIVE_CAM_LOG: std::sync::Once = std::sync::Once::new();
        LIVE_CAM_LOG.call_once(|| {
            tracing::info!(
                near = view.near,
                far = view.far,
                fov = view.fov,
                aspect = view.aspect,
                "Streamline: live title camera active for DLSS-G reprojection"
            );
        });
        let mut earlier = EARLIER_CAMERA.lock().unwrap_or_else(PoisonError::into_inner);
        let mut usual = None;
        // Match Hurricane Classic (`dlssfg.rs`): never reset optical-flow history merely because
        // a non-rendering game tick incremented `n` by > 1; only reset on explicit scene reset,
        // render-size change, or a real frame-time gap (> 120ms / 4x usual).
        let previous = earlier.as_ref().filter(|old| {
            if scene.reset || old.drawn != scene.drawn {
                return false;
            }
            usual = old.usual;
            !history_gap(&mut usual, now.saturating_duration_since(old.at))
        });
        let before = previous.map(|old| &old.view).unwrap_or(&view);
        let clip_to_prev = single4(&view.clip_to_clip_of(before));
        let prev_to_clip = single4(&before.clip_to_clip_of(&view));
        let reset = previous.is_none();
        *earlier = Some(EarlierCamera { view, drawn: scene.drawn, at: now, usual });
        (
            single4(&view.to_clip),
            single4(&view.from_clip),
            clip_to_prev,
            prev_to_clip,
            view.axes(),
            view.near,
            view.far,
            view.fov,
            view.aspect,
            reset,
        )
    } else {
        TEL_FALLBACK_CAM.fetch_add(1, Relaxed);
        *EARLIER_CAMERA.lock().unwrap_or_else(PoisonError::into_inner) = None;
        let (to_clip, from_clip, far) = projection(scene.planes, scene.angle, scene.drawn, scene.depth_inverted).ok_or("no camera is like this")?;
        (
            to_clip,
            from_clip,
            STILL,
            STILL,
            [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, -1.0], [0.0, 0.0, 0.0]],
            scene.planes[0].min(scene.planes[1]),
            far,
            scene.angle,
            scene.drawn[0] as f32 / scene.drawn[1].max(1) as f32,
            scene.reset || VIEWPORTS.get().is_some(),
        )
    };
    if reset {
        TEL_RESETS.fetch_add(1, Relaxed);
    }
    let constants = abi::Constants {
        base: abi::BaseStructure::new(abi::CONSTANTS, 2),
        camera_view_to_clip: to_clip,
        clip_to_camera_view: from_clip,
        clip_to_lens_clip: STILL,
        clip_to_prev_clip: clip_to_prev,
        prev_clip_to_clip: prev_to_clip,
        jitter_offset: scene.jitter,
        mvec_scale: std::array::from_fn(|i| scene.motion_scale[i] / scene.drawn[i].max(1) as f32),
        camera_pinhole_offset: [0.0; 2],
        camera_pos,
        camera_up,
        camera_right,
        camera_fwd,
        camera_near: near,
        camera_far: far,
        camera_fov: fov,
        camera_aspect_ratio: aspect,
        motion_vectors_invalid_value: abi::INVALID_FLOAT,
        depth_inverted: abi::boolean(scene.depth_inverted),
        camera_motion_included: abi::TRUE,
        motion_vectors_3d: abi::FALSE,
        reset: abi::boolean(reset),
        orthographic_projection: abi::FALSE,
        motion_vectors_dilated: abi::FALSE,
        motion_vectors_jittered: abi::boolean(scene.motion_jittered),
        min_relative_linear_depth_object_separation: 40.0,
    };
    let state = D3D12_RESOURCE_STATE_COMMON.0 as u32;
    let mut depth_res = abi::Resource::from_d3d12_texture(depth, state);
    let mut motion_res = abi::Resource::from_d3d12_texture(motion, state);
    LAST_INPUT_FORMATS.store(
        u64::from(motion_res.native_format) | (u64::from(depth_res.native_format) << 32),
        Relaxed,
    );
    let part = abi::Extent::sized(scene.drawn);
    let tags = [
        abi::ResourceTag::new(&mut depth_res, abi::BUFFER_DEPTH, abi::ONLY_VALID_NOW, part),
        abi::ResourceTag::new(&mut motion_res, abi::BUFFER_MOTION_VECTORS, abi::ONLY_VALID_NOW, part),
    ];
    // SAFETY: the library's functions; an open list, textures that live until it has run, and descriptions that live for the calls.
    unsafe {
        checked((library.constants)(&constants, token, &VIEW), "its camera is not taken")?;
        checked((library.tag)(token, &VIEW, tags.as_ptr(), tags.len() as u32, list.as_raw()), "its textures are not taken")?;
    }
    DESCRIBED.store(n, Relaxed);
    numbers::described(n);
    Ok(())
}

/// What frame generation does now, and what came of it since the log heard of it last.
#[derive(Default)]
struct Now {
    on: bool,
    /// Pictures between two the card was last switched to (0 while off).
    between: u32,
    /// Last concrete formats supplied to `slDLSSGSetOptions`.
    formats: abi::DlssgFormats,
    /// Frames in a row that were described.
    row: u32,
    /// The most the card makes between two; 0: nobody asked yet.
    most: u32,
    refused: u32,
    frames: u64,
    shown: u64,
    status: u32,
    /// Consecutive visible presents where DLSS-G was ON but presented < 2 pictures (stuck 1.00x).
    consecutive_1x: u32,
    /// True after observing an unfocused/Alt+Tab present so focus return gets a fresh rearm budget.
    was_unfocused: bool,
    /// Scheduled clean two-frame OFF -> ON cycle to recover from a silent Streamline 1.00x stall.
    rearm_pending: bool,
    /// Rearm attempts used since the last healthy (>= 2 presented) frame or focus return.
    rearm_tries: u32,
    /// Earliest instant another automatic rearm cycle is allowed.
    rearm_cooldown_until: Option<Instant>,
}

static NOW: Mutex<Option<Now>> = Mutex::new(None);
/// What the last report counted, for tests: frames of the engine's, and pictures shown.
static LAST: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
/// Live frame-generation output multiplier × 100 (0 = FG inactive; e.g. 200 = 2.00x, 300 = 3.00x).
static ACTIVE_RATIO_X100: AtomicU32 = AtomicU32::new(0);

/// Returns `(multiplier, backend_label)` while DLSS or FSR Frame Generation is active, for Hurricane's F9 HUD.
pub(crate) fn active_fg_ratio() -> Option<(f32, String)> {
    let raw = ACTIVE_RATIO_X100.load(Relaxed);
    if raw > 100 {
        return Some((raw as f32 / 100.0, "DLSS FG".to_owned()));
    }
    if proxy_fg_mode() {
        let count = between_now();
        if count > 0 {
            return Some(((count + 1) as f32, "DLSS FG".to_owned()));
        }
    }
    crate::fsrfg::active_fg_ratio()
}

/// Pops the presenting frame number while the present command list is still open and tags
/// `BUFFER_HUDLESS_COLOR` and `BUFFER_UI_COLOR_AND_ALPHA` so DLSS-G isolates 3D scene motion
/// from the game HUD and overlays cleanly at all output resolutions.
pub(crate) fn begin_present(
    list: &ID3D12GraphicsCommandList7,
    hudless: Option<&ID3D12Resource>,
    ui: Option<&ID3D12Resource>,
    size: [u32; 2],
) -> (u64, bool, bool) {
    if proxy_fg_mode() {
        let (n, described) = numbers::presents();
        return (n, described, false);
    }
    let Some(library) = LIBRARY.get() else { return (0, false, false) };
    if PARTS.get().is_none() {
        return (0, false, false);
    }
    let (n, described) = numbers::presents();
    let mut hudless_tagged = false;
    if generates()
        && described
        && let Some(tex) = hudless
        && let Some(token) = token(n)
    {
        static UI_TAG_REFUSED: AtomicBool = AtomicBool::new(false);
        let mut hud_res = abi::Resource::from_d3d12_texture(tex, D3D12_RESOURCE_STATE_COMMON.0 as u32);
        let mut ui_res = ui
            .filter(|_| !UI_TAG_REFUSED.load(Relaxed))
            .map(|u| abi::Resource::from_d3d12_texture(u, D3D12_RESOURCE_STATE_COMMON.0 as u32));
        let hud_tag = abi::ResourceTag::new(&mut hud_res, abi::BUFFER_HUDLESS_COLOR, abi::ONLY_VALID_NOW, abi::Extent::sized(size));
        let (code, tagged_ui_this_frame) = if !UI_TAG_REFUSED.load(Relaxed) {
            let ui_extent = if ui_res.is_some() { abi::Extent::sized(size) } else { abi::Extent::sized([0, 0]) };
            let ui_ptr = ui_res.as_mut().map_or(std::ptr::null_mut(), std::ptr::from_mut);
            let tags = [
                hud_tag,
                abi::ResourceTag::new(ui_ptr, abi::BUFFER_UI_COLOR_AND_ALPHA, abi::ONLY_VALID_NOW, ui_extent),
            ];
            // SAFETY: open present command list; `tex` and `ui` live until the list executes.
            let combined = unsafe { (library.tag)(token, &VIEW, tags.as_ptr(), tags.len() as u32, list.as_raw()) };
            if combined == 0 {
                (0, ui_res.is_some())
            } else {
                // Fall back to HUDless-only so older/incompatible Streamline plugins never lose HUDless exclusion.
                UI_TAG_REFUSED.store(true, Relaxed);
                tracing::warn!(
                    code = combined,
                    result = abi::result_name(combined),
                    "Streamline: UI_COLOR_AND_ALPHA tag refused; continuing with HUDless-only tagging"
                );
                // SAFETY: open present command list; `tex` lives until the list executes.
                (unsafe { (library.tag)(token, &VIEW, &hud_tag, 1, list.as_raw()) }, false)
            }
        } else {
            // SAFETY: open present command list; `tex` lives until the list executes.
            (unsafe { (library.tag)(token, &VIEW, &hud_tag, 1, list.as_raw()) }, false)
        };
        if code == 0 {
            hudless_tagged = true;
            static HUDLESS_LOG: std::sync::Once = std::sync::Once::new();
            HUDLESS_LOG.call_once(|| {
                tracing::info!(
                    width = size[0],
                    height = size[1],
                    format = hud_res.native_format,
                    "Streamline: tagging HUDless scene buffer for clean DLSS-G interpolation"
                );
            });
            if tagged_ui_this_frame {
                static UI_LOG: std::sync::Once = std::sync::Once::new();
                let ui_fmt = ui_res.map_or(0, |r| r.native_format);
                UI_LOG.call_once(|| {
                    tracing::info!(
                        width = size[0],
                        height = size[1],
                        format = ui_fmt,
                        "Streamline: tagging UI_COLOR_AND_ALPHA plane for crisp DLSS-G HUD exclusion"
                    );
                });
            }
        } else {
            static HUDLESS_ERR: std::sync::Once = std::sync::Once::new();
            HUDLESS_ERR.call_once(|| {
                tracing::warn!(code, result = abi::result_name(code), "Streamline: HUDless tag refused");
            });
        }
    }
    (n, described, hudless_tagged)
}

/// Marks render submission end, updates `DlssgOptions` (with concrete normalized formats), and
/// emits `PRESENT_START` immediately before `IDXGISwapChain::Present`.
pub(crate) fn finish_present_setup(
    n: u64,
    described: bool,
    has_hudless: bool,
    size: [u32; 2],
    format: DXGI_FORMAT,
    buffers: u32,
) -> u64 {
    if proxy_fg_mode() {
        mark(n, abi::RENDER_SUBMIT_END);
        let count = between_now();
        proxy_fg::present(n, described, size, buffers, count);
        mark(n, abi::PRESENT_START);
        return n;
    }
    let Some(parts) = PARTS.get() else { return 0 };
    mark(n, abi::RENDER_SUBMIT_END);
    let active = generates();
    let was_on = NOW.lock().unwrap_or_else(PoisonError::into_inner).as_ref().is_some_and(|now| now.on);
    if active || was_on {
        let mut now = NOW.lock().unwrap_or_else(PoisonError::into_inner);
        now.get_or_insert_default().turn(parts, described, has_hudless, size, format, buffers);
    }
    mark(n, abi::PRESENT_START);
    n
}

/// It is over.
pub(crate) fn after_present(n: u64) {
    if proxy_fg_mode() {
        if n != 0 {
            proxy_fg::presented();
            mark(n, abi::PRESENT_END);
        }
        return;
    }
    let Some(parts) = PARTS.get() else { return };
    if n == 0 {
        return;
    }
    mark(n, abi::PRESENT_END);
    if generates() {
        CPU_BOUND_BYPASS.store(false, Relaxed);
        let mut now = NOW.lock().unwrap_or_else(PoisonError::into_inner);
        now.get_or_insert_default().count(parts);
    } else if effective_reflex() > 0 && reflex_cpu_bound_enabled()
        && let Some(get_state) = parts.reflex_state
    {
        let mut watch = CPU_WATCH.lock().unwrap_or_else(PoisonError::into_inner);
        let changed = watch.frame(
            crate::render::cpubound::Load::default(),
            [u64::from(effective_reflex()), 0],
            [n, n],
            |results| {
                let mut st = abi::ReflexState::default();
                // SAFETY: Streamline slReflexGetState with initialized version-2 struct.
                let code = unsafe { get_state(&mut st) };
                if code == 0 {
                    results.fill_from_sl(&st.frame_report);
                }
                code
            },
        );
        if let Some(cpu_bound) = changed {
            CPU_BOUND_BYPASS.store(cpu_bound, Relaxed);
            tracing::info!(
                cpu_bound,
                "Streamline: Reflex sleep {} (CPU-bound detection; LARP_REFLEX_CPU_BOUND=0 disables)",
                if cpu_bound { "bypassed while CPU-bound" } else { "restored (GPU-bound)" }
            );
        }
    }
}

impl Now {
    fn options(&self, on: bool, between: u32, formats: abi::DlssgFormats) -> abi::DlssgOptions {
        let mut o = abi::DlssgOptions::new(if on { abi::DLSSG_ON } else { abi::DLSSG_OFF });
        o.num_frames_to_generate = between.max(1);
        // (Menus come and go; its memory stays.)
        o.flags = abi::DLSSG_RETAIN_RESOURCES_WHEN_OFF;
        // Leave backbuffer count and extents at 0 (matching Classic `larp-gpu::streamline::dlssg`)
        // so Streamline tracks live swap-chain and depth/mvec dimensions dynamically across resets.
        formats.apply(&mut o);
        o
    }

    /// On as long as frames are described, but for the first few, and off at once without.
    fn turn(&mut self, parts: &Parts, described: bool, has_hudless: bool, _size: [u32; 2], format: DXGI_FORMAT, buffers: u32) {
        const ENOUGH: u32 = 4;
        const TRIES: u32 = 3;
        if RENDER_RESET_PENDING.swap(false, Relaxed) {
            // Cycle DLSS-G OFF cleanly across a live render-target rebuild (`upscaler_mode` change)
            // so Streamline drops stale optical-flow history and resets its frame timer cleanly.
            self.row = 0;
        }
        self.row = if described { self.row + 1 } else { 0 };
        let wanted = between_now();
        let on = wanted > 0 && self.row >= ENOUGH && self.refused < TRIES;
        let packed = LAST_INPUT_FORMATS.load(Relaxed);
        let mvec_fmt = DXGI_FORMAT((packed & 0xFFFF_FFFF) as i32);
        let depth_fmt = DXGI_FORMAT((packed >> 32) as i32);
        let formats = normalize_dlssg_formats(format, mvec_fmt, depth_fmt, has_hudless);

        // Two-frame clean rearm: if DLSS-G silently got stuck at 1.00x during capture/focus
        // transitions, drop it to OFF for exactly one present, then let the next frame re-enable ON.
        if self.rearm_pending && self.on && on {
            self.rearm_pending = false;
            self.consecutive_1x = 0;
            self.rearm_tries = self.rearm_tries.saturating_add(1);
            let cooldown_secs = if self.rearm_tries >= 5 {
                // Slow recovery backoff so long capture/overlay sessions never permanently disable DLSS-G.
                30
            } else if OVERLAY_HOOK_DETECTED.load(Relaxed) {
                8
            } else {
                4
            };
            self.rearm_cooldown_until = Some(Instant::now() + Duration::from_secs(cooldown_secs));
            let between = wanted.min(self.most.max(1));
            // SAFETY: single OFF transition this frame; next frame will transition back to ON.
            let code = unsafe { (parts.options)(&VIEW, &self.options(false, between, formats)) };
            if code == 0 || code == abi::RESULT_WARN_OUT_OF_VRAM {
                self.on = false;
                self.between = 0;
                ACTIVE_RATIO_X100.store(0, Relaxed);
                tracing::warn!(
                    attempt = self.rearm_tries,
                    buffers,
                    "Streamline: DLSS-G stuck at 1.00x; cycling OFF -> ON cleanly across two frames"
                );
            } else {
                tracing::warn!(
                    attempt = self.rearm_tries,
                    code,
                    result = abi::result_name(code),
                    "Streamline: DLSS-G rearm OFF call refused"
                );
            }
            return;
        }
        if !on {
            self.consecutive_1x = 0;
            self.rearm_pending = false;
        }

        if on == self.on && (!on || (self.most > 0 && wanted.min(self.most) == self.between && self.formats == formats)) {
            return;
        }
        if on {
            warn_conflicting_overlays();
        }
        if on && self.most == 0 {
            let mut state = abi::DlssgState::default();
            // SAFETY: the library's function, with places that live for the call.
            let code = unsafe { (parts.state)(&VIEW, &mut state, &self.options(true, wanted, formats)) };
            let native_most = if code == 0 { state.num_frames_to_generate_max.max(1) } else { 1 };
            self.most = mfg::effective_max_generated(native_most);
            tracing::info!(
                native_most,
                effective_most = self.most,
                "Streamline: this card makes up to {} pictures between two (native {}); about {} MiB of its memory",
                self.most,
                native_most,
                state.estimated_vram_usage_in_bytes >> 20
            );
        }
        let between = wanted.min(self.most.max(1));
        // SAFETY: as above.
        let code = unsafe { (parts.options)(&VIEW, &self.options(on, between, formats)) };
        // (The one is only a warning: it is close to the end of the card's memory.)
        if code == 0 || code == abi::RESULT_WARN_OUT_OF_VRAM {
            self.on = on;
            self.between = if on { between } else { 0 };
            self.formats = formats;
            self.consecutive_1x = 0;
            ACTIVE_RATIO_X100.store(if on { (between + 1) * 100 } else { 0 }, Relaxed);
            tracing::info!(
                color = formats.color,
                depth = formats.depth,
                mvec = formats.mvec,
                hudless = formats.hudless,
                buffers,
                "Streamline: frame generation is {}",
                if on { format!("on, {}x", between + 1) } else { "off".into() }
            );
        } else {
            self.refused += 1;
            tracing::warn!("Streamline: frame generation is not switched {} ({}, {code})", if on { "on" } else { "off" }, abi::result_name(code));
        }
    }

    /// Pure watchdog step for detecting silent 1.00x DLSS-G stalls, `FC feedback: 1` metering
    /// wedges, and Alt+Tab/borderless focus-return stalls. Returns the HUD ratio to publish (`Some(x100)`).
    fn update_stall_watchdog(
        &mut self,
        presented: u32,
        on_screen: bool,
        focused: bool,
        fc_feedback_stall: bool,
        now: Instant,
    ) -> Option<u32> {
        const STUCK_1X_FRAMES: u32 = 45;
        const POST_FOCUS_STUCK_FRAMES: u32 = 12;
        const FC_FEEDBACK_STUCK_FRAMES: u32 = 12;
        const HUD_DROP_1X_FRAMES: u32 = 15;
        const MAX_REARM_TRIES: u32 = 5;

        if self.between < 1 {
            return None;
        }
        if presented >= 2 {
            if self.consecutive_1x >= HUD_DROP_1X_FRAMES {
                tracing::info!(
                    stalled_frames = self.consecutive_1x,
                    presented,
                    "Streamline: DLSS-G interpolation active again"
                );
            }
            self.consecutive_1x = 0;
            self.was_unfocused = false;
            self.rearm_tries = 0;
            self.rearm_pending = false;
            return Some((self.between + 1) * 100);
        }
        if !on_screen || !focused {
            // Minimized, hidden, or unfocused (e.g. Alt+Tab to Discord/second monitor):
            // never burn rearm budget or arm cooldown while unfocused, only drop the stale 2x HUD badge.
            self.was_unfocused = true;
            self.consecutive_1x = self.consecutive_1x.saturating_add(1);
            return (self.consecutive_1x >= HUD_DROP_1X_FRAMES).then_some(100);
        }
        if self.was_unfocused {
            // Focus just returned from Alt+Tab or a second-monitor app: clear any stale cooldown
            // and rearm budget so DLSS-G recovers promptly if it woke up stuck at 1.00x.
            self.was_unfocused = false;
            self.rearm_tries = 0;
            self.rearm_cooldown_until = None;
            // Give Streamline exactly POST_FOCUS_STUCK_FRAMES focused frames to wake up naturally
            // before forcing a rearm (even if the window was unfocused for many frames).
            self.consecutive_1x = STUCK_1X_FRAMES.saturating_sub(POST_FOCUS_STUCK_FRAMES);
        }
        if fc_feedback_stall {
            self.consecutive_1x = self
                .consecutive_1x
                .max(STUCK_1X_FRAMES.saturating_sub(FC_FEEDBACK_STUCK_FRAMES));
        }
        self.consecutive_1x = self.consecutive_1x.saturating_add(1);
        let cooling = self.rearm_cooldown_until.is_some_and(|until| now < until);
        if self.consecutive_1x >= STUCK_1X_FRAMES && !cooling {
            if self.rearm_tries >= MAX_REARM_TRIES {
                // Backoff already elapsed: grant a slow recovery retry instead of stalling at 1.00x forever.
                self.rearm_tries = MAX_REARM_TRIES.saturating_sub(1);
            }
            self.rearm_pending = true;
        }
        if self.consecutive_1x >= HUD_DROP_1X_FRAMES { Some(100) } else { None }
    }

    fn count(&mut self, parts: &Parts) {
        const EVERY: u64 = 600;
        if !self.on {
            return;
        }
        let mut state = abi::DlssgState::default();
        // SAFETY: the library's function; without options it says what was shown since it was asked last.
        if unsafe { (parts.state)(&VIEW, &mut state, std::ptr::null()) } != 0 {
            return;
        }
        self.frames += 1;
        self.shown += u64::from(state.num_frames_actually_presented);
        if state.status != self.status {
            self.status = state.status;
            tracing::warn!("Streamline: frame generation says {}", abi::dlssg_status_text(state.status));
        }
        let fc_stall = FLIP_FEEDBACK_STALL.swap(false, Relaxed);
        if let Some(ratio_x100) = self.update_stall_watchdog(
            state.num_frames_actually_presented,
            crate::system::window::on_screen(),
            crate::system::window::visible(),
            fc_stall,
            Instant::now(),
        ) {
            ACTIVE_RATIO_X100.store(ratio_x100, Relaxed);
        }
        LAST[0].store(self.frames as u32, Relaxed);
        LAST[1].store(self.shown as u32, Relaxed);
        if self.frames == EVERY / 5 || self.frames.is_multiple_of(EVERY) {
            let live_cam = TEL_LIVE_CAM.swap(0, Relaxed);
            let fallback_cam = TEL_FALLBACK_CAM.swap(0, Relaxed);
            let resets = TEL_RESETS.swap(0, Relaxed);
            let skipped_n = TEL_SKIPPED_N.swap(0, Relaxed);
            tracing::info!(
                live_cam,
                fallback_cam,
                resets,
                skipped_n,
                "Streamline: {} pictures shown for the last {} frames ({:.2} for each)",
                self.shown,
                self.frames,
                self.shown as f64 / self.frames as f64
            );
            if self.frames.is_multiple_of(EVERY) {
                (self.frames, self.shown) = (0, 0);
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// For a test with a card: everything as in a game that wants `between` pictures.
    pub(crate) fn begin_for_test(program: &Path, between: u32) {
        set_frame_generation(between);
        begin(program, Wish { reflex: 1, between, proxy_fg: false });
    }

    /// Frames of the engine's and pictures shown, since the last report.
    pub(crate) fn seen() -> [u32; 2] {
        LAST.each_ref().map(|n| n.load(Relaxed))
    }

    #[test]
    fn the_player_is_understood() {
        let wish = |r, g| {
            let w = Wish::of(r, g);
            (w.reflex, w.between)
        };
        assert_eq!(wish(None, None), (0, 0));
        assert_eq!(wish(Some("on"), None), (1, 0));
        assert_eq!(wish(Some(" BOOST "), Some("2x")), (2, 1));
        assert_eq!(wish(Some("off"), Some("4x")), (1, 3), "there is none without Reflex");
        assert_eq!(wish(Some("off"), Some("off")), (0, 0));
        assert_eq!(wish(None, Some("9x")), (0, 0));
    }

    #[test]
    fn a_camera_goes_to_the_picture_and_back() {
        let times = |a: Matrix, b: Matrix| -> [[f64; 4]; 4] {
            std::array::from_fn(|r| std::array::from_fn(|c| (0..4).map(|k| f64::from(a[r][k]) * f64::from(b[k][c])).sum()))
        };
        for (planes, inverted) in [([0.15, 7000.0], true), ([7000.0, 0.15], true), ([0.2, f32::INFINITY], true), ([0.2, 900.0], false), ([0.2, f32::MAX], false)] {
            let (to, from, far) = projection(planes, 0.9, [2560, 1440], inverted).unwrap();
            assert!(far.is_finite());
            for (r, row) in times(to, from).iter().enumerate() {
                for (c, v) in row.iter().enumerate() {
                    assert!((v - f64::from(u8::from(r == c))).abs() < 1e-4, "{planes:?} {inverted}: {row:?}");
                }
            }
            // Right-handed (-Z): point (0, 0, -near, 1) has w = +near, z = -near*to[2][2] + to[3][2].
            let near = planes[0].min(planes[1]);
            assert!((-to[2][2] + to[3][2] / near - f32::from(u8::from(inverted))).abs() < 1e-3);
        }
        for (planes, angle) in [([0.0, 10.0], 1.0), ([f32::NAN, 10.0], 1.0), ([0.1, 10.0], 0.0), ([0.1, 10.0], f32::NAN), ([5.0, 5.0], 1.0)] {
            assert!(projection(planes, angle, [16, 9], true).is_none(), "{planes:?} {angle}");
        }
    }

    #[test]
    fn dlssg_formats_normalize_typeless_depth_and_hudless() {
        let f = normalize_dlssg_formats(DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_FORMAT_R16G16_FLOAT, DXGI_FORMAT_R32G8X24_TYPELESS, true);
        assert_eq!(f.color, DXGI_FORMAT_R10G10B10A2_UNORM.0 as u32);
        assert_eq!(f.mvec, DXGI_FORMAT_R16G16_FLOAT.0 as u32);
        assert_eq!(f.depth, DXGI_FORMAT_D32_FLOAT_S8X24_UINT.0 as u32);
        assert_eq!(f.hudless, DXGI_FORMAT_R10G10B10A2_UNORM.0 as u32);
        let no_hudless = normalize_dlssg_formats(DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_UNKNOWN, DXGI_FORMAT_UNKNOWN, false);
        assert_eq!(no_hudless.hudless, 0);
        assert_eq!(no_hudless.mvec, DXGI_FORMAT_R16G16_FLOAT.0 as u32);
        assert_eq!(no_hudless.depth, DXGI_FORMAT_D32_FLOAT.0 as u32);
    }

    #[test]
    fn stall_watchdog_recovers_steady_fc_feedback_and_alt_tab_stalls() {
        let now = Instant::now();
        let mut s = Now { on: true, between: 2, ..Now::default() };

        // Steady visible 1.00x drops HUD badge at 15 frames and arms rearm at 45 frames.
        for _ in 0..44 {
            s.update_stall_watchdog(1, true, true, false, now);
            assert!(!s.rearm_pending);
        }
        assert_eq!(s.update_stall_watchdog(1, true, true, false, now), Some(100));
        assert!(s.rearm_pending);

        // Healthy frame clears all stall/rearm state and restores 3.00x ratio.
        assert_eq!(s.update_stall_watchdog(3, true, true, false, now), Some(300));
        assert!(!s.rearm_pending && s.consecutive_1x == 0 && s.rearm_tries == 0);

        // `FC feedback: 1` expedites rearm to 12 frames.
        for i in 0..12 {
            s.update_stall_watchdog(1, true, true, i == 0, now);
        }
        assert!(s.rearm_pending);

        // Unfocused borderless window (`on_screen=true, focused=false`) drops fake 2x HUD badge
        // without burning rearms even across 50 frames, and returning focus clears any stale
        // cooldown and arms recovery cleanly within 12 frames.
        s.rearm_pending = false;
        s.rearm_tries = 5;
        s.rearm_cooldown_until = Some(now + Duration::from_secs(4));
        s.consecutive_1x = 0;
        for _ in 0..14 {
            assert_eq!(s.update_stall_watchdog(1, true, false, false, now), None);
            assert!(!s.rearm_pending);
        }
        for _ in 0..36 {
            assert_eq!(s.update_stall_watchdog(1, true, false, false, now), Some(100));
            assert!(!s.rearm_pending);
        }
        assert!(s.was_unfocused);
        // Focus returns after 50 unfocused frames while cooldown was still active: cooldown clears
        // immediately, Streamline gets 11 natural wake frames, and recovery arms on frame 12.
        for _ in 0..11 {
            s.update_stall_watchdog(1, true, true, false, now);
            assert!(!s.rearm_pending);
        }
        assert_eq!(s.rearm_tries, 0);
        assert!(s.rearm_cooldown_until.is_none());
        s.update_stall_watchdog(1, true, true, false, now);
        assert!(s.rearm_pending);

        // Minimized window (`on_screen=false`) never burns rearms while still dropping HUD badge.
        s.rearm_pending = false;
        s.consecutive_1x = 0;
        for _ in 0..50 {
            s.update_stall_watchdog(1, false, false, false, now);
            assert!(!s.rearm_pending);
        }

        // Long capture/overlay session: after MAX_REARM_TRIES=5 and cooldown elapses, slow recovery
        // still grants another rearm instead of stalling at 1.00x permanently until Alt+Tab.
        s.was_unfocused = false;
        s.rearm_tries = 5;
        s.rearm_cooldown_until = Some(now + Duration::from_secs(30));
        s.consecutive_1x = 45;
        assert_eq!(s.update_stall_watchdog(1, true, true, false, now), Some(100));
        assert!(!s.rearm_pending);
        assert_eq!(s.update_stall_watchdog(1, true, true, false, now + Duration::from_secs(31)), Some(100));
        assert!(s.rearm_pending);
        assert_eq!(s.rearm_tries, 4);
    }
}

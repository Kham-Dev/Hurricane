//! Reflex (NVIDIA's low latency mode): the driver holds the title's update
//! thread at the start of a game tick until the card can take the frame that
//! tick makes, so the frame's input is read as late as it can be and no
//! frame waits in the queue behind another.
//!
//! The driver needs two things from an application: a call in which it may
//! sleep, just before a frame's simulation reads its input, and markers that
//! say where a frame's simulation, its submission and its present begin and
//! end, each with the frame's number. The title has neither (a console has
//! no such driver), so the layer gives both from what it knows of the
//! title's frame:
//!
//! - The sleep and the simulation's markers stand around the title's
//!   in-game tick (`larp_game::hooks::Hooks::ingame_tick`), on its update
//!   thread: the tick runs the job graph that reads the pads, updates the
//!   game, then waits for the render thread and builds the frame's draws.
//! - The submission begins where the title's submit thread begins a frame
//!   (the origin event, [`crate::frame`]) and ends at its present; the
//!   present's markers stand around the layer's present of it. With frame
//!   generation that is where the frame is handed over: the driver puts the
//!   number on the swap chain's next present, whichever picture that shows.
//!
//! A frame's number is given at its tick and has to stand on its present,
//! which another thread makes a tick or two later. It goes there with the
//! frame, by the three places where the title hands a frame on:
//!
//! - The update thread flips the frame heaps once in the tick, when the
//!   render thread has finished the frame before and before it is let into
//!   this one ([`frame_built`]): the tick's number waits there for the
//!   render thread. A number still waiting from an earlier flip is of a
//!   frame the render thread never began.
//! - The render thread begins a frame by posting its token item to the
//!   submit thread ([`frame_posted`], `Hooks::post_frame_token`): the
//!   number joins a queue in the items' order, or with no number waiting
//!   (a frame no tick built: the loading screen) a new one does.
//! - The submit thread runs that item as the origin event and takes the
//!   queue's oldest number; the present that follows carries it.
//!
//! A tick that builds no frame (a change of the game's state) marks a
//! simulation whose number no present takes.
//!
//! The calls are NVAPI's (`nvapi64.dll`): the driver's own on Windows, and
//! under Proton dxvk-nvapi's, which hands them to vkd3d-proton's low latency
//! device (`VK_NV_low_latency2`). dxvk-nvapi numbers the frames anew in the
//! order it first sees each; vkd3d-proton takes the number 0 as none,
//! expects the presents' numbers to rise, and gives each submission the
//! lowest number of a simulation start above the last present's end. Numbers
//! from one counter, first marked at their ticks and presented in the ticks'
//! order, meet all of it; where frames of ticks and frames of none mix (into
//! and out of the loading screen) a present can come out of order, and
//! vkd3d-proton then leaves it without a number.
//!
//! The mode is asked for ([`set`]: off, on, or on with boost, which also
//! holds the card at its highest clock whatever the load) by the layer's
//! settings, at the start and from its menu while the title runs. What is
//! asked for is given to the driver by the title's thread that next comes
//! to a tick, an origin event or a present, so NVAPI is first called where
//! the host device is sure to be there, and is not loaded at all while the
//! mode stays off.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, Once, OnceLock, PoisonError};
use std::time::Instant;

use windows::core::{GUID, Interface};

/// NVAPI's functions, by their numbers for `nvapi_QueryInterface`.
const INITIALIZE: u32 = 0x0150_E828;
const SET_SLEEP_MODE: u32 = 0xAC1C_A9E0;
const SLEEP: u32 = 0x852C_D1D2;
const SET_LATENCY_MARKER: u32 = 0xD998_4C05;

/// Official AMD Radeon Anti-Lag 2.0 DX12 SDK (`ffx_antilag2_dx12.h`,
/// `GPUOpen-LibrariesAndSDKs/AntiLag2-SDK`, MIT License).
/// `MIDL_INTERFACE("44085fbe-e839-40c5-bf38-0ebc5ab4d0a6") IAmdExtAntiLagApi : public IUnknown`
const IID_AMD_EXT_ANTI_LAG_API: GUID = GUID::from_u128(0x44085fbe_e839_40c5_bf38_0ebc5ab4d0a6);

/// `AMD::AntiLag2DX12::APIData_v2::Flags` bit positions.
#[cfg(test)]
const ANTILAG2_FLAG_SIGNAL_FG_FRAME_TYPE: u32 = 1 << 2;
#[cfg(test)]
const ANTILAG2_FLAG_IS_INTERPOLATED_FRAME: u32 = 1 << 3;
const ANTILAG2_FLAG_SIGNAL_END_OF_FRAME_IDX: u32 = 1 << 5;

/// `IAmdExtAntiLagApi` COM vtable (`IUnknown` + `UpdateAntiLagState`).
#[repr(C)]
struct AmdExtAntiLagVtbl {
    query_interface: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> i32,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    update_anti_lag_state: unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32,
}

/// `AMD::AntiLag2DX12::APIData_v1` (32 bytes on x64).
#[repr(C)]
struct AntiLag2DataV1 {
    ui_size: u32,
    ui_version: u32,
    /// `1` = Anti-Lag 2 enabled, `2` = Anti-Lag 2 disabled.
    e_mode: u32,
    s_control_str: *const u8,
    ui_control_str_length: u32,
    max_fps: u32,
}

/// `AMD::AntiLag2DX12::APIData_v2` (176 bytes on x64).
#[repr(C)]
struct AntiLag2DataV2 {
    ui_size: u32,
    ui_version: u32,
    flags: u32,
    _pad: u32,
    ii_frame_idx: u64,
    uii_reserved: [u64; 19],
}

const _: () = assert!(size_of::<AntiLag2DataV1>() == 32 && size_of::<AntiLag2DataV2>() == 176);

unsafe fn amd_antilag2_update_state(api: *mut c_void, data: *mut c_void) -> i32 {
    let vtbl = unsafe { *(api as *const *const AmdExtAntiLagVtbl) };
    unsafe { ((*vtbl).update_anti_lag_state)(api, data) }
}

unsafe fn amd_antilag2_release(api: *mut c_void) -> u32 {
    let vtbl = unsafe { *(api as *const *const AmdExtAntiLagVtbl) };
    unsafe { ((*vtbl).release)(api) }
}

fn antilag2_env_disabled() -> bool {
    static OFF: OnceLock<bool> = OnceLock::new();
    *OFF.get_or_init(|| {
        std::env::var("LARP_ANTILAG2")
            .ok()
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
    })
}

/// Opt-in override (`LARP_ANTILAG2_WITH_FG=1`) to keep AMD Anti-Lag 2 enabled
/// while `dlssfg` runs 2x FSR Frame Generation. Off by default because `dlssfg`
/// defers `Kept(N)` presentation to the midframe of Frame N+1 rather than using
/// AMD's synchronous `FfxFrameGenerationSwapChain`, which causes `amdxc64.dll`
/// `Update()` to stall/deadlock at its 200 ms timeout (5.0 FPS).
fn antilag2_with_fg_allowed() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("LARP_ANTILAG2_WITH_FG")
            .ok()
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
    })
}

/// Returns `true` when AMD Anti-Lag 2 should yield (`eMode = 2`) because
/// `dlssfg` frame generation is actively presenting deferred midframe `Kept(N)`
/// frames.
fn amd_antilag2_yields_to_fg(is_amd: bool, fg_active: bool, allow_with_fg: bool) -> bool {
    is_amd && fg_active && !allow_with_fg
}

/// Consecutive AMD Anti-Lag 2 pre-tick waits >= 80 ms before tripping the
/// safety circuit-breaker (prevents `amdxc64.dll` 200 ms / 5 FPS lockups).
const AL2_STALL_THRESHOLD_US: u64 = 80_000;
const AL2_STALL_LIMIT: u8 = 3;
static AL2_STALL_STREAK: AtomicU8 = AtomicU8::new(0);
static AL2_STALLED: AtomicBool = AtomicBool::new(false);

fn record_antilag2_stall(slept_us: u64, streak: &mut u8) -> bool {
    if slept_us >= AL2_STALL_THRESHOLD_US {
        *streak = streak.saturating_add(1);
        *streak >= AL2_STALL_LIMIT
    } else {
        *streak = 0;
        false
    }
}

/// `NV_SET_SLEEP_MODE_PARAMS_V1`.
#[repr(C)]
struct SleepMode {
    version: u32,
    low_latency: u8,
    boost: u8,
    /// The shortest frame the driver's sleep allows, 0 for no limit.
    minimum_interval_us: u32,
    use_markers: u8,
    use_min_queue_time: u8,
    reserved: [u8; 30],
}

/// `NV_LATENCY_MARKER_PARAMS_V1`.
#[repr(C)]
struct Marker {
    version: u32,
    frame: u64,
    kind: u32,
    reserved0: u64,
    reserved: [u8; 56],
}

const _: () = assert!(size_of::<SleepMode>() == 44 && size_of::<Marker>() == 88);

/// A structure's version word: its size, and version 1 above it.
const fn version<T>() -> u32 {
    size_of::<T>() as u32 | 1 << 16
}

/// `NV_LATENCY_MARKER_TYPE`.
#[derive(Clone, Copy)]
#[repr(u32)]
enum Kind {
    SimulationStart = 0,
    SimulationEnd = 1,
    SubmitStart = 2,
    SubmitEnd = 3,
    PresentStart = 4,
    PresentEnd = 5,
}

enum Api {
    /// Through NVIDIA Streamline (`crate::slfg`, whose frame generation needs its Reflex).
    Streamline,
    /// Direct NVIDIA NVAPI (`nvapi64.dll`).
    NvApi {
        /// The host device (it lives as long as the process), as NVAPI takes it.
        device: usize,
        set_sleep_mode: unsafe extern "C" fn(*mut c_void, *mut SleepMode) -> i32,
        sleep: unsafe extern "C" fn(*mut c_void) -> i32,
        marker: unsafe extern "C" fn(*mut c_void, *mut Marker) -> i32,
    },
    /// Official AMD Radeon Anti-Lag 2.0 DX12 driver extension (`amdxc64.dll` `IAmdExtAntiLagApi`).
    AmdAntiLag2 {
        /// Live `IAmdExtAntiLagApi*` COM interface (held for process lifetime alongside the host device).
        api: usize,
    },
}

impl Api {
    fn is_amd(&self) -> bool {
        matches!(self, Api::AmdAntiLag2 { .. })
    }
}

/// What the driver's low latency mode is asked to be.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Mode {
    Off = 0,
    On = 1,
    /// On, and the card held at its highest clock.
    Boost = 2,
}

/// NVAPI's calls, or why there are none; looked for when the mode is first
/// asked to be on.
static API: OnceLock<Result<Api, String>> = OnceLock::new();
/// The mode asked for, the one last given to the driver (`NONE` before the
/// first), and whether the driver has the mode on.
static WANTED: AtomicU8 = AtomicU8::new(Mode::On as u8);
static GIVEN: AtomicU8 = AtomicU8::new(NONE);
static ACTIVE: AtomicBool = AtomicBool::new(false);
const NONE: u8 = u8::MAX;

/// Asks for `mode`, from any thread at any time.
pub fn set(mode: Mode) {
    if mode == Mode::Off {
        AL2_STALLED.store(false, Relaxed);
        AL2_STALL_STREAK.store(0, Relaxed);
    }
    WANTED.store(mode as u8, Relaxed);
}

/// For the settings menu: how the mode stands now.
pub fn status() -> String {
    let is_amd = crate::host::host_vendor() == crate::host::HostVendor::Amd;
    let raw_wanted = WANTED.load(Relaxed);
    if is_amd && raw_wanted != Mode::Off as u8 {
        if AL2_STALLED.load(Relaxed) {
            return larp_core::i18n::lookup("status.antilag2_stalled")
                .unwrap_or("Paused automatically after an AMD driver pacing stall.")
                .to_owned();
        }
        if amd_antilag2_yields_to_fg(true, crate::dlssfg::generated_each() != 0, antilag2_with_fg_allowed()) {
            return larp_core::i18n::lookup("status.antilag2_paused_fg")
                .unwrap_or("Paused while FSR Frame Generation is active (midframe pacer active).")
                .to_owned();
        }
    }
    let wanted = wanted_now();
    if GIVEN.load(Relaxed) != wanted {
        return larp_core::i18n::text("status.reflex_next_frame").to_owned();
    }
    match API.get() {
        Some(Err(why)) if wanted != Mode::Off as u8 => larp_core::i18n::format("status.not_there", &[why]),
        Some(Ok(Api::AmdAntiLag2 { .. })) if wanted != Mode::Off as u8 && ACTIVE.load(Relaxed) => {
            larp_core::i18n::lookup("status.antilag2_active")
                .unwrap_or("AMD Anti-Lag 2 active (amdxc64.dll).")
                .to_owned()
        }
        _ if wanted != Mode::Off as u8 && !ACTIVE.load(Relaxed) => {
            if is_amd {
                larp_core::i18n::lookup("status.antilag2_refused")
                    .unwrap_or("The AMD driver refused Anti-Lag 2.")
                    .to_owned()
            } else {
                larp_core::i18n::text("status.reflex_refused").to_owned()
            }
        }
        _ => String::new(),
    }
}

/// The calls while the mode is on. A change of what is asked for is given
/// to the driver first.
/// The mode asked for; at least on while Streamline generates frames
/// (which needs Reflex), and automatically paused on AMD while `dlssfg`
/// runs deferred midframe FSR Frame Generation (or if the 80 ms stall
/// circuit-breaker tripped).
fn wanted_now() -> u8 {
    let wanted = WANTED.load(Relaxed);
    if crate::host::host_vendor() == crate::host::HostVendor::Amd && wanted != Mode::Off as u8 {
        if AL2_STALLED.load(Relaxed) {
            return Mode::Off as u8;
        }
        if amd_antilag2_yields_to_fg(true, crate::dlssfg::generated_each() != 0, antilag2_with_fg_allowed()) {
            static YIELD_HB: Once = Once::new();
            YIELD_HB.call_once(|| {
                tracing::info!(
                    "Anti-Lag 2: automatically yielding while FSR Frame Generation is active (prevents 200 ms / 5 FPS amdxc64.dll deadlock; set LARP_ANTILAG2_WITH_FG=1 to force)"
                );
            });
            return Mode::Off as u8;
        }
    }
    if wanted == Mode::Off as u8 && crate::slfg::live() && crate::dlssfg::asked_count() != 0 { Mode::On as u8 } else { wanted }
}

fn api() -> Option<&'static Api> {
    let wanted = wanted_now();
    if GIVEN.load(Relaxed) != wanted {
        give(wanted);
    }
    if ACTIVE.load(Relaxed) { API.get()?.as_ref().ok() } else { None }
}

/// Gives the mode asked for to the driver: one thread at a time.
#[cold]
fn give(wanted: u8) {
    static GIVING: Mutex<()> = Mutex::new(());
    let _one = GIVING.lock().unwrap_or_else(PoisonError::into_inner);
    if GIVEN.load(Relaxed) == wanted {
        return;
    }
    let on = wanted != Mode::Off as u8;
    // Off with driver API never loaded: nothing to tell the driver.
    let api = if on { Some(API.get_or_init(load)) } else { API.get() };
    let active = match api {
        None => false,
        Some(Err(why)) => {
            if on {
                if crate::host::host_vendor() == crate::host::HostVendor::Amd {
                    tracing::info!("Anti-Lag 2: not available: {why}");
                } else {
                    tracing::info!("Reflex: not available: {why}");
                }
            }
            false
        }
        Some(Ok(Api::AmdAntiLag2 { api })) => {
            let enabled = on && !antilag2_env_disabled();
            let mut data = AntiLag2DataV1 {
                ui_size: size_of::<AntiLag2DataV1>() as u32,
                ui_version: 1,
                e_mode: if enabled { 1 } else { 2 },
                s_control_str: std::ptr::null(),
                ui_control_str_length: 0,
                max_fps: 0,
            };
            // SAFETY: live `IAmdExtAntiLagApi` COM pointer + valid 32-byte `APIData_v1`.
            let hr = unsafe { amd_antilag2_update_state(*api as *mut c_void, (&mut data as *mut AntiLag2DataV1).cast()) };
            if hr != 0 {
                tracing::warn!(hr = format_args!("{hr:#x}"), "Anti-Lag 2: UpdateAntiLagState refused state transition");
                false
            } else if enabled {
                tracing::info!(
                    "Anti-Lag 2: low latency mode on (amdxc64.dll IAmdExtAntiLagApi); the update thread paces before each game tick"
                );
                true
            } else {
                tracing::info!("Anti-Lag 2: low latency mode off");
                false
            }
        }
        Some(Ok(Api::Streamline)) => {
            let boost = wanted == Mode::Boost as u8;
            let status = crate::slfg::reflex_set(u32::from(on) + u32::from(boost));
            if status != 0 {
                tracing::warn!(status, "Reflex: Streamline refused the low latency mode");
                false
            } else if on {
                tracing::info!(
                    boost,
                    "Reflex: low latency mode on (Streamline); the update thread sleeps before each game tick when enabled"
                );
                true
            } else {
                tracing::info!("Reflex: low latency mode off");
                false
            }
        }
        Some(Ok(Api::NvApi { device, set_sleep_mode, .. })) => {
            let boost = wanted == Mode::Boost as u8;
            let mut mode = SleepMode {
                version: version::<SleepMode>(),
                low_latency: u8::from(on),
                boost: u8::from(boost),
                minimum_interval_us: 0,
                use_markers: 1,
                use_min_queue_time: 0,
                reserved: [0; 30],
            };
            // SAFETY: the host device and a structure of the version it
            // names. The mode is the device's: a swap chain made later
            // takes it.
            let status = unsafe { set_sleep_mode(*device as *mut c_void, &mut mode) };
            if status != 0 {
                tracing::warn!(status, "Reflex: NvAPI_D3D_SetSleepMode refused the low latency mode (status -3: the driver has none)");
                false
            } else if on {
                tracing::info!(
                    boost,
                    "Reflex: low latency mode on; the update thread sleeps before each game tick for as long as the driver says"
                );
                true
            } else {
                tracing::info!("Reflex: low latency mode off");
                false
            }
        }
    };
    ACTIVE.store(active, Relaxed);
    GIVEN.store(wanted, Relaxed);
}

fn load_amd_antilag2(host: &crate::host::Host) -> Result<Api, String> {
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    if antilag2_env_disabled() {
        return Err("disabled by LARP_ANTILAG2=0".into());
    }
    let name: Vec<u16> = "amdxc64.dll\0".encode_utf16().collect();
    // SAFETY: terminated UTF-16 module name; queries already-loaded AMD D3D12 UMD.
    let module = unsafe { GetModuleHandleW(name.as_ptr()) };
    if module.is_null() {
        return Err("amdxc64.dll is not loaded (requires Windows AMD Adrenalin 24.5.1+ driver)".into());
    }
    // SAFETY: loaded AMD UMD module and terminated ASCII export name.
    let proc = unsafe { GetProcAddress(module, c"AmdExtD3DCreateInterface".as_ptr().cast()) }
        .ok_or("amdxc64.dll has no AmdExtD3DCreateInterface export")?;
    type PfnAmdExtD3DCreateInterface =
        unsafe extern "C" fn(*mut c_void, *const GUID, *mut *mut c_void) -> i32;
    // SAFETY: exact signature from AMD `ffx_antilag2_dx12.h`.
    let create_interface: PfnAmdExtD3DCreateInterface = unsafe { std::mem::transmute(proc) };
    let mut api_ptr: *mut c_void = std::ptr::null_mut();
    // SAFETY: live `ID3D12Device*` (inherits `IUnknown`), exact `IID_AMD_EXT_ANTI_LAG_API`, valid out pointer.
    let hr = unsafe { create_interface(host.device.as_raw(), &IID_AMD_EXT_ANTI_LAG_API, &mut api_ptr) };
    if hr != 0 || api_ptr.is_null() {
        return Err(format!("AMD Anti-Lag 2 interface unavailable (hr {hr:#x}; requires RX 5000+ & Adrenalin 24.5.1+)"));
    }
    // Probe driver support exactly as `AMD::AntiLag2DX12::Initialize` does: send APIData_v1 with eMode=2 (disabled).
    let mut init_data = AntiLag2DataV1 {
        ui_size: size_of::<AntiLag2DataV1>() as u32,
        ui_version: 1,
        e_mode: 2,
        s_control_str: std::ptr::null(),
        ui_control_str_length: 0,
        max_fps: 0,
    };
    // SAFETY: live `IAmdExtAntiLagApi` pointer and valid 32-byte `APIData_v1`.
    let probe_hr = unsafe { amd_antilag2_update_state(api_ptr, (&mut init_data as *mut AntiLag2DataV1).cast()) };
    if probe_hr != 0 {
        // SAFETY: release COM interface on failed initialization probe, matching `DeInitialize`.
        unsafe {
            amd_antilag2_release(api_ptr);
        }
        return Err(format!("AMD driver did not accept Anti-Lag 2.0 probe (hr {probe_hr:#x})"));
    }
    tracing::info!("Anti-Lag 2: initialized via amdxc64.dll (IAmdExtAntiLagApi)");
    Ok(Api::AmdAntiLag2 { api: api_ptr as usize })
}

fn load() -> Result<Api, String> {
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    let host = crate::host::host().ok_or("no host device")?;
    if host.is_amd() {
        return load_amd_antilag2(host);
    }
    if crate::slfg::reflex_ready() {
        tracing::info!("Reflex: through Streamline (its frame generation needs Streamline's Reflex and PCL markers)");
        return Ok(Api::Streamline);
    }
    let name: Vec<u16> = "nvapi64.dll\0".encode_utf16().collect();
    // SAFETY: a terminated name.
    let module = unsafe { LoadLibraryW(name.as_ptr()) };
    if module.is_null() {
        return Err("no nvapi64.dll: the card's driver is not NVIDIA's".into());
    }
    // SAFETY: a loaded module and a terminated name.
    let query = unsafe { GetProcAddress(module, c"nvapi_QueryInterface".as_ptr().cast()) }
        .ok_or("nvapi64.dll has no nvapi_QueryInterface")?;
    // SAFETY: NVAPI's one export, which takes a function's number and
    // returns the function or null.
    let query: unsafe extern "C" fn(u32) -> *mut c_void = unsafe { std::mem::transmute(query) };
    let find = |id: u32, name: &str| {
        // SAFETY: as above.
        let f = unsafe { query(id) };
        if f.is_null() { Err(format!("NVAPI has no {name}")) } else { Ok(f) }
    };
    // SAFETY: each is NVAPI's function of that number, with its signature
    // from NVAPI's header.
    let (initialize, set_sleep_mode, sleep, marker) = unsafe {
        (
            std::mem::transmute::<*mut c_void, unsafe extern "C" fn() -> i32>(find(INITIALIZE, "NvAPI_Initialize")?),
            std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut c_void, *mut SleepMode) -> i32>(find(
                SET_SLEEP_MODE,
                "NvAPI_D3D_SetSleepMode",
            )?),
            std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut c_void) -> i32>(find(SLEEP, "NvAPI_D3D_Sleep")?),
            std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut c_void, *mut Marker) -> i32>(find(
                SET_LATENCY_MARKER,
                "NvAPI_D3D_SetLatencyMarker",
            )?),
        )
    };
    // SAFETY: NVAPI's initialisation, which takes nothing.
    let status = unsafe { initialize() };
    if status != 0 {
        return Err(format!("NvAPI_Initialize: status {status}"));
    }
    Ok(Api::NvApi { device: host.device.as_raw() as usize, set_sleep_mode, sleep, marker })
}

/// The counter the frames' numbers come from (the first is 1).
static LAST: AtomicU64 = AtomicU64::new(0);

fn number() -> u64 {
    LAST.fetch_add(1, Relaxed) + 1
}

/// The frame of the tick being run (only the update thread ticks), and the
/// last one whose heaps flipped.
static TICK: AtomicU64 = AtomicU64::new(0);
static FLIPPED: AtomicU64 = AtomicU64::new(0);

/// The frame the update thread has built and the render thread has not
/// begun, 0 for none.
static BUILT: AtomicU64 = AtomicU64::new(0);

/// A frame's number, and whether a tick gave it.
type Frame = (u64, bool);

/// Frames whose token item the render thread has posted and the submit
/// thread has not run, oldest first, and the frame the submit thread is in.
#[derive(Default)]
struct Submitting {
    posted: VecDeque<Frame>,
    current: Option<Frame>,
}

/// The render thread ends a frame only when the submit thread has made the
/// present before last (one present is in flight), so more posted frames
/// than this are of items that did not come to the origin event.
const POSTED: usize = 4;

fn submitting() -> std::sync::MutexGuard<'static, Submitting> {
    static SUBMITTING: OnceLock<Mutex<Submitting>> = OnceLock::new();
    SUBMITTING.get_or_init(Mutex::default).lock().unwrap_or_else(PoisonError::into_inner)
}

/// Since the last line: sleeps, their microseconds and the longest; presents
/// that carried a tick's number and those that carried their own; built
/// frames the render thread did not begin and posted ones the submit thread
/// did not; calls NVAPI refused.
static SLEEPS: AtomicU64 = AtomicU64::new(0);
static SLEPT_US: AtomicU64 = AtomicU64::new(0);
static LONGEST_US: AtomicU64 = AtomicU64::new(0);
static OF_A_TICK: AtomicU64 = AtomicU64::new(0);
static OF_THEIR_OWN: AtomicU64 = AtomicU64::new(0);
static NOT_BEGUN: AtomicU64 = AtomicU64::new(0);
static NOT_RUN: AtomicU64 = AtomicU64::new(0);
static REFUSED: AtomicU64 = AtomicU64::new(0);

fn mark(api: &Api, frame: u64, kind: Kind) {
    match api {
        Api::Streamline => {
            if crate::slfg::pcl_marker(frame, kind as u32) != 0 {
                REFUSED.fetch_add(1, Relaxed);
            }
        }
        Api::NvApi { device, marker: marker_fn, .. } => {
            let mut marker = Marker { version: version::<Marker>(), frame, kind: kind as u32, reserved0: 0, reserved: [0; 56] };
            // SAFETY: the host device and a structure of the version it names.
            if unsafe { marker_fn(*device as *mut c_void, &mut marker) } != 0 {
                REFUSED.fetch_add(1, Relaxed);
            }
        }
        Api::AmdAntiLag2 { .. } => {}
    }
}

fn parse_sleep_enabled(value: Option<&str>, streamline: bool) -> bool {
    match value.map(|v| v.trim().to_ascii_lowercase()) {
        Some(v) if matches!(v.as_str(), "0" | "off" | "false" | "no") => false,
        Some(v) if matches!(v.as_str(), "1" | "on" | "true" | "yes") => true,
        // On Streamline, swap-chain flip metering + PCL markers already pace frames;
        // skipping the pre-tick CPU sleep eliminates the 3-6 ms post-Present GPU idle
        // bubble (+4-6 base FPS, -12 ms p99) while keeping Reflex + DLSS-G active.
        // Non-Streamline NVAPI/NGX keeps pre-tick sleep enabled by default.
        _ => !streamline,
    }
}

/// Whether [`tick_begin`] invokes the driver's pre-tick sleep (`LARP_REFLEX_SLEEP`,
/// defaults to `0` on Streamline and `1` on legacy NVAPI/NGX). Keeping sleep off on
/// Streamline keeps Reflex initialized and all PCL frame markers active (required by
/// DLSS Frame Generation) while eliminating post-Present GPU starvation.
fn sleep_enabled(streamline: bool) -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let raw = std::env::var("LARP_REFLEX_SLEEP").ok();
        let on = parse_sleep_enabled(raw.as_deref(), streamline);
        if !on {
            if streamline && raw.as_deref().map(str::trim).unwrap_or("").is_empty() {
                tracing::info!(
                    "Reflex: Streamline pre-tick CPU sleep off by default (Hurricane; set LARP_REFLEX_SLEEP=1 to re-enable); PCL markers remain active for DLSS-G"
                );
            } else {
                tracing::info!(
                    "Reflex: pre-tick CPU sleep disabled (LARP_REFLEX_SLEEP=0); Streamline Reflex & PCL markers remain active for frame generation"
                );
            }
        }
        on
    })
}

/// The title's update thread is about to run a game tick: the driver's
/// sleep, then the simulation of a new frame begins.
pub fn tick_begin() {
    let Some(api) = api() else { return };
    if let Api::AmdAntiLag2 { api } = api {
        let _zone = larp_tracy::zone!("Anti-Lag 2: driver pace before the game tick");
        let before = Instant::now();
        // SAFETY: live `IAmdExtAntiLagApi`; `nullptr` triggers the Anti-Lag 2.0 delay
        // (`AMD::AntiLag2DX12::Update`). `S_OK` (0) and `S_FALSE` (1) are both success.
        let hr = unsafe { amd_antilag2_update_state(*api as *mut c_void, std::ptr::null_mut()) };
        if hr != 0 && hr != 1 {
            REFUSED.fetch_add(1, Relaxed);
        }
        let elapsed_us = before.elapsed().as_micros() as u64;
        slept(elapsed_us);
        let mut streak = AL2_STALL_STREAK.load(Relaxed);
        let tripped = record_antilag2_stall(elapsed_us, &mut streak);
        AL2_STALL_STREAK.store(streak, Relaxed);
        if tripped && !AL2_STALLED.swap(true, Relaxed) {
            tracing::warn!(
                elapsed_ms = format_args!("{:.1}", elapsed_us as f64 / 1e3),
                streak,
                "Anti-Lag 2: amdxc64.dll pre-tick wait stalled >= 80 ms for 3 consecutive frames; automatically disabling Anti-Lag 2 to prevent 5 FPS lock"
            );
            give(Mode::Off as u8);
            return;
        }
        static AL2_TICK_HB: Once = Once::new();
        AL2_TICK_HB.call_once(|| {
            tracing::info!(hr = format_args!("{hr:#x}"), "Anti-Lag 2: first pre-tick latency pace executed");
        });
        return;
    }
    let frame = number();
    let streamline = matches!(api, Api::Streamline);
    if sleep_enabled(streamline) {
        let _zone = larp_tracy::zone!("Reflex: the driver's sleep before the game tick");
        let before = Instant::now();
        let refused = match api {
            Api::Streamline => crate::slfg::reflex_sleep(frame) != 0,
            Api::NvApi { device, sleep, .. } => {
                // SAFETY: the host device.
                unsafe { sleep(*device as *mut c_void) != 0 }
            }
            Api::AmdAntiLag2 { .. } => false,
        };
        if refused {
            REFUSED.fetch_add(1, Relaxed);
        }
        slept(before.elapsed().as_micros() as u64);
    }
    TICK.store(frame, Relaxed);
    mark(api, frame, Kind::SimulationStart);
}

/// Counts a sleep before a game tick of `us` microseconds, for [`line`].
fn slept(us: u64) {
    SLEEPS.fetch_add(1, Relaxed);
    SLEPT_US.fetch_add(us, Relaxed);
    LONGEST_US.fetch_max(us, Relaxed);
}

/// The game tick [`tick_begin`] opened has returned.
pub fn tick_end() {
    let frame = TICK.swap(0, Relaxed);
    if frame != 0
        && let Some(api) = api()
    {
        mark(api, frame, Kind::SimulationEnd);
    }
}

/// The update thread flips the frame heaps: the tick it is in has a frame
/// for the render thread. Outside a tick (the title's start and end) and at
/// a tick's second flip, nothing.
pub fn frame_built() {
    let frame = TICK.load(Relaxed);
    if frame != 0 && FLIPPED.swap(frame, Relaxed) != frame && BUILT.swap(frame, Relaxed) != 0 {
        NOT_BEGUN.fetch_add(1, Relaxed);
    }
}

/// The render thread posts a frame's token item, with the token the frame's
/// record has: 0 for a new frame, whose item the submit thread runs as the
/// origin event. A record that has its token is shown again with no origin
/// event; its present takes a number of its own.
pub fn frame_posted(token: u64) {
    let built = BUILT.swap(0, Relaxed);
    if token != 0 {
        NOT_BEGUN.fetch_add(u64::from(built != 0), Relaxed);
        return;
    }
    if !ACTIVE.load(Relaxed) || API.get().and_then(|r| r.as_ref().ok()).is_some_and(Api::is_amd) {
        return;
    }
    let frame = if built != 0 { (built, true) } else { (number(), false) };
    let mut submitting = submitting();
    submitting.posted.push_back(frame);
    while submitting.posted.len() > POSTED {
        submitting.posted.pop_front();
        NOT_RUN.fetch_add(1, Relaxed);
    }
}

/// The title's submit thread begins a frame at the origin event: the oldest
/// posted one, or with none posted one of its own.
pub(crate) fn submit_begin() {
    let Some(api) = api() else { return };
    if api.is_amd() {
        return;
    }
    let frame = {
        let mut submitting = submitting();
        let frame = submitting.posted.pop_front().unwrap_or_else(|| (number(), false));
        submitting.current = Some(frame);
        frame.0
    };
    mark(api, frame, Kind::SubmitStart);
}

/// The title presents: the frame its submission ends and its present
/// begins with, for [`present_end`]; 0 without the mode.
pub(crate) fn present_begin() -> u64 {
    present_begin_taken(take_present_frame())
}

/// Captures the current frame's Reflex `(frame_id, from_tick)` tuple on the
/// title's `Present` thread so a pipelined `SubmitOp::Present` on `larp-submit`
/// carries the exact frame ID even after the title begins Frame N+1's submission.
pub(crate) fn take_present_frame() -> Option<(u64, bool)> {
    let api = api()?;
    if api.is_amd() {
        return Some((0, false));
    }
    Some(submitting().current.take().unwrap_or_else(|| (number(), false)))
}

/// Emits Reflex SubmitEnd + PresentStart markers (NVIDIA) or AMD Anti-Lag 2
/// `MarkEndOfFrameRendering` (AMD) for a frame tuple captured by [`take_present_frame`].
pub(crate) fn present_begin_taken(taken: Option<(u64, bool)>) -> u64 {
    let Some((frame, ticked)) = taken else { return 0 };
    let Some(api) = api() else { return 0 };
    if let Api::AmdAntiLag2 { api } = api {
        let mut data = AntiLag2DataV2 {
            ui_size: size_of::<AntiLag2DataV2>() as u32,
            ui_version: 2,
            flags: ANTILAG2_FLAG_SIGNAL_END_OF_FRAME_IDX,
            _pad: 0,
            ii_frame_idx: 0,
            uii_reserved: [0; 19],
        };
        // SAFETY: live `IAmdExtAntiLagApi` + valid 176-byte `APIData_v2` (`MarkEndOfFrameRendering`).
        let hr = unsafe { amd_antilag2_update_state(*api as *mut c_void, (&mut data as *mut AntiLag2DataV2).cast()) };
        if hr != 0 && hr != 1 {
            REFUSED.fetch_add(1, Relaxed);
        }
        return 0;
    }
    if ticked { &OF_A_TICK } else { &OF_THEIR_OWN }.fetch_add(1, Relaxed);
    mark(api, frame, Kind::SubmitEnd);
    mark(api, frame, Kind::PresentStart);
    PRESENTING.store(frame, Relaxed);
    frame
}

/// The number of the frame being presented (0: none, Reflex inactive), for
/// Streamline's tags of it (`crate::slfg`).
static PRESENTING: AtomicU64 = AtomicU64::new(0);

pub(crate) fn presenting() -> u64 {
    if ACTIVE.load(Relaxed) { PRESENTING.load(Relaxed) } else { 0 }
}

/// The present [`present_begin`] opened has been made.
pub(crate) fn present_end(frame: u64) {
    if frame != 0
        && let Some(api) = api()
    {
        mark(api, frame, Kind::PresentEnd);
    }
}

/// The log's lines of what was counted since the last, while the mode is
/// on, right after the frame line (`crate::host`'s meter): the sleeps for a
/// release build too, indented as that line's continuation, where there
/// were any (none with `LARP_REFLEX_SLEEP=0` or without a game tick).
pub(crate) fn line() {
    // Taken while the mode is off too: sleeps from before it went off are
    // not of the time since the last line once it is on again.
    let sleeps = SLEEPS.swap(0, Relaxed);
    let slept = SLEPT_US.swap(0, Relaxed);
    let longest = LONGEST_US.swap(0, Relaxed);
    if !ACTIVE.load(Relaxed) {
        return;
    }
    let is_amd = API.get().and_then(|r| r.as_ref().ok()).is_some_and(Api::is_amd);
    let name = if is_amd { "Anti-Lag 2" } else { "Reflex" };
    if sleeps != 0 {
        tracing::info!(
            "  {name}: {} sleeps before a game tick since the last line, {:.1} ms on average, the longest {:.1} ms",
            sleeps,
            slept as f64 / 1e3 / sleeps as f64,
            longest as f64 / 1e3,
        );
    }
    tracing::debug!(
        "{name} since the last line: {} sleeps before a game tick, {:.1} ms on average, the longest {:.1} ms; presents with a tick's frame number {} and with one of their own {}; built frames the render thread did not begin {} and posted ones the submit thread did not {}; calls refused {}",
        sleeps,
        slept as f64 / 1e3 / sleeps.max(1) as f64,
        longest as f64 / 1e3,
        OF_A_TICK.swap(0, Relaxed),
        OF_THEIR_OWN.swap(0, Relaxed),
        NOT_BEGUN.swap(0, Relaxed),
        NOT_RUN.swap(0, Relaxed),
        REFUSED.swap(0, Relaxed),
    );
}

/// For tests of [`line`] through the frame meter (`crate::host`'s
/// `meter_tests`, under their lock: the mode and the counts are
/// process-wide).
#[cfg(test)]
pub(crate) mod testing {
    use super::{ACTIVE, LONGEST_US, Relaxed, SLEEPS, SLEPT_US};

    /// The mode on, as if the driver had taken it, until dropped; then off
    /// with no sleeps counted.
    pub(crate) struct On;

    impl On {
        pub(crate) fn new() -> Self {
            ACTIVE.store(true, Relaxed);
            On
        }
    }

    impl Drop for On {
        fn drop(&mut self) {
            ACTIVE.store(false, Relaxed);
            for count in [&SLEEPS, &SLEPT_US, &LONGEST_US] {
                count.store(0, Relaxed);
            }
        }
    }

    /// A sleep before a game tick of `us` microseconds, counted as
    /// `tick_begin` counts the driver's.
    pub(crate) fn slept(us: u64) {
        super::slept(us);
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::c_void;
    use std::mem::{offset_of, size_of};
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::{
        ANTILAG2_FLAG_IS_INTERPOLATED_FRAME, ANTILAG2_FLAG_SIGNAL_END_OF_FRAME_IDX,
        ANTILAG2_FLAG_SIGNAL_FG_FRAME_TYPE, AmdExtAntiLagVtbl, AntiLag2DataV1, AntiLag2DataV2,
        IID_AMD_EXT_ANTI_LAG_API, amd_antilag2_release, amd_antilag2_update_state, parse_sleep_enabled,
    };

    #[test]
    fn reflex_sleep_defaults_off_on_streamline_and_on_legacy_nvapi() {
        // Legacy NVAPI/NGX defaults on unless explicitly disabled.
        assert!(parse_sleep_enabled(None, false));
        assert!(parse_sleep_enabled(Some(""), false));
        assert!(parse_sleep_enabled(Some("1"), false));
        assert!(parse_sleep_enabled(Some("true"), false));
        assert!(!parse_sleep_enabled(Some("0"), false));
        assert!(!parse_sleep_enabled(Some("off"), false));
        assert!(!parse_sleep_enabled(Some("FALSE"), false));
        assert!(!parse_sleep_enabled(Some(" no "), false));
        // Streamline defaults off unless explicitly enabled.
        assert!(!parse_sleep_enabled(None, true));
        assert!(!parse_sleep_enabled(Some(""), true));
        assert!(parse_sleep_enabled(Some("1"), true));
        assert!(parse_sleep_enabled(Some("on"), true));
        assert!(parse_sleep_enabled(Some("TRUE"), true));
        assert!(!parse_sleep_enabled(Some("0"), true));
    }

    #[test]
    fn amd_antilag2_abi_matches_official_sdk_header() {
        // Exact GUID from `ffx_antilag2_dx12.h`: 44085fbe-e839-40c5-bf38-0ebc5ab4d0a6.
        assert_eq!(IID_AMD_EXT_ANTI_LAG_API.data1, 0x4408_5fbe);
        assert_eq!(IID_AMD_EXT_ANTI_LAG_API.data2, 0xe839);
        assert_eq!(IID_AMD_EXT_ANTI_LAG_API.data3, 0x40c5);
        assert_eq!(IID_AMD_EXT_ANTI_LAG_API.data4, [0xbf, 0x38, 0x0e, 0xbc, 0x5a, 0xb4, 0xd0, 0xa6]);

        // Exact struct sizes & field offsets matching x64 MSVC `APIData_v1` & `APIData_v2`.
        assert_eq!(size_of::<AntiLag2DataV1>(), 32);
        assert_eq!(offset_of!(AntiLag2DataV1, ui_size), 0);
        assert_eq!(offset_of!(AntiLag2DataV1, ui_version), 4);
        assert_eq!(offset_of!(AntiLag2DataV1, e_mode), 8);
        assert_eq!(offset_of!(AntiLag2DataV1, s_control_str), 16);
        assert_eq!(offset_of!(AntiLag2DataV1, ui_control_str_length), 24);
        assert_eq!(offset_of!(AntiLag2DataV1, max_fps), 28);

        assert_eq!(size_of::<AntiLag2DataV2>(), 176);
        assert_eq!(offset_of!(AntiLag2DataV2, ui_size), 0);
        assert_eq!(offset_of!(AntiLag2DataV2, ui_version), 4);
        assert_eq!(offset_of!(AntiLag2DataV2, flags), 8);
        assert_eq!(offset_of!(AntiLag2DataV2, ii_frame_idx), 16);
        assert_eq!(offset_of!(AntiLag2DataV2, uii_reserved), 24);

        assert_eq!(ANTILAG2_FLAG_SIGNAL_FG_FRAME_TYPE, 0x04);
        assert_eq!(ANTILAG2_FLAG_IS_INTERPOLATED_FRAME, 0x08);
        assert_eq!(ANTILAG2_FLAG_SIGNAL_END_OF_FRAME_IDX, 0x20);
    }

    #[test]
    fn amd_antilag2_com_vtable_dispatch_matches_slot_order() {
        #[repr(C)]
        struct FakeCom {
            vtbl: *const AmdExtAntiLagVtbl,
            updates: AtomicU32,
            last_mode: AtomicU32,
            last_flags: AtomicU32,
            releases: AtomicU32,
        }
        unsafe extern "system" fn qi(_: *mut c_void, _: *const windows::core::GUID, _: *mut *mut c_void) -> i32 {
            -1
        }
        unsafe extern "system" fn add_ref(_: *mut c_void) -> u32 {
            1
        }
        unsafe extern "system" fn release(this: *mut c_void) -> u32 {
            let obj = unsafe { &*(this as *const FakeCom) };
            obj.releases.fetch_add(1, Ordering::Relaxed);
            0
        }
        unsafe extern "system" fn update(this: *mut c_void, data: *mut c_void) -> i32 {
            let obj = unsafe { &*(this as *const FakeCom) };
            obj.updates.fetch_add(1, Ordering::Relaxed);
            if !data.is_null() {
                let ver = unsafe { *(data as *const u32).add(1) };
                if ver == 1 {
                    let v1 = unsafe { &*(data as *const AntiLag2DataV1) };
                    obj.last_mode.store(v1.e_mode, Ordering::Relaxed);
                } else if ver == 2 {
                    let v2 = unsafe { &*(data as *const AntiLag2DataV2) };
                    obj.last_flags.store(v2.flags, Ordering::Relaxed);
                }
            }
            0
        }
        static VTBL: AmdExtAntiLagVtbl = AmdExtAntiLagVtbl {
            query_interface: qi,
            add_ref,
            release,
            update_anti_lag_state: update,
        };
        let mut fake = FakeCom {
            vtbl: &VTBL,
            updates: AtomicU32::new(0),
            last_mode: AtomicU32::new(0),
            last_flags: AtomicU32::new(0),
            releases: AtomicU32::new(0),
        };
        let ptr = (&mut fake as *mut FakeCom).cast::<c_void>();
        let mut v1 = AntiLag2DataV1 {
            ui_size: 32,
            ui_version: 1,
            e_mode: 1,
            s_control_str: std::ptr::null(),
            ui_control_str_length: 0,
            max_fps: 0,
        };
        let mut v2 = AntiLag2DataV2 {
            ui_size: 176,
            ui_version: 2,
            flags: ANTILAG2_FLAG_SIGNAL_FG_FRAME_TYPE | ANTILAG2_FLAG_IS_INTERPOLATED_FRAME,
            _pad: 0,
            ii_frame_idx: 0,
            uii_reserved: [0; 19],
        };
        unsafe {
            assert_eq!(amd_antilag2_update_state(ptr, (&mut v1 as *mut AntiLag2DataV1).cast()), 0);
            assert_eq!(amd_antilag2_update_state(ptr, std::ptr::null_mut()), 0);
            assert_eq!(amd_antilag2_update_state(ptr, (&mut v2 as *mut AntiLag2DataV2).cast()), 0);
            assert_eq!(amd_antilag2_release(ptr), 0);
        }
        assert_eq!(fake.updates.load(Ordering::Relaxed), 3);
        assert_eq!(fake.last_mode.load(Ordering::Relaxed), 1);
        assert_eq!(fake.last_flags.load(Ordering::Relaxed), 0x0C);
        assert_eq!(fake.releases.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn amd_antilag2_yields_to_fg_and_circuit_breaker_trips_on_3_consecutive_80ms_stalls() {
        use super::{AL2_STALL_THRESHOLD_US, amd_antilag2_yields_to_fg, record_antilag2_stall};

        // AMD yields when FG is active unless explicitly allowed; NVIDIA never yields here.
        assert!(amd_antilag2_yields_to_fg(true, true, false));
        assert!(!amd_antilag2_yields_to_fg(true, false, false));
        assert!(!amd_antilag2_yields_to_fg(true, true, true));
        assert!(!amd_antilag2_yields_to_fg(false, true, false));

        // Transient stalls reset streak; 3 consecutive >= 80 ms stalls trip circuit-breaker.
        let mut streak = 0u8;
        assert!(!record_antilag2_stall(AL2_STALL_THRESHOLD_US, &mut streak));
        assert_eq!(streak, 1);
        assert!(!record_antilag2_stall(185_000, &mut streak));
        assert_eq!(streak, 2);
        assert!(!record_antilag2_stall(500, &mut streak));
        assert_eq!(streak, 0);

        assert!(!record_antilag2_stall(184_000, &mut streak));
        assert!(!record_antilag2_stall(186_000, &mut streak));
        assert!(record_antilag2_stall(185_000, &mut streak));
        assert_eq!(streak, 3);
    }
}

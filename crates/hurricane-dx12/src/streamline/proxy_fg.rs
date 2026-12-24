//! Proxy way of DLSS frame generation: through Streamline's own DXGI proxy swap chain and proxy device queue, with frame based
//! resource tagging. The host still draws on the native queue behind Streamline's proxy of the device, and holds a proxy of the swap
//! chain factory that makes the window's buffers on Streamline's queue. Each drawn frame is copied into our own depth and motion vector
//! textures, which are tagged at present, and the driver shows the generated frames on the proxy swap chain. Reflex and its markers
//! come from the same Streamline session.

use std::collections::BTreeMap;
use std::ffi::{CStr, c_void};
use std::mem::ManuallyDrop;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock, PoisonError};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::IDXGIFactory2;
use windows::core::Interface;

use super::abi;
use super::{Scene, VIEW};

const INTERPOSER: &str = "sl.interposer.dll";
/// The state the copies of depth and motion vectors are in once the command list has written them (non-pixel shader resource).
const INPUT_STATE: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATES(0x40);
/// Copy sets in the ring: enough for the frames in flight, with headroom.
const COPIES: usize = 4;

struct Sl {
    init: abi::SlInit,
    set_device: abi::SlSetD3DDevice,
    function: abi::SlGetFeatureFunction,
    token: abi::SlGetNewFrameToken,
    constants: abi::SlSetConstants,
    tag: abi::SlSetTagForFrame,
    upgrade: abi::SlUpgradeInterface,
    get_native: abi::SlGetNativeInterface,
}

struct Functions {
    dlssg_set_options: abi::SlDlssgSetOptions,
    dlssg_get_state: abi::SlDlssgGetState,
    reflex_set_options: abi::SlReflexSetOptions,
    reflex_sleep: abi::SlReflexSleep,
    pcl_set_marker: abi::SlPclSetMarker,
}

struct Proxies {
    _device: ID3D12Device,
    queue: ID3D12CommandQueue,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Proxies {}
unsafe impl Sync for Proxies {}

static SL: OnceLock<Sl> = OnceLock::new();
static FUNCTIONS: OnceLock<Functions> = OnceLock::new();
static PROXIES: OnceLock<Proxies> = OnceLock::new();
static DEVICE: OnceLock<ID3D12Device> = OnceLock::new();
/// Why Proxy frame generation is not there; set once.
static MISSING: OnceLock<String> = OnceLock::new();
/// The window's swap chain was made through Streamline's factory proxy.
static SWAP_CHAIN_PROXIED: AtomicBool = AtomicBool::new(false);
static REFLEX_MODE: AtomicU32 = AtomicU32::new(0);
static SHOWN: AtomicU32 = AtomicU32::new(0);
static STATUS: AtomicU32 = AtomicU32::new(0);
static PRESENTS_ON: AtomicU64 = AtomicU64::new(0);

struct CopyPair {
    depth: ID3D12Resource,
    vectors: ID3D12Resource,
    state: D3D12_RESOURCE_STATES,
}

struct Ring {
    key: (u64, u32, u32, u64, u32, u32),
    pairs: Vec<CopyPair>,
    next: usize,
}

static RING: Mutex<Option<Ring>> = Mutex::new(None);
/// The previous ring, kept alive until the card is surely done with its copies.
static OLD_RING: Mutex<Option<Ring>> = Mutex::new(None);

/// A frame's copies and the numbers with which its constants are made at the present.
struct Placed {
    depth: ID3D12Resource,
    vectors: ID3D12Resource,
    render: [u32; 2],
    vectors_size: [u32; 2],
    vectors_scale: [f32; 2],
    jitter: [f32; 2],
    reset: bool,
    planes: [f32; 2],
    fov: f32,
    depth_inverted: bool,
    vectors_jittered: bool,
}

static SCENES: Mutex<BTreeMap<u64, Placed>> = Mutex::new(BTreeMap::new());

struct Given {
    on: bool,
    count: u32,
}

static GIVEN: Mutex<Given> = Mutex::new(Given { on: false, count: 0 });

fn given() -> std::sync::MutexGuard<'static, Given> {
    GIVEN.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The last sizes (render, motion vectors, back buffer) with which a frame was tagged; a change starts anew.
static SIZES: Mutex<Option<[[u32; 2]; 3]>> = Mutex::new(None);
static MOST: AtomicU32 = AtomicU32::new(1);

fn once_warn(key: &'static str, message: impl FnOnce() -> String) {
    static SAID: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
    let first = {
        let mut said = SAID.lock().unwrap_or_else(PoisonError::into_inner);
        if said.contains(&key) {
            false
        } else {
            said.push(key);
            true
        }
    };
    if first {
        tracing::warn!("ProxyFG: {}", message());
    }
}

/// Starts Streamline for Proxy frame generation and Reflex. Before there is a device.
pub(super) fn start(program: &Path, reflex: u32) {
    REFLEX_MODE.store(reflex, Relaxed);
    if let Err(why) = load(program) {
        tracing::warn!("ProxyFG: {why}; its frame generation and Reflex are off for this run");
        let _ = MISSING.set(why);
    }
}

/// Applies a changed Reflex mode without restarting.
pub(super) fn set_reflex(mode: u32) {
    let old = REFLEX_MODE.swap(mode, Relaxed);
    if old == mode {
        return;
    }
    let Some(functions) = FUNCTIONS.get() else { return };
    let reflex = abi::ReflexOptions {
        base: abi::BaseStructure::new(abi::REFLEX_OPTIONS, 1),
        mode,
        frame_limit_us: 0,
        use_markers_to_optimize: false,
        virtual_key: 0,
        id_thread: 0,
    };
    // SAFETY: filled options, and the library's function.
    let code = unsafe { (functions.reflex_set_options)(&reflex) };
    tracing::info!(mode, code, result = abi::result_name(code), "ProxyFG: Reflex switched");
}

fn load(program: &Path) -> Result<(), String> {
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
    let folder = std::path::absolute(program.join("streamline")).map_err(|e| e.to_string())?;
    let file = folder.join(INTERPOSER);
    if !file.is_file() {
        return Err(format!("there is no {}", file.display()));
    }
    // SAFETY: a whole path; its own folder and the system's are looked in for what it needs, and no others.
    let library = unsafe { LoadLibraryExW(super::wide(&file).as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32) };
    if library.is_null() {
        return Err(format!("{}: {}", file.display(), std::io::Error::last_os_error()));
    }
    // SAFETY: a library that stays, and whole names.
    let find = |name: &CStr| unsafe { GetProcAddress(library, name.as_ptr().cast()) }.map(|f| f as usize).ok_or_else(|| format!("{INTERPOSER} has no {}", name.to_string_lossy()));
    // SAFETY: the library's functions, with the signatures of its headers.
    let sl = unsafe {
        Sl {
            init: std::mem::transmute::<usize, abi::SlInit>(find(c"slInit")?),
            set_device: std::mem::transmute::<usize, abi::SlSetD3DDevice>(find(c"slSetD3DDevice")?),
            function: std::mem::transmute::<usize, abi::SlGetFeatureFunction>(find(c"slGetFeatureFunction")?),
            token: std::mem::transmute::<usize, abi::SlGetNewFrameToken>(find(c"slGetNewFrameToken")?),
            constants: std::mem::transmute::<usize, abi::SlSetConstants>(find(c"slSetConstants")?),
            tag: std::mem::transmute::<usize, abi::SlSetTagForFrame>(find(c"slSetTagForFrame")?),
            upgrade: std::mem::transmute::<usize, abi::SlUpgradeInterface>(find(c"slUpgradeInterface")?),
            get_native: std::mem::transmute::<usize, abi::SlGetNativeInterface>(find(c"slGetNativeInterface")?),
        }
    };
    let features = [abi::FEATURE_DLSS_G, abi::FEATURE_REFLEX, abi::FEATURE_PCL];
    let dlss = std::path::absolute(program.join("dlss")).map_err(|e| e.to_string())?;
    let folders = [super::wide(&folder), super::wide(&dlss)];
    let paths = [folders[0].as_ptr(), folders[1].as_ptr()];
    let preferences = abi::Preferences {
        base: abi::BaseStructure::new(abi::PREFERENCES, 1),
        show_console: false,
        log_level: abi::LOG_DEFAULT,
        paths_to_plugins: paths.as_ptr(),
        num_paths_to_plugins: paths.len() as u32,
        path_to_logs_and_data: std::ptr::null(),
        allocate_callback: std::ptr::null(),
        release_callback: std::ptr::null(),
        log_message_callback: Some(super::said),
        flags: abi::DISABLE_CL_STATE_TRACKING | abi::DISABLE_DEBUG_TEXT | abi::USE_MANUAL_HOOKING | abi::USE_DXGI_FACTORY_PROXY | abi::USE_FRAME_BASED_RESOURCE_TAGGING,
        features_to_load: features.as_ptr(),
        num_features_to_load: features.len() as u32,
        application_id: 0,
        engine: abi::ENGINE_CUSTOM,
        engine_version: c"1.0".as_ptr(),
        project_id: c"0b6c8f0e-6f0f-4c39-8f5e-6a4b7f1d2c93".as_ptr(),
        render_api: abi::RENDER_API_D3D12,
    };
    // SAFETY: filled preferences, which the library copies what it keeps of; library paths live for the call.
    let code = unsafe { (sl.init)(&preferences, abi::SDK_VERSION) };
    if code != abi::RESULT_OK {
        return Err(format!("slInit failed: {} ({code})", abi::result_name(code)));
    }
    let _ = SL.set(sl);
    Ok(())
}

/// The host device is made: Streamline is given it, the feature functions are fetched, and the graphics queue is made through
/// Streamline's proxy of the device. The native queue is returned for all the host's graphics work, or None to make it as before.
pub(super) fn device_made(device: &ID3D12Device) -> Option<ID3D12CommandQueue> {
    if MISSING.get().is_some() {
        return None;
    }
    let sl = SL.get()?;
    let failed = |why: String| -> Option<ID3D12CommandQueue> {
        tracing::warn!("ProxyFG: {why}; its frame generation is off for this run");
        let _ = MISSING.set(why);
        None
    };
    // SAFETY: the library's function, and a device that lives as long as the program.
    let code = unsafe { (sl.set_device)(device.as_raw()) };
    if code != abi::RESULT_OK {
        return failed(format!("Streamline does not take the card: {} ({code})", abi::result_name(code)));
    }
    let functions = (|| -> Result<Functions, String> {
        let find = |feature: u32, name: &CStr| -> Result<*mut c_void, String> {
            let mut f = std::ptr::null_mut();
            // SAFETY: the library's function, and an open name.
            let code = unsafe { (sl.function)(feature, name.as_ptr(), &mut f) };
            if code != abi::RESULT_OK || f.is_null() {
                Err(format!("there is no {} ({}, {code})", name.to_string_lossy(), abi::result_name(code)))
            } else {
                Ok(f)
            }
        };
        // SAFETY: each export has the signature of its name in Streamline's headers.
        Ok(unsafe {
            Functions {
                dlssg_set_options: std::mem::transmute::<*mut c_void, abi::SlDlssgSetOptions>(find(abi::FEATURE_DLSS_G, c"slDLSSGSetOptions")?),
                dlssg_get_state: std::mem::transmute::<*mut c_void, abi::SlDlssgGetState>(find(abi::FEATURE_DLSS_G, c"slDLSSGGetState")?),
                reflex_set_options: std::mem::transmute::<*mut c_void, abi::SlReflexSetOptions>(find(abi::FEATURE_REFLEX, c"slReflexSetOptions")?),
                reflex_sleep: std::mem::transmute::<*mut c_void, abi::SlReflexSleep>(find(abi::FEATURE_REFLEX, c"slReflexSleep")?),
                pcl_set_marker: std::mem::transmute::<*mut c_void, abi::SlPclSetMarker>(find(abi::FEATURE_PCL, c"slPCLSetMarker")?),
            }
        })
    })();
    let functions = match functions {
        Ok(f) => f,
        Err(why) => return failed(why),
    };
    let mode = REFLEX_MODE.load(Relaxed);
    if mode != 0 {
        let reflex = abi::ReflexOptions {
            base: abi::BaseStructure::new(abi::REFLEX_OPTIONS, 1),
            mode,
            frame_limit_us: 0,
            use_markers_to_optimize: false,
            virtual_key: 0,
            id_thread: 0,
        };
        // SAFETY: filled options.
        let code = unsafe { (functions.reflex_set_options)(&reflex) };
        if code != abi::RESULT_OK {
            return failed(format!("Reflex does not start: {} ({code})", abi::result_name(code)));
        }
    }
    let proxy_device = {
        let mut raw = device.as_raw();
        // SAFETY: Streamline upgrades the device interface to its proxy, with its own reference.
        let code = unsafe { (sl.upgrade)(&mut raw) };
        if code != abi::RESULT_OK || raw.is_null() {
            return failed(format!("the device was not upgraded: {} ({code})", abi::result_name(code)));
        }
        // SAFETY: the proxy's reference, now ours.
        unsafe { ID3D12Device::from_raw(raw) }
    };
    let desc = D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() };
    // SAFETY: a plain queue on our proxy device.
    let proxy_queue: ID3D12CommandQueue = match unsafe { proxy_device.CreateCommandQueue(&desc) } {
        Ok(q) => q,
        Err(e) => return failed(format!("the proxy graphics queue was not made: {e}")),
    };
    let mut behind: *mut c_void = std::ptr::null_mut();
    // SAFETY: the proxy queue gives its native queue, and adds a reference for us.
    let code = unsafe { (sl.get_native)(proxy_queue.as_raw(), &mut behind) };
    if code != abi::RESULT_OK || behind.is_null() {
        return failed(format!("the proxy graphics queue has no native queue: {} ({code})", abi::result_name(code)));
    }
    // SAFETY: the reference added by slGetNativeInterface.
    let native: ID3D12CommandQueue = unsafe { ID3D12CommandQueue::from_raw(behind) };
    let _ = DEVICE.set(device.clone());
    let _ = FUNCTIONS.set(functions);
    let _ = PROXIES.set(Proxies { _device: proxy_device, queue: proxy_queue });
    tracing::info!(
        "ProxyFG: Streamline's proxy device and queue are made; Reflex{}, frame generation through its swap chain",
        if REFLEX_MODE.load(Relaxed) == 2 { " with boost" } else { "" }
    );
    Some(native)
}

/// For the swap chain: Streamline's proxy of `factory` and the proxy queue to make it on; None to make it as before.
pub(super) fn swap_chain_factory(factory: &IDXGIFactory2) -> Option<(IDXGIFactory2, ID3D12CommandQueue)> {
    if MISSING.get().is_some() {
        return None;
    }
    let sl = SL.get()?;
    FUNCTIONS.get()?;
    let proxies = PROXIES.get()?;
    let mut raw = factory.as_raw();
    // SAFETY: as for the device: a new proxy with its own reference.
    let code = unsafe { (sl.upgrade)(&mut raw) };
    if code != abi::RESULT_OK || raw.is_null() || raw == factory.as_raw() {
        let why = format!("the DXGI factory was not upgraded: {} ({code})", abi::result_name(code));
        swap_chain_failed(why);
        return None;
    }
    // SAFETY: the proxy's reference, now ours.
    Some((unsafe { IDXGIFactory2::from_raw(raw) }, proxies.queue.clone()))
}

fn swap_chain_failed(why: String) {
    tracing::warn!("ProxyFG: {why}; its frame generation is off for this run");
    let _ = MISSING.set(why);
}

/// The window's swap chain was made through the factory proxy (or not).
pub(super) fn swap_chain_made(proxied: bool, error: Option<&windows::core::Error>) {
    SWAP_CHAIN_PROXIED.store(proxied, Relaxed);
    if proxied {
        tracing::info!("ProxyFG: the swap chain is Streamline's proxy; its frame generation can run on the host's presents");
    } else {
        let why = format!(
            "the swap chain could not be made through Streamline's proxy ({})",
            error.map(|e| e.to_string()).unwrap_or_else(|| "the factory was not upgraded".into())
        );
        swap_chain_failed(why);
    }
}

/// Streamline's frame generation has its functions, and the swap chain its proxy.
pub(super) fn ready() -> bool {
    FUNCTIONS.get().is_some() && SWAP_CHAIN_PROXIED.load(Relaxed)
}

pub(super) fn reflex_ready() -> bool {
    FUNCTIONS.get().is_some()
}

fn token(n: u64) -> Option<*mut abi::FrameToken> {
    let sl = SL.get()?;
    let mut token = std::ptr::null_mut();
    let index = (n as u32).max(1);
    // SAFETY: the library's function, with places that live for the call.
    let code = unsafe { (sl.token)(&mut token, &index) };
    (code == abi::RESULT_OK && !token.is_null()).then_some(token)
}

/// Reflex's sleep for frame `n`.
pub(super) fn reflex_sleep(n: u64) {
    let Some(functions) = FUNCTIONS.get() else { return };
    let Some(token) = token(n) else { return };
    // SAFETY: an open frame token of ours.
    unsafe { (functions.reflex_sleep)(token) };
}

/// A Reflex marker for frame `n` at `place`.
pub(super) fn reflex_marker(n: u64, place: u32) {
    let Some(functions) = FUNCTIONS.get() else { return };
    let Some(token) = token(n) else { return };
    // SAFETY: an open frame token of ours.
    unsafe { (functions.pcl_set_marker)(place, token) };
}

fn make_resource(device: &ID3D12Device, desc: &D3D12_RESOURCE_DESC) -> Result<ID3D12Resource, String> {
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let copy = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Alignment: 0,
        Width: desc.Width,
        Height: desc.Height,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: desc.Format,
        SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: D3D12_RESOURCE_FLAG_NONE,
    };
    let mut out: Option<ID3D12Resource> = None;
    // SAFETY: a plain default-heap texture of the given description.
    unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &copy, D3D12_RESOURCE_STATE_COMMON, None, &mut out) }
        .map_err(|e| format!("a copy texture: {e}"))?;
    out.ok_or_else(|| "no memory for a copy texture".into())
}

fn make_ring(device: &ID3D12Device, depth: &D3D12_RESOURCE_DESC, motion: &D3D12_RESOURCE_DESC) -> Result<Ring, String> {
    let mut pairs = Vec::with_capacity(COPIES);
    for _ in 0..COPIES {
        pairs.push(CopyPair {
            depth: make_resource(device, depth)?,
            vectors: make_resource(device, motion)?,
            state: D3D12_RESOURCE_STATE_COMMON,
        });
    }
    Ok(Ring {
        key: (depth.Width, depth.Height, depth.Format.0 as u32, motion.Width, motion.Height, motion.Format.0 as u32),
        pairs,
        next: 0,
    })
}

fn transition(resource: &ID3D12Resource, before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                // SAFETY: a borrowed pointer, which the barrier never gives back.
                pResource: unsafe { std::mem::transmute_copy(resource) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }
}

fn location(r: &ID3D12Resource) -> D3D12_TEXTURE_COPY_LOCATION {
    D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: a borrowed pointer, which the copy description never gives back; the resource lives through the list's run.
        pResource: unsafe { std::mem::transmute_copy(r) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
    }
}

/// Copies the frame's depth and motion vectors into our own textures in `list`, for the present of the drawn frame.
pub(super) fn describe(list: &ID3D12GraphicsCommandList7, depth: &ID3D12Resource, motion: &ID3D12Resource, scene: &Scene) {
    if !ready() {
        return;
    }
    let Some(device) = DEVICE.get() else { return };
    let n = super::drawn();
    if n == 0 {
        return;
    }
    // SAFETY: descriptions of live textures.
    let (depth_desc, motion_desc) = unsafe { (depth.GetDesc(), motion.GetDesc()) };
    if depth_desc.Width == 0 || depth_desc.Height == 0 || motion_desc.Width == 0 || motion_desc.Height == 0 {
        return;
    }
    let key = (depth_desc.Width, depth_desc.Height, depth_desc.Format.0 as u32, motion_desc.Width, motion_desc.Height, motion_desc.Format.0 as u32);
    let mut ring_guard = RING.lock().unwrap_or_else(PoisonError::into_inner);
    if ring_guard.as_ref().is_none_or(|ring| ring.key != key || ring.pairs.len() != COPIES) {
        match make_ring(device, &depth_desc, &motion_desc) {
            Ok(ring) => {
                let old = ring_guard.replace(ring);
                if let Some(old) = old {
                    *OLD_RING.lock().unwrap_or_else(PoisonError::into_inner) = Some(old);
                }
            }
            Err(why) => {
                once_warn("no copies", || format!("no copies of depth and motion vectors: {why}; frame generation is off"));
                return;
            }
        }
    }
    let Some(ring) = ring_guard.as_mut() else { return };
    let idx = ring.next % ring.pairs.len();
    ring.next = (idx + 1) % ring.pairs.len();
    let pair = &mut ring.pairs[idx];
    let before = pair.state;
    let barriers = [
        transition(depth, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_SOURCE),
        transition(motion, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_SOURCE),
        transition(&pair.depth, before, D3D12_RESOURCE_STATE_COPY_DEST),
        transition(&pair.vectors, before, D3D12_RESOURCE_STATE_COPY_DEST),
    ];
    // SAFETY: an open list, and resources that live until it has run.
    unsafe {
        list.ResourceBarrier(&barriers);
        let (to, from) = (location(&pair.depth), location(depth));
        list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
        let (to, from) = (location(&pair.vectors), location(motion));
        list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
        list.ResourceBarrier(&[
            transition(depth, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON),
            transition(motion, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON),
            transition(&pair.depth, D3D12_RESOURCE_STATE_COPY_DEST, INPUT_STATE),
            transition(&pair.vectors, D3D12_RESOURCE_STATE_COPY_DEST, INPUT_STATE),
        ]);
    }
    pair.state = INPUT_STATE;
    let placed = Placed {
        depth: pair.depth.clone(),
        vectors: pair.vectors.clone(),
        render: scene.drawn,
        vectors_size: [motion_desc.Width as u32, motion_desc.Height as u32],
        vectors_scale: scene.motion_scale,
        jitter: scene.jitter,
        reset: scene.reset,
        planes: scene.planes,
        fov: scene.angle,
        depth_inverted: scene.depth_inverted,
        vectors_jittered: scene.motion_jittered,
    };
    {
        let mut scenes = SCENES.lock().unwrap_or_else(PoisonError::into_inner);
        scenes.insert(n, placed);
        while scenes.len() > 16 {
            scenes.pop_first();
        }
    }
    drop(ring_guard);
    super::numbers::described(n);
}

const IDENTITY: abi::Float4x4 = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]];

fn projection(near: f32, far: f32, fov_y: f32, aspect: f32, inverted: bool) -> abi::Float4x4 {
    if far.is_nan() || !(near > 0.0 && near.is_finite() && fov_y > 0.0 && fov_y < std::f32::consts::PI && aspect > 0.0) {
        return IDENTITY;
    }
    let y = 1.0 / (fov_y * 0.5).tan();
    let x = y / aspect;
    let infinite = !far.is_finite() || far > 1e30 || far <= near;
    let (a, b) = match (infinite, inverted) {
        (false, false) => (far / (far - near), -near * far / (far - near)),
        (false, true) => (near / (near - far), far * near / (far - near)),
        (true, false) => (1.0, -near),
        (true, true) => (0.0, near),
    };
    [[x, 0.0, 0.0, 0.0], [0.0, y, 0.0, 0.0], [0.0, 0.0, a, 1.0], [0.0, 0.0, b, 0.0]]
}

fn unprojection(m: &abi::Float4x4) -> abi::Float4x4 {
    let (x, y, a, b) = (m[0][0], m[1][1], m[2][2], m[3][2]);
    if x == 0.0 || y == 0.0 || b == 0.0 {
        return IDENTITY;
    }
    [[1.0 / x, 0.0, 0.0, 0.0], [0.0, 1.0 / y, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0 / b], [0.0, 0.0, 1.0, -a / b]]
}

fn fit(jitter: [f32; 2], vectors_scale: [f32; 2], planes: [f32; 2], sizes: [[u32; 2]; 2], copies: [(u64, u32); 2]) -> bool {
    let finite = jitter.iter().chain(&vectors_scale).all(|v| v.is_finite());
    let planes = !planes.iter().any(|p| p.is_nan()) && planes[0].min(planes[1]).is_finite();
    let sizes = sizes
        .into_iter()
        .zip(copies)
        .all(|(size, (width, height))| !size.contains(&0) && u64::from(size[0]) <= width && size[1] <= height);
    finite && planes && sizes
}

fn constants(f: &Placed) -> abi::Constants {
    let scale = |i: usize| {
        let s = if f.vectors_scale[i] == 0.0 { f.vectors_size[i] as f32 } else { f.vectors_scale[i] };
        s / f.vectors_size[i].max(1) as f32
    };
    let (near, far) = (f.planes[0].min(f.planes[1]), f.planes[0].max(f.planes[1]));
    let aspect = f.render[0].max(1) as f32 / f.render[1].max(1) as f32;
    let to_clip = projection(near, far, f.fov, aspect, f.depth_inverted);
    abi::Constants {
        base: abi::BaseStructure::new(abi::CONSTANTS, 2),
        camera_view_to_clip: to_clip,
        clip_to_camera_view: unprojection(&to_clip),
        clip_to_lens_clip: IDENTITY,
        clip_to_prev_clip: IDENTITY,
        prev_clip_to_clip: IDENTITY,
        jitter_offset: f.jitter,
        mvec_scale: [scale(0), scale(1)],
        camera_pinhole_offset: [0.0, 0.0],
        camera_pos: [0.0, 0.0, 0.0],
        camera_up: [0.0, 1.0, 0.0],
        camera_right: [1.0, 0.0, 0.0],
        camera_fwd: [0.0, 0.0, 1.0],
        camera_near: near,
        camera_far: far,
        camera_fov: f.fov,
        camera_aspect_ratio: aspect,
        motion_vectors_invalid_value: 0.0,
        depth_inverted: abi::boolean(f.depth_inverted),
        camera_motion_included: abi::TRUE,
        motion_vectors_3d: abi::FALSE,
        reset: abi::boolean(f.reset),
        orthographic_projection: abi::FALSE,
        motion_vectors_dilated: abi::FALSE,
        motion_vectors_jittered: abi::boolean(f.vectors_jittered),
        min_relative_linear_depth_object_separation: 40.0,
    }
}

unsafe extern "C" fn present_error(error: *const i32) {
    // SAFETY: the error for the call.
    let code = unsafe { error.as_ref() }.copied().unwrap_or(0);
    once_warn("present failed", || format!("a present failed ({:#x})", code as u32));
}

/// Before the host presents frame `number` of `size` through Streamline's proxy swap chain: tags the frame's copies, gives its
/// constants, and switches frame generation on or off for `count` frames between the engine's (0 off). True if frames are generated.
pub(super) fn present(number: u64, described: bool, size: [u32; 2], buffers: u32, count: u32) -> bool {
    if !ready() {
        return false;
    }
    let (Some(sl), Some(functions)) = (SL.get(), FUNCTIONS.get()) else { return false };
    let scene = {
        let mut scenes = SCENES.lock().unwrap_or_else(PoisonError::into_inner);
        let scene = if described { scenes.remove(&number) } else { None };
        scenes.retain(|&at, _| at >= number);
        scene
    };
    if described && scene.is_none() {
        once_warn("no scene", || "a frame came to its present without copies; it is presented as it is".into());
    }
    let Some(token) = token(number) else {
        once_warn("no token", || "Streamline gave no frame token; frames are presented as they are".into());
        return false;
    };
    let mut given = given();
    let frame = scene.filter(|f| {
        let copies = [&f.depth, &f.vectors].map(|t| {
            // SAFETY: the description of a live texture.
            let desc = unsafe { t.GetDesc() };
            (desc.Width, desc.Height)
        });
        let ok = fit(f.jitter, f.vectors_scale, f.planes, [f.render, f.vectors_size], copies);
        if !ok {
            once_warn("unfit", || format!("a frame is not fit for Streamline: render {:?}, motion {:?}, copies {copies:?}, jitter {:?}, scale {:?}, planes {:?}; it is presented as it is", f.render, f.vectors_size, f.jitter, f.vectors_scale, f.planes));
        }
        ok
    });
    if let Some(f) = &frame {
        let sizes = [f.render, f.vectors_size, size];
        let mut constants = constants(f);
        {
            let mut last = SIZES.lock().unwrap_or_else(PoisonError::into_inner);
            if last.as_ref() != Some(&sizes) {
                constants.reset = abi::TRUE;
                *last = Some(sizes);
            }
        }
        let mut depth = abi::Resource::texture(f.depth.as_raw(), INPUT_STATE.0 as u32);
        let mut motion = abi::Resource::texture(f.vectors.as_raw(), INPUT_STATE.0 as u32);
        let depth_extent = abi::Extent::sized(f.render);
        let vector_extent = abi::Extent::sized(f.vectors_size);
        let tags = [
            abi::ResourceTag::new(&mut depth, abi::BUFFER_DEPTH, abi::VALID_UNTIL_PRESENT, depth_extent),
            abi::ResourceTag::new(&mut motion, abi::BUFFER_MOTION_VECTORS, abi::VALID_UNTIL_PRESENT, vector_extent),
            // No colour without the interface: an empty tag (the proxy swap chain's back buffer is the colour).
            abi::ResourceTag::new(std::ptr::null_mut(), abi::BUFFER_HUDLESS_COLOR, abi::VALID_UNTIL_PRESENT, abi::Extent::sized(size)),
        ];
        // SAFETY: the library's functions, with structures and resources that live for the calls and until the present.
        let set = unsafe { (sl.constants)(&constants, token, &VIEW) };
        let tagged = unsafe { (sl.tag)(token, &VIEW, tags.as_ptr(), tags.len() as u32, std::ptr::null_mut()) };
        if set != abi::RESULT_OK || tagged != abi::RESULT_OK {
            once_warn("tag failed", || format!("its camera or textures were not taken ({} {} / {} {})", set, abi::result_name(set), tagged, abi::result_name(tagged)));
        }
    } else if given.on {
        // The previous frame's tags no longer hold what they did.
        let empty = [
            abi::ResourceTag::new(std::ptr::null_mut(), abi::BUFFER_DEPTH, abi::VALID_UNTIL_PRESENT, abi::Extent::sized(size)),
            abi::ResourceTag::new(std::ptr::null_mut(), abi::BUFFER_MOTION_VECTORS, abi::VALID_UNTIL_PRESENT, abi::Extent::sized(size)),
            abi::ResourceTag::new(std::ptr::null_mut(), abi::BUFFER_HUDLESS_COLOR, abi::VALID_UNTIL_PRESENT, abi::Extent::sized(size)),
        ];
        // SAFETY: the library's function, with structures that live for the call.
        unsafe { (sl.tag)(token, &VIEW, empty.as_ptr(), empty.len() as u32, std::ptr::null_mut()) };
    }
    let on = frame.is_some() && count > 0;
    let wanted = count.max(1);
    let resized = on && SIZES.lock().unwrap_or_else(PoisonError::into_inner).is_none();
    if on != given.on || (on && (given.count != wanted || resized)) {
        let mut options = abi::DlssgOptions::new(if on { abi::DLSSG_ON } else { abi::DLSSG_OFF });
        options.num_frames_to_generate = wanted;
        options.flags = abi::DLSSG_RETAIN_RESOURCES_WHEN_OFF;
        options.num_back_buffers = buffers;
        (options.color_width, options.color_height) = (size[0], size[1]);
        options.on_error_callback = Some(present_error);
        if on {
            let mut state = abi::DlssgState::default();
            // SAFETY: a structure to fill, with the options it reads.
            let code = unsafe { (functions.dlssg_get_state)(&VIEW, &mut state, &options) };
            let most = if code == abi::RESULT_OK { state.num_frames_to_generate_max.max(1) } else { 1 };
            MOST.store(most, Relaxed);
            options.num_frames_to_generate = wanted.min(most);
        }
        // SAFETY: filled options for the viewport, on the presenting thread.
        let code = unsafe { (functions.dlssg_set_options)(&VIEW, &options) };
        tracing::info!(
            on,
            generated_each = if on { options.num_frames_to_generate } else { 0 },
            code,
            result = abi::result_name(code),
            "ProxyFG: Streamline frame generation switched"
        );
        if code == abi::RESULT_OK || code == abi::RESULT_WARN_OUT_OF_VRAM {
            given.on = on;
            given.count = wanted;
            if !on {
                SHOWN.store(0, Relaxed);
            }
        }
    }
    if given.on {
        PRESENTS_ON.fetch_add(1, Relaxed);
    }
    given.on
}

/// After the host's present through Streamline's proxy swap chain: what the driver showed for it, and a change of its status.
pub(super) fn presented() {
    if !ready() || !given().on {
        return;
    }
    let Some(functions) = FUNCTIONS.get() else { return };
    let mut state = abi::DlssgState::default();
    // SAFETY: a structure to fill, no options.
    let code = unsafe { (functions.dlssg_get_state)(&VIEW, &mut state, std::ptr::null()) };
    if code != abi::RESULT_OK {
        return;
    }
    SHOWN.store(state.num_frames_actually_presented, Relaxed);
    if state.num_frames_to_generate_max > 0 {
        MOST.store(state.num_frames_to_generate_max, Relaxed);
    }
    let before = STATUS.swap(state.status, Relaxed);
    if state.status != before {
        tracing::warn!(
            status = format_args!("{:#x}", state.status),
            "ProxyFG: frame generation status changed (0 fine, 1 picture too small, 2 Reflex not seen, 4 HDR format, 8 constants not valid, 16 back buffer index not asked)"
        );
    }
}

/// The window's buffers are about to be made again: frame generation is off until the next present that tags a frame.
pub(super) fn resizing() {
    *SIZES.lock().unwrap_or_else(PoisonError::into_inner) = None;
    if !ready() {
        return;
    }
    let Some(functions) = FUNCTIONS.get() else { return };
    let mut given = given();
    if given.on {
        let options = abi::DlssgOptions::new(abi::DLSSG_OFF);
        // SAFETY: filled options.
        unsafe { (functions.dlssg_set_options)(&VIEW, &options) };
        given.on = false;
        given.count = 0;
        SHOWN.store(0, Relaxed);
    }
}

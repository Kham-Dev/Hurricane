//! AMD FSR 3.1 / FSR 4 Frame Generation + high-resolution paced HUDless presenter
//! for Hurricane Native DX12.
//!
//! Runs on AMD (FSR 4 FG on RX 9000 / RDNA 4, FSR 3.1 FG on RDNA 2/3), Intel, and NVIDIA
//! GPUs via `bin\fsr\amd_fidelityfx_loader_dx12.dll` + `amd_fidelityfx_framegeneration_dx12.dll`.
//!
//! Uses `FFX_FRAMEGENERATION_FLAG_NO_SWAPCHAIN_CONTEXT_NOTIFY` so Hurricane keeps full control
//! of its 3-buffer `IDXGISwapChain3`, compositing crisp non-interpolated HUD + F9/F10 Studio
//! overlays cleanly over both the interpolated frame and the real frame, with a lightweight
//! high-resolution timer thread pacing the real frame at `T + period / 2` without stalling the
//! engine thread.
use std::ffi::c_void;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Condvar, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use larp_game::settings::Target;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::{DXGI_PRESENT, IDXGISwapChain3};
use windows::core::Interface;

use crate::dlss::ffx_runtime::{self as rt, Header, OverrideVersion, Resource};
use crate::render::bright;
use crate::streamline::Camera;

const MOTION_VECTORS_AT_OUTPUT: u32 = 1 << 1;
const MOTION_VECTORS_JITTERED: u32 = 1 << 2;
const DEPTH_INVERTED: u32 = 1 << 3;
const HIGH_DYNAMIC_RANGE: u32 = 1 << 5;
const NO_SWAP_CHAIN: u32 = 1 << 3;

const HEADERS_VERSION: u32 = (4 << 22) | 2;
const TRANSFER_SRGB: u32 = 0;
const TRANSFER_PQ: u32 = 1;
const TRANSFER_SCRGB: u32 = 2;

#[repr(C)]
struct CreateDesc {
    header: Header,
    flags: u32,
    display: [u32; 2],
    max_render: [u32; 2],
    format: u32,
}

#[repr(C)]
struct CreateVersion {
    header: Header,
    version: u32,
}

#[repr(C)]
struct Configure {
    header: Header,
    swap_chain: *mut c_void,
    present_callback: *const c_void,
    present_callback_context: *mut c_void,
    generation_callback: *const c_void,
    generation_callback_context: *mut c_void,
    enabled: bool,
    allow_async: bool,
    hudless: Resource,
    flags: u32,
    only_generated: bool,
    rect: [i32; 4],
    frame: u64,
}

#[repr(C)]
struct DistortedBetween {
    header: Header,
    field: Resource,
}

#[repr(C)]
struct PrepareV2 {
    header: Header,
    frame: u64,
    flags: u32,
    list: *mut c_void,
    render: [u32; 2],
    jitter: [f32; 2],
    vectors_scale: [f32; 2],
    frame_ms: f32,
    reset: bool,
    near: f32,
    far: f32,
    fov: f32,
    meters: f32,
    depth: Resource,
    vectors: Resource,
    position: [f32; 3],
    up: [f32; 3],
    right: [f32; 3],
    forward: [f32; 3],
}

#[repr(C)]
struct Generate {
    header: Header,
    list: *mut c_void,
    picture: Resource,
    outputs: [Resource; 4],
    count: u32,
    reset: bool,
    transfer: u32,
    luminance: [f32; 2],
    rect: [i32; 4],
    frame: u64,
}

const _: () = {
    assert!(size_of::<CreateDesc>() == 40);
    assert!(size_of::<Configure>() == 144);
    assert!(size_of::<DistortedBetween>() == 64);
    assert!(size_of::<PrepareV2>() == 232);
    assert!(size_of::<Generate>() == 312);
};

/// Frame metadata captured during the upscaler pass.
#[derive(Clone, Copy)]
pub(crate) struct SceneInfo {
    pub render: [u32; 2],
    pub jitter: [f32; 2],
    pub motion_scale: [f32; 2],
    pub planes: [f32; 2],
    pub fov: f32,
    pub frame_ms: f32,
    pub depth_inverted: bool,
    pub motion_jittered: bool,
    pub full_size_motion: bool,
    pub reset: bool,
    pub camera: Option<Camera>,
}

struct Captured {
    depth: ID3D12Resource,
    motion: ID3D12Resource,
    depth_key: (u64, u32, i32, u32),
    motion_key: (u64, u32, i32, u32),
    scene: Option<SceneInfo>,
}

struct FsrContext {
    handle: rt::Context,
    size: [u32; 2],
    format: DXGI_FORMAT,
    flags: u32,
    next_frame: u64,
    provider: String,
    interp_out: ID3D12Resource,
    ours: crate::render::between_passes::Ours,
    car: Option<crate::render::between_car::Car>,
}

// SAFETY: accessed only under `GEN` mutex on the screen present thread.
unsafe impl Send for FsrContext {}

impl Drop for FsrContext {
    fn drop(&mut self) {
        if let Some(api) = rt::api()
            && !self.handle.is_null()
        {
            // SAFETY: destroyed after GPU completion (`air.settle` on resize/drop).
            let _ = unsafe { (api.destroy)(&mut self.handle, std::ptr::null()) };
            self.handle = std::ptr::null_mut();
        }
    }
}

struct Runtime {
    device: ID3D12Device,
    offered: Vec<(u64, String)>,
}

static RUNTIME: OnceLock<Runtime> = OnceLock::new();
static EXPLICIT_FSR: OnceLock<bool> = OnceLock::new();
static SELECTED: AtomicBool = AtomicBool::new(false);
static WANTED: AtomicU32 = AtomicU32::new(0);
static ACTIVE_RATIO_X100: AtomicU32 = AtomicU32::new(0);
static ACTIVE_LABEL: Mutex<Option<String>> = Mutex::new(None);
static CAPTURED: Mutex<Option<Captured>> = Mutex::new(None);
static GEN: Mutex<Option<FsrContext>> = Mutex::new(None);

/// Whether the user explicitly asked for FSR Frame Generation (`frame_generator = fsr`).
/// Latched at startup so changing `frame_generator` in F10 takes effect cleanly on next start
/// without killing active DLSS Frame Generation mid-session.
pub(crate) fn explicitly_requested() -> bool {
    *EXPLICIT_FSR.get_or_init(|| {
        crate::settings::wanted(Target::FrameGenerator).is_some_and(|v| (v - 2.0).abs() < 0.5)
    })
}

/// Starts the AMD FidelityFX Frame Generation runtime when Streamline DLSS-G is not taking
/// over the swap chain (all AMD/Intel GPUs, or any GPU with `frame_generator = fsr`).
pub(crate) fn start(device: &ID3D12Device, program_dir: &Path) {
    if larp_core::optiscaler::holds_fg() {
        WANTED.store(0, Relaxed);
        tracing::info!("FSR FG: held off because OptiScaler generates frames itself (LARP_FG_WITH_OPTISCALER=1 to override)");
        return;
    }
    let want_between = crate::settings::wanted(Target::FrameGeneration)
        .map_or(0, |v| v.round().clamp(0.0, 5.0) as u32);
    WANTED.store(want_between, Relaxed);

    let explicit_fsr = explicitly_requested();
    let sl_available = crate::streamline::there();
    if sl_available && !explicit_fsr {
        return;
    }
    let _ = rt::load(program_dir);
    let offered = rt::versions(device, rt::CREATE_FRAMEGENERATION);
    if offered.is_empty() {
        if explicit_fsr || want_between > 0 {
            tracing::warn!("FSR FG: FidelityFX runtime offers no frame generation provider on this GPU");
        }
        return;
    }
    let names: Vec<String> = offered.iter().map(|(_, n)| n.clone()).collect();
    let _ = RUNTIME.set(Runtime { device: device.clone(), offered });
    SELECTED.store(true, Relaxed);
    tracing::info!(
        versions = ?names,
        wanted_x = if want_between > 0 { 2 } else { 0 },
        "FSR FG: AMD FidelityFX Frame Generation runtime ready"
    );
}

/// Updates desired frame-generation state live from F10 without restarting.
pub(crate) fn set_frame_generation(between: u32) {
    let effective = if larp_core::optiscaler::holds_fg() { 0 } else { between };
    WANTED.store(effective, Relaxed);
    if effective == 0 {
        ACTIVE_RATIO_X100.store(0, Relaxed);
    }
}

/// True when FSR FG is the active frame-generation backend and the user wants FG on (`>= 2x`).
pub(crate) fn active_now() -> bool {
    !larp_core::optiscaler::holds_fg() && SELECTED.load(Relaxed) && WANTED.load(Relaxed) > 0 && RUNTIME.get().is_some()
}

/// Live multiplier and active versioned backend label for the Hurricane F9 performance HUD.
pub(crate) fn active_fg_ratio() -> Option<(f32, String)> {
    let raw = ACTIVE_RATIO_X100.load(Relaxed);
    if raw <= 100 {
        return None;
    }
    let label = ACTIVE_LABEL
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
        .unwrap_or_else(|| "FSR FG".to_owned());
    Some((raw as f32 / 100.0, label))
}

fn copy_key(tex: &ID3D12Resource) -> (u64, u32, i32, u32) {
    // SAFETY: live D3D12 texture.
    let d = unsafe { tex.GetDesc() };
    let flags = d.Flags.0 as u32 & D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL.0 as u32;
    (d.Width, d.Height, d.Format.0, flags)
}

fn make_staging_copy(device: &ID3D12Device, src: &ID3D12Resource) -> Result<ID3D12Resource, String> {
    // SAFETY: plain texture clone matching format, dimensions, and depth-stencil flag.
    let src_desc = unsafe { src.GetDesc() };
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let flags = src_desc.Flags & D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL;
    let desc = D3D12_RESOURCE_DESC1 {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: src_desc.Width,
        Height: src_desc.Height,
        DepthOrArraySize: src_desc.DepthOrArraySize,
        MipLevels: src_desc.MipLevels,
        Format: src_desc.Format,
        SampleDesc: src_desc.SampleDesc,
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: flags,
        ..Default::default()
    };
    let dev10: ID3D12Device10 = device.cast().map_err(|e| format!("ID3D12Device10: {e}"))?;
    let mut out: Option<ID3D12Resource> = None;
    unsafe {
        dev10.CreateCommittedResource3(
            &heap,
            D3D12_HEAP_FLAG_NONE,
            &desc,
            D3D12_BARRIER_LAYOUT_COMMON,
            None,
            None,
            None,
            &mut out,
        )
    }
    .map_err(|e| format!("FSR FG staging texture: {e}"))?;
    out.ok_or_else(|| "FSR FG staging texture null".into())
}

fn make_interp_output(device: &ID3D12Device, size: [u32; 2], format: DXGI_FORMAT) -> Result<ID3D12Resource, String> {
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC1 {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(size[0]),
        Height: size[1],
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let dev10: ID3D12Device10 = device.cast().map_err(|e| format!("ID3D12Device10: {e}"))?;
    let mut out: Option<ID3D12Resource> = None;
    // SAFETY: plain UAV 2D texture in COMMON layout.
    unsafe {
        dev10.CreateCommittedResource3(
            &heap,
            D3D12_HEAP_FLAG_NONE,
            &desc,
            D3D12_BARRIER_LAYOUT_COMMON,
            None,
            None,
            None,
            &mut out,
        )
    }
    .map_err(|e| format!("FSR FG output texture: {e}"))?;
    out.ok_or_else(|| "FSR FG output texture null".into())
}

fn tex_barrier(
    tex: &ID3D12Resource,
    before: (D3D12_BARRIER_SYNC, D3D12_BARRIER_ACCESS, D3D12_BARRIER_LAYOUT),
    after: (D3D12_BARRIER_SYNC, D3D12_BARRIER_ACCESS, D3D12_BARRIER_LAYOUT),
) -> D3D12_TEXTURE_BARRIER {
    D3D12_TEXTURE_BARRIER {
        SyncBefore: before.0,
        SyncAfter: after.0,
        AccessBefore: before.1,
        AccessAfter: after.1,
        LayoutBefore: before.2,
        LayoutAfter: after.2,
        // SAFETY: borrowed pointer valid for the command list recording.
        pResource: unsafe { std::mem::transmute_copy(tex) },
        Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() },
        Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
    }
}

/// Copies the frame's depth and motion vectors on the upscaler's `aside` list so FSR FG has
/// stable snapshots when `screen::show()` runs. Both inputs start and end in `COMMON`.
pub(crate) fn capture_inputs(
    list: &ID3D12GraphicsCommandList7,
    depth: &ID3D12Resource,
    motion: &ID3D12Resource,
    scene: SceneInfo,
) {
    if !active_now() {
        return;
    }
    let Some(rt_state) = RUNTIME.get() else { return };
    let dk = copy_key(depth);
    let mk = copy_key(motion);
    let mut guard = CAPTURED.lock().unwrap_or_else(PoisonError::into_inner);
    let need_alloc = guard.as_ref().is_none_or(|c| c.depth_key != dk || c.motion_key != mk);
    if need_alloc {
        let Ok(dc) = make_staging_copy(&rt_state.device, depth) else { return };
        let Ok(mc) = make_staging_copy(&rt_state.device, motion) else { return };
        *guard = Some(Captured {
            depth: dc,
            motion: mc,
            depth_key: dk,
            motion_key: mk,
            scene: None,
        });
    }
    let Some(cap) = guard.as_mut() else { return };
    let common = (D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_LAYOUT_COMMON);
    let src_copy = (D3D12_BARRIER_SYNC_COPY, D3D12_BARRIER_ACCESS_COPY_SOURCE, D3D12_BARRIER_LAYOUT_COPY_SOURCE);
    let dst_copy = (D3D12_BARRIER_SYNC_COPY, D3D12_BARRIER_ACCESS_COPY_DEST, D3D12_BARRIER_LAYOUT_COPY_DEST);
    let pre = [
        tex_barrier(depth, common, src_copy),
        tex_barrier(motion, common, src_copy),
        tex_barrier(&cap.depth, common, dst_copy),
        tex_barrier(&cap.motion, common, dst_copy),
    ];
    let post = [
        tex_barrier(depth, src_copy, common),
        tex_barrier(motion, src_copy, common),
        tex_barrier(&cap.depth, dst_copy, common),
        tex_barrier(&cap.motion, dst_copy, common),
    ];
    let g_pre = [D3D12_BARRIER_GROUP {
        Type: D3D12_BARRIER_TYPE_TEXTURE,
        NumBarriers: pre.len() as u32,
        Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: pre.as_ptr() },
    }];
    let g_post = [D3D12_BARRIER_GROUP {
        Type: D3D12_BARRIER_TYPE_TEXTURE,
        NumBarriers: post.len() as u32,
        Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: post.as_ptr() },
    }];
    // SAFETY: open command list; textures in COMMON before and restored to COMMON after.
    unsafe {
        list.Barrier(&g_pre);
        list.CopyResource(&cap.depth, depth);
        list.CopyResource(&cap.motion, motion);
        list.Barrier(&g_post);
    }
    cap.scene = Some(scene);
}

fn context_flags(scene: &SceneInfo, format: DXGI_FORMAT, is_hdr: bool) -> u32 {
    let mut f = 0u32;
    if scene.depth_inverted {
        f |= DEPTH_INVERTED;
    }
    if scene.motion_jittered {
        f |= MOTION_VECTORS_JITTERED;
    }
    if scene.full_size_motion {
        f |= MOTION_VECTORS_AT_OUTPUT;
    }
    if format == DXGI_FORMAT_R16G16B16A16_FLOAT || (format == DXGI_FORMAT_R10G10B10A2_UNORM && is_hdr) {
        f |= HIGH_DYNAMIC_RANGE;
    }
    f
}

fn transfer_and_luminance(format: DXGI_FORMAT, is_hdr: bool) -> (u32, [f32; 2]) {
    if format == DXGI_FORMAT_R10G10B10A2_UNORM && is_hdr {
        (TRANSFER_PQ, [0.0, 10000.0])
    } else if format == DXGI_FORMAT_R16G16B16A16_FLOAT {
        (TRANSFER_SCRGB, [0.0, 80.0])
    } else {
        (TRANSFER_SRGB, [0.0, 0.0])
    }
}

fn create_context(
    device: &ID3D12Device,
    offered: &[(u64, String)],
    size: [u32; 2],
    format: DXGI_FORMAT,
    flags: u32,
) -> Result<FsrContext, String> {
    let api = rt::api().ok_or("FidelityFX runtime not loaded")?;
    if rt::device_removed(device) {
        return Err("D3D12 device removed".into());
    }
    let fmt = rt::surface_format(format);
    if fmt == 0 || size.contains(&0) {
        return Err(format!("FSR FG unsupported surface format {} or size {:?}", format.0, size));
    }
    let pinned_id = std::env::var("LARP_FSR_FG_VERSION")
        .ok()
        .filter(|v| !v.trim().is_empty() && !v.trim().eq_ignore_ascii_case("default"))
        .and_then(|asked| offered.iter().find(|(_, n)| n.contains(asked.trim())).map(|(id, _)| *id));

    let wanted = crate::render::between_passes::wanted();
    let try_make = |with_version: bool| -> (u32, rt::Context, crate::render::between_passes::Ours) {
        let mut backend = rt::backend(device);
        let mut ov = OverrideVersion {
            header: Header { kind: rt::OVERRIDE_VERSION, next: &mut backend.header },
            id: pinned_id.unwrap_or(0),
        };
        let next = if pinned_id.is_some() { &mut ov.header } else { &mut backend.header };
        let mut ver = CreateVersion {
            header: Header { kind: rt::CREATE_FRAMEGENERATION_VERSION, next },
            version: HEADERS_VERSION,
        };
        let mut desc = CreateDesc {
            header: Header {
                kind: rt::CREATE_FRAMEGENERATION,
                next: if with_version { &mut ver.header } else { next },
            },
            flags,
            display: size,
            max_render: size,
            format: fmt,
        };
        let mut handle: rt::Context = std::ptr::null_mut();
        // SAFETY: descriptor chain alive for call duration; vtable hook is scoped to `create`.
        let (code, ours) = crate::render::between_passes::making(device, flags & DEPTH_INVERTED != 0, wanted, || unsafe {
            (api.create)(&mut handle, &mut desc.header, std::ptr::null())
        });
        if code != rt::OK && !handle.is_null() && !rt::device_removed(device) {
            // SAFETY: clean up partial handle returned alongside error while device is still live.
            unsafe { (api.destroy)(&mut handle, std::ptr::null()) };
            handle = std::ptr::null_mut();
        }
        (code, handle, ours)
    };

    let (mut code, mut handle, mut ours) = try_make(true);
    if (code != rt::OK || handle.is_null()) && !rt::device_removed(device) {
        tracing::warn!(code, "FSR FG: create with version header refused; retrying without version header");
        (code, handle, ours) = try_make(false);
    }
    if code != rt::OK || handle.is_null() {
        return Err(format!("FSR FG ffxCreateContext failed ({code})"));
    }
    let provider = rt::provider(&mut handle).unwrap_or_else(|| "3.1".into());
    *ACTIVE_LABEL.lock().unwrap_or_else(PoisonError::into_inner) = Some(format!("FSR {provider} FG"));
    let interp_out = make_interp_output(device, size, format)?;
    let car = if ours.car() {
        crate::render::between_car::Car::new(device)
            .inspect_err(|why| tracing::warn!("FSR FG: car-ghosting mask init failed: {why}"))
            .ok()
    } else {
        None
    };
    tracing::info!(
        version = %provider,
        size = ?size,
        format = format.0,
        flags = format_args!("{flags:#x}"),
        car_fix = car.is_some(),
        edge_fix = wanted.edge && ours.mixed,
        "FSR FG: frame generation context active (2x)"
    );
    Ok(FsrContext {
        handle,
        size,
        format,
        flags,
        next_frame: 0,
        provider,
        interp_out,
        ours,
        car,
    })
}

/// Records FSR 3.1 / FSR 4 frame interpolation on `list` from `hudless` (in `COMMON`),
/// returning the interpolated scene texture (also in `COMMON`) ready for HUD compositing.
pub(crate) fn generate(
    list: &ID3D12GraphicsCommandList7,
    swap_chain: *mut c_void,
    hudless: &ID3D12Resource,
    size: [u32; 2],
    format: DXGI_FORMAT,
) -> Result<Option<ID3D12Resource>, String> {
    if !active_now() {
        ACTIVE_RATIO_X100.store(0, Relaxed);
        return Ok(None);
    }
    let Some(rt_state) = RUNTIME.get() else { return Ok(None) };
    let Some(api) = rt::api() else { return Ok(None) };
    if rt::device_removed(&rt_state.device) {
        return Ok(None);
    }
    let (depth_tex, motion_tex, scene) = {
        let mut cap_guard = CAPTURED.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(cap) = cap_guard.as_mut() else {
            return Ok(None);
        };
        let Some(scene) = cap.scene.take() else {
            return Ok(None);
        };
        (cap.depth.clone(), cap.motion.clone(), scene)
    };

    if scene.render.contains(&0) || scene.render[0] > size[0] || scene.render[1] > size[1] {
        return Ok(None);
    }

    let is_hdr = bright::range().is_some();
    let flags = context_flags(&scene, format, is_hdr);
    let mut gen_guard = GEN.lock().unwrap_or_else(PoisonError::into_inner);
    let matches = gen_guard
        .as_ref()
        .is_some_and(|c| c.size == size && c.format == format && c.flags == flags);
    if !matches {
        *gen_guard = None;
        *gen_guard = Some(create_context(&rt_state.device, &rt_state.offered, size, format, flags)?);
    }
    let ctx = gen_guard.as_mut().expect("context created above");
    let frame_id = ctx.next_frame;
    ctx.next_frame = ctx.next_frame.wrapping_add(1);
    let rect = [0, 0, size[0] as i32, size[1] as i32];

    // FidelityFX FG and `between_car` both emit legacy `ResourceBarrier` calls internally.
    // Resources cross from `screen::show` (Enhanced Barriers) in `COMMON`, transition here via
    // legacy `ResourceBarrier`, and return to `COMMON` before `screen::show` resumes.
    let legacy = |tex: &ID3D12Resource, before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES| {
        D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    // SAFETY: borrowed pointer alive for the command list recording.
                    pResource: unsafe { std::mem::transmute_copy(tex) },
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: before,
                    StateAfter: after,
                }),
            },
        }
    };
    let srv = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
    let uav = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
    let common = D3D12_RESOURCE_STATE_COMMON;
    let pre = [
        legacy(&depth_tex, common, srv),
        legacy(&motion_tex, common, srv),
        legacy(hudless, common, srv),
        legacy(&ctx.interp_out, common, uav),
    ];
    let post = [
        legacy(&depth_tex, srv, common),
        legacy(&motion_tex, srv, common),
        legacy(hudless, srv, common),
        legacy(&ctx.interp_out, uav, common),
    ];
    // SAFETY: open command list; resources enter and leave this section in COMMON state.
    unsafe { list.ResourceBarrier(&pre) };

    let motion_scale = scene.motion_scale.map(|v| if v == 0.0 { 1.0 } else { v });
    let car_field = if ctx.ours.car() {
        ctx.car
            .as_mut()
            .map(|c| {
                // SAFETY: `list` is open; `depth_tex` and `motion_tex` are in NON_PIXEL_SHADER_RESOURCE.
                unsafe {
                    c.find(
                        &rt_state.device,
                        list,
                        &crate::render::between_car::Of {
                            depth: &depth_tex,
                            motion: &motion_tex,
                            render: scene.render,
                            motion_scale,
                            flags,
                            angle: scene.fov,
                            reset: scene.reset || frame_id == 0,
                        },
                    )
                }
            })
            .transpose()
            .unwrap_or_else(|why| {
                static SAID: std::sync::Once = std::sync::Once::new();
                SAID.call_once(|| tracing::warn!("FSR FG: car-ghosting mask skipped: {why}"));
                None
            })
    } else {
        None
    };

    // Register (or clear) the car-mask distortion resource on every frame when patched passes are active.
    let mut distort = ctx.ours.car().then(|| DistortedBetween {
        header: Header::new(rt::CONFIGURE_FRAMEGENERATION_DISTORTION),
        field: car_field.as_ref().map_or(Resource::NONE, |f| rt::resource(f, rt::STATE_COMPUTE_READ)),
    });
    let configure = Configure {
        header: Header {
            kind: rt::CONFIGURE_FRAMEGENERATION,
            next: distort.as_mut().map_or(std::ptr::null_mut(), |d| &raw mut d.header),
        },
        swap_chain,
        present_callback: std::ptr::null(),
        present_callback_context: std::ptr::null_mut(),
        generation_callback: std::ptr::null(),
        generation_callback_context: std::ptr::null_mut(),
        enabled: true,
        allow_async: false,
        hudless: Resource::NONE,
        flags: NO_SWAP_CHAIN,
        only_generated: false,
        rect,
        frame: frame_id,
    };
    let [right, up, forward, position] = scene
        .camera
        .map_or([[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, -1.0], [0.0, 0.0, 0.0]], |c| c.axes());
    let prepare = PrepareV2 {
        header: Header::new(rt::DISPATCH_FRAMEGENERATION_PREPARE_V2),
        frame: frame_id,
        flags: NO_SWAP_CHAIN,
        list: list.as_raw(),
        render: scene.render,
        jitter: scene.jitter,
        vectors_scale: motion_scale,
        frame_ms: scene.frame_ms,
        reset: scene.reset || frame_id == 0,
        near: scene.planes[0],
        far: scene.planes[1],
        fov: scene.fov,
        meters: 0.0,
        depth: rt::resource(&depth_tex, rt::STATE_COMPUTE_READ),
        vectors: rt::resource(&motion_tex, rt::STATE_COMPUTE_READ),
        position,
        up,
        right,
        forward,
    };
    let mut outputs = [Resource::NONE; 4];
    outputs[0] = rt::resource(&ctx.interp_out, rt::STATE_UNORDERED_ACCESS);
    let (transfer, luminance) = transfer_and_luminance(format, is_hdr);
    let generate_desc = Generate {
        header: Header::new(rt::DISPATCH_FRAMEGENERATION),
        list: list.as_raw(),
        picture: rt::resource(hudless, rt::STATE_COMPUTE_READ),
        outputs,
        count: 1,
        reset: scene.reset || frame_id == 0,
        transfer,
        luminance,
        rect,
        frame: frame_id,
    };

    if rt::device_removed(&rt_state.device) {
        let mut all_post = Vec::with_capacity(5);
        all_post.extend_from_slice(&post);
        if let Some(ref field) = car_field {
            all_post.push(legacy(field, srv, common));
        }
        // SAFETY: open command list; restores all resources to COMMON before early return.
        unsafe { list.ResourceBarrier(&all_post) };
        ACTIVE_RATIO_X100.store(0, Relaxed);
        return Ok(None);
    }

    // SAFETY: strict FSR 4 call order (Configure -> PrepareV2 -> Generate) under `GEN` mutex.
    let res = unsafe {
        let mut r = (api.configure)(&mut ctx.handle, &configure.header);
        if r == rt::OK && !rt::device_removed(&rt_state.device) {
            r = (api.dispatch)(&mut ctx.handle, &prepare.header);
        }
        if r == rt::OK && !rt::device_removed(&rt_state.device) {
            r = (api.dispatch)(&mut ctx.handle, &generate_desc.header);
        }
        let mut all_post = Vec::with_capacity(5);
        all_post.extend_from_slice(&post);
        if let Some(ref field) = car_field {
            all_post.push(legacy(field, srv, common));
        }
        list.ResourceBarrier(&all_post);
        r
    };
    if res != rt::OK {
        ACTIVE_RATIO_X100.store(0, Relaxed);
        return Err(format!("FSR FG dispatch returned FidelityFX {res}"));
    }

    ACTIVE_RATIO_X100.store(200, Relaxed);
    static FRAMES: AtomicU64 = AtomicU64::new(0);
    let n = FRAMES.fetch_add(1, Relaxed) + 1;
    if n == 1 || n == 120 || n.is_multiple_of(600) {
        tracing::info!(
            version = %ctx.provider,
            frames = n,
            "FSR FG: {} pictures shown for {} real frames (2.00 for each)",
            n * 2,
            n
        );
    }
    Ok(Some(ctx.interp_out.clone()))
}

/// Drops cached FSR FG context and staging resources (call after GPU settle on resize/shutdown).
pub(crate) fn reset_resources() {
    flush_pacer();
    *GEN.lock().unwrap_or_else(PoisonError::into_inner) = None;
    *CAPTURED.lock().unwrap_or_else(PoisonError::into_inner) = None;
    ACTIVE_RATIO_X100.store(0, Relaxed);
}

// ---------------------------------------------------------------------------
// High-resolution non-blocking real-frame pacer
// ---------------------------------------------------------------------------

struct PendingPresent {
    swap: IDXGISwapChain3,
    interval: u32,
    flags: DXGI_PRESENT,
    at: Instant,
}

// SAFETY: `IDXGISwapChain3::Present` is serialized by `PACER` (the screen thread waits via
// `wait_pacer()` before touching the swap chain again).
unsafe impl Send for PendingPresent {}

struct PacerState {
    pending: Option<PendingPresent>,
    last_frame_at: Option<Instant>,
    ema_period_us: f64,
    last_err: Option<String>,
}

struct Pacer {
    state: Mutex<PacerState>,
    wake: Condvar,
    done: Condvar,
}

static PACER: OnceLock<Pacer> = OnceLock::new();

fn pacer() -> &'static Pacer {
    PACER.get_or_init(|| {
        let p = Pacer {
            state: Mutex::new(PacerState {
                pending: None,
                last_frame_at: None,
                ema_period_us: 16_667.0,
                last_err: None,
            }),
            wake: Condvar::new(),
            done: Condvar::new(),
        };
        let _ = std::thread::Builder::new().name("fsr-fg-pace".into()).spawn(pacer_loop);
        p
    })
}

fn sleep_until_precise(target: Instant) {
    let now = Instant::now();
    if now >= target {
        return;
    }
    let spin = Duration::from_micros(600);
    let remaining = target - now;
    if remaining > spin {
        let sleep_dur = remaining - spin;
        // SAFETY: Win32 high-resolution waitable timer with automatic cleanup.
        unsafe {
            use windows_sys::Win32::Foundation::CloseHandle;
            use windows_sys::Win32::System::Threading::{
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, SetWaitableTimerEx,
                WaitForSingleObject,
            };
            let timer = CreateWaitableTimerExW(
                std::ptr::null(),
                std::ptr::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                0x001F_0003, // TIMER_ALL_ACCESS
            );
            if !timer.is_null() {
                let due: i64 = -((sleep_dur.as_nanos() / 100).max(1) as i64);
                if SetWaitableTimerEx(timer, &due, 0, None, std::ptr::null(), std::ptr::null(), 0) != 0 {
                    WaitForSingleObject(timer, 100);
                }
                CloseHandle(timer);
            } else {
                std::thread::sleep(sleep_dur);
            }
        }
    }
    while Instant::now() < target {
        std::hint::spin_loop();
    }
}

fn pacer_loop() {
    let p = pacer();
    loop {
        let job = {
            let mut s = p.state.lock().unwrap_or_else(PoisonError::into_inner);
            while s.pending.is_none() {
                s = p.wake.wait(s).unwrap_or_else(PoisonError::into_inner);
            }
            // Peek & take outside lock only AFTER waiting? No: take target time, sleep without lock, then present.
            s.pending.as_ref().map(|j| j.at).expect("checked")
        };
        sleep_until_precise(job);
        let mut s = p.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(pending) = s.pending.take() {
            // SAFETY: serialized access to swap chain; `wait_pacer()` waits on `done`.
            let res = unsafe { pending.swap.Present(pending.interval, pending.flags) };
            if res.is_err() {
                s.last_err = Some(format!("FSR FG real-frame Present failed: {res:?}"));
            }
            p.done.notify_all();
        }
    }
}

/// Waits for any in-flight paced real-frame `Present` to finish before the screen thread
/// queries `GetCurrentBackBufferIndex()` or resizes the swap chain.
pub(crate) fn wait_pacer() -> Result<(), String> {
    let Some(p) = PACER.get() else { return Ok(()) };
    let mut s = p.state.lock().unwrap_or_else(PoisonError::into_inner);
    while s.pending.is_some() {
        s = p.done.wait(s).unwrap_or_else(PoisonError::into_inner);
    }
    if let Some(err) = s.last_err.take() {
        return Err(err);
    }
    Ok(())
}

/// Immediately executes or waits out any pending paced `Present` (for resize / shutdown).
pub(crate) fn flush_pacer() {
    let _ = wait_pacer();
}

/// Schedules the real frame's `Present` at `now + ema_period / 2` on the pacer thread so the
/// engine returns immediately while maintaining even 2× frame spacing.
pub(crate) fn schedule_real_present(swap: IDXGISwapChain3, interval: u32, flags: DXGI_PRESENT) {
    let p = pacer();
    let now = Instant::now();
    let mut s = p.state.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(prev) = s.last_frame_at {
        let dt_us = now.saturating_duration_since(prev).as_micros() as f64;
        if (2_000.0..=150_000.0).contains(&dt_us) {
            s.ema_period_us = s.ema_period_us * 0.8 + dt_us * 0.2;
        }
    }
    s.last_frame_at = Some(now);
    let half = Duration::from_micros((s.ema_period_us * 0.5).clamp(1_000.0, 40_000.0) as u64);
    s.pending = Some(PendingPresent {
        swap,
        interval,
        flags,
        at: now + half,
    });
    p.wake.notify_one();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fsrfg_generates_interpolated_frame_live_on_d3d12_device() {
        let Some(folder) = std::env::var_os("HURRICANE_FSR_TEST") else { return };
        let Some(gpu) = crate::render::testgpu::Gpu::get() else { return };
        let _ = rt::load(Path::new(&folder)).expect("rt::load");
        let offered = rt::versions(&gpu.device, rt::CREATE_FRAMEGENERATION);
        assert!(!offered.is_empty(), "FidelityFX offers no FG versions");
        let _ = RUNTIME.set(Runtime { device: gpu.device.clone(), offered });
        SELECTED.store(true, Relaxed);
        WANTED.store(1, Relaxed);

        let tex = |w, h, fmt, flags| -> ID3D12Resource {
            let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
            let desc = D3D12_RESOURCE_DESC1 {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: w,
                Height: h,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: fmt,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Flags: flags,
                ..Default::default()
            };
            let mut r: Option<ID3D12Resource> = None;
            let dev10: ID3D12Device10 = gpu.device.cast().unwrap();
            unsafe {
                dev10.CreateCommittedResource3(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_BARRIER_LAYOUT_COMMON,
                    None,
                    None,
                    None,
                    &mut r,
                )
            }
            .expect("texture");
            r.unwrap()
        };
        let depth_stencil = tex(640, 360, DXGI_FORMAT_R32G8X24_TYPELESS, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL);
        let depth_only = tex(640, 360, DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_NONE);
        let motion = tex(640, 360, DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE);
        let hudless = tex(960, 540, DXGI_FORMAT_R8G8B8A8_UNORM, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET);
        let scene = SceneInfo {
            render: [640, 360],
            jitter: [0.0, 0.0],
            motion_scale: [640.0, 360.0],
            planes: [7000.0, 0.15],
            fov: 1.0,
            frame_ms: 16.6,
            depth_inverted: true,
            motion_jittered: false,
            full_size_motion: false,
            reset: true,
            camera: None,
        };
        for frame in 0..3 {
            let mut produced = None;
            gpu.run(|list| {
                capture_inputs(list, &depth_stencil, &motion, SceneInfo { reset: frame == 0, ..scene });
                produced = generate(list, std::ptr::null_mut(), &hudless, [960, 540], DXGI_FORMAT_R8G8B8A8_UNORM)
                    .expect("fsrfg::generate with depth+stencil");
            });
            assert!(produced.is_some(), "frame {frame} should produce interpolated texture");
        }
        {
            let guard = GEN.lock().unwrap_or_else(PoisonError::into_inner);
            let ctx = guard.as_ref().expect("context active");
            assert!(ctx.ours.car() && ctx.car.is_some(), "car-ghosting fix should engage on FidelityFX 4.0.2.4555");
        }
        for frame in 0..2 {
            let mut produced = None;
            gpu.run(|list| {
                capture_inputs(list, &depth_only, &motion, SceneInfo { reset: frame == 0, ..scene });
                produced = generate(list, std::ptr::null_mut(), &hudless, [960, 540], DXGI_FORMAT_R8G8B8A8_UNORM)
                    .expect("fsrfg::generate without stencil");
            });
            assert!(produced.is_some(), "fallback frame {frame} should produce interpolated texture");
        }
        reset_resources();
        let complaints = gpu.complaints();
        assert!(complaints.is_empty(), "D3D12 debug complaints: {complaints:?}");
    }
}

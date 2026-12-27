//! Intel XeSS Super Resolution backend for Hurricane Native DX12.
//!
//! Runs on Intel Arc (XMX), AMD, and NVIDIA (DP4a SM6.4) GPUs via `bin\xess\libxess.dll`.
use std::ffi::{CStr, c_char, c_void};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

use super::ffx::Create;

type Handle = *mut c_void;

const SUCCESS: i32 = 0;

const HIGH_RES_MV: u32 = 1 << 0;
const INVERTED_DEPTH: u32 = 1 << 1;
const EXPOSURE_SCALE_TEXTURE: u32 = 1 << 2;
const LDR_INPUT_COLOR: u32 = 1 << 6;
const JITTERED_MV: u32 = 1 << 7;
const ENABLE_AUTOEXPOSURE: u32 = 1 << 8;

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Version {
    major: u16,
    minor: u16,
    patch: u16,
    reserved: u16,
}

#[repr(C)]
struct InitParams {
    output: [u32; 2],
    quality: i32,
    flags: u32,
    creation_node_mask: u32,
    visible_node_mask: u32,
    temp_buffer_heap: *mut c_void,
    buffer_heap_offset: u64,
    temp_texture_heap: *mut c_void,
    texture_heap_offset: u64,
    pipeline_library: *mut c_void,
}

#[repr(C)]
struct ExecuteParams {
    color: *mut c_void,
    velocity: *mut c_void,
    depth: *mut c_void,
    exposure_scale: *mut c_void,
    responsive_mask: *mut c_void,
    output: *mut c_void,
    jitter: [f32; 2],
    exposure: f32,
    reset_history: u32,
    input: [u32; 2],
    color_base: [u32; 2],
    velocity_base: [u32; 2],
    depth_base: [u32; 2],
    responsive_mask_base: [u32; 2],
    reserved0: [u32; 2],
    output_base: [u32; 2],
    descriptor_heap: *mut c_void,
    descriptor_heap_offset: u32,
}

const _: () = {
    assert!(size_of::<InitParams>() == 64);
    assert!(std::mem::offset_of!(InitParams, temp_buffer_heap) == 24);
    assert!(std::mem::offset_of!(ExecuteParams, jitter) == 48);
    assert!(std::mem::offset_of!(ExecuteParams, input) == 64);
    assert!(std::mem::offset_of!(ExecuteParams, descriptor_heap) == 120);
    assert!(size_of::<ExecuteParams>() == 136);
};

type GetVersion = unsafe extern "C" fn(*mut Version) -> i32;
type CreateContext = unsafe extern "C" fn(*mut c_void, *mut Handle) -> i32;
type BuildPipelines = unsafe extern "C" fn(Handle, *mut c_void, bool, u32) -> i32;
type Init = unsafe extern "C" fn(Handle, *const InitParams) -> i32;
type Execute = unsafe extern "C" fn(Handle, *mut c_void, *const ExecuteParams) -> i32;
type DestroyContext = unsafe extern "C" fn(Handle) -> i32;
type SetPair = unsafe extern "C" fn(Handle, f32, f32) -> i32;
type SetOne = unsafe extern "C" fn(Handle, f32) -> i32;
type LogCallback = unsafe extern "C" fn(*const c_char, i32);
type SetLogging = unsafe extern "C" fn(Handle, i32, Option<LogCallback>) -> i32;

struct Api {
    create: CreateContext,
    build: BuildPipelines,
    init: Init,
    execute: Execute,
    destroy: DestroyContext,
    velocity_scale: SetPair,
    exposure_multiplier: SetOne,
    logging: SetLogging,
    version: String,
}

static API: OnceLock<Result<Api, String>> = OnceLock::new();

unsafe extern "C" fn xess_log(message: *const c_char, level: i32) {
    if message.is_null() {
        return;
    }
    // SAFETY: NUL-terminated ASCII/UTF-8 log message valid for callback.
    let text = unsafe { CStr::from_ptr(message) }.to_string_lossy();
    if level >= 3 {
        tracing::error!("XeSS: {text}");
    } else {
        tracing::warn!("XeSS: {text}");
    }
}

fn wide(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide().chain([0]).collect()
}

fn export(module: usize, name: &CStr) -> Result<usize, String> {
    use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
    // SAFETY: live HMODULE and NUL-terminated symbol name.
    unsafe { GetProcAddress(module as _, name.as_ptr().cast()) }
        .map(|f| f as usize)
        .ok_or_else(|| format!("libxess.dll has no {}", name.to_string_lossy()))
}

fn library_path(program_dir: &Path) -> Result<PathBuf, String> {
    const DLL: &str = "libxess.dll";
    if let Ok(dir) = std::env::var("LARP_XESS_PATH")
        && !dir.trim().is_empty()
    {
        let p = PathBuf::from(dir.trim()).join(DLL);
        if p.is_file() {
            return Ok(p);
        }
        return Err(format!("no {DLL} in LARP_XESS_PATH ({})", p.display()));
    }
    let candidates = [program_dir.join("xess").join(DLL), program_dir.join(DLL)];
    candidates
        .into_iter()
        .find(|p| p.is_file())
        .ok_or_else(|| format!("no {DLL} in {}\\xess", program_dir.display()))
}

fn load_api(program_dir: &Path) -> Result<&'static Api, String> {
    API.get_or_init(|| {
        use windows_sys::Win32::System::LibraryLoader::{LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW};
        let path = library_path(program_dir)?;
        let w = wide(&path);
        // SAFETY: NUL-terminated DLL path.
        let module = unsafe { LoadLibraryExW(w.as_ptr(), std::ptr::null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH) };
        if module.is_null() {
            return Err(format!("could not load {}: {}", path.display(), std::io::Error::last_os_error()));
        }
        let m = module as usize;
        // SAFETY: exports match `xess.h` / `xess_d3d12.h`.
        let get_version: GetVersion = unsafe { std::mem::transmute(export(m, c"xessGetVersion")?) };
        let mut v = Version::default();
        let version = if unsafe { get_version(&mut v) } == SUCCESS {
            format!("{}.{}.{}", v.major, v.minor, v.patch)
        } else {
            "?".into()
        };
        let api = unsafe {
            Api {
                create: std::mem::transmute::<usize, CreateContext>(export(m, c"xessD3D12CreateContext")?),
                build: std::mem::transmute::<usize, BuildPipelines>(export(m, c"xessD3D12BuildPipelines")?),
                init: std::mem::transmute::<usize, Init>(export(m, c"xessD3D12Init")?),
                execute: std::mem::transmute::<usize, Execute>(export(m, c"xessD3D12Execute")?),
                destroy: std::mem::transmute::<usize, DestroyContext>(export(m, c"xessDestroyContext")?),
                velocity_scale: std::mem::transmute::<usize, SetPair>(export(m, c"xessSetVelocityScale")?),
                exposure_multiplier: std::mem::transmute::<usize, SetOne>(export(m, c"xessSetExposureMultiplier")?),
                logging: std::mem::transmute::<usize, SetLogging>(export(m, c"xessSetLoggingCallback")?),
                version,
            }
        };
        Ok(api)
    })
    .as_ref()
    .map_err(Clone::clone)
}

fn preset_for_ratio(ratio: f32) -> (i32, &'static str) {
    match ratio {
        r if r <= 1.01 => (106, "Native AA"),
        r if r <= 1.51 => (104, "Ultra Quality"),
        r if r <= 1.71 => (103, "Quality"),
        r if r <= 2.01 => (102, "Balanced"),
        r if r <= 2.31 => (101, "Performance"),
        _ => (100, "Ultra Performance"),
    }
}

fn init_flags(create: &Create, has_exposure: bool) -> u32 {
    let mut flags = 0;
    if !create.hdr {
        flags |= LDR_INPUT_COLOR;
    }
    if create.full_size_motion {
        flags |= HIGH_RES_MV;
    }
    if create.jittered_motion {
        flags |= JITTERED_MV;
    }
    if create.depth_inverted {
        flags |= INVERTED_DEPTH;
    }
    if has_exposure && !create.auto_exposure {
        flags |= EXPOSURE_SCALE_TEXTURE;
    } else {
        flags |= ENABLE_AUTOEXPOSURE;
    }
    flags
}

/// Loaded Intel XeSS runtime.
pub(crate) struct Xess {
    device: ID3D12Device,
    api: &'static Api,
}

impl Xess {
    pub(crate) fn start(device: &ID3D12Device, program_dir: &Path) -> Result<Xess, String> {
        let api = load_api(program_dir)?;
        let mut probe: Handle = std::ptr::null_mut();
        // SAFETY: probe context creation on live D3D12 device.
        let res = unsafe { (api.create)(device.as_raw(), &mut probe) };
        if res < SUCCESS || probe.is_null() {
            return Err(format!("XeSS {} refused this GPU (code {res})", api.version));
        }
        // SAFETY: destroy temporary probe context immediately.
        unsafe { (api.destroy)(probe) };
        tracing::info!(version = %api.version, "XeSS: Super Resolution runtime ready");
        Ok(Xess { device: device.clone(), api })
    }

    pub(crate) fn feature(
        &self,
        create: &Create,
        render: [u32; 2],
        output: [u32; 2],
        has_exposure: bool,
    ) -> Result<XessFeature, String> {
        let mut handle: Handle = std::ptr::null_mut();
        // SAFETY: live device + valid out pointer.
        let res = unsafe { (self.api.create)(self.device.as_raw(), &mut handle) };
        if res < SUCCESS || handle.is_null() {
            return Err(format!("xessD3D12CreateContext failed ({res})"));
        }
        // SAFETY: register static logging callback.
        unsafe { (self.api.logging)(handle, 2, Some(xess_log)) };

        let ratio = (output[0] as f32 / render[0].max(1) as f32).max(output[1] as f32 / render[1].max(1) as f32);
        let (quality, preset_name) = preset_for_ratio(ratio);
        let flags = init_flags(create, has_exposure);
        // SAFETY: build pipelines and initialize context before first execute.
        let _ = unsafe { (self.api.build)(handle, std::ptr::null_mut(), true, flags) };
        let params = InitParams {
            output,
            quality,
            flags,
            creation_node_mask: 1,
            visible_node_mask: 1,
            temp_buffer_heap: std::ptr::null_mut(),
            buffer_heap_offset: 0,
            temp_texture_heap: std::ptr::null_mut(),
            texture_heap_offset: 0,
            pipeline_library: std::ptr::null_mut(),
        };
        let init_res = unsafe { (self.api.init)(handle, &params) };
        if init_res < SUCCESS {
            unsafe { (self.api.destroy)(handle) };
            return Err(format!("xessD3D12Init failed ({init_res})"));
        }
        static HEARTBEAT: AtomicBool = AtomicBool::new(false);
        if !HEARTBEAT.swap(true, Relaxed) {
            tracing::info!(
                version = %self.api.version,
                preset = preset_name,
                render = ?render,
                output = ?output,
                "XeSS: Super Resolution context active"
            );
        }
        Ok(XessFeature {
            handle,
            api: self.api,
            render,
            output,
            has_exposure: flags & EXPOSURE_SCALE_TEXTURE != 0,
            velocity_scale: [0.0, 0.0],
            exposure_mult: 0.0,
        })
    }
}

pub(crate) struct XessFeature {
    handle: Handle,
    api: &'static Api,
    pub(crate) render: [u32; 2],
    pub(crate) output: [u32; 2],
    has_exposure: bool,
    velocity_scale: [f32; 2],
    exposure_mult: f32,
}

// SAFETY: accessed exclusively under the upscaler context mutex.
unsafe impl Send for XessFeature {}
unsafe impl Sync for XessFeature {}

impl Drop for XessFeature {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: retired after GPU completion via `leave()`.
            unsafe { (self.api.destroy)(self.handle) };
            self.handle = std::ptr::null_mut();
        }
    }
}

pub(crate) struct XessPicture<'a> {
    pub colour: &'a ID3D12Resource,
    pub depth: &'a ID3D12Resource,
    pub motion: &'a ID3D12Resource,
    pub exposure: Option<&'a ID3D12Resource>,
    pub output: &'a ID3D12Resource,
    pub jitter: [f32; 2],
    pub motion_scale: [f32; 2],
    pub render: [u32; 2],
    pub pre_exposure: f32,
    pub reset: bool,
}

fn texture_barrier(
    texture: &ID3D12Resource,
    layout: D3D12_BARRIER_LAYOUT,
    access: D3D12_BARRIER_ACCESS,
    to_away: bool,
) -> D3D12_TEXTURE_BARRIER {
    let home = (D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_LAYOUT_COMMON);
    let away = (D3D12_BARRIER_SYNC_COMPUTE_SHADING, access, layout);
    let (before, after) = if to_away { (home, away) } else { (away, home) };
    D3D12_TEXTURE_BARRIER {
        SyncBefore: before.0,
        SyncAfter: after.0,
        AccessBefore: before.1,
        AccessAfter: after.1,
        LayoutBefore: before.2,
        LayoutAfter: after.2,
        // SAFETY: borrowed pointer valid for the command list recording.
        pResource: unsafe { std::mem::transmute_copy(texture) },
        Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() },
        Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
    }
}

fn emit_barriers(list: &ID3D12GraphicsCommandList7, p: &XessPicture<'_>, to_away: bool) {
    let mut b = Vec::with_capacity(5);
    for tex in [Some(p.colour), Some(p.depth), Some(p.motion), p.exposure].into_iter().flatten() {
        b.push(texture_barrier(
            tex,
            D3D12_BARRIER_LAYOUT_SHADER_RESOURCE,
            D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
            to_away,
        ));
    }
    b.push(texture_barrier(
        p.output,
        D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS,
        D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
        to_away,
    ));
    let group = D3D12_BARRIER_GROUP {
        Type: D3D12_BARRIER_TYPE_TEXTURE,
        NumBarriers: b.len() as u32,
        Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: b.as_ptr() },
    };
    // SAFETY: valid open command list and non-empty enhanced barrier group.
    unsafe { list.Barrier(&[group]) };
}

impl XessFeature {
    /// Records one XeSS execution. All textures start and end in `COMMON`.
    pub(crate) fn evaluate(&mut self, list: &ID3D12GraphicsCommandList7, p: &XessPicture<'_>) -> Result<(), String> {
        let scale = [
            if p.motion_scale[0] == 0.0 { 1.0 } else { p.motion_scale[0] },
            if p.motion_scale[1] == 0.0 { 1.0 } else { p.motion_scale[1] },
        ];
        if self.velocity_scale != scale {
            // SAFETY: initialized XeSS context.
            let res = unsafe { (self.api.velocity_scale)(self.handle, scale[0], scale[1]) };
            if res < SUCCESS {
                return Err(format!("xessSetVelocityScale failed ({res})"));
            }
            self.velocity_scale = scale;
        }
        let mult = if p.pre_exposure.is_finite() && p.pre_exposure > 0.0 { 1.0 / p.pre_exposure } else { 1.0 };
        if self.exposure_mult != mult {
            // SAFETY: initialized XeSS context.
            let res = unsafe { (self.api.exposure_multiplier)(self.handle, mult) };
            if res < SUCCESS {
                return Err(format!("xessSetExposureMultiplier failed ({res})"));
            }
            self.exposure_mult = mult;
        }
        let exp_ptr = if self.has_exposure {
            p.exposure.map_or(std::ptr::null_mut(), Interface::as_raw)
        } else {
            std::ptr::null_mut()
        };
        let params = ExecuteParams {
            color: p.colour.as_raw(),
            velocity: p.motion.as_raw(),
            depth: p.depth.as_raw(),
            exposure_scale: exp_ptr,
            responsive_mask: std::ptr::null_mut(),
            output: p.output.as_raw(),
            jitter: p.jitter,
            exposure: 1.0,
            reset_history: u32::from(p.reset),
            input: p.render,
            color_base: [0, 0],
            velocity_base: [0, 0],
            depth_base: [0, 0],
            responsive_mask_base: [0, 0],
            reserved0: [0, 0],
            output_base: [0, 0],
            descriptor_heap: std::ptr::null_mut(),
            descriptor_heap_offset: 0,
        };
        emit_barriers(list, p, true);
        // SAFETY: open command list, initialized context, resources in SRV/UAV layouts.
        let code = unsafe { (self.api.execute)(self.handle, list.as_raw(), &params) };
        emit_barriers(list, p, false);
        if code < SUCCESS {
            return Err(format!("xessD3D12Execute failed ({code})"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Dxgi::Common::*;

    #[test]
    fn xess_quality_presets_match_scale_ratios() {
        assert_eq!(preset_for_ratio(1.0).0, 106);
        assert_eq!(preset_for_ratio(1.3).0, 104);
        assert_eq!(preset_for_ratio(1.5).0, 104);
        assert_eq!(preset_for_ratio(1.6).0, 103);
        assert_eq!(preset_for_ratio(1.8).0, 102);
        assert_eq!(preset_for_ratio(2.0).0, 102);
        assert_eq!(preset_for_ratio(3.0).0, 100);
    }

    #[test]
    fn xess_upscales_live_on_d3d12_device() {
        let Some(folder) = std::env::var_os("HURRICANE_XESS_TEST") else { return };
        let Some(gpu) = crate::render::testgpu::Gpu::get() else { return };
        let xess = Xess::start(&gpu.device, Path::new(&folder)).expect("Xess::start");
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
        let colour = tex(640, 360, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_NONE);
        let depth = tex(640, 360, DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_NONE);
        let motion = tex(640, 360, DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE);
        let output = tex(960, 540, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        let create = Create {
            raw_flags: (1 << 0) | (1 << 3) | (1 << 5),
            hdr: true,
            full_size_motion: false,
            jittered_motion: false,
            depth_inverted: true,
            auto_exposure: true,
            most_render: [640, 360],
            most_output: [960, 540],
        };
        let mut feat = xess.feature(&create, [640, 360], [960, 540], false).expect("Xess::feature");
        gpu.run(|list| {
            let pic = XessPicture {
                colour: &colour,
                depth: &depth,
                motion: &motion,
                exposure: None,
                output: &output,
                jitter: [0.0, 0.0],
                motion_scale: [640.0, 360.0],
                render: [640, 360],
                pre_exposure: 1.0,
                reset: true,
            };
            feat.evaluate(list, &pic).expect("XessFeature::evaluate");
        });
        drop(feat);
        let complaints = gpu.complaints();
        assert!(complaints.is_empty(), "D3D12 debug complaints: {complaints:?}");
    }
}

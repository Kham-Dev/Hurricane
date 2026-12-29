//! NVIDIA's NGX, which has DLSS.
//!
//! Its core comes with the driver and is called by function pointers: nothing of NVIDIA's is part of this program. The model (`nvngx_dlss.dll`) lies in a
//! folder beside the program. What the core is told goes through a map of names and values, a C++ object whose table of functions has one of two
//! orders; which, is tried at the start ([`probe`]).
//!
//! From Hurricane Classic (`larp-gpu`'s `dlss.rs`, GPL-3.0-or-later; Hurricane Classic and those it credits), without ray reconstruction and other upscalers.
use std::ffi::{CStr, c_void};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

use super::ffx::Create;

pub(crate) const MODEL: &str = "nvngx_dlss.dll";

/// DLSS CNN fast default preset "E" (`NVSDK_NGX_DLSS_Hint_Render_Preset_E`).
pub(crate) const PRESET_E: u32 = 5;
/// DLSS Transformer preset "K" (`NVSDK_NGX_DLSS_Hint_Render_Preset_K`).
pub(crate) const PRESET_K: u32 = 11;
/// DLSS Transformer presets "L" (Ultra Performance) and "M" (Performance).
pub(crate) const PRESET_L: u32 = 12;
pub(crate) const PRESET_M: u32 = 13;
/// DLSS Ray Reconstruction default Transformer preset "E" (`NVSDK_NGX_RayReconstruction_Hint_Render_Preset_E`).
pub(crate) const RR_PRESET_E: u32 = 5;

const VERSION: u32 = 0x15;
const SUPER_SAMPLING: i32 = 1;
const RAY_RECONSTRUCTION: i32 = 13;

const IS_HDR: i32 = 1 << 0;
const MOTION_LOW_RES: i32 = 1 << 1;
const MOTION_JITTERED: i32 = 1 << 2;
const INVERTED_DEPTH: i32 = 1 << 3;
const EXPOSES_ITSELF: i32 = 1 << 6;

fn succeeded(result: u32) -> bool {
    result & 0xFFF0_0000 != 0xBAD0_0000
}

/// A result as a message shows it, with the name `nvsdk_ngx_defs.h` has for it.
fn said(result: u32) -> String {
    const NAMES: [&str; 19] = [
        "Fail",
        "FeatureNotSupported",
        "PlatformError",
        "FeatureAlreadyExists",
        "FeatureNotFound",
        "InvalidParameter",
        "ScratchBufferTooSmall",
        "NotInitialized",
        "UnsupportedInputFormat",
        "RWFlagMissing",
        "MissingInput",
        "UnableToInitializeFeature",
        "OutOfDate",
        "OutOfGPUMemory",
        "UnsupportedFormat",
        "UnableToWriteToAppDataPath",
        "UnsupportedParameter",
        "Denied",
        "NotImplemented",
    ];
    match NAMES.get((result ^ 0xBAD0_0000) as usize) {
        Some(name) => format!("{name}, {result:#x}"),
        None => format!("{result:#x}"),
    }
}

#[repr(C)]
struct Params {
    table: *const usize,
}

type Init = unsafe extern "C" fn(*const u8, i32, *const u8, *const u16, *mut c_void, u32, *const Info) -> u32;
type Get = unsafe extern "C" fn(*mut *mut Params) -> u32;
type Destroy = unsafe extern "C" fn(*mut Params) -> u32;
type Make = unsafe extern "C" fn(*mut c_void, i32, *mut Params, *mut *mut c_void) -> u32;
type Evaluate = unsafe extern "C" fn(*mut c_void, *const c_void, *const Params, *const c_void) -> u32;
type Release = unsafe extern "C" fn(*mut c_void) -> u32;

/// `NVSDK_NGX_FeatureCommonInfo`.
#[repr(C)]
struct Info {
    folders: *const *const u16,
    count: u32,
    internal: *mut c_void,
    log: *const c_void,
    level: u32,
    others_off: bool,
}

/// Where the functions for each kind of value are in a map's table.
#[derive(Clone, Copy, Debug)]
struct Layout {
    set_pointer: usize,
    set_u32: usize,
    set_i32: usize,
    set_f32: usize,
    set_resource: usize,
    get_u32: usize,
    get_i32: usize,
    get_f32: usize,
}

const LAYOUTS: [Layout; 2] = [
    Layout { set_pointer: 0, set_u32: 4, set_i32: 3, set_f32: 6, set_resource: 1, get_u32: 12, get_i32: 11, get_f32: 14 },
    Layout { set_pointer: 7, set_u32: 3, set_i32: 4, set_f32: 1, set_resource: 6, get_u32: 11, get_i32: 12, get_f32: 9 },
];

/// A map of the core's, destroyed at the end.
struct Map {
    params: *mut Params,
    layout: Layout,
    destroy: Destroy,
}

impl Map {
    /// # Safety
    /// `get` and `destroy` are the core's.
    unsafe fn new(get: Get, destroy: Destroy, layout: Layout) -> Result<Map, String> {
        let mut params = std::ptr::null_mut();
        // SAFETY: the caller's.
        let result = unsafe { get(&mut params) };
        if !succeeded(result) || params.is_null() {
            return Err(format!("NGX gives no map of values ({})", said(result)));
        }
        Ok(Map { params, layout, destroy })
    }

    fn at(&self, i: usize) -> usize {
        // SAFETY: a live map; its table has 17 places, and all of `LAYOUTS` are below that.
        unsafe { (*self.params).table.add(i).read() }
    }

    fn set_u32(&self, name: &CStr, v: u32) {
        // SAFETY: the table's function for this kind, a live map and a whole name.
        unsafe { std::mem::transmute::<usize, unsafe extern "C" fn(*mut Params, *const i8, u32)>(self.at(self.layout.set_u32))(self.params, name.as_ptr(), v) };
    }

    fn set_i32(&self, name: &CStr, v: i32) {
        // SAFETY: as above.
        unsafe { std::mem::transmute::<usize, unsafe extern "C" fn(*mut Params, *const i8, i32)>(self.at(self.layout.set_i32))(self.params, name.as_ptr(), v) };
    }

    fn set_f32(&self, name: &CStr, v: f32) {
        // SAFETY: as above.
        unsafe { std::mem::transmute::<usize, unsafe extern "C" fn(*mut Params, *const i8, f32)>(self.at(self.layout.set_f32))(self.params, name.as_ptr(), v) };
    }

    fn set_resource(&self, name: &CStr, v: Option<&ID3D12Resource>) {
        let v = v.map_or(std::ptr::null_mut(), |r| r.as_raw());
        // SAFETY: as above; the map does not hold on to the resource.
        unsafe {
            std::mem::transmute::<usize, unsafe extern "C" fn(*mut Params, *const i8, *mut c_void)>(self.at(self.layout.set_resource))(self.params, name.as_ptr(), v)
        };
    }

    fn set_pointer(&self, name: &CStr, v: *const c_void) {
        // SAFETY: as above; the core reads the pointed data during the next Evaluate call.
        unsafe {
            std::mem::transmute::<usize, unsafe extern "C" fn(*mut Params, *const i8, *const c_void)>(self.at(self.layout.set_pointer))(self.params, name.as_ptr(), v)
        };
    }

    fn get(&self, i: usize, name: &CStr) -> Option<u32> {
        let mut out = 0u64;
        // SAFETY: as above; every kind has eight bytes at the most.
        let result = unsafe { std::mem::transmute::<usize, unsafe extern "C" fn(*const Params, *const i8, *mut u64) -> u32>(self.at(i))(self.params, name.as_ptr(), &mut out) };
        succeeded(result).then_some(out as u32)
    }
}

impl Drop for Map {
    fn drop(&mut self) {
        // SAFETY: a map of the core's that nobody else has.
        unsafe { (self.destroy)(self.params) };
    }
}

/// The order of the maps' functions: values set and read back.
///
/// # Safety
/// The functions are the core's.
unsafe fn probe(get: Get, destroy: Destroy) -> Result<Layout, String> {
    for layout in LAYOUTS {
        // SAFETY: the caller's.
        let map = unsafe { Map::new(get, destroy, layout)? };
        map.set_u32(c"hurricane.probe.u32", 0x1234_5678);
        map.set_f32(c"hurricane.probe.f32", 2.5);
        if map.get(layout.get_u32, c"hurricane.probe.u32") == Some(0x1234_5678) && map.get(layout.get_f32, c"hurricane.probe.f32") == Some(2.5f32.to_bits()) {
            return Ok(layout);
        }
    }
    Err("NGX's maps of values have an order nobody here knows".into())
}

fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    s.encode_wide().chain([0]).collect()
}

/// The folder a driver's key names for the core.
fn registered(key: &str, value: &str) -> Option<String> {
    use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
    let (key, value) = (wide(key.as_ref()), wide(value.as_ref()));
    let mut text = [0u16; 1024];
    let mut bytes = size_of_val(&text) as u32;
    // SAFETY: whole names, and room for so many bytes.
    let failed = unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, key.as_ptr(), value.as_ptr(), RRF_RT_REG_SZ, std::ptr::null_mut(), text.as_mut_ptr().cast(), &mut bytes) };
    (failed == 0).then(|| String::from_utf16_lossy(text.split(|&c| c == 0).next().unwrap_or(&[])))
}

/// The driver's core, from the folders its keys name and from nowhere else.
fn core() -> Result<usize, String> {
    use windows_sys::Win32::System::LibraryLoader::{LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW};
    let keys = [
        (r"SYSTEM\CurrentControlSet\Services\nvlddmkm\Parameters\NGXCore", "NGXPath"),
        (r"SYSTEM\CurrentControlSet\Services\nvlddmkm\NGXCore", "NGXPath"),
        (r"SOFTWARE\NVIDIA Corporation\Global\NGXCore", "FullPath"),
    ];
    let mut tried = Vec::new();
    for folder in keys.into_iter().filter_map(|(key, value)| registered(key, value)) {
        let path = Path::new(&folder).join("_nvngx.dll");
        // SAFETY: a whole path.
        let library = unsafe { LoadLibraryExW(wide(path.as_os_str()).as_ptr(), std::ptr::null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH) };
        if !library.is_null() {
            return Ok(library as usize);
        }
        tried.push(path.display().to_string());
    }
    Err(if tried.is_empty() { "the driver has no NGX (no NVIDIA card?)".into() } else { format!("the driver's NGX does not load: {}", tried.join(", ")) })
}

fn export(library: usize, name: &CStr) -> Result<usize, String> {
    // SAFETY: a library that is loaded, for good, and a whole name.
    unsafe { windows_sys::Win32::System::LibraryLoader::GetProcAddress(library as _, name.as_ptr().cast()) }
        .map(|f| f as usize)
        .ok_or_else(|| format!("the driver's NGX has no {}", name.to_string_lossy()))
}

/// The core, once it is ready and has DLSS for this card.
pub(crate) struct Ngx {
    allocate: Get,
    destroy: Destroy,
    make: Make,
    evaluate: Evaluate,
    release: Release,
    layout: Layout,
    /// The core takes one call at a time.
    calls: Mutex<()>,
}

impl Ngx {
    /// `models`: the folder with [`MODEL`]. `data`: where NGX may write. An error says why there is no DLSS.
    pub(crate) fn start(device: &ID3D12Device, models: &Path, data: &Path) -> Result<Ngx, String> {
        let model = models.join(MODEL);
        if !model.is_file() {
            return Err(format!("there is no {}", model.display()));
        }
        let core = core()?;
        // SAFETY: the core's functions, with the signatures of `nvsdk_ngx.h`.
        let (init, capable, allocate, destroy, make, evaluate, release) = unsafe {
            (
                std::mem::transmute::<usize, Init>(export(core, c"NVSDK_NGX_D3D12_Init_ProjectID")?),
                std::mem::transmute::<usize, Get>(export(core, c"NVSDK_NGX_D3D12_GetCapabilityParameters")?),
                std::mem::transmute::<usize, Get>(export(core, c"NVSDK_NGX_D3D12_AllocateParameters")?),
                std::mem::transmute::<usize, Destroy>(export(core, c"NVSDK_NGX_D3D12_DestroyParameters")?),
                std::mem::transmute::<usize, Make>(export(core, c"NVSDK_NGX_D3D12_CreateFeature")?),
                std::mem::transmute::<usize, Evaluate>(export(core, c"NVSDK_NGX_D3D12_EvaluateFeature")?),
                std::mem::transmute::<usize, Release>(export(core, c"NVSDK_NGX_D3D12_ReleaseFeature")?),
            )
        };
        // (For good: the core may look there at any time.)
        let folders: &'static [*const u16; 1] = Box::leak(Box::new([Box::leak(wide(models.as_os_str()).into_boxed_slice()).as_ptr()]));
        let info: &'static Info = Box::leak(Box::new(Info {
            folders: folders.as_ptr(),
            count: 1,
            internal: std::ptr::null_mut(),
            log: std::ptr::null(),
            level: 0,
            others_off: false,
        }));
        const PROJECT: &CStr = c"0b6c8f0e-6f0f-4c39-8f5e-6a4b7f1d2c93";
        // SAFETY: the core's function, whole texts, and a device that lives as long as the program.
        let result = unsafe { init(PROJECT.as_ptr().cast(), 0, c"1.0".as_ptr().cast(), wide(data.as_os_str()).as_ptr(), device.as_raw(), VERSION, info) };
        if !succeeded(result) {
            return Err(format!("NGX does not start ({})", said(result)));
        }
        // SAFETY: the core's functions.
        let (layout, map) = unsafe {
            let layout = probe(allocate, destroy)?;
            (layout, Map::new(capable, destroy, layout)?)
        };
        let number = |name| map.get(layout.get_i32, name);
        if number(c"SuperSampling.NeedsUpdatedDriver").is_some_and(|v| v != 0) {
            return Err("DLSS wants a newer driver".into());
        }
        if number(c"SuperSampling.Available") != Some(1) {
            let why = number(c"SuperSampling.FeatureInitResult").map_or("no reason given".into(), said);
            return Err(format!("this card has no DLSS ({why})"));
        }
        let rr_needs_drv = number(c"SuperSamplingDenoising.NeedsUpdatedDriver").is_some_and(|v| v != 0);
        let rr_avail = number(c"SuperSamplingDenoising.Available") == Some(1);
        let rr_why = if rr_needs_drv {
            "wants a newer driver".into()
        } else {
            number(c"SuperSamplingDenoising.FeatureInitResult").map_or("no reason given".into(), said)
        };
        crate::render::rr::offered(rr_avail && !rr_needs_drv, &rr_why);
        drop(map);
        Ok(Ngx { allocate, destroy, make, evaluate, release, layout, calls: Mutex::new(()) })
    }

    fn one_at_a_time(&self) -> MutexGuard<'_, ()> {
        self.calls.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Makes DLSS for pictures of `render` that become `output`, with the model `preset`. The work for it goes into `list`.
    pub(crate) fn feature(
        self: &Arc<Ngx>,
        list: &ID3D12GraphicsCommandList7,
        of: &Create,
        render: [u32; 2],
        output: [u32; 2],
        preset: u32,
    ) -> Result<Feature, String> {
        let _one = self.one_at_a_time();
        // SAFETY: the core's functions.
        let map = unsafe { Map::new(self.allocate, self.destroy, self.layout)? };
        // Per NVIDIA DLSS SR Guide §3.9, only J (10) and K (11) support manual exposure;
        // force auto-exposure for other transformer presets (L/M) so dark/weather scenes never clip.
        let auto_exposure = of.auto_exposure || !matches!(preset, 10 | PRESET_K);
        let flags = [
            (of.hdr, IS_HDR),
            (!of.full_size_motion, MOTION_LOW_RES),
            (of.jittered_motion, MOTION_JITTERED),
            (of.depth_inverted, INVERTED_DEPTH),
            (auto_exposure, EXPOSES_ITSELF),
        ];
        map.set_u32(c"CreationNodeMask", 1);
        map.set_u32(c"VisibilityNodeMask", 1);
        map.set_u32(c"Width", render[0]);
        map.set_u32(c"Height", render[1]);
        map.set_u32(c"OutWidth", output[0]);
        map.set_u32(c"OutHeight", output[1]);
        map.set_i32(c"PerfQualityValue", quality(render, output));
        map.set_i32(c"DLSS.Feature.Create.Flags", flags.iter().filter(|(on, _)| *on).map(|(_, flag)| flag).sum());
        map.set_i32(c"DLSS.Enable.Output.Subrects", 0);
        map.set_i32(c"FreeMemOnReleaseFeature", 1);
        if let Some((make_cb, free_cb)) = crate::render::ngx_memory::callbacks() {
            map.set_pointer(c"ResourceAllocCallback", make_cb);
            map.set_pointer(c"ResourceReleaseCallback", free_cb);
        }
        for name in [
            c"DLSS.Hint.Render.Preset.DLAA",
            c"DLSS.Hint.Render.Preset.Quality",
            c"DLSS.Hint.Render.Preset.Balanced",
            c"DLSS.Hint.Render.Preset.Performance",
            c"DLSS.Hint.Render.Preset.UltraPerformance",
            c"DLSS.Hint.Render.Preset.UltraQuality",
        ] {
            map.set_u32(name, preset);
        }
        let mut handle = std::ptr::null_mut();
        // SAFETY: an open list, a live map and a place for the answer.
        let result = unsafe { (self.make)(list.as_raw(), SUPER_SAMPLING, map.params, &mut handle) };
        if !succeeded(result) || handle.is_null() {
            return Err(format!("DLSS is not made for {render:?} to {output:?} ({})", said(result)));
        }
        Ok(Feature { ngx: self.clone(), handle, map, render, output, preset, auto_exposure })
    }

    /// Makes DLSS Ray Reconstruction for pictures of `render` that become `output`, with model `preset`.
    pub(crate) fn rr_feature(
        self: &Arc<Ngx>,
        list: &ID3D12GraphicsCommandList7,
        of: &Create,
        render: [u32; 2],
        output: [u32; 2],
        preset: u32,
        auto_exposure: bool,
    ) -> Result<Feature, String> {
        let _one = self.one_at_a_time();
        // SAFETY: the core's functions.
        let map = unsafe { Map::new(self.allocate, self.destroy, self.layout)? };
        let flags = [
            (of.hdr, IS_HDR),
            (!of.full_size_motion, MOTION_LOW_RES),
            (of.jittered_motion, MOTION_JITTERED),
            (of.depth_inverted, INVERTED_DEPTH),
            (auto_exposure, EXPOSES_ITSELF),
        ];
        map.set_u32(c"CreationNodeMask", 1);
        map.set_u32(c"VisibilityNodeMask", 1);
        map.set_u32(c"Width", render[0]);
        map.set_u32(c"Height", render[1]);
        map.set_u32(c"OutWidth", output[0]);
        map.set_u32(c"OutHeight", output[1]);
        map.set_i32(c"PerfQualityValue", quality(render, output));
        map.set_i32(c"DLSS.Feature.Create.Flags", flags.iter().filter(|(on, _)| *on).map(|(_, flag)| flag).sum());
        map.set_i32(c"DLSS.Enable.Output.Subrects", 0);
        map.set_i32(c"FreeMemOnReleaseFeature", 1);
        if let Some((make_cb, free_cb)) = crate::render::ngx_memory::callbacks() {
            map.set_pointer(c"ResourceAllocCallback", make_cb);
            map.set_pointer(c"ResourceReleaseCallback", free_cb);
        }
        // One model for all of it, roughness packed into normals alpha, hardware depth buffer.
        map.set_i32(c"DLSS.Denoise.Mode", 1);
        map.set_u32(c"DLSS.Roughness.Mode", 1);
        map.set_u32(c"DLSS.Use.HW.Depth", 1);
        for name in [
            c"RayReconstruction.Hint.Render.Preset.Performance",
            c"RayReconstruction.Hint.Render.Preset.Balanced",
            c"RayReconstruction.Hint.Render.Preset.Quality",
            c"RayReconstruction.Hint.Render.Preset.UltraPerformance",
            c"RayReconstruction.Hint.Render.Preset.UltraQuality",
            c"RayReconstruction.Hint.Render.Preset.DLAA",
        ] {
            map.set_u32(name, preset);
        }
        let mut handle = std::ptr::null_mut();
        // SAFETY: an open list, a live map and a place for the answer.
        let result = unsafe { (self.make)(list.as_raw(), RAY_RECONSTRUCTION, map.params, &mut handle) };
        if !succeeded(result) || handle.is_null() {
            return Err(format!("Ray Reconstruction is not made for {render:?} to {output:?} ({})", said(result)));
        }
        Ok(Feature { ngx: self.clone(), handle, map, render, output, preset, auto_exposure })
    }
}

/// `NVSDK_NGX_PerfQuality_Value` for two sizes. The one without scaling is only right if nothing is scaled: it leaves an edge black otherwise.
fn quality(render: [u32; 2], output: [u32; 2]) -> i32 {
    if render == output {
        return 5;
    }
    let ratio = (0..2).map(|i| render[i] as f32 / output[i].max(1) as f32).fold(f32::MAX, f32::min);
    match ratio {
        r if r >= 0.65 => 2,
        r if r >= 0.57 => 1,
        r if r >= 0.49 => 0,
        _ => 3,
    }
}

/// What one picture is made from.
pub(crate) struct Picture<'a> {
    pub(crate) colour: &'a ID3D12Resource,
    pub(crate) depth: &'a ID3D12Resource,
    pub(crate) motion: &'a ID3D12Resource,
    pub(crate) exposure: Option<&'a ID3D12Resource>,
    pub(crate) output: &'a ID3D12Resource,
    pub(crate) jitter: [f32; 2],
    pub(crate) motion_scale: [f32; 2],
    pub(crate) render: [u32; 2],
    pub(crate) pre_exposure: f32,
    pub(crate) frame_ms: f32,
    pub(crate) reset: bool,
}

/// DLSS for one pair of sizes, with its memory of earlier pictures. It must not go before the card is through with the lists it is in.
pub(crate) struct Feature {
    ngx: Arc<Ngx>,
    handle: *mut c_void,
    map: Map,
    pub(crate) render: [u32; 2],
    pub(crate) output: [u32; 2],
    pub(crate) preset: u32,
    pub(crate) auto_exposure: bool,
}

// SAFETY: every call goes to the core one at a time, whichever thread makes it.
unsafe impl Send for Feature {}
// SAFETY: as above; the map is only used under the same lock.
unsafe impl Sync for Feature {}

impl Feature {
    /// Records the work for one picture. All textures are in the layout `COMMON` before and after it. The list's state is anybody's afterwards.
    pub(crate) fn evaluate(&self, list: &ID3D12GraphicsCommandList7, of: &Picture) -> Result<(), String> {
        let _one = self.ngx.one_at_a_time();
        let map = &self.map;
        let exposure = of.exposure.filter(|_| !self.auto_exposure);
        map.set_resource(c"Color", Some(of.colour));
        map.set_resource(c"Output", Some(of.output));
        map.set_resource(c"Depth", Some(of.depth));
        map.set_resource(c"MotionVectors", Some(of.motion));
        map.set_resource(c"ExposureTexture", exposure);
        map.set_f32(c"Jitter.Offset.X", of.jitter[0]);
        map.set_f32(c"Jitter.Offset.Y", of.jitter[1]);
        map.set_f32(c"MV.Scale.X", of.motion_scale[0]);
        map.set_f32(c"MV.Scale.Y", of.motion_scale[1]);
        map.set_i32(c"Reset", i32::from(of.reset));
        map.set_f32(c"Sharpness", 0.0);
        map.set_u32(c"DLSS.Render.Subrect.Dimensions.Width", of.render[0]);
        map.set_u32(c"DLSS.Render.Subrect.Dimensions.Height", of.render[1]);
        map.set_f32(c"DLSS.Pre.Exposure", of.pre_exposure);
        map.set_f32(c"DLSS.Exposure.Scale", 1.0);
        map.set_f32(c"FrameTimeDeltaInMsec", of.frame_ms);
        let read = [Some(of.colour), Some(of.depth), Some(of.motion), exposure];
        let turn = |there: bool| {
            let mut all: Vec<_> = read.iter().flatten().map(|r| barrier(r, D3D12_BARRIER_LAYOUT_SHADER_RESOURCE, D3D12_BARRIER_ACCESS_SHADER_RESOURCE, there)).collect();
            all.push(barrier(of.output, D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS, D3D12_BARRIER_ACCESS_UNORDERED_ACCESS, there));
            let group = D3D12_BARRIER_GROUP {
                Type: D3D12_BARRIER_TYPE_TEXTURE,
                NumBarriers: all.len() as u32,
                Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: all.as_ptr() },
            };
            // SAFETY: an open list, and barriers that live for the call.
            unsafe { list.Barrier(&[group]) };
        };
        turn(true);
        // SAFETY: an open list, a feature and a map that live, and textures in the layouts it wants.
        let result = unsafe { (self.ngx.evaluate)(list.as_raw(), self.handle, map.params, std::ptr::null()) };
        turn(false);
        if succeeded(result) { Ok(()) } else { Err(format!("DLSS makes no picture ({})", said(result))) }
    }

    /// Records DLSS Ray Reconstruction for one picture with decoded G-buffer guides and camera matrices.
    /// All textures are in `COMMON` before and after.
    pub(crate) fn evaluate_rr(
        &self,
        list: &ID3D12GraphicsCommandList7,
        of: &Picture,
        found: &crate::render::rr::Found,
        guides: &crate::render::rr::Guides,
    ) -> Result<(), String> {
        let _one = self.ngx.one_at_a_time();
        let map = &self.map;
        let exposure = of.exposure.filter(|_| !self.auto_exposure);
        map.set_resource(c"Color", Some(of.colour));
        map.set_resource(c"Output", Some(of.output));
        map.set_resource(c"Depth", Some(of.depth));
        map.set_resource(c"MotionVectors", Some(of.motion));
        map.set_resource(c"ExposureTexture", exposure);
        map.set_resource(c"DLSS.Input.Bias.Current.Color.Mask", guides.mask.as_ref());
        map.set_resource(c"DLSS.Input.DiffuseAlbedo", Some(&guides.surfaces[0]));
        map.set_resource(c"DLSS.Input.SpecularAlbedo", Some(&guides.surfaces[1]));
        map.set_resource(c"GBuffer.Normals", Some(&guides.surfaces[2]));
        map.set_resource(c"DLSSD.SpecularHitDistance", Some(&guides.surfaces[3]));
        map.set_resource(c"GBuffer.Roughness", None);
        let camera = found.view.as_ref().map(|v| (v.of_world(), v.projection));
        map.set_pointer(c"WorldToViewMatrix", camera.as_ref().map_or(std::ptr::null(), |c| c.0.as_ptr().cast()));
        map.set_pointer(c"ViewToClipMatrix", camera.as_ref().map_or(std::ptr::null(), |c| c.1.as_ptr().cast()));
        map.set_f32(c"Jitter.Offset.X", of.jitter[0]);
        map.set_f32(c"Jitter.Offset.Y", of.jitter[1]);
        map.set_f32(c"MV.Scale.X", of.motion_scale[0]);
        map.set_f32(c"MV.Scale.Y", of.motion_scale[1]);
        map.set_i32(c"Reset", i32::from(of.reset));
        map.set_f32(c"Sharpness", 0.0);
        map.set_u32(c"DLSS.Render.Subrect.Dimensions.Width", of.render[0]);
        map.set_u32(c"DLSS.Render.Subrect.Dimensions.Height", of.render[1]);
        map.set_f32(c"DLSS.Pre.Exposure", of.pre_exposure);
        map.set_f32(c"DLSS.Exposure.Scale", 1.0);
        map.set_f32(c"FrameTimeDeltaInMsec", of.frame_ms);
        let read = [
            Some(of.colour),
            Some(of.depth),
            Some(of.motion),
            exposure,
            Some(&guides.surfaces[0]),
            Some(&guides.surfaces[1]),
            Some(&guides.surfaces[2]),
            Some(&guides.surfaces[3]),
            guides.mask.as_ref(),
        ];
        let turn = |there: bool| {
            let mut all: Vec<_> = read.iter().flatten().map(|r| barrier(r, D3D12_BARRIER_LAYOUT_SHADER_RESOURCE, D3D12_BARRIER_ACCESS_SHADER_RESOURCE, there)).collect();
            all.push(barrier(of.output, D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS, D3D12_BARRIER_ACCESS_UNORDERED_ACCESS, there));
            let group = D3D12_BARRIER_GROUP {
                Type: D3D12_BARRIER_TYPE_TEXTURE,
                NumBarriers: all.len() as u32,
                Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: all.as_ptr() },
            };
            // SAFETY: an open list, and barriers that live for the call.
            unsafe { list.Barrier(&[group]) };
        };
        turn(true);
        // SAFETY: an open list, a feature and a map that live, camera matrices alive on stack, textures in layout.
        let result = unsafe { (self.ngx.evaluate)(list.as_raw(), self.handle, map.params, std::ptr::null()) };
        turn(false);
        if succeeded(result) { Ok(()) } else { Err(format!("Ray Reconstruction makes no picture ({})", said(result))) }
    }
}

impl Drop for Feature {
    fn drop(&mut self) {
        let _one = self.ngx.one_at_a_time();
        // SAFETY: a feature of the core's that nobody else has; the card is through with it.
        unsafe { (self.ngx.release)(self.handle) };
    }
}

/// `there`: from `COMMON` to `layout`; otherwise back.
fn barrier(texture: &ID3D12Resource, layout: D3D12_BARRIER_LAYOUT, access: D3D12_BARRIER_ACCESS, there: bool) -> D3D12_TEXTURE_BARRIER {
    let home = (D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_LAYOUT_COMMON);
    let away = (D3D12_BARRIER_SYNC_COMPUTE_SHADING, access, layout);
    let (before, after) = if there { (home, away) } else { (away, home) };
    D3D12_TEXTURE_BARRIER {
        SyncBefore: before.0,
        SyncAfter: after.0,
        AccessBefore: before.1,
        AccessAfter: after.1,
        LayoutBefore: before.2,
        LayoutAfter: after.2,
        // SAFETY: the barrier is gone before the texture, and does not count it.
        pResource: unsafe { std::mem::transmute_copy(texture) },
        Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() },
        Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
    }
}

#[cfg(test)]
mod tests {
    use windows::Win32::Graphics::Dxgi::Common::*;

    use super::*;
    use crate::render::testgpu::{Gpu, committed};

    #[test]
    fn sizes_have_their_quality() {
        let to = [3840, 2160];
        for (render, want) in [([3840, 2160], 5), ([2560, 1440], 2), ([2227, 1253], 1), ([1920, 1080], 0), ([1280, 720], 3), ([3840, 2144], 2)] {
            assert_eq!(quality(render, to), want, "{render:?}");
        }
    }

    #[test]
    fn a_result_has_its_name() {
        assert_eq!(said(0xBAD0_0005), "InvalidParameter, 0xbad00005");
        assert_eq!(said(0xBAD0_0012), "NotImplemented, 0xbad00012");
        assert_eq!(said(0xBAD0_0013), "0xbad00013");
        assert!(succeeded(1) && !succeeded(0xBAD0_0000));
    }

    #[test]
    fn no_library_is_an_error_and_not_a_crash() {
        let Some(gpu) = Gpu::get() else { return };
        let nowhere = std::env::temp_dir().join("hurricane-no-dlss-here");
        let why = Ngx::start(&gpu.device, &nowhere, &std::env::temp_dir()).err().expect("there is none");
        assert!(why.contains(MODEL), "{why}");
    }

    fn texture(gpu: &Gpu, [w, h]: [u32; 2], format: DXGI_FORMAT, flags: D3D12_RESOURCE_FLAGS) -> ID3D12Resource {
        let device: ID3D12Device10 = gpu.device.cast().expect("a device of today");
        let desc = D3D12_RESOURCE_DESC1 {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(w),
            Height: h,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: flags,
            ..Default::default()
        };
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let mut r: Option<ID3D12Resource> = None;
        // SAFETY: a plain creation.
        unsafe { device.CreateCommittedResource3(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_BARRIER_LAYOUT_COMMON, None, None, None, &mut r) }.expect("a texture");
        r.expect("a texture")
    }

    /// Copies between a buffer and a texture of 8 bytes a texel.
    fn copy(gpu: &Gpu, texture: &ID3D12Resource, buffer: &ID3D12Resource, [w, h]: [u32; 2], row: u32, into_texture: bool) {
        use std::mem::ManuallyDrop;
        let t = D3D12_TEXTURE_COPY_LOCATION {
            pResource: ManuallyDrop::new(Some(texture.clone())),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        };
        let b = D3D12_TEXTURE_COPY_LOCATION {
            pResource: ManuallyDrop::new(Some(buffer.clone())),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: 0,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: DXGI_FORMAT_R16G16B16A16_FLOAT, Width: w, Height: h, Depth: 1, RowPitch: row },
                },
            },
        };
        let (to, from) = if into_texture { (t, b) } else { (b, t) };
        // SAFETY: a copy within both; it has run when this returns.
        gpu.run(|list| unsafe { list.CopyTextureRegion(&to, 0, 0, 0, &from, None) });
        for side in [to, from] {
            drop(ManuallyDrop::into_inner(side.pResource));
        }
    }

    /// With `HURRICANE_STREAMLINE=<a folder with `streamline` and `dlss`>`: DLSS is there although Streamline had NGX first. (Alone in its process.)
    #[test]
    fn dlss_is_there_beside_frame_generation() {
        let Some(folder) = std::env::var_os("HURRICANE_STREAMLINE") else { return };
        let folder = Path::new(&folder);
        crate::streamline::tests::begin_for_test(folder, 1);
        let gpu = Gpu::get().expect("a card");
        crate::streamline::device(&gpu.device);
        assert!(crate::streamline::there());
        Ngx::start(&gpu.device, &folder.join("dlss"), &std::env::temp_dir()).map(drop).expect("DLSS");
    }

    /// With `HURRICANE_DLSS=<folder with the model>`: a picture dark on the left and bright on the right comes out large, and the same.
    #[test]
    fn the_card_makes_a_picture_large() {
        let Some(models) = std::env::var_os("HURRICANE_DLSS") else { return };
        let Some(gpu) = Gpu::get() else { return };
        let ngx = Arc::new(Ngx::start(&gpu.device, models.as_ref(), &std::env::temp_dir()).expect("DLSS"));
        let (small, large) = ([1280u32, 720u32], [1920u32, 1080u32]);
        let (dark, bright) = (0x3400u16, 0x3A00u16); // 0.25 and 0.75
        let colour = texture(&gpu, small, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_NONE);
        let row = (small[0] * 8).next_multiple_of(256);
        let mut bytes = vec![0u8; (row * small[1]) as usize];
        for (i, texel) in bytes.chunks_exact_mut(8).enumerate() {
            let v = if (i as u32 % (row / 8)) < small[0] / 2 { dark } else { bright };
            texel.copy_from_slice(&[v, v, v, 0x3C00].map(u16::to_le_bytes).concat());
        }
        let up = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, bytes.len() as u64, D3D12_RESOURCE_FLAG_NONE);
        gpu.write_buffer(&up, 0, &bytes);
        copy(&gpu, &colour, &up, small, row, true);
        let motion = texture(&gpu, small, DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE);
        let output = texture(&gpu, large, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        let of = Create {
            raw_flags: (1 << 0) | (1 << 3) | (1 << 5),
            hdr: true,
            full_size_motion: false,
            jittered_motion: false,
            depth_inverted: true,
            auto_exposure: false,
            most_render: small,
            most_output: large,
        };
        // (A plain one, and the two an engine draws into.)
        for (format, flags) in [
            (DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_NONE),
            (DXGI_FORMAT_R32_TYPELESS, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL),
            (DXGI_FORMAT_R32G8X24_TYPELESS, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL),
        ] {
            let depth = texture(&gpu, small, format, flags);
            let mut feature = None;
            gpu.run(|list| feature = Some(ngx.feature(list, &of, small, large, PRESET_K).expect("a feature")));
            let feature = feature.expect("a feature");
            for i in 0..8 {
                let picture = Picture {
                    colour: &colour,
                    depth: &depth,
                    motion: &motion,
                    exposure: None,
                    output: &output,
                    jitter: [0.0; 2],
                    motion_scale: [1.0; 2],
                    render: small,
                    pre_exposure: 1.0,
                    frame_ms: 16.0,
                    reset: i == 0,
                };
                gpu.run(|list| feature.evaluate(list, &picture).expect("a picture"));
            }
            let row = (large[0] * 8).next_multiple_of(256);
            let back = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, u64::from(row * large[1]), D3D12_RESOURCE_FLAG_NONE);
            copy(&gpu, &output, &back, large, row, false);
            let out = gpu.read_buffer(&back, 0, u64::from(row * large[1]));
            let red = |x: u32, y: u32| {
                let at = (y * row + x * 8) as usize;
                let half = u16::from_le_bytes([out[at], out[at + 1]]);
                // (No number here is so small that it has no exponent.)
                f32::from_bits((u32::from(half & 0x7FFF) << 13) + (112 << 23))
            };
            let seen = [red(400, 200), red(400, 900), red(1500, 200), red(1500, 900)];
            println!("{format:?}: left {:?}, right {:?}", &seen[..2], &seen[2..]);
            assert!(seen[..2].iter().all(|v| (v - 0.25).abs() < 0.03) && seen[2..].iter().all(|v| (v - 0.75).abs() < 0.05), "{seen:?}");
        }
        // Also verify high-dynamic-range scene luminance with auto_exposure=true (matching the game's Create flags)
        // across Preset K (Transformer) and Preset E (CNN) so neither clips or blows out exposure.
        let hdr_dark = 0x2200u16; // ~0.015625
        let hdr_bright = 0x4400u16; // 4.0
        for (i, texel) in bytes.chunks_exact_mut(8).enumerate() {
            let v = if (i as u32 % (row / 8)) < small[0] / 2 { hdr_dark } else { hdr_bright };
            texel.copy_from_slice(&[v, v, v, 0x3C00].map(u16::to_le_bytes).concat());
        }
        gpu.write_buffer(&up, 0, &bytes);
        copy(&gpu, &colour, &up, small, row, true);
        let depth = texture(&gpu, small, DXGI_FORMAT_R32G8X24_TYPELESS, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL);
        let of_auto = Create { auto_exposure: true, ..of };
        for (label, preset) in [("Preset E auto_exp", 5u32), ("Preset K auto_exp", PRESET_K)] {
            let mut feature = None;
            gpu.run(|list| feature = Some(ngx.feature(list, &of_auto, small, large, preset).expect("a feature")));
            let feature = feature.expect("a feature");
            for i in 0..8 {
                let picture = Picture {
                    colour: &colour,
                    depth: &depth,
                    motion: &motion,
                    exposure: None,
                    output: &output,
                    jitter: [0.0; 2],
                    motion_scale: [1.0; 2],
                    render: small,
                    pre_exposure: 1.0,
                    frame_ms: 16.0,
                    reset: i == 0,
                };
                gpu.run(|list| feature.evaluate(list, &picture).expect("a picture"));
            }
            let out_row = (large[0] * 8).next_multiple_of(256);
            let back = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, u64::from(out_row * large[1]), D3D12_RESOURCE_FLAG_NONE);
            copy(&gpu, &output, &back, large, out_row, false);
            let out = gpu.read_buffer(&back, 0, u64::from(out_row * large[1]));
            let red = |x: u32, y: u32| {
                let at = (y * out_row + x * 8) as usize;
                let half = u16::from_le_bytes([out[at], out[at + 1]]);
                f32::from_bits((u32::from(half & 0x7FFF) << 13) + (112 << 23))
            };
            let seen = [red(400, 200), red(400, 900), red(1500, 200), red(1500, 900)];
            println!("{label}: left {:?}, right {:?}", &seen[..2], &seen[2..]);
            assert!(seen[..2].iter().all(|v| (v - 0.015625).abs() < 0.02) && seen[2..].iter().all(|v| (v - 4.0).abs() < 0.3), "{label}: {seen:?}");
        }
        assert_eq!(gpu.complaints(), Vec::<String>::new());
    }

    /// With `HURRICANE_DLSS=<folder with nvngx_dlss.dll + nvngx_dlssd.dll>`: Ray Reconstruction creates and evaluates cleanly on the GPU.
    #[test]
    fn rr_evaluates_on_gpu() {
        let Some(models) = std::env::var_os("HURRICANE_DLSS") else { return };
        let Some(gpu) = Gpu::get() else { return };
        let ngx = Arc::new(Ngx::start(&gpu.device, models.as_ref(), &std::env::temp_dir()).expect("DLSS"));
        let (small, large) = ([1280u32, 720u32], [1920u32, 1080u32]);
        let colour = texture(&gpu, small, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_NONE);
        let depth = texture(&gpu, small, DXGI_FORMAT_R32G8X24_TYPELESS, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL);
        let motion = texture(&gpu, small, DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE);
        let output = texture(&gpu, large, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        let diffuse = texture(&gpu, small, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        let specular = texture(&gpu, small, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        let normals = texture(&gpu, small, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        let hits = texture(&gpu, small, DXGI_FORMAT_R16_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        let mask = texture(&gpu, small, DXGI_FORMAT_R8_UNORM, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        let of = Create {
            raw_flags: (1 << 0) | (1 << 3) | (1 << 5),
            hdr: true,
            full_size_motion: false,
            jittered_motion: false,
            depth_inverted: true,
            auto_exposure: true,
            most_render: small,
            most_output: large,
        };
        let mut feature = None;
        gpu.run(|list| feature = Some(ngx.rr_feature(list, &of, small, large, RR_PRESET_E, true).expect("RR feature")));
        let feature = feature.expect("RR feature");
        let all_tex = crate::render::textures::Textures::new(&gpu.device).expect("textures");
        let dummy = all_tex.of(0x9990, &[3, 0, 0, 0, small[0], 0, small[1], 1 | 1 << 16, 20, 1, 0, 0, 2, 0]).expect("dummy depth");
        let found = crate::render::rr::Found::for_test(dummy);
        let guides = crate::render::rr::Guides { surfaces: [diffuse, specular, normals, hits], mask: Some(mask), color: None };
        for i in 0..3 {
            let pic = Picture {
                colour: &colour,
                depth: &depth,
                motion: &motion,
                exposure: None,
                output: &output,
                jitter: [0.0; 2],
                motion_scale: [1.0; 2],
                render: small,
                pre_exposure: 1.0,
                frame_ms: 16.0,
                reset: i == 0,
            };
            gpu.run(|list| feature.evaluate_rr(list, &pic, &found, &guides).expect("RR evaluate"));
        }
        assert_eq!(gpu.complaints(), Vec::<String>::new());
    }

    #[test]
    #[ignore = "benchmarks 1440p RR guides and NGX presets on local GPU"]
    fn bench_1440p_rr_and_guides() {
        let Some(models) = std::env::var_os("HURRICANE_DLSS") else { return };
        let Some(gpu) = Gpu::get() else { return };
        let ngx = Arc::new(Ngx::start(&gpu.device, models.as_ref(), &std::env::temp_dir()).expect("DLSS"));
        let res = [2560u32, 1440u32];
        let half_res = [1280u32, 720u32];
        let all_tex = crate::render::textures::Textures::new(&gpu.device).expect("textures");
        let made_tex = |obj: usize, sz: [u32; 2], fmt: u32, flags: u32| {
            all_tex.of(obj, &[3, 0, 0, 0, sz[0], 0, sz[1], 1 | 1 << 16, fmt, 1, 0, 0, flags, 0]).expect("tex")
        };
        // Non-zero G-buffer surfaces (roughness ~ 0.15 so glossy hit-distance branch is active!)
        let colour_g = made_tex(0x1100, res, 28, 5);
        let facing_g = made_tex(0x1200, res, 28, 5);
        let head_on_g = made_tex(0x1300, res, 28, 5);
        let depth_g = made_tex(0x1400, res, 20, 2);
        let color_hdr = made_tex(0x1500, res, 10, 5);
        let light_m = made_tex(0x1600, res, 61, 5);
        let hit_full = made_tex(0x1700, res, 10, 5);
        let hit_half = made_tex(0x1800, half_res, 10, 5);
        // Clear facing/colour/head_on/depth to non-zero via RTV/UAV or copy so pixels aren't early-out sky!
        let fill_const = |tex: &ID3D12Resource, fmt: DXGI_FORMAT, sz: [u32; 2], pixel: &[u8]| {
            let bpp = pixel.len() as u32;
            let row = (sz[0] * bpp).next_multiple_of(256);
            let mut row_bytes = vec![0u8; row as usize];
            for x in 0..sz[0] as usize {
                row_bytes[x * pixel.len()..(x + 1) * pixel.len()].copy_from_slice(pixel);
            }
            let mut all = Vec::with_capacity((row * sz[1]) as usize);
            for _ in 0..sz[1] {
                all.extend_from_slice(&row_bytes);
            }
            let up = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, all.len() as u64, D3D12_RESOURCE_FLAG_NONE);
            gpu.write_buffer(&up, 0, &all);
            gpu.copy_rows(tex, &up, fmt, sz, row, true);
        };
        fill_const(&colour_g.resource, DXGI_FORMAT_R8G8B8A8_UNORM, res, &[200, 100, 50, 255]);
        // facing: r = smoothness 0xD8 (roughness 0.15 < 0.48), gba = valid oct normal
        fill_const(&facing_g.resource, DXGI_FORMAT_R8G8B8A8_UNORM, res, &[0xD8, 0xFF, 0x0F, 0x80]);
        fill_const(&head_on_g.resource, DXGI_FORMAT_R8G8B8A8_UNORM, res, &[128, 128, 128, 255]);
        fill_const(&depth_g.resource, DXGI_FORMAT_R32_TYPELESS, res, &0.01f32.to_le_bytes());
        fill_const(&color_hdr.resource, DXGI_FORMAT_R16G16B16A16_FLOAT, res, &[0x00, 0x3C, 0x00, 0x3C, 0x00, 0x3C, 0x00, 0x3C]);
        fill_const(&hit_full.resource, DXGI_FORMAT_R16G16B16A16_FLOAT, res, &[0x00, 0x49, 0, 0, 0, 0, 0, 0]);
        fill_const(&hit_half.resource, DXGI_FORMAT_R16G16B16A16_FLOAT, half_res, &[0x00, 0x49, 0, 0, 0, 0, 0, 0]);

        // Timestamp helper
        let qheap: ID3D12QueryHeap = unsafe {
            let mut h = None;
            gpu.device.CreateQueryHeap(&D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: 64, NodeMask: 0 }, &mut h).unwrap();
            h.unwrap()
        };
        let qbuf = committed(&gpu.device, D3D12_HEAP_TYPE_READBACK, 512, D3D12_RESOURCE_FLAG_NONE);
        let freq = unsafe {
            let q: ID3D12CommandQueue = gpu.device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default()).unwrap();
            q.GetTimestampFrequency().unwrap() as f64 / 1000.0
        };
        let time_op = |iters: u32, f: &mut dyn FnMut(&ID3D12GraphicsCommandList7)| -> f64 {
            let mut times = Vec::new();
            for i in 0..(iters + 5) {
                gpu.run(|list| {
                    unsafe { list.EndQuery(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, 0) };
                    f(list);
                    unsafe {
                        list.EndQuery(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, 1);
                        list.ResolveQueryData(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, 0, 2, &qbuf, 0);
                    }
                });
                let mut ptr = std::ptr::null_mut();
                unsafe { qbuf.Map(0, None, Some(&mut ptr)).unwrap() };
                let pair = unsafe { *(ptr as *const [u64; 2]) };
                unsafe { qbuf.Unmap(0, None) };
                if i >= 5 {
                    times.push((pair[1].saturating_sub(pair[0])) as f64 / freq);
                }
            }
            times.sort_by(|a, b| a.partial_cmp(b).unwrap());
            times[times.len() / 2]
        };

        // 1. Benchmark guides.dxil in 3 configurations
        let mut found = crate::render::rr::Found::for_bench([colour_g.clone(), facing_g.clone(), head_on_g.clone()], depth_g.clone(), None);
        let beside = crate::render::rr::Beside { color: &color_hdr, masks: [Some(&light_m), None], planes: [1000.0, 0.1], inverted: true };
        let ms_no_hit = time_op(20, &mut |list| { let _ = crate::render::rr::guides(&gpu.device, list, &found, res, &beside).unwrap(); });
        found = crate::render::rr::Found::for_bench([colour_g.clone(), facing_g.clone(), head_on_g.clone()], depth_g.clone(), Some((hit_half.resource.clone(), DXGI_FORMAT_R16G16B16A16_FLOAT, half_res)));
        let ms_half_hit = time_op(20, &mut |list| { let _ = crate::render::rr::guides(&gpu.device, list, &found, res, &beside).unwrap(); });
        found = crate::render::rr::Found::for_bench([colour_g.clone(), facing_g.clone(), head_on_g.clone()], depth_g.clone(), Some((hit_full.resource.clone(), DXGI_FORMAT_R16G16B16A16_FLOAT, res)));
        let ms_full_hit = time_op(20, &mut |list| { let _ = crate::render::rr::guides(&gpu.device, list, &found, res, &beside).unwrap(); });
        println!("BENCH guides.dxil @ 2560x1440 (glossy): no_hit={ms_no_hit:.3} ms | half_hit={ms_half_hit:.3} ms | full_hit={ms_full_hit:.3} ms");

        // 2. Benchmark NGX DLSS SR (E, K) and DLSS RR (A..=E) at 2560x1440 Native DLAA
        let motion = texture(&gpu, res, DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE);
        let output = texture(&gpu, res, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        let of = Create {
            raw_flags: (1 << 0) | (1 << 3) | (1 << 5),
            hdr: true,
            full_size_motion: false,
            jittered_motion: false,
            depth_inverted: true,
            auto_exposure: true,
            most_render: res,
            most_output: res,
        };
        let mut guides_out = None;
        gpu.run(|list| guides_out = Some(crate::render::rr::guides(&gpu.device, list, &found, res, &beside).unwrap()));
        let guides_out = guides_out.unwrap();

        for (name, preset) in [("SR-E (CNN)", PRESET_E), ("SR-K (Trans)", PRESET_K)] {
            let mut feat = None;
            gpu.run(|list| feat = Some(ngx.feature(list, &of, res, res, preset).unwrap()));
            let feat = feat.unwrap();
            let mut first = true;
            let ms = time_op(20, &mut |list| {
                let pic = Picture {
                    colour: &color_hdr.resource, depth: &depth_g.resource, motion: &motion, exposure: None, output: &output,
                    jitter: [0.0; 2], motion_scale: [1.0; 2], render: res, pre_exposure: 1.0, frame_ms: 16.0, reset: first,
                };
                first = false;
                feat.evaluate(list, &pic).unwrap();
            });
            println!("BENCH NGX {name:14} @ 2560x1440 DLAA: {ms:.3} ms");
        }
        for (name, preset) in [("RR-A", 1u32), ("RR-B", 2), ("RR-C", 3), ("RR-D (Trans1)", 4), ("RR-E (Trans2)", 5)] {
            let mut feat = None;
            gpu.run(|list| feat = ngx.rr_feature(list, &of, res, res, preset, true).ok());
            let Some(feat) = feat else { println!("BENCH NGX {name}: unsupported"); continue };
            let mut first = true;
            let ms = time_op(20, &mut |list| {
                let pic = Picture {
                    colour: guides_out.color.as_ref().unwrap_or(&color_hdr.resource), depth: &depth_g.resource, motion: &motion, exposure: None, output: &output,
                    jitter: [0.0; 2], motion_scale: [1.0; 2], render: res, pre_exposure: 1.0, frame_ms: 16.0, reset: first,
                };
                first = false;
                feat.evaluate_rr(list, &pic, &found, &guides_out).unwrap();
            });
            println!("BENCH NGX {name:14} @ 2560x1440 DLAA: {ms:.3} ms");
        }
    }
}

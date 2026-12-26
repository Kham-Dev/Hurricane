//! AMD FidelityFX SDK DX12 runtime loader shared by FSR Super Resolution (`dlss::fsr`)
//! and FSR Frame Generation (`fsrfg`).
//!
//! Loads `amd_fidelityfx_loader_dx12.dll` (and sibling `amd_fidelityfx_upscaler_dx12.dll` /
//! `amd_fidelityfx_framegeneration_dx12.dll`) from `bin\fsr\` or `LARP_FSR_PATH`.
use std::ffi::{CStr, c_void};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use windows::Win32::Graphics::Direct3D12::{
    D3D12_RESOURCE_DIMENSION_TEXTURE1D, D3D12_RESOURCE_DIMENSION_TEXTURE2D,
    D3D12_RESOURCE_DIMENSION_TEXTURE3D, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
    D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_FLAGS, ID3D12Device, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

pub const OK: u32 = 0;

pub const QUERY_GET_VERSIONS: u64 = 4;
pub const OVERRIDE_VERSION: u64 = 5;
pub const QUERY_GET_PROVIDER_VERSION: u64 = 6;
pub const CREATE_BACKEND_DX12: u64 = 0x0000_0002;
pub const CREATE_UPSCALE: u64 = 0x0001_0000;
pub const DISPATCH_UPSCALE: u64 = 0x0001_0001;
pub const QUERY_UPSCALE_JITTER_PHASE_COUNT: u64 = 0x0001_0004;
pub const QUERY_UPSCALE_JITTER_OFFSET: u64 = 0x0001_0005;
pub const QUERY_UPSCALE_GPU_MEMORY: u64 = 0x0001_0008;
pub const CREATE_UPSCALE_VERSION: u64 = 0x0001_000B;
pub const CREATE_FRAMEGENERATION: u64 = 0x0002_0001;
pub const CONFIGURE_FRAMEGENERATION: u64 = 0x0002_0002;
pub const DISPATCH_FRAMEGENERATION: u64 = 0x0002_0003;
pub const CONFIGURE_FRAMEGENERATION_DISTORTION: u64 = 0x0002_0008;
pub const DISPATCH_FRAMEGENERATION_PREPARE_V2: u64 = 0x0002_000C;
pub const CREATE_FRAMEGENERATION_VERSION: u64 = 0x0002_000E;

pub const STATE_UNORDERED_ACCESS: u32 = 1 << 1;
pub const STATE_COMPUTE_READ: u32 = 1 << 2;

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct ResourceDescription {
    pub kind: u32,
    pub format: u32,
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    pub mip_count: u32,
    pub flags: u32,
    pub usage: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct Resource {
    pub resource: *mut c_void,
    pub description: ResourceDescription,
    pub state: u32,
}

impl Resource {
    pub const NONE: Resource = Resource {
        resource: std::ptr::null_mut(),
        description: ResourceDescription {
            kind: 0,
            format: 0,
            width: 0,
            height: 0,
            depth: 0,
            mip_count: 0,
            flags: 0,
            usage: 0,
        },
        state: 0,
    };
}

const _: () = assert!(size_of::<Resource>() == 48);

pub fn surface_format(format: DXGI_FORMAT) -> u32 {
    match format {
        DXGI_FORMAT_R32G32B32A32_TYPELESS => 1,
        DXGI_FORMAT_R32G32B32A32_UINT => 2,
        DXGI_FORMAT_R32G32B32A32_FLOAT => 3,
        DXGI_FORMAT_R16G16B16A16_FLOAT => 4,
        DXGI_FORMAT_R32G32_FLOAT => 6,
        DXGI_FORMAT_X32_TYPELESS_G8X24_UINT | DXGI_FORMAT_X24_TYPELESS_G8_UINT | DXGI_FORMAT_R8_UINT => 7,
        DXGI_FORMAT_R24G8_TYPELESS | DXGI_FORMAT_D24_UNORM_S8_UINT | DXGI_FORMAT_R24_UNORM_X8_TYPELESS | DXGI_FORMAT_R32_UINT => 8,
        DXGI_FORMAT_R8G8B8A8_TYPELESS => 9,
        DXGI_FORMAT_R8G8B8A8_UNORM => 10,
        DXGI_FORMAT_R8G8B8A8_SNORM => 11,
        DXGI_FORMAT_R8G8B8A8_UNORM_SRGB => 12,
        DXGI_FORMAT_B8G8R8A8_TYPELESS => 13,
        DXGI_FORMAT_B8G8R8A8_UNORM => 14,
        DXGI_FORMAT_B8G8R8A8_UNORM_SRGB => 15,
        DXGI_FORMAT_R11G11B10_FLOAT => 16,
        DXGI_FORMAT_R10G10B10A2_UNORM => 17,
        DXGI_FORMAT_R16G16_FLOAT => 18,
        DXGI_FORMAT_R16G16_UINT => 19,
        DXGI_FORMAT_R16_FLOAT => 21,
        DXGI_FORMAT_R16_UINT => 22,
        DXGI_FORMAT_D16_UNORM | DXGI_FORMAT_R16_UNORM => 23,
        DXGI_FORMAT_R16_SNORM => 24,
        DXGI_FORMAT_R8_UNORM | DXGI_FORMAT_A8_UNORM => 25,
        DXGI_FORMAT_R8G8_UNORM => 26,
        DXGI_FORMAT_R8G8_UINT => 27,
        DXGI_FORMAT_R32G8X24_TYPELESS
        | DXGI_FORMAT_D32_FLOAT_S8X24_UINT
        | DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS
        | DXGI_FORMAT_D32_FLOAT
        | DXGI_FORMAT_R32_FLOAT => 28,
        DXGI_FORMAT_R9G9B9E5_SHAREDEXP => 29,
        DXGI_FORMAT_R16G16B16A16_TYPELESS => 30,
        DXGI_FORMAT_R32G32_TYPELESS => 31,
        DXGI_FORMAT_R10G10B10A2_TYPELESS => 32,
        DXGI_FORMAT_R16G16_TYPELESS => 33,
        DXGI_FORMAT_R16_TYPELESS => 34,
        DXGI_FORMAT_R8_TYPELESS => 35,
        DXGI_FORMAT_R8G8_TYPELESS => 36,
        DXGI_FORMAT_R32_TYPELESS => 37,
        DXGI_FORMAT_R8_SNORM => 39,
        _ => 0,
    }
}

fn usage_of(format: DXGI_FORMAT, flags: D3D12_RESOURCE_FLAGS) -> u32 {
    const DEPTH_TARGET: u32 = 1 << 2;
    const STENCIL_TARGET: u32 = 1 << 5;
    const UAV: u32 = 1 << 1;
    let mut usage = match format {
        DXGI_FORMAT_D16_UNORM | DXGI_FORMAT_D32_FLOAT => DEPTH_TARGET,
        DXGI_FORMAT_D24_UNORM_S8_UINT | DXGI_FORMAT_D32_FLOAT_S8X24_UINT => DEPTH_TARGET | STENCIL_TARGET,
        _ => 0,
    };
    if flags.contains(D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL) {
        usage |= match format {
            DXGI_FORMAT_R24G8_TYPELESS | DXGI_FORMAT_R32G8X24_TYPELESS => DEPTH_TARGET | STENCIL_TARGET,
            _ => DEPTH_TARGET,
        };
    }
    if flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS) {
        usage |= UAV;
    }
    usage
}

pub fn resource(texture: &ID3D12Resource, state: u32) -> Resource {
    // SAFETY: live D3D12 resource.
    let desc = unsafe { texture.GetDesc() };
    let kind = match (desc.Dimension, desc.DepthOrArraySize) {
        (D3D12_RESOURCE_DIMENSION_TEXTURE1D, _) => 1,
        (D3D12_RESOURCE_DIMENSION_TEXTURE2D, 6) => 3,
        (D3D12_RESOURCE_DIMENSION_TEXTURE2D, _) => 2,
        (D3D12_RESOURCE_DIMENSION_TEXTURE3D, _) => 4,
        _ => 0,
    };
    Resource {
        resource: texture.as_raw(),
        description: ResourceDescription {
            kind,
            format: surface_format(desc.Format),
            width: desc.Width as u32,
            height: desc.Height,
            depth: u32::from(desc.DepthOrArraySize),
            mip_count: u32::from(desc.MipLevels),
            flags: 0,
            usage: usage_of(desc.Format, desc.Flags),
        },
        state,
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct Header {
    pub kind: u64,
    pub next: *mut Header,
}

impl Header {
    pub const fn new(kind: u64) -> Self {
        Self { kind, next: std::ptr::null_mut() }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct BackendDx12 {
    pub header: Header,
    pub device: *mut c_void,
}

#[repr(C)]
pub struct OverrideVersion {
    pub header: Header,
    pub id: u64,
}

#[repr(C)]
struct GetVersions {
    header: Header,
    create_desc_type: u64,
    device: *mut c_void,
    count: *mut u64,
    ids: *mut u64,
    names: *mut *const u8,
}

#[repr(C)]
struct ProviderVersion {
    header: Header,
    id: u64,
    name: *const u8,
}

pub type Context = *mut c_void;
type Create = unsafe extern "C" fn(*mut Context, *mut Header, *const c_void) -> u32;
type Destroy = unsafe extern "C" fn(*mut Context, *const c_void) -> u32;
type Configure = unsafe extern "C" fn(*mut Context, *const Header) -> u32;
type Query = unsafe extern "C" fn(*mut Context, *mut Header) -> u32;
type Dispatch = unsafe extern "C" fn(*mut Context, *const Header) -> u32;

pub struct Api {
    pub create: Create,
    pub destroy: Destroy,
    pub configure: Configure,
    pub query: Query,
    pub dispatch: Dispatch,
}

static API: OnceLock<Result<Api, String>> = OnceLock::new();

fn wide(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide().chain([0]).collect()
}

fn export(module: usize, name: &CStr) -> Result<usize, String> {
    use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
    // SAFETY: live HMODULE and NUL-terminated ASCII name.
    unsafe { GetProcAddress(module as _, name.as_ptr().cast()) }
        .map(|f| f as usize)
        .ok_or_else(|| format!("amd_fidelityfx_loader_dx12.dll has no {}", name.to_string_lossy()))
}

fn loader_path(program_dir: &Path) -> Result<PathBuf, String> {
    const DLL: &str = "amd_fidelityfx_loader_dx12.dll";
    if let Ok(dir) = std::env::var("LARP_FSR_PATH")
        && !dir.trim().is_empty()
    {
        let p = PathBuf::from(dir.trim()).join(DLL);
        if p.is_file() {
            return Ok(p);
        }
        return Err(format!("no {DLL} in LARP_FSR_PATH ({})", p.display()));
    }
    let candidates = [program_dir.join("fsr").join(DLL), program_dir.join(DLL)];
    candidates
        .into_iter()
        .find(|p| p.is_file())
        .ok_or_else(|| format!("no {DLL} in {}\\fsr", program_dir.display()))
}

/// Loads `amd_fidelityfx_loader_dx12.dll` once and caches its function table.
pub fn load(program_dir: &Path) -> Result<&'static Api, String> {
    API.get_or_init(|| {
        use windows_sys::Win32::System::LibraryLoader::{LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW};
        let path = loader_path(program_dir)?;
        let w = wide(&path);
        // SAFETY: NUL-terminated path; altered search path loads sibling upscaler/FG DLLs from the same folder.
        let module = unsafe { LoadLibraryExW(w.as_ptr(), std::ptr::null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH) };
        if module.is_null() {
            return Err(format!("could not load {}: {}", path.display(), std::io::Error::last_os_error()));
        }
        let m = module as usize;
        // SAFETY: signatures match `ffx_api.h`.
        let api = unsafe {
            Api {
                create: std::mem::transmute::<usize, Create>(export(m, c"ffxCreateContext")?),
                destroy: std::mem::transmute::<usize, Destroy>(export(m, c"ffxDestroyContext")?),
                configure: std::mem::transmute::<usize, Configure>(export(m, c"ffxConfigure")?),
                query: std::mem::transmute::<usize, Query>(export(m, c"ffxQuery")?),
                dispatch: std::mem::transmute::<usize, Dispatch>(export(m, c"ffxDispatch")?),
            }
        };
        tracing::info!(path = %path.display(), "FidelityFX: runtime loaded");
        Ok(api)
    })
    .as_ref()
    .map_err(Clone::clone)
}

pub fn api() -> Option<&'static Api> {
    API.get().and_then(|r| r.as_ref().ok())
}

pub fn backend(device: &ID3D12Device) -> BackendDx12 {
    BackendDx12 { header: Header::new(CREATE_BACKEND_DX12), device: device.as_raw() }
}

pub fn device_removed(device: &ID3D12Device) -> bool {
    // SAFETY: plain read-only query.
    unsafe { device.GetDeviceRemovedReason() }.is_err()
}

pub fn versions(device: &ID3D12Device, create_desc_type: u64) -> Vec<(u64, String)> {
    let Some(api) = api() else { return Vec::new() };
    if device_removed(device) {
        return Vec::new();
    }
    let mut count = 0u64;
    let mut q = GetVersions {
        header: Header::new(QUERY_GET_VERSIONS),
        create_desc_type,
        device: device.as_raw(),
        count: &mut count,
        ids: std::ptr::null_mut(),
        names: std::ptr::null_mut(),
    };
    // SAFETY: valid query descriptor with null context.
    if unsafe { (api.query)(std::ptr::null_mut(), &mut q.header) } != OK || count == 0 || device_removed(device) {
        return Vec::new();
    }
    let mut ids = vec![0u64; count as usize];
    let mut names = vec![std::ptr::null::<u8>(); count as usize];
    q.ids = ids.as_mut_ptr();
    q.names = names.as_mut_ptr();
    // SAFETY: buffers sized to `count`.
    if unsafe { (api.query)(std::ptr::null_mut(), &mut q.header) } != OK {
        return Vec::new();
    }
    ids.iter()
        .zip(&names)
        .take(count as usize)
        .map(|(&id, &name)| {
            let text = if name.is_null() {
                "?".to_owned()
            } else {
                // SAFETY: NUL-terminated string owned by runtime.
                unsafe { CStr::from_ptr(name.cast()) }.to_string_lossy().into_owned()
            };
            (id, text)
        })
        .collect()
}

pub fn provider(context: &mut Context) -> Option<String> {
    let api = api()?;
    let mut q = ProviderVersion { header: Header::new(QUERY_GET_PROVIDER_VERSION), id: 0, name: std::ptr::null() };
    // SAFETY: live context created by runtime.
    if unsafe { (api.query)(context, &mut q.header) } != OK || q.name.is_null() {
        return None;
    }
    // SAFETY: NUL-terminated string owned by runtime.
    Some(unsafe { CStr::from_ptr(q.name.cast()) }.to_string_lossy().into_owned())
}

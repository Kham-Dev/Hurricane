//! Per-frame player-vehicle mask generator for FSR Frame Generation ([`super::between_passes`]).
//!
//! The engine marks all vehicles uniformly in the stencil buffer beside depth. This 7-pass compute
//! chain (`shaders/between_car.hlsl`) isolates the chase-camera vehicle by anchoring on near-static
//! vehicle body pixels near screen-bottom-center, flood-filling across continuous depth, and writing
//! an `R16G16_FLOAT` distortion field whose tiny sub-half-pixel signals tell our patched FidelityFX
//! disocclusion and interpolation passes to preserve the vehicle and its under-car contact shadow.
use std::mem::ManuallyDrop;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use crate::d3d::err;

const CODE: [&[u8]; 7] = [
    include_bytes!("../../shaders/between_car_0.dxil"),
    include_bytes!("../../shaders/between_car_1.dxil"),
    include_bytes!("../../shaders/between_car_2.dxil"),
    include_bytes!("../../shaders/between_car_3.dxil"),
    include_bytes!("../../shaders/between_car_4.dxil"),
    include_bytes!("../../shaders/between_car_5.dxil"),
    include_bytes!("../../shaders/between_car_6.dxil"),
];

const NEAREST: usize = 0;
const MARK: usize = 1;
const ROWS: usize = 2;
const COLUMNS: usize = 3;
const FIELD: usize = 4;
const BOX: usize = 5;
const UNDER: usize = 6;

const SPREADS: usize = 4;
const LONGEST: u32 = 4096;

/// Four SRVs + four UAVs per frame slot.
const VIEWS: u32 = 8;
/// Ring slots covering more than the maximum in-flight frames on either queue.
const FRAMES: u32 = 16;

/// Engine stencil bits for vehicles and vehicle bodies.
const VEHICLE: u32 = 0x40;
const BODY: [u32; 2] = [0x43, 0x42];

/// Upscaler flag bits matching `fsrfg.rs` (`MOTION_VECTORS_AT_OUTPUT`, `DEPTH_INVERTED`).
const LARGE_MOTION: u32 = 1 << 1;
pub(crate) const INVERTED: u32 = 1 << 3;

#[repr(C)]
struct Settings {
    render: [u32; 2],
    motion_size: [u32; 2],
    motion_scale: [f32; 2],
    vehicle: u32,
    body: [u32; 2],
    inverted: u32,
    before: u32,
    unit: f32,
    zone: f32,
    zoom: f32,
    follow_share: f32,
    foot_share: f32,
}
const WORDS: u32 = (size_of::<Settings>() / 4) as u32;
const _: () = assert!(WORDS == 16);

/// Max share of road motion a chase-camera vehicle may have to be identified without history
/// (`LARP_FG_CAR_FOLLOW=0` disables).
const FOLLOWED: f32 = 0.25;

fn followed() -> f32 {
    static SHARE: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *SHARE.get_or_init(|| if std::env::var("LARP_FG_CAR_FOLLOW").is_ok_and(|v| v.trim() == "0") { 0.0 } else { FOLLOWED })
}

/// Max share of ground motion the on-foot player may have for shadow-zone masking
/// (`LARP_FG_FOOT_FIX=0` disables).
const ON_FOOT: f32 = 0.25;

fn on_foot() -> f32 {
    static SHARE: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *SHARE.get_or_init(|| if std::env::var("LARP_FG_FOOT_FIX").is_ok_and(|v| v.trim() == "0") { 0.0 } else { ON_FOOT })
}

/// Per-frame inputs for vehicle detection. Both `depth` and `motion` must already be in
/// `D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE`.
pub(crate) struct Of<'a> {
    pub(crate) depth: &'a ID3D12Resource,
    pub(crate) motion: &'a ID3D12Resource,
    pub(crate) render: [u32; 2],
    pub(crate) motion_scale: [f32; 2],
    pub(crate) flags: u32,
    /// Vertical field of view in radians.
    pub(crate) angle: f32,
    pub(crate) reset: bool,
}

fn unit([width, height]: [u32; 2]) -> f32 {
    0.49 / width.max(height).max(1) as f32
}

fn zoom(before: Option<f32>, now: f32) -> f32 {
    before.filter(|_| sound(now)).map_or(1.0, |before| ((before / 2.0).tan() / (now / 2.0).tan()).clamp(0.9, 1.1))
}

fn sound(angle: f32) -> bool {
    angle > 0.01 && angle < 3.1
}

fn planes(format: DXGI_FORMAT) -> Option<[DXGI_FORMAT; 2]> {
    match format {
        DXGI_FORMAT_R32G8X24_TYPELESS | DXGI_FORMAT_D32_FLOAT_S8X24_UINT => {
            Some([DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS, DXGI_FORMAT_X32_TYPELESS_G8X24_UINT])
        }
        DXGI_FORMAT_R24G8_TYPELESS | DXGI_FORMAT_D24_UNORM_S8_UINT => {
            Some([DXGI_FORMAT_R24_UNORM_X8_TYPELESS, DXGI_FORMAT_X24_TYPELESS_G8_UINT])
        }
        _ => None,
    }
}

fn motion_format(format: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    match format {
        DXGI_FORMAT_R16G16_TYPELESS | DXGI_FORMAT_R16G16_FLOAT => Some(DXGI_FORMAT_R16G16_FLOAT),
        DXGI_FORMAT_R32G32_TYPELESS | DXGI_FORMAT_R32G32_FLOAT => Some(DXGI_FORMAT_R32G32_FLOAT),
        _ => None,
    }
}

fn make_uav_tex(device: &ID3D12Device, size: [u32; 2], format: DXGI_FORMAT) -> Result<ID3D12Resource, String> {
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Alignment: 0,
        Width: u64::from(size[0]),
        Height: size[1],
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    };
    let mut out: Option<ID3D12Resource> = None;
    // SAFETY: plain default-heap 2D UAV texture starting in COMMON state (zero-initialized by D3D12).
    unsafe {
        device
            .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut out)
            .map_err(err("car-mask UAV texture"))?;
    }
    out.ok_or_else(|| "car-mask UAV texture null".into())
}

fn transition(tex: &ID3D12Resource, before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                // SAFETY: borrowed pointer valid for the command list recording.
                pResource: unsafe { std::mem::transmute_copy(tex) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }
}

fn uav_barrier() -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER { pResource: ManuallyDrop::new(None) }),
        },
    }
}

struct Textures {
    size: [u32; 2],
    marks: [ID3D12Resource; 2],
    nearest: ID3D12Resource,
    edges: ID3D12Resource,
    field: ID3D12Resource,
}

impl Textures {
    fn new(device: &ID3D12Device, size: [u32; 2]) -> Result<Textures, String> {
        if size.iter().any(|&s| s == 0 || s > LONGEST) {
            return Err(format!("render size {size:?} outside supported car-mask bounds"));
        }
        let words = DXGI_FORMAT_R32_UINT;
        Ok(Textures {
            size,
            marks: [make_uav_tex(device, size, words)?, make_uav_tex(device, size, words)?],
            nearest: make_uav_tex(device, [size[0].max(size[1]), 3], words)?,
            edges: make_uav_tex(device, [8, 1], words)?,
            field: make_uav_tex(device, size, DXGI_FORMAT_R16G16_FLOAT)?,
        })
    }
}

/// Persistent GPU state for per-frame player-vehicle mask generation.
pub(crate) struct Car {
    signature: ID3D12RootSignature,
    states: Vec<ID3D12PipelineState>,
    views: ID3D12DescriptorHeap,
    step: u32,
    textures: Option<Textures>,
    gone: Vec<(u32, Textures)>,
    frame: u32,
    before: bool,
    angle: Option<f32>,
}

// SAFETY: D3D12 interfaces are free-threaded; accessed under `fsrfg::GEN`.
unsafe impl Send for Car {}

impl Car {
    pub(crate) fn new(device: &ID3D12Device) -> Result<Car, String> {
        // SAFETY: creating root signature, compute PSOs, and shader-visible CBV/SRV/UAV descriptor heap from embedded signed DXILs.
        unsafe {
            let signature: ID3D12RootSignature = device.CreateRootSignature(0, CODE[0]).map_err(err("car-mask root signature"))?;
            let state = |code: &[u8]| {
                let mut desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: ManuallyDrop::new(Some(signature.clone())),
                    CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                    ..Default::default()
                };
                let made = device.CreateComputePipelineState::<ID3D12PipelineState>(&desc);
                ManuallyDrop::drop(&mut desc.pRootSignature);
                made.map_err(err("car-mask compute PSO"))
            };
            let states = CODE.iter().map(|code| state(code)).collect::<Result<Vec<_>, _>>()?;
            let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
            let desc = D3D12_DESCRIPTOR_HEAP_DESC {
                Type: kind,
                NumDescriptors: VIEWS * FRAMES,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            };
            let views = device.CreateDescriptorHeap(&desc).map_err(err("car-mask descriptor heap"))?;
            let step = device.GetDescriptorHandleIncrementSize(kind);
            Ok(Car { signature, states, views, step, textures: None, gone: Vec::new(), frame: 0, before: false, angle: None })
        }
    }

    /// Runs the 7-pass vehicle detector on `list` using legacy `ResourceBarrier`s so it composes cleanly
    /// with FidelityFX FG on the same command list.
    ///
    /// Returns `&t.field` transitioned to `D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE`; caller MUST
    /// transition it back to `D3D12_RESOURCE_STATE_COMMON` after FidelityFX FG dispatch completes.
    ///
    /// # Safety
    /// `list` is an open graphics/compute command list, `of.depth` and `of.motion` are already in
    /// `D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE`, and all resources stay alive until GPU completion.
    pub(crate) unsafe fn find(&mut self, device: &ID3D12Device, list: &ID3D12GraphicsCommandList7, of: &Of<'_>) -> Result<ID3D12Resource, String> {
        // SAFETY: querying live D3D12 resources.
        let (depth, moved) = unsafe { (of.depth.GetDesc(), of.motion.GetDesc()) };
        let [depth_as, stencil_as] = planes(depth.Format).ok_or_else(|| format!("depth format {} has no stencil plane", depth.Format.0))?;
        let motion_as = motion_format(moved.Format).ok_or_else(|| format!("unsupported motion format {}", moved.Format.0))?;
        let motion_size = if of.flags & LARGE_MOTION != 0 { [moved.Width as u32, moved.Height] } else { of.render };
        let holds = |d: &D3D12_RESOURCE_DESC, [width, height]: [u32; 2]| d.Width >= width.into() && d.Height >= height;
        if !holds(&depth, of.render) || !holds(&moved, motion_size) {
            return Err(format!("frame textures smaller than render size ({:?})", of.render));
        }
        self.frame = self.frame.wrapping_add(1);
        self.gone.retain(|(until, _)| *until != self.frame);
        if let Some(old) = self.textures.take_if(|t| t.size != of.render) {
            self.gone.push((self.frame.wrapping_add(FRAMES), old));
        }
        if self.textures.is_none() {
            self.textures = Some(Textures::new(device, of.render)?);
            (self.before, self.angle) = (false, None);
        }
        if of.reset {
            (self.before, self.angle) = (false, None);
        }
        let settings = Settings {
            render: of.render,
            motion_size,
            motion_scale: of.motion_scale,
            vehicle: VEHICLE,
            body: BODY,
            inverted: u32::from(of.flags & INVERTED != 0),
            before: u32::from(self.before),
            unit: unit(of.render),
            zone: 1.0 / of.render[0].max(of.render[1]) as f32,
            zoom: zoom(self.angle, of.angle),
            follow_share: followed(),
            foot_share: on_foot(),
        };
        (self.before, self.angle) = (true, sound(of.angle).then_some(of.angle));
        let t = self.textures.as_ref().ok_or("no textures")?;
        let (now, last) = (&t.marks[(self.frame & 1) as usize], &t.marks[((self.frame & 1) ^ 1) as usize]);
        let at = (self.frame % FRAMES) * VIEWS * self.step;
        // SAFETY: descriptor slot is unused by in-flight frames; resource transitions match exact D3D12 state.
        unsafe {
            let first = self.views.GetCPUDescriptorHandleForHeapStart().ptr + at as usize;
            let place = |n: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: first + (n * self.step) as usize };
            for (n, texture, format, plane) in [
                (0, of.depth, stencil_as, 1),
                (1, of.motion, motion_as, 0),
                (2, of.depth, depth_as, 0),
                (3, last, DXGI_FORMAT_R32_UINT, 0),
            ] {
                let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: format,
                    ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                        Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, PlaneSlice: plane, ..Default::default() },
                    },
                };
                device.CreateShaderResourceView(texture, Some(&desc), place(n));
            }
            let written = [now, &t.field, &t.nearest, &t.edges];
            for (n, texture) in (4..).zip(written) {
                device.CreateUnorderedAccessView(texture, None::<&ID3D12Resource>, None, place(n));
            }
            let pre = [
                transition(last, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                transition(now, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
                transition(&t.field, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
                transition(&t.nearest, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
                transition(&t.edges, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            ];
            list.ResourceBarrier(&pre);
            list.SetDescriptorHeaps(&[Some(self.views.clone())]);
            list.SetComputeRootSignature(&self.signature);
            list.SetComputeRoot32BitConstants(0, WORDS, (&raw const settings).cast(), 0);
            list.SetComputeRootDescriptorTable(
                1,
                D3D12_GPU_DESCRIPTOR_HANDLE { ptr: self.views.GetGPUDescriptorHandleForHeapStart().ptr + u64::from(at) },
            );
            let tiles = of.render.map(|s| s.div_ceil(8));
            let uav = [uav_barrier()];
            let run = |pass: usize, [x, y]: [u32; 2]| {
                list.SetPipelineState(&self.states[pass]);
                list.Dispatch(x, y, 1);
                list.ResourceBarrier(&uav);
            };
            run(NEAREST, tiles);
            run(MARK, tiles);
            for _ in 0..SPREADS {
                run(ROWS, [of.render[1], 1]);
                run(COLUMNS, [of.render[0], 1]);
            }
            for pass in [BOX, UNDER, FIELD] {
                run(pass, tiles);
            }
            let post = [
                transition(last, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COMMON),
                transition(now, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON),
                transition(&t.nearest, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON),
                transition(&t.edges, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON),
                transition(&t.field, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
            ];
            list.ResourceBarrier(&post);
        }
        Ok(t.field.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::super::testgpu::Gpu;
    use super::*;

    #[test]
    fn embedded_car_shaders_are_valid_dxbc() {
        for (i, code) in CODE.iter().enumerate() {
            assert!(code.starts_with(b"DXBC"), "pass {i} missing DXBC header");
            assert_eq!(u32::from_le_bytes(code[24..28].try_into().unwrap()) as usize, code.len(), "pass {i} length mismatch");
        }
    }

    #[test]
    fn zoom_and_format_helpers_cover_depth_stencil_and_motion() {
        assert!((zoom(None, 1.0) - 1.0).abs() < 1e-6);
        assert!((zoom(Some(1.0), 1.0) - 1.0).abs() < 1e-6);
        assert!(zoom(Some(1.2), 1.0) > 1.0);
        assert!(planes(DXGI_FORMAT_R32G8X24_TYPELESS).is_some());
        assert!(planes(DXGI_FORMAT_D24_UNORM_S8_UINT).is_some());
        assert!(planes(DXGI_FORMAT_R32_FLOAT).is_none());
        assert_eq!(motion_format(DXGI_FORMAT_R16G16_TYPELESS), Some(DXGI_FORMAT_R16G16_FLOAT));
    }

    #[test]
    fn car_mask_pipeline_runs_cleanly_on_d3d12_device() {
        let Some(gpu) = Gpu::get() else { return };
        let mut car = Car::new(&gpu.device).expect("Car::new");
        let make = |format, flags| -> ID3D12Resource {
            let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: 128,
                Height: 72,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
                Flags: flags,
                ..Default::default()
            };
            let mut r: Option<ID3D12Resource> = None;
            unsafe {
                gpu.device
                    .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut r)
                    .expect("test texture");
            }
            r.unwrap()
        };
        let depth = make(DXGI_FORMAT_R32G8X24_TYPELESS, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL);
        let motion = make(DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE);
        for frame in 0..2 {
            gpu.run(|list| {
                let pre = [
                    transition(&depth, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                    transition(&motion, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                ];
                unsafe { list.ResourceBarrier(&pre) };
                let field = unsafe {
                    car.find(
                        &gpu.device,
                        list,
                        &Of {
                            depth: &depth,
                            motion: &motion,
                            render: [128, 72],
                            motion_scale: [128.0, 72.0],
                            flags: INVERTED,
                            angle: 1.0,
                            reset: frame == 0,
                        },
                    )
                }
                .expect("Car::find");
                let post = [
                    transition(&depth, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COMMON),
                    transition(&motion, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COMMON),
                    transition(&field, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COMMON),
                ];
                unsafe { list.ResourceBarrier(&post) };
            });
        }
        let complaints = gpu.complaints();
        assert!(complaints.is_empty(), "D3D12 debug complaints: {complaints:?}");
    }
}

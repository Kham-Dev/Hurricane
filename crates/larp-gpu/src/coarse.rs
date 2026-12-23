//! Adaptive Variable Rate Shading (`LARP_ADAPTIVE_VRS`, default OFF; live-toggleable
//! from F10 and the Launcher).
//!
//! Computes a 16x16 perceptual detail map from each upscaled frame and applies D3D12 Tier 2
//! image-based VRS to deferred material shading passes (excluding hair, skin, glass, eyes,
//! and sensitive materials). Works on both NVIDIA RTX 20+ (16x16 HW tiles) and AMD RDNA
//! 2/3/3.5/4 (8x8 HW tiles) with zero shader cache rebuilds.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_R8_UINT, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC,
};
use windows::core::s;

use crate::pipeline::host::HostPipeline;

const NONE: u8 = 0;
const DEFERRED_MATERIAL: u8 = 1;

/// Vertex program shared by deferred material shading passes.
const MATERIALS_VS: &str = "25ebc92075b62822";

/// Materials that always stay at full 1x1 rate (hair, skin, eyes, glass, fine detail).
const FULL_RATE_HASHES: &[&str] = &[
    "60aa3af5", "01999631", "ae6cafce", "e5a6ec76", "a9e08165", "a36c8b66", "a944b2f7", "8be3f98f",
    "6714207e", "6992feba", "a526d35f", "a4d6fe2c", "8dc057ff", "fd940a43", "c0189175", "c3b4b080",
    "05e66d0b", "e3bcc531", "2c062bc4", "7fb750dd", "a836ba3b", "60b22761", "b2b24814", "7b53bfb9",
    "bc2a04b3", "5c0525c0", "8efefcb5", "d1bab293", "677ea27c", "5a53c4e2", "a9dca163", "1dfc591b",
    "bb126ca8", "c54460b5", "c18de7d1", "4f09104d", "7f1732ff", "de68993b", "5d6f2241", "f51f10b8",
    "54d209e7", "dc17f8b8", "e6f7b6d9", "1cfc0a25", "1fa49769", "7e39ed4b", "6f6b8d4b", "2374acfc",
    "fd9018fe", "8e7bd6d0", "49e77957", "c27a93c9", "ea322c53", "2e51149d", "0e44bcc5", "cfa481f1",
    "0aabf997", "5257b845", "cf56badd", "70f21bca",
];

const ANALYSIS_TILE: u32 = 16;
const SETS: u32 = 16;
const DEFAULT_LIMIT: f32 = 7.0;

static INITIALIZED: OnceLock<()> = OnceLock::new();
static ENABLED: AtomicBool = AtomicBool::new(false);
static SUPPORTED: OnceLock<Option<u32>> = OnceLock::new();
static DRAWN: AtomicU64 = AtomicU64::new(0);

fn init_env() {
    INITIALIZED.get_or_init(|| {
        let on = matches!(
            std::env::var("LARP_ADAPTIVE_VRS")
                .ok()
                .as_deref()
                .map(|s| s.trim().to_ascii_lowercase())
                .as_deref(),
            Some("1" | "on" | "true" | "yes")
        );
        if on {
            ENABLED.store(true, Relaxed);
            tracing::info!("adaptive VRS: enabled at startup (LARP_ADAPTIVE_VRS=1)");
        }
    });
}

/// Whether Adaptive VRS is currently enabled (OFF by default unless toggled on).
#[inline]
pub fn enabled() -> bool {
    init_env();
    ENABLED.load(Relaxed)
}

/// Live-toggle Adaptive VRS from F10 or launcher settings.
pub fn set_enabled(on: bool) {
    init_env();
    let prev = ENABLED.swap(on, Relaxed);
    if prev != on {
        tracing::info!(on, "adaptive VRS: state changed");
    }
}

/// Returns hardware VRS Tier 2 tile size (`16` on NVIDIA, `8` on AMD RDNA 2+) if supported.
fn hw_tile_size(device: &ID3D12Device) -> Option<u32> {
    *SUPPORTED.get_or_init(|| {
        let mut opts = D3D12_FEATURE_DATA_D3D12_OPTIONS6::default();
        // SAFETY: live device and matching OPTIONS6 struct.
        let ok = unsafe {
            device.CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS6,
                (&raw mut opts).cast(),
                size_of_val(&opts) as u32,
            )
        };
        if ok.is_err()
            || opts.VariableShadingRateTier.0 < D3D12_VARIABLE_SHADING_RATE_TIER_2.0
            || !matches!(opts.ShadingRateImageTileSize, 8 | 16)
        {
            tracing::warn!(
                tier = opts.VariableShadingRateTier.0,
                tile = opts.ShadingRateImageTileSize,
                "adaptive VRS: GPU does not support Tier 2 VRS with 8x8 or 16x16 tiles"
            );
            return None;
        }
        tracing::info!(
            tier = opts.VariableShadingRateTier.0,
            tile = opts.ShadingRateImageTileSize,
            "adaptive VRS: Tier 2 hardware VRS ready"
        );
        Some(opts.ShadingRateImageTileSize)
    })
}

fn kind(p: &HostPipeline) -> u8 {
    *p.coarse.get_or_init(|| {
        if p.compute || p.samples != 1 {
            return NONE;
        }
        let [first, .., last] = p.stages.as_slice() else { return NONE };
        if !first.shader.hash.starts_with(MATERIALS_VS) {
            return NONE;
        }
        let ps = last.shader.hash.as_str();
        if FULL_RATE_HASHES.iter().any(|&h| ps.starts_with(h)) {
            return NONE;
        }
        DEFERRED_MATERIAL
    })
}

struct Map {
    size: [u32; 2],
    tile_div: u32,
    rate: ID3D12Resource,
    light: ID3D12Resource,
    root: ID3D12RootSignature,
    pipeline: ID3D12PipelineState,
    views: ID3D12DescriptorHeap,
    step: u32,
    turns: AtomicU32,
}

// SAFETY: D3D12 COM objects are thread-safe; access is serialized by `MAP`.
unsafe impl Send for Map {}
unsafe impl Sync for Map {}

static MAP: Mutex<Option<Map>> = Mutex::new(None);
/// Active shading-rate image handle + render dimensions for lock-free draw checks.
static LIVE_MAP: Mutex<Option<([u32; 2], ID3D12Resource)>> = Mutex::new(None);

fn committed(
    device: &ID3D12Device,
    desc: &D3D12_RESOURCE_DESC,
    state: D3D12_RESOURCE_STATES,
) -> windows::core::Result<ID3D12Resource> {
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut made = None;
    // SAFETY: live device and valid descriptions.
    unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, desc, state, None, &mut made)? };
    made.ok_or_else(windows::core::Error::empty)
}

impl Map {
    fn new(device: &ID3D12Device, size: [u32; 2], hw_tile: u32) -> windows::core::Result<Self> {
        let tile_div = ANALYSIS_TILE / hw_tile;
        let tex_w = size[0].div_ceil(ANALYSIS_TILE) * tile_div;
        let tex_h = size[1].div_ceil(ANALYSIS_TILE) * tile_div;
        let one = DXGI_SAMPLE_DESC { Count: 1, Quality: 0 };
        let rate = committed(
            device,
            &D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: u64::from(tex_w.max(1)),
                Height: tex_h.max(1),
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_R8_UINT,
                SampleDesc: one,
                Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                ..Default::default()
            },
            D3D12_RESOURCE_STATE_SHADING_RATE_SOURCE,
        )?;
        let light = committed(
            device,
            &D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: 16,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_UNKNOWN,
                SampleDesc: one,
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                ..Default::default()
            },
            D3D12_RESOURCE_STATE_COMMON,
        )?;
        let range = |kind, at| D3D12_DESCRIPTOR_RANGE {
            RangeType: kind,
            NumDescriptors: 1,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: at,
        };
        let ranges = [
            range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 0),
            range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, 1),
        ];
        let params = [
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Constants: D3D12_ROOT_CONSTANTS { ShaderRegister: 0, RegisterSpace: 0, Num32BitValues: 5 },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                        NumDescriptorRanges: ranges.len() as u32,
                        pDescriptorRanges: ranges.as_ptr(),
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_UAV,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Descriptor: D3D12_ROOT_DESCRIPTOR { ShaderRegister: 1, RegisterSpace: 0 },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
        ];
        let sampler = D3D12_STATIC_SAMPLER_DESC {
            Filter: D3D12_FILTER_MIN_MAG_LINEAR_MIP_POINT,
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            ShaderRegister: 0,
            RegisterSpace: 0,
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            ..Default::default()
        };
        let rs_desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: params.len() as u32,
            pParameters: params.as_ptr(),
            NumStaticSamplers: 1,
            pStaticSamplers: &sampler,
            Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
        };
        let cs = crate::host::compile(include_str!("coarse.hlsl"), s!("main"), s!("cs_5_1"))?;
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        // SAFETY: live device and valid COM creation descriptions.
        unsafe {
            let mut blob = None;
            D3D12SerializeRootSignature(&rs_desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)?;
            let blob = blob.ok_or_else(windows::core::Error::empty)?;
            let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            let root: ID3D12RootSignature = device.CreateRootSignature(0, bytes)?;
            let pso_desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: cs.as_ptr().cast(), BytecodeLength: cs.len() },
                ..Default::default()
            };
            let pipeline: ID3D12PipelineState = device.CreateComputePipelineState(&pso_desc)?;
            let views: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: kind,
                NumDescriptors: SETS * 2,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })?;
            Ok(Self {
                size,
                tile_div,
                rate,
                light,
                root,
                pipeline,
                views,
                step: device.GetDescriptorHandleIncrementSize(kind),
                turns: AtomicU32::new(0),
            })
        }
    }
}

/// Generates the next frame's VRS map from the finished upscaled `picture` (in `UAV` layout),
/// sized to the deferred `render` resolution. Returns `true` if GPU state was modified (caller
/// must call `state.after_foreign(list)`).
pub(crate) fn make_map(
    list: &crate::host::HostList,
    picture: Option<&ID3D12Resource>,
    render: [u32; 2],
) -> bool {
    if !enabled() || render[0] < 64 || render[1] < 64 {
        return false;
    }
    let (Some(picture), Some(host)) = (picture, crate::host::host()) else {
        return false;
    };
    let device = &host.device;
    let Some(hw_tile) = hw_tile_size(device) else {
        return false;
    };
    // SAFETY: live resource.
    let desc = unsafe { picture.GetDesc() };
    if desc.SampleDesc.Count != 1 {
        return false;
    }
    let mut guard = MAP.lock().unwrap_or_else(|e| e.into_inner());
    let needs_new = guard.as_ref().is_none_or(|m| m.size != render);
    if needs_new {
        if let Some(old) = guard.take() {
            crate::host::release_later(vec![old.rate, old.light], 0);
            crate::host::release_later(vec![old.views], 0);
        }
        match Map::new(device, render, hw_tile) {
            Ok(map) => {
                *LIVE_MAP.lock().unwrap_or_else(|e| e.into_inner()) = Some((render, map.rate.clone()));
                tracing::info!(?render, hw_tile, "adaptive VRS: built shading-rate map");
                *guard = Some(map);
            }
            Err(e) => {
                tracing::warn!(error = %e, "adaptive VRS: failed to create shading-rate map");
                return false;
            }
        }
    }
    let Some(map) = guard.as_ref() else { return false };
    let turn = map.turns.fetch_add(1, Relaxed);
    let set = (turn % SETS) * 2;
    let (cpu_base, gpu_base) = unsafe {
        (
            map.views.GetCPUDescriptorHandleForHeapStart().ptr,
            map.views.GetGPUDescriptorHandleForHeapStart().ptr,
        )
    };
    let cpu = |at: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu_base + ((set + at) * map.step) as usize };
    let read_desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: desc.Format,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() },
        },
    };
    let limit = if turn < 3 { 0.0f32 } else { DEFAULT_LIMIT };
    let words = [render[0], render[1], limit.to_bits(), turn % 3, map.tile_div];
    crate::cardzones::own(list, "layer: adaptive VRS map");
    list.flush_pending_barriers();
    let l = &list.list;
    // SAFETY: open list, live resources, valid ring-buffered descriptor slots.
    unsafe {
        device.CreateShaderResourceView(picture, Some(&read_desc), cpu(0));
        device.CreateUnorderedAccessView(&map.rate, None::<&ID3D12Resource>, None, cpu(1));
        let [there, back] = crate::barriers::around(
            picture,
            [0; 6],
            crate::barriers::LAYOUT_UNORDERED_ACCESS,
            crate::barriers::ACCESS_SHADER_RESOURCE,
        );
        crate::barriers::record_textures(l, &[there]);
        l.ResourceBarrier(&[crate::host::transition(
            &map.rate,
            D3D12_RESOURCE_STATE_SHADING_RATE_SOURCE,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        )]);
        l.SetDescriptorHeaps(&[Some(map.views.clone())]);
        l.SetComputeRootSignature(&map.root);
        l.SetPipelineState(&map.pipeline);
        l.SetComputeRoot32BitConstants(0, words.len() as u32, words.as_ptr().cast(), 0);
        l.SetComputeRootDescriptorTable(1, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: gpu_base + u64::from(set * map.step) });
        l.SetComputeRootUnorderedAccessView(2, map.light.GetGPUVirtualAddress());
        l.Dispatch(render[0].div_ceil(ANALYSIS_TILE), render[1].div_ceil(ANALYSIS_TILE), 1);
        l.ResourceBarrier(&[crate::host::transition(
            &map.rate,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_SHADING_RATE_SOURCE,
        )]);
        crate::barriers::record_textures(l, &[back]);
    }
    true
}

/// Runs `draw` with the adaptive Tier 2 VRS image bound if Adaptive VRS is active and `p`
/// is an eligible full-screen deferred material pass.
#[inline]
pub(crate) fn run(
    list: &ID3D12GraphicsCommandList7,
    p: Option<&HostPipeline>,
    view: Option<&D3D12_VIEWPORT>,
    draw: impl FnOnce(),
) {
    if !enabled() {
        return draw();
    }
    let Some(p) = p else { return draw() };
    if kind(p) == NONE {
        return draw();
    }
    let Some(v) = view else { return draw() };
    let rate_img = {
        let guard = LIVE_MAP.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .as_ref()
            .filter(|(sz, _)| {
                (v.TopLeftX, v.TopLeftY, v.Width, v.Height) == (0.0, 0.0, sz[0] as f32, sz[1] as f32)
            })
            .map(|(_, r)| r.clone())
    };
    let Some(rate_img) = rate_img else { return draw() };
    let by_map = [
        D3D12_SHADING_RATE_COMBINER_PASSTHROUGH,
        D3D12_SHADING_RATE_COMBINER_OVERRIDE,
    ];
    // SAFETY: open direct list on a Tier 2 VRS GPU; `rate_img` is in SHADING_RATE_SOURCE state.
    unsafe {
        list.RSSetShadingRateImage(&rate_img);
        list.RSSetShadingRate(D3D12_SHADING_RATE_1X1, Some(by_map.as_ptr()));
    }
    draw();
    unsafe {
        list.RSSetShadingRate(D3D12_SHADING_RATE_1X1, None);
        list.RSSetShadingRateImage(None::<&ID3D12Resource>);
    }
    let n = DRAWN.fetch_add(1, Relaxed) + 1;
    if n == 1 || n % 200_000 == 0 {
        tracing::info!(draws = n, "adaptive VRS: deferred material draws shaded via VRS map (heartbeat)");
    }
}

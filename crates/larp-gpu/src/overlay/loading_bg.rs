//! Animated randomized loading screen background shown across startup
//! (`LOADING CACHED PIPELINES` AND the `ACCOUNT PICKER` screen) until 3D
//! gameplay starts (`crate::frame::in_gameplay()`), then smoothly faded out
//! and released to 0 MB VRAM (0.00 ms gameplay cost).
//!
//! Runs inside `overlay::record` right AFTER all title planes (`whole` + `over`)
//! and right BEFORE our overlay panels (`Place::Top`, `Place::Corner`, `Place::Middle`),
//! so no game UI plane can overwrite it while `ACCOUNT PICKER (Y) PLAYER (A)`,
//! the top progress card, and F9/F10 stay razor-sharp on top.
//!
//! 100% GitHub-safe: bundles zero copyrighted assets. At runtime it loads:
//! 1. Custom full-res `.png` / `.jpg` / `.jpeg` / `.bmp` wallpapers placed in
//!    `<larp_root>\loading\` (or `LARP_LOADING_DIR`) PLUS auto-captured native
//!    full-res title loading screens in `<larp_root>\loading\native\`, shuffled
//!    randomly every launch and rendered crisp 1920x1080 edge-to-edge;
//! 2. Zero-stall async native screen harvester: while the title displays its own
//!    native loading artwork right after Account Picker, automatically captures
//!    each unique full-res screen (up to 16, de-duplicated by perceptual hash)
//!    into `<larp_root>\loading\native\` so subsequent launches cycle through
//!    the title's own loading screens during pipeline/account startup;
//! 3. Clean full-bleed 1920x1080 `<game_dir>\xbs_splash.png` on Launch #1
//!    before native screens are cached (no low-res cropped boxes);
//! 4. Built-in procedural dusk twilight gradient as final fallback.
//!
//! Disable via `LARP_LOADING_BG=0`.

use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Mutex, Once, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::s;

use crate::host::{Host, transition};

const SLIDE_W: u32 = 1920;
const SLIDE_H: u32 = 1080;
const MAX_SLIDES: usize = 16;
const MAX_NATIVE_CAPTURES: usize = 16;
/// Fast async probe cadence while our custom backdrop is active so we detect
/// the title's own native loading screens within <= 250 ms and stop our backdrop
/// permanently (the 8-point HLSL `flat_gate` already prevents overlap on frame 0).
const DETECT_PROBE_INTERVAL: Duration = Duration::from_millis(250);
/// Slower background harvest cadence once our custom backdrop has stopped
/// (only used on fresh installs with fewer than `MAX_NATIVE_CAPTURES` slides).
const CAPTURE_PROBE_INTERVAL: Duration = Duration::from_millis(2200);
const SLIDE_HOLD_SECS: f32 = 6.5;
const CROSSFADE_SECS: f32 = 1.25;
const FADE_OUT_SECS: f32 = 0.45;
const VIEW_SLOTS: u32 = 64; // 64 ring sets × 3 SRVs (snapshot, slide A, slide B) = 192 descriptors

const SOURCE: &str = r#"
Texture2D<float4> title_tex : register(t0);
Texture2D<float4> slide_a   : register(t1);
Texture2D<float4> slide_b   : register(t2);
SamplerState lin_clamp      : register(s0);

cbuffer Params : register(b0) {
    float2 pan_a;
    float  zoom_a;
    float  crossfade;
    float2 pan_b;
    float  zoom_b;
    float  master_alpha;
    float  paper_white;
    uint   flags;
    uint   _pad0;
    uint   _pad1;
};

static const float PQ_M1 = 0.1593017578125, PQ_M2 = 78.84375;
static const float PQ_C1 = 0.8359375, PQ_C2 = 18.8515625, PQ_C3 = 18.6875;
static const float3x3 BT709_TO_BT2020 = {
    0.6274039, 0.3292830, 0.0433131,
    0.0690973, 0.9195404, 0.0113623,
    0.0163914, 0.0880133, 0.8955953,
};

struct Corner {
    float4 at : SV_Position;
    float2 uv : TEXCOORD0;
};

Corner corner(uint i : SV_VertexID) {
    Corner c;
    c.uv = float2(float(i & 1), float(i >> 1)) * 2.0;
    c.at = float4(c.uv.x * 2.0 - 1.0, 1.0 - c.uv.y * 2.0, 0.0, 1.0);
    return c;
}

float3 linear_to_pq(float3 nits) {
    float3 y = saturate(nits / 10000.0);
    float3 p = pow(y, PQ_M1);
    return pow((PQ_C1 + PQ_C2 * p) / (1.0 + PQ_C3 * p), PQ_M2);
}

float3 encode_display(float3 srgb) {
    float3 c = saturate(srgb);
    if ((flags & 1u) != 0u) {
        float3 lo = c / 12.92;
        float3 hi = pow((c + 0.055) / 1.055, 2.4);
        c = lerp(hi, lo, step(c, 0.04045));
    }
    if ((flags & 2u) != 0u) {
        float3 lin2020 = mul(BT709_TO_BT2020, pow(c, 2.2)) * paper_white;
        c = linear_to_pq(lin2020);
    }
    return c;
}

float4 shade(Corner c) : SV_Target {
    float4 src = title_tex.Sample(lin_clamp, c.uv);

    // Auto-detect flat dark startup / Account Picker screen (e.g. #20202C or black):
    // probe 4 outer margins + 4 inner-quadrant points (all clear of bottom-right
    // Account Picker prompts) so full-bleed native loading screens NEVER pass
    // flat_gate even for a single frame (0-frame overlap).
    float3 p0 = title_tex.Sample(lin_clamp, float2(0.04, 0.16)).rgb;
    float3 p1 = title_tex.Sample(lin_clamp, float2(0.96, 0.16)).rgb;
    float3 p2 = title_tex.Sample(lin_clamp, float2(0.04, 0.82)).rgb;
    float3 p3 = title_tex.Sample(lin_clamp, float2(0.96, 0.48)).rgb;
    float3 p4 = title_tex.Sample(lin_clamp, float2(0.24, 0.28)).rgb;
    float3 p5 = title_tex.Sample(lin_clamp, float2(0.76, 0.28)).rgb;
    float3 p6 = title_tex.Sample(lin_clamp, float2(0.24, 0.72)).rgb;
    float3 p7 = title_tex.Sample(lin_clamp, float2(0.76, 0.72)).rgb;
    float3 bg = (p0 + p1 + p2 + p3 + p4 + p5 + p6 + p7) * 0.125;
    float spread = max(
        max(max(length(p0 - bg), length(p1 - bg)), max(length(p2 - bg), length(p3 - bg))),
        max(max(length(p4 - bg), length(p5 - bg)), max(length(p6 - bg), length(p7 - bg)))
    );
    float bg_max = max(bg.r, max(bg.g, bg.b));

    // Only replace genuinely flat dark screens; pass native title loading screens & 3D scenes straight through!
    float flat_gate = (1.0 - smoothstep(0.025, 0.075, spread)) * (1.0 - smoothstep(0.28, 0.40, bg_max));
    if (flat_gate <= 0.001 || master_alpha <= 0.001) {
        return src;
    }

    float2 uv_a = clamp((c.uv - 0.5) / max(zoom_a, 0.5) + 0.5 + pan_a, 0.002, 0.998);
    float2 uv_b = clamp((c.uv - 0.5) / max(zoom_b, 0.5) + 0.5 + pan_b, 0.002, 0.998);
    float3 col_a = slide_a.Sample(lin_clamp, uv_a).rgb;
    float3 col_b = slide_b.Sample(lin_clamp, uv_b).rgb;
    float3 art = lerp(col_a, col_b, smoothstep(0.0, 1.0, crossfade));

    // Subtle cinematic vignette + top/bottom-right readability scrim for progress bar & Account Picker.
    float2 d = (c.uv - 0.5) * float2(1.12, 1.12);
    float vig = 1.0 - smoothstep(0.42, 1.02, dot(d, d)) * 0.24;
    float top_scrim = 1.0 - (1.0 - smoothstep(0.0, 0.14, c.uv.y)) * 0.22;
    float br_scrim = 1.0 - smoothstep(0.66, 0.94, c.uv.x) * smoothstep(0.84, 0.98, c.uv.y) * 0.50;
    art *= vig * top_scrim * br_scrim;

    float3 backdrop = encode_display(art);

    // Preserve bright title UI (e.g. "ACCOUNT PICKER (Y)  PLAYER (A)") razor-sharp on top of the art!
    float ui_diff = length(src.rgb - bg);
    float ui_mask = smoothstep(0.035, 0.12, ui_diff);
    float blend_w = saturate(master_alpha * flat_gate * (1.0 - ui_mask));
    return float4(lerp(src.rgb, backdrop, blend_w), 1.0);
}
"#;

#[derive(Clone, Copy)]
struct Motion {
    zoom_from: f32,
    zoom_to: f32,
    pan_from: [f32; 2],
    pan_to: [f32; 2],
}

impl Motion {
    fn sample(self, t: f32) -> (f32, [f32; 2]) {
        let u = t.clamp(0.0, 1.0);
        let s = u * u * (3.0 - 2.0 * u);
        let z = self.zoom_from + (self.zoom_to - self.zoom_from) * s;
        let px = self.pan_from[0] + (self.pan_to[0] - self.pan_from[0]) * s;
        let py = self.pan_from[1] + (self.pan_to[1] - self.pan_from[1]) * s;
        (z, [px, py])
    }
}

struct CpuSlide {
    rgba: Vec<u8>, // SLIDE_W * SLIDE_H * 4
    motion: Motion,
}

struct GpuSlide {
    tex: ID3D12Resource,
    motion: Motion,
}

struct ReadbackCapture {
    buf: ID3D12Resource,
    width: u32,
    height: u32,
    row_pitch: u32,
    format: i32,
    wait_fence: Option<u64>,
    last_probe: Instant,
}

struct RuntimeState {
    started: Instant,
    fade_started: Option<Instant>,
    source_desc: String,
    cpu_slides: Vec<CpuSlide>,
    gpu_slides: Vec<Option<GpuSlide>>,
    snapshot: Option<(u32, u32, i32, ID3D12Resource)>,
    capture: Option<ReadbackCapture>,
    logged_active: bool,
    /// Latched `true` permanently the moment the title starts showing its own
    /// native loading screens so our custom backdrop NEVER overlaps or flashes
    /// back in during inter-slide fades.
    backdrop_stopped: bool,
}

struct CaptureIndex {
    native_dir: Option<PathBuf>,
    fingerprints: Vec<[u8; 144]>,
    count: usize,
    saver_busy: bool,
}

struct Pass {
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    next: AtomicU32,
    root: ID3D12RootSignature,
    made: Mutex<Vec<(i32, Option<ID3D12PipelineState>)>>,
}

unsafe impl Send for Pass {}
unsafe impl Sync for Pass {}

static DONE: AtomicBool = AtomicBool::new(false);
static BACKDROP_STOPPED: AtomicBool = AtomicBool::new(false);
static READY: AtomicBool = AtomicBool::new(false);
static START_LOADER: Once = Once::new();
static STATE: Mutex<Option<RuntimeState>> = Mutex::new(None);
static CAPTURE_INDEX: Mutex<Option<CaptureIndex>> = Mutex::new(None);

fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        !matches!(
            std::env::var("LARP_LOADING_BG").unwrap_or_default().trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "off" | "no"
        )
    })
}

/// Fast-path check called once per present. Stays active from boot across both
/// `LOADING CACHED PIPELINES` and `ACCOUNT PICKER` until 3D gameplay starts
/// (`crate::frame::in_gameplay()`), then fades out and returns `false` forever.
pub(crate) fn active() -> bool {
    if DONE.load(Ordering::Relaxed) || !enabled() {
        return false;
    }
    if !crate::frame::in_gameplay() {
        START_LOADER.call_once(spawn_loader);
        return READY.load(Ordering::Acquire);
    }
    READY.load(Ordering::Acquire)
}

fn push_slide(slide: CpuSlide, source_note: Option<String>) {
    if DONE.load(Ordering::Relaxed) || BACKDROP_STOPPED.load(Ordering::Relaxed) {
        return;
    }
    let mut slot = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let state = slot.get_or_insert_with(|| RuntimeState {
        started: Instant::now(),
        fade_started: None,
        source_desc: source_note.clone().unwrap_or_default(),
        cpu_slides: Vec::new(),
        gpu_slides: Vec::new(),
        snapshot: None,
        capture: None,
        logged_active: false,
        backdrop_stopped: false,
    });
    if state.backdrop_stopped {
        return;
    }
    if let Some(note) = source_note {
        state.source_desc = note;
    }
    state.cpu_slides.push(slide);
    state.gpu_slides.push(None);
    READY.store(true, Ordering::Release);
}

fn collect_images_in(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    rd.flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "png" | "jpg" | "jpeg" | "bmp"))
        })
        .collect()
}

fn spawn_loader() {
    let _ = std::thread::Builder::new().name("larp-loading-bg".into()).spawn(|| {
        let mut rng = Rng::seeded();
        let mut total_pushed = 0usize;
        let mut native_fingerprints: Vec<[u8; 144]> = Vec::new();
        let native_dir = resolve_native_capture_dir();

        if let Some(gdip) = GdiplusSession::start() {
            // 1. Collect custom wallpapers in <larp_root>\loading\ AND auto-captured
            //    native full-res title loading screens in <larp_root>\loading\native\.
            let mut custom_paths = resolve_loading_dir().map(|d| collect_images_in(&d)).unwrap_or_default();
            let mut native_paths = native_dir.as_deref().map(collect_images_in).unwrap_or_default();
            let custom_found = custom_paths.len();
            let native_found = native_paths.len();

            rng.shuffle(&mut custom_paths);
            rng.shuffle(&mut native_paths);

            // Seed perceptual fingerprints from any existing native captures so we never save duplicates.
            let mut all_paths: Vec<(PathBuf, bool)> = Vec::with_capacity(custom_found + native_found);
            for p in custom_paths {
                all_paths.push((p, false));
            }
            for p in native_paths {
                all_paths.push((p, true));
            }
            rng.shuffle(&mut all_paths);

            let mut loaded_custom = 0usize;
            let mut loaded_native = 0usize;
            for (p, is_native) in all_paths {
                if DONE.load(Ordering::Relaxed) {
                    break;
                }
                let stopped = BACKDROP_STOPPED.load(Ordering::Relaxed);
                // Once our backdrop has stopped, skip decoding custom slides and
                // stop early if the native capture cache is already full.
                if stopped && (!is_native || native_found >= MAX_NATIVE_CAPTURES) {
                    continue;
                }
                if let Some((w, h, rgba)) = gdip.decode_rgba(&p) {
                    if is_native {
                        native_fingerprints.push(compute_fingerprint_rgba(&rgba, w, h));
                    }
                    if !stopped && total_pushed < MAX_SLIDES {
                        let fitted = compose_cover_16_9(&rgba, w, h);
                        if is_native {
                            loaded_native += 1;
                        } else {
                            loaded_custom += 1;
                        }
                        total_pushed += 1;
                        let desc = match (loaded_custom, loaded_native) {
                            (c, n) if c > 0 && n > 0 => format!("loading\\ ({c} custom + {n} captured)"),
                            (c, 0) if c > 0 => format!("loading\\ ({c} custom)"),
                            (0, n) if n > 0 => format!("loading\\native\\ ({n} captured screens)"),
                            _ => String::new(),
                        };
                        push_slide(CpuSlide { rgba: fitted, motion: rng.random_motion() }, Some(desc));
                    }
                }
            }

            // Publish capture index immediately so auto-capturer knows what native screens already exist.
            {
                let mut idx = CAPTURE_INDEX.lock().unwrap_or_else(|e| e.into_inner());
                *idx = Some(CaptureIndex {
                    native_dir: native_dir.clone(),
                    count: native_fingerprints.len().max(native_found),
                    fingerprints: native_fingerprints,
                    saver_busy: false,
                });
            }

            // 2. Launch #1 fallback (before any native title screens are auto-captured):
            //    clean full-bleed 1920x1080 cover key art (zero low-res cropped boxes!).
            if total_pushed == 0
                && !DONE.load(Ordering::Relaxed)
                && !BACKDROP_STOPPED.load(Ordering::Relaxed)
                && let Some(splash_path) = resolve_game_splash()
                && let Some((w, h, rgba)) = gdip.decode_rgba(&splash_path)
            {
                let full_cover = compose_cover_16_9(&rgba, w, h);
                push_slide(
                    CpuSlide { rgba: full_cover, motion: rng.random_motion() },
                    Some("game\\xbs_splash.png (full-res; harvesting native screens)".into()),
                );
                total_pushed += 1;
            }
        } else {
            let mut idx = CAPTURE_INDEX.lock().unwrap_or_else(|e| e.into_inner());
            *idx = Some(CaptureIndex {
                native_dir,
                fingerprints: Vec::new(),
                count: 0,
                saver_busy: false,
            });
        }

        // 3. Procedural dusk fallback only if no local images exist at all.
        if total_pushed == 0 && !DONE.load(Ordering::Relaxed) && !BACKDROP_STOPPED.load(Ordering::Relaxed) {
            let mut order = [0usize, 1, 2, 3];
            rng.shuffle(&mut order);
            for variant in order {
                push_slide(
                    CpuSlide {
                        rgba: make_procedural_twilight_slide(variant),
                        motion: rng.random_motion(),
                    },
                    Some("procedural dusk backdrop (4 scenes)".into()),
                );
            }
        }
    });
}

fn pass(device: &ID3D12Device) -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    PASS.get_or_init(|| match Pass::new(device) {
        Ok(p) => Some(p),
        Err(e) => {
            tracing::warn!(error = %e, "loading_bg: D3D12 pass unavailable, using plain screen");
            None
        }
    })
    .as_ref()
}

impl Pass {
    fn new(device: &ID3D12Device) -> windows::core::Result<Pass> {
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        let range = D3D12_DESCRIPTOR_RANGE {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
            NumDescriptors: 3,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: D3D12_DESCRIPTOR_RANGE_OFFSET_APPEND,
        };
        let params = [
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE { NumDescriptorRanges: 1, pDescriptorRanges: &range },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            },
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Constants: D3D12_ROOT_CONSTANTS { ShaderRegister: 0, RegisterSpace: 0, Num32BitValues: 12 },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            },
        ];
        let sampler = D3D12_STATIC_SAMPLER_DESC {
            Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
            MaxLOD: f32::MAX,
            ShaderRegister: 0,
            RegisterSpace: 0,
            ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            ..Default::default()
        };
        let desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: params.len() as u32,
            pParameters: params.as_ptr(),
            NumStaticSamplers: 1,
            pStaticSamplers: &sampler,
            Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
        };
        unsafe {
            let mut blob: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
            D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)?;
            let blob = blob.ok_or_else(windows::core::Error::empty)?;
            let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            let root: ID3D12RootSignature = device.CreateRootSignature(0, bytes)?;
            let views: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: kind,
                NumDescriptors: VIEW_SLOTS * 3,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })?;
            Ok(Pass {
                cpu: views.GetCPUDescriptorHandleForHeapStart().ptr,
                gpu: views.GetGPUDescriptorHandleForHeapStart().ptr,
                step: device.GetDescriptorHandleIncrementSize(kind),
                views,
                next: AtomicU32::new(0),
                root,
                made: Mutex::default(),
            })
        }
    }

    fn pipeline(&self, device: &ID3D12Device, format: DXGI_FORMAT) -> Option<ID3D12PipelineState> {
        let mut made = self.made.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, p)) = made.iter().find(|m| m.0 == format.0) {
            return p.clone();
        }
        let p = self
            .make(device, format)
            .inspect_err(|e| tracing::warn!(error = %e, format = format.0, "loading_bg: pipeline creation failed"))
            .ok();
        made.push((format.0, p.clone()));
        p
    }

    fn make(&self, device: &ID3D12Device, format: DXGI_FORMAT) -> windows::core::Result<ID3D12PipelineState> {
        let vs = crate::host::compile(SOURCE, s!("corner"), s!("vs_5_1"))?;
        let ps = crate::host::compile(SOURCE, s!("shade"), s!("ps_5_1"))?;
        let code = |bytes: &[u8]| D3D12_SHADER_BYTECODE { pShaderBytecode: bytes.as_ptr().cast(), BytecodeLength: bytes.len() };
        let mut blend = D3D12_BLEND_DESC::default();
        blend.RenderTarget[0] = D3D12_RENDER_TARGET_BLEND_DESC {
            BlendEnable: false.into(),
            RenderTargetWriteMask: D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8,
            ..Default::default()
        };
        let mut targets = [DXGI_FORMAT_UNKNOWN; 8];
        targets[0] = format;
        unsafe {
            let desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&self.root),
                VS: code(&vs[..]),
                PS: code(&ps[..]),
                BlendState: blend,
                SampleMask: u32::MAX,
                RasterizerState: D3D12_RASTERIZER_DESC {
                    FillMode: D3D12_FILL_MODE_SOLID,
                    CullMode: D3D12_CULL_MODE_NONE,
                    DepthClipEnable: true.into(),
                    ..Default::default()
                },
                PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
                NumRenderTargets: 1,
                RTVFormats: targets,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                ..Default::default()
            };
            device.CreateGraphicsPipelineState(&desc)
        }
    }
}

fn make_snapshot_texture(device: &ID3D12Device, width: u32, height: u32, format: DXGI_FORMAT) -> Option<ID3D12Resource> {
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        ..Default::default()
    };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(width),
        Height: height,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: D3D12_RESOURCE_FLAG_NONE,
        ..Default::default()
    };
    let mut tex: Option<ID3D12Resource> = None;
    unsafe {
        device
            .CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut tex,
            )
            .ok()?;
    }
    tex
}

fn capture_format_supported(format: DXGI_FORMAT) -> bool {
    matches!(
        format,
        DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM | DXGI_FORMAT_R10G10B10A2_UNORM
    )
}

fn make_readback_buffer(device: &ID3D12Device, width: u32, height: u32) -> Option<(ID3D12Resource, u32)> {
    let row_pitch = (width * 4).next_multiple_of(D3D12_TEXTURE_DATA_PITCH_ALIGNMENT);
    let bytes = u64::from(row_pitch) * u64::from(height);
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_READBACK,
        ..Default::default()
    };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_UNKNOWN,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_NONE,
        ..Default::default()
    };
    let mut buf: Option<ID3D12Resource> = None;
    unsafe {
        device
            .CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut buf,
            )
            .ok()?;
    }
    buf.map(|b| (b, row_pitch))
}

fn upload_slide_texture(
    host: &Host,
    list: &ID3D12GraphicsCommandList,
    rgba: &[u8],
    retire: &mut Vec<ID3D12Resource>,
) -> Option<ID3D12Resource> {
    let row_pitch = (SLIDE_W * 4).next_multiple_of(D3D12_TEXTURE_DATA_PITCH_ALIGNMENT);
    let upload_bytes = u64::from(row_pitch) * u64::from(SLIDE_H);
    let (staging, mapped) = host.upload_buffer(crate::hostmem::Pool::Upload, upload_bytes)?;

    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        ..Default::default()
    };
    let tex_desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(SLIDE_W),
        Height: SLIDE_H,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: D3D12_RESOURCE_FLAG_NONE,
        ..Default::default()
    };
    let mut tex: Option<ID3D12Resource> = None;
    unsafe {
        host.device
            .CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &tex_desc,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut tex,
            )
            .ok()?;
        let tex = tex?;
        let src_stride = (SLIDE_W * 4) as usize;
        for y in 0..SLIDE_H as usize {
            std::ptr::copy_nonoverlapping(
                rgba.as_ptr().add(y * src_stride),
                mapped.add(y * row_pitch as usize),
                src_stride,
            );
        }
        let from = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(&staging),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: 0,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                        Width: SLIDE_W,
                        Height: SLIDE_H,
                        Depth: 1,
                        RowPitch: row_pitch,
                    },
                },
            },
        };
        let to = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(&tex),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        };
        list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
        list.ResourceBarrier(&[transition(
            &tex,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
        )]);
        retire.push(staging);
        Some(tex)
    }
}

#[inline]
fn decode_pixel_rgb(row: &[u8], x: u32, format: i32) -> [u8; 3] {
    let i = (x as usize) * 4;
    if format == DXGI_FORMAT_B8G8R8A8_UNORM.0 {
        [row[i + 2], row[i + 1], row[i]]
    } else if format == DXGI_FORMAT_R10G10B10A2_UNORM.0 {
        let w = u32::from_le_bytes([row[i], row[i + 1], row[i + 2], row[i + 3]]);
        let r = ((w & 0x3FF) * 255 / 1023) as u8;
        let g = (((w >> 10) & 0x3FF) * 255 / 1023) as u8;
        let b = (((w >> 20) & 0x3FF) * 255 / 1023) as u8;
        [r, g, b]
    } else {
        [row[i], row[i + 1], row[i + 2]]
    }
}

/// Computes `(mean_luma, mean_saturation, color_std_dev)` across a 32×18 interior
/// grid (`x ∈ [8%..92%]`, `y ∈ [18%..82%]`), clear of top/bottom letterbox bars
/// and bottom-right Account Picker prompts.
fn interior_artwork_stats(
    data: &[u8],
    width: u32,
    height: u32,
    row_pitch: u32,
    format: i32,
) -> Option<(f64, f64, f64)> {
    if width < 640 || height < 360 {
        return None;
    }
    let pitch = row_pitch as usize;
    if data.len() < pitch * height as usize {
        return None;
    }
    let mut sum_r = 0.0f64;
    let mut sum_g = 0.0f64;
    let mut sum_b = 0.0f64;
    let mut sum_sat = 0.0f64;
    let mut samples = [[0u8; 3]; 32 * 18];
    let mut idx = 0usize;
    for gy in 0..18u32 {
        let y = ((0.18 + 0.64 * (gy as f32 + 0.5) / 18.0) * height as f32).round() as u32;
        let row = &data[y.min(height - 1) as usize * pitch..(y.min(height - 1) as usize + 1) * pitch];
        for gx in 0..32u32 {
            let x = ((0.08 + 0.84 * (gx as f32 + 0.5) / 32.0) * width as f32).round() as u32;
            let c = decode_pixel_rgb(row, x.min(width - 1), format);
            samples[idx] = c;
            idx += 1;
            sum_r += f64::from(c[0]);
            sum_g += f64::from(c[1]);
            sum_b += f64::from(c[2]);
            let mx = c[0].max(c[1]).max(c[2]);
            let mn = c[0].min(c[1]).min(c[2]);
            sum_sat += f64::from(mx - mn);
        }
    }
    let n = samples.len() as f64;
    let mr = sum_r / n;
    let mg = sum_g / n;
    let mb = sum_b / n;
    let mean_luma = 0.299 * mr + 0.587 * mg + 0.114 * mb;
    let mean_sat = sum_sat / n;
    let var = samples
        .iter()
        .map(|c| {
            let dr = f64::from(c[0]) - mr;
            let dg = f64::from(c[1]) - mg;
            let db = f64::from(c[2]) - mb;
            (dr * dr + dg * dg + db * db) / 3.0
        })
        .sum::<f64>()
        / n;
    Some((mean_luma, mean_sat, var.sqrt()))
}

/// Returns `true` when the title backbuffer shows rich colorful artwork (native
/// title loading screen, full-bleed art, or 3D scene) rather than a flat dark
/// startup / Account Picker screen or monochrome disclaimer text.
fn frame_has_native_artwork(data: &[u8], width: u32, height: u32, row_pitch: u32, format: i32) -> bool {
    let Some((mean_luma, mean_sat, std_dev)) = interior_artwork_stats(data, width, height, row_pitch, format) else {
        return false;
    };
    mean_luma >= 28.0 && mean_sat >= 14.0 && std_dev >= 22.0
}

/// Checks whether a startup frame matches the title's native loading-screen layout:
/// - Uniform `#20202C` (`RGB(32, 32, 44)`) dark top letterbox bar (>= 75% of probes)
/// - Vivid, high-contrast artwork across the center (`std >= 25`,
///   `sat >= 20`, `luma >= 42`), strictly rejecting flat `#20202C` Account Picker,
///   pure black screens, and plain text splashes.
fn classify_native_loading_frame(data: &[u8], width: u32, height: u32, row_pitch: u32, format: i32) -> Option<[u8; 144]> {
    let (mean_luma, mean_sat, std_dev) = interior_artwork_stats(data, width, height, row_pitch, format)?;
    if mean_luma < 42.0 || mean_sat < 20.0 || std_dev < 25.0 {
        return None;
    }
    let pitch = row_pitch as usize;
    let sample = |x: u32, y: u32| -> [u8; 3] {
        let row = &data[y as usize * pitch..(y as usize + 1) * pitch];
        decode_pixel_rgb(row, x.min(width - 1), format)
    };

    // 1. Top strip check (y = 1.5%, 16 probes across x = 10%..90%): must match #20202C bar.
    let top_y = ((height as f32 * 0.015).round() as u32).min(height - 1);
    let mut bar_hits = 0u32;
    for i in 0..16u32 {
        let x = ((0.10 + 0.80 * (i as f32 / 15.0)) * width as f32).round() as u32;
        let [r, g, b] = sample(x, top_y);
        let dr = (i32::from(r) - 32).abs();
        let dg = (i32::from(g) - 32).abs();
        let db = (i32::from(b) - 44).abs();
        if dr <= 20 && dg <= 20 && db <= 22 {
            bar_hits += 1;
        }
    }
    if bar_hits < 12 {
        return None;
    }

    // 2. 16×9 perceptual luminance fingerprint over center illustration (x∈[5%..95%], y∈[12%..88%]).
    let mut fp = [0u8; 144];
    for gy in 0..9u32 {
        let y = ((0.12 + 0.76 * (gy as f32 + 0.5) / 9.0) * height as f32).round() as u32;
        for gx in 0..16u32 {
            let x = ((0.05 + 0.90 * (gx as f32 + 0.5) / 16.0) * width as f32).round() as u32;
            let [r, g, b] = sample(x, y);
            fp[(gy * 16 + gx) as usize] = ((77 * u32::from(r) + 150 * u32::from(g) + 29 * u32::from(b)) >> 8) as u8;
        }
    }
    Some(fp)
}

fn compute_fingerprint_rgba(rgba: &[u8], width: u32, height: u32) -> [u8; 144] {
    let mut fp = [0u8; 144];
    for gy in 0..9u32 {
        let y = (((0.12 + 0.76 * (gy as f32 + 0.5) / 9.0) * height as f32).round() as u32).min(height - 1);
        for gx in 0..16u32 {
            let x = (((0.05 + 0.90 * (gx as f32 + 0.5) / 16.0) * width as f32).round() as u32).min(width - 1);
            let i = ((y * width + x) * 4) as usize;
            let (r, g, b) = (rgba[i], rgba[i + 1], rgba[i + 2]);
            fp[(gy * 16 + gx) as usize] = ((77 * u32::from(r) + 150 * u32::from(g) + 29 * u32::from(b)) >> 8) as u8;
        }
    }
    fp
}

fn fingerprint_diff(a: &[u8; 144], b: &[u8; 144]) -> f32 {
    let sum: u32 = a.iter().zip(b.iter()).map(|(&x, &y)| u32::from(x.abs_diff(y))).sum();
    sum as f32 / 144.0
}

fn fingerprint_hash64(fp: &[u8; 144]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for &b in fp {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// Polls an in-flight async backbuffer readback once its fence completes.
/// Returns `true` if the frame contains native title artwork / loading screens
/// (so our custom startup backdrop should stop permanently with zero overlap),
/// and optionally saves unique native loading screens into `loading\native\`.
fn poll_and_harvest_readback(cap: &mut ReadbackCapture, completed_fence: u64) -> bool {
    let Some(wait_fence) = cap.wait_fence else {
        return false;
    };
    if completed_fence < wait_fence {
        return false;
    }
    cap.wait_fence = None;

    let mut ptr: *mut c_void = std::ptr::null_mut();
    let total_bytes = (cap.row_pitch as usize) * (cap.height as usize);
    let range = D3D12_RANGE { Begin: 0, End: total_bytes };
    if unsafe { cap.buf.Map(0, Some(&range), Some(&mut ptr)) }.is_err() || ptr.is_null() {
        return false;
    }
    let slice = unsafe { std::slice::from_raw_parts(ptr as *const u8, total_bytes) };
    let maybe_fp = classify_native_loading_frame(slice, cap.width, cap.height, cap.row_pitch, cap.format);
    let native_art_detected =
        maybe_fp.is_some() || frame_has_native_artwork(slice, cap.width, cap.height, cap.row_pitch, cap.format);
    let mut job: Option<(PathBuf, Vec<u8>, u32, u32, u32, i32, usize)> = None;

    if let Some(fp) = maybe_fp {
        let mut idx_guard = CAPTURE_INDEX.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(idx) = idx_guard.as_mut()
            && !idx.saver_busy
            && idx.count < MAX_NATIVE_CAPTURES
            && let Some(dir) = idx.native_dir.clone()
        {
            let is_dup = idx.fingerprints.iter().any(|existing| fingerprint_diff(existing, &fp) < 14.0);
            if !is_dup {
                idx.fingerprints.push(fp);
                idx.count += 1;
                idx.saver_busy = true;
                let hash = fingerprint_hash64(&fp);
                let out_path = dir.join(format!("native_load_{hash:016x}.png"));
                let raw_copy = slice.to_vec();
                job = Some((out_path, raw_copy, cap.width, cap.height, cap.row_pitch, cap.format, idx.count));
            }
        }
    }

    let empty = D3D12_RANGE { Begin: 0, End: 0 };
    unsafe { cap.buf.Unmap(0, Some(&empty)) };

    if let Some((out_path, raw_copy, w, h, row_pitch, format, total_count)) = job {
        let _ = std::thread::Builder::new().name("larp-loadcap".into()).spawn(move || {
            if let Some(parent) = out_path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let mut rgba = vec![0u8; (w * h * 4) as usize];
            let pitch = row_pitch as usize;
            for y in 0..h as usize {
                let src_row = &raw_copy[y * pitch..(y + 1) * pitch];
                let dst_row = &mut rgba[y * w as usize * 4..(y + 1) * w as usize * 4];
                for x in 0..w as usize {
                    let [r, g, b] = decode_pixel_rgb(src_row, x as u32, format);
                    let di = x * 4;
                    dst_row[di] = r;
                    dst_row[di + 1] = g;
                    dst_row[di + 2] = b;
                    dst_row[di + 3] = 255;
                }
            }
            let final_rgba = if w == SLIDE_W && h == SLIDE_H {
                rgba
            } else {
                compose_cover_16_9(&rgba, w, h)
            };
            if let Some(gdip) = GdiplusSession::start()
                && gdip.save_rgba_png(&out_path, SLIDE_W, SLIDE_H, &final_rgba)
            {
                tracing::info!(
                    file = %out_path.file_name().and_then(|s| s.to_str()).unwrap_or("native.png"),
                    src_w = w,
                    src_h = h,
                    cached = total_count,
                    "loading_bg: captured native full-res loading screen"
                );
            }
            if let Some(idx) = CAPTURE_INDEX.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                idx.saver_busy = false;
            }
        });
    }

    native_art_detected
}

/// Composites the animated Ken Burns loading backdrop directly onto `back`
/// (which enters and exits in `D3D12_RESOURCE_STATE_COPY_DEST`), right AFTER
/// all title planes (`whole` + `over`) and right BEFORE our overlay panels.
///
/// The moment the title begins displaying its own native loading artwork (or
/// 3D gameplay starts), the custom backdrop stops permanently and drops all
/// slide & snapshot VRAM so our backdrop NEVER overlaps native loading screens
/// or flashes during inter-slide fades.
pub(crate) fn composite_back(
    host: &Host,
    list: &ID3D12GraphicsCommandList,
    back: &ID3D12Resource,
    format: DXGI_FORMAT,
    width: u32,
    height: u32,
) -> Option<Vec<ID3D12Resource>> {
    if !active() || width == 0 || height == 0 {
        return None;
    }

    let mut held = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let state = held.as_mut()?;

    let in_game = crate::frame::in_gameplay();
    let (signalled_fence, completed_fence) = host.direct_fence_values();

    // Poll any completed async readback first so native-screen detection and
    // harvesting take effect immediately on this frame.
    let native_art_seen = state
        .capture
        .as_mut()
        .is_some_and(|cap| poll_and_harvest_readback(cap, completed_fence));

    let (need_harvest, harvest_ready) = {
        let idx_guard = CAPTURE_INDEX.lock().unwrap_or_else(|e| e.into_inner());
        match idx_guard.as_ref() {
            // Loader thread still indexing existing files: wait briefly before
            // deciding whether background harvesting is still needed.
            None => (true, false),
            Some(idx) => {
                let need = idx.count < MAX_NATIVE_CAPTURES && idx.native_dir.is_some();
                (need, need && !idx.saver_busy)
            }
        }
    };

    if native_art_seen && !state.backdrop_stopped {
        state.backdrop_stopped = true;
        BACKDROP_STOPPED.store(true, Ordering::Release);
        let mut released_count = 0usize;
        for slot in state.gpu_slides.drain(..) {
            if slot.is_some() {
                released_count += 1;
            }
        }
        state.cpu_slides.clear();
        state.cpu_slides.shrink_to_fit();
        state.snapshot = None;
        tracing::info!(
            released_textures = released_count,
            continuing_harvest = (!in_game && need_harvest && capture_format_supported(format)),
            "loading_bg: native title loading screen detected — stopping custom backdrop permanently (0 overlap)"
        );
    }

    // Once our custom backdrop has stopped, NEVER draw onto `back` again.
    // Either shut down completely (0 MB VRAM) or run readback-only background
    // harvesting on fresh installs until gameplay starts or cache is full.
    if state.backdrop_stopped {
        if in_game || !need_harvest || !capture_format_supported(format) {
            state.capture = None;
            *held = None;
            READY.store(false, Ordering::Release);
            DONE.store(true, Ordering::Release);
            tracing::info!(
                in_gameplay = in_game,
                "loading_bg: shutdown complete, all loading backdrop & readback resources released (0 MB VRAM)"
            );
            return None;
        }
        if harvest_ready {
            let need_alloc = state.capture.as_ref().is_none_or(|c| {
                c.wait_fence.is_none() && (c.width != width || c.height != height || c.format != format.0)
            });
            if need_alloc && let Some((buf, row_pitch)) = make_readback_buffer(&host.device, width, height) {
                state.capture = Some(ReadbackCapture {
                    buf,
                    width,
                    height,
                    row_pitch,
                    format: format.0,
                    wait_fence: None,
                    last_probe: Instant::now() - CAPTURE_PROBE_INTERVAL,
                });
            }
            if let Some(cap) = state.capture.as_mut()
                && cap.wait_fence.is_none()
                && cap.width == width
                && cap.height == height
                && cap.format == format.0
                && cap.last_probe.elapsed() >= CAPTURE_PROBE_INTERVAL
            {
                cap.last_probe = Instant::now();
                cap.wait_fence = Some(signalled_fence.saturating_add(2));
                let rb = cap.buf.clone();
                let row_pitch = cap.row_pitch;
                unsafe {
                    list.ResourceBarrier(&[transition(
                        back,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                        D3D12_RESOURCE_STATE_COPY_SOURCE,
                    )]);
                    let src = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(back),
                        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                    };
                    let dst = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(&rb),
                        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                            PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                                Offset: 0,
                                Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                                    Format: format,
                                    Width: width,
                                    Height: height,
                                    Depth: 1,
                                    RowPitch: row_pitch,
                                },
                            },
                        },
                    };
                    list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
                    list.ResourceBarrier(&[transition(
                        back,
                        D3D12_RESOURCE_STATE_COPY_SOURCE,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                    )]);
                }
                return Some(vec![rb]);
            }
        }
        return None;
    }

    let pass = pass(&host.device)?;
    let pipeline = pass.pipeline(&host.device, format)?;
    let count = state.gpu_slides.len();
    if count == 0 {
        return None;
    }

    let master_alpha = if !in_game {
        state.fade_started = None;
        (state.started.elapsed().as_secs_f32() / 0.40).clamp(0.0, 1.0)
    } else {
        let f0 = *state.fade_started.get_or_insert_with(Instant::now);
        (1.0 - f0.elapsed().as_secs_f32() / FADE_OUT_SECS).clamp(0.0, 1.0)
    };

    if in_game && master_alpha <= 0.001 {
        let mut released_count = 0usize;
        for slot in state.gpu_slides.drain(..) {
            if slot.is_some() {
                released_count += 1;
            }
        }
        state.cpu_slides.clear();
        state.cpu_slides.shrink_to_fit();
        state.snapshot = None;
        state.capture = None;
        *held = None;
        BACKDROP_STOPPED.store(true, Ordering::Release);
        READY.store(false, Ordering::Release);
        DONE.store(true, Ordering::Release);
        tracing::info!(
            released_textures = released_count,
            "loading_bg: gameplay started, loading backdrop & snapshot released (0 MB VRAM)"
        );
        return None;
    }

    if state.snapshot.as_ref().is_none_or(|s| (s.0, s.1, s.2) != (width, height, format.0)) {
        let tex = make_snapshot_texture(&host.device, width, height, format)?;
        state.snapshot = Some((width, height, format.0, tex));
    }
    let snapshot = state.snapshot.as_ref()?.3.clone();

    // Non-blocking native-screen detector (and Launch #1 harvester): always
    // probe every DETECT_PROBE_INTERVAL (250 ms) while our custom backdrop is
    // active so we stop permanently the instant native loading art appears —
    // even when loading\native\ is already full.
    let want_probe = !in_game && capture_format_supported(format);
    let mut arm_readback: Option<(ID3D12Resource, u32)> = None;
    if want_probe {
        let need_alloc = state.capture.as_ref().is_none_or(|c| {
            c.wait_fence.is_none() && (c.width != width || c.height != height || c.format != format.0)
        });
        if need_alloc && let Some((buf, row_pitch)) = make_readback_buffer(&host.device, width, height) {
            state.capture = Some(ReadbackCapture {
                buf,
                width,
                height,
                row_pitch,
                format: format.0,
                wait_fence: None,
                last_probe: Instant::now() - DETECT_PROBE_INTERVAL,
            });
        }
        if let Some(cap) = state.capture.as_mut()
            && cap.wait_fence.is_none()
            && cap.width == width
            && cap.height == height
            && cap.format == format.0
            && cap.last_probe.elapsed() >= DETECT_PROBE_INTERVAL
        {
            cap.last_probe = Instant::now();
            cap.wait_fence = Some(signalled_fence.saturating_add(2));
            arm_readback = Some((cap.buf.clone(), cap.row_pitch));
        }
    }

    let elapsed = state.started.elapsed().as_secs_f32();
    let cycle = (elapsed / SLIDE_HOLD_SECS).floor() as usize;
    let in_slide = elapsed % SLIDE_HOLD_SECS;
    let idx_a = cycle % count;
    let idx_b = (idx_a + 1) % count;

    let fade_start = (SLIDE_HOLD_SECS - CROSSFADE_SECS).max(0.1);
    let crossfade = if count > 1 && in_slide > fade_start {
        ((in_slide - fade_start) / CROSSFADE_SECS).clamp(0.0, 1.0)
    } else {
        0.0
    };

    let mut retained = Vec::with_capacity(6);
    for idx in [idx_a, idx_b] {
        if state.gpu_slides[idx].is_none()
            && let Some(cpu) = state.cpu_slides.get_mut(idx)
            && !cpu.rgba.is_empty()
            && let Some(tex) = upload_slide_texture(host, list, &cpu.rgba, &mut retained)
        {
            let motion = cpu.motion;
            cpu.rgba = Vec::new();
            cpu.rgba.shrink_to_fit();
            state.gpu_slides[idx] = Some(GpuSlide { tex, motion });
        }
    }

    let slide_a = state.gpu_slides[idx_a].as_ref()?;
    let slide_b = state.gpu_slides[idx_b].as_ref().unwrap_or(slide_a);

    if !state.logged_active {
        state.logged_active = true;
        tracing::info!(
            slides = count,
            source = %state.source_desc,
            format = format.0,
            "loading_bg: animated randomized loading screen active (1080p post-plane backbuffer pass)"
        );
    }

    let prog_a = (in_slide / SLIDE_HOLD_SECS).clamp(0.0, 1.0);
    let prog_b = ((in_slide - fade_start).max(0.0) / SLIDE_HOLD_SECS).clamp(0.0, 1.0);
    let (zoom_a, pan_a) = slide_a.motion.sample(prog_a);
    let (zoom_b, pan_b) = slide_b.motion.sample(prog_b);

    retained.push(snapshot.clone());
    retained.push(slide_a.tex.clone());
    if idx_b != idx_a {
        retained.push(slide_b.tex.clone());
    }
    if let Some((ref rb, _)) = arm_readback {
        retained.push(rb.clone());
    }

    let base_slot = (pass.next.fetch_add(1, Ordering::Relaxed) % VIEW_SLOTS) * 3;
    let cpu_at = |off: u32| D3D12_CPU_DESCRIPTOR_HANDLE {
        ptr: pass.cpu + ((base_slot + off) * pass.step) as usize,
    };
    let gpu_base = D3D12_GPU_DESCRIPTOR_HANDLE {
        ptr: pass.gpu + u64::from(base_slot * pass.step),
    };

    let view_snap = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: format,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, ..Default::default() },
        },
    };
    let view_slide = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, ..Default::default() },
        },
    };

    let target = host.rtv(0, Some(back), None);
    let linear_flag = u32::from(format == DXGI_FORMAT_R16G16B16A16_FLOAT);
    let pq_flag = u32::from(format == DXGI_FORMAT_R10G10B10A2_UNORM && crate::hdr::hdr_active()) << 1;
    let constants: [u32; 12] = [
        pan_a[0].to_bits(),
        pan_a[1].to_bits(),
        zoom_a.to_bits(),
        crossfade.to_bits(),
        pan_b[0].to_bits(),
        pan_b[1].to_bits(),
        zoom_b.to_bits(),
        master_alpha.to_bits(),
        crate::hdr::paper_white().to_bits(),
        linear_flag | pq_flag,
        0,
        0,
    ];

    unsafe {
        host.device.CreateShaderResourceView(&snapshot, Some(&view_snap), cpu_at(0));
        host.device.CreateShaderResourceView(&slide_a.tex, Some(&view_slide), cpu_at(1));
        host.device.CreateShaderResourceView(&slide_b.tex, Some(&view_slide), cpu_at(2));

        // Copy composed title frame from `back` (COPY_DEST) -> `snapshot` (COPY_DEST),
        // optionally also copying into our async readback buffer while `back` is COPY_SOURCE.
        list.ResourceBarrier(&[transition(
            back,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        )]);
        list.CopyResource(&snapshot, back);
        if let Some((ref rb, row_pitch)) = arm_readback {
            let src = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(back),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            let dst = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(rb),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: format,
                            Width: width,
                            Height: height,
                            Depth: 1,
                            RowPitch: row_pitch,
                        },
                    },
                },
            };
            list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
        }
        list.ResourceBarrier(&[
            transition(&snapshot, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE),
            transition(back, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_RENDER_TARGET),
        ]);

        list.SetDescriptorHeaps(&[Some(pass.views.clone())]);
        list.SetGraphicsRootSignature(&pass.root);
        list.SetPipelineState(&pipeline);
        list.SetGraphicsRootDescriptorTable(0, gpu_base);
        list.SetGraphicsRoot32BitConstants(1, constants.len() as u32, constants.as_ptr().cast(), 0);
        list.OMSetRenderTargets(1, Some(&target), false, None);
        list.RSSetViewports(&[D3D12_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: width as f32,
            Height: height as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        }]);
        list.RSSetScissorRects(&[RECT { left: 0, top: 0, right: width as i32, bottom: height as i32 }]);
        list.IASetPrimitiveTopology(windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY(4));
        list.DrawInstanced(3, 1, 0, 0);

        list.ResourceBarrier(&[
            transition(&snapshot, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COPY_DEST),
            transition(back, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_DEST),
        ]);
    }

    Some(retained)
}

// ============================================================================
// Pure-Win32 GDI+ Image Loader & PNG Encoder + Cover Resizer + RNG
// ============================================================================

#[repr(C)]
struct GdiplusStartupInput {
    version: u32,
    debug_event_callback: usize,
    suppress_background_thread: i32,
    suppress_external_codecs: i32,
}

#[repr(C)]
struct GpRect {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

#[repr(C)]
struct BitmapData {
    width: u32,
    height: u32,
    stride: i32,
    pixel_format: i32,
    scan0: *mut u8,
    reserved: usize,
}

#[repr(C)]
struct Clsid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

/// Standard Windows GDI+ PNG encoder CLSID (`{557CF406-1A04-11D3-9A73-0000F81EF32E}`).
const PNG_ENCODER_CLSID: Clsid = Clsid {
    data1: 0x557C_F406,
    data2: 0x1A04,
    data3: 0x11D3,
    data4: [0x9A, 0x73, 0x00, 0x00, 0xF8, 0x1E, 0xF3, 0x2E],
};

#[link(name = "gdiplus")]
unsafe extern "system" {
    fn GdiplusStartup(token: *mut usize, input: *const GdiplusStartupInput, output: *mut c_void) -> i32;
    fn GdiplusShutdown(token: usize);
    fn GdipCreateBitmapFromFile(filename: *const u16, bitmap: *mut *mut c_void) -> i32;
    fn GdipCreateBitmapFromScan0(
        width: i32,
        height: i32,
        stride: i32,
        format: i32,
        scan0: *mut u8,
        bitmap: *mut *mut c_void,
    ) -> i32;
    fn GdipSaveImageToFile(
        image: *mut c_void,
        filename: *const u16,
        clsid_encoder: *const Clsid,
        encoder_params: *const c_void,
    ) -> i32;
    fn GdipGetImageWidth(image: *mut c_void, width: *mut u32) -> i32;
    fn GdipGetImageHeight(image: *mut c_void, height: *mut u32) -> i32;
    fn GdipBitmapLockBits(
        bitmap: *mut c_void,
        rect: *const GpRect,
        flags: u32,
        format: i32,
        locked: *mut BitmapData,
    ) -> i32;
    fn GdipBitmapUnlockBits(bitmap: *mut c_void, locked: *mut BitmapData) -> i32;
    fn GdipDisposeImage(image: *mut c_void) -> i32;
}

struct GdiplusSession(usize);

impl GdiplusSession {
    fn start() -> Option<Self> {
        let mut token = 0usize;
        let input = GdiplusStartupInput {
            version: 1,
            debug_event_callback: 0,
            suppress_background_thread: 0,
            suppress_external_codecs: 0,
        };
        let st = unsafe { GdiplusStartup(&mut token, &input, std::ptr::null_mut()) };
        (st == 0 && token != 0).then_some(Self(token))
    }

    fn decode_rgba(&self, path: &Path) -> Option<(u32, u32, Vec<u8>)> {
        const IMAGE_LOCK_MODE_READ: u32 = 1;
        const PIXEL_FORMAT_32BPP_ARGB: i32 = 0x0026_200A;

        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let mut bmp: *mut c_void = std::ptr::null_mut();
        if unsafe { GdipCreateBitmapFromFile(wide.as_ptr(), &mut bmp) } != 0 || bmp.is_null() {
            return None;
        }
        let mut w = 0u32;
        let mut h = 0u32;
        let ok = unsafe {
            GdipGetImageWidth(bmp, &mut w) == 0 && GdipGetImageHeight(bmp, &mut h) == 0 && w >= 64 && h >= 64 && w <= 8192 && h <= 8192
        };
        if !ok {
            unsafe { GdipDisposeImage(bmp) };
            return None;
        }
        let rect = GpRect { x: 0, y: 0, w: w as i32, h: h as i32 };
        let mut bd = BitmapData {
            width: 0,
            height: 0,
            stride: 0,
            pixel_format: 0,
            scan0: std::ptr::null_mut(),
            reserved: 0,
        };
        let locked = unsafe { GdipBitmapLockBits(bmp, &rect, IMAGE_LOCK_MODE_READ, PIXEL_FORMAT_32BPP_ARGB, &mut bd) } == 0;
        let out = if locked && !bd.scan0.is_null() {
            let mut rgba = vec![0u8; (w * h * 4) as usize];
            for y in 0..h as usize {
                let row_ptr = unsafe { bd.scan0.offset(y as isize * bd.stride as isize) };
                let src = unsafe { std::slice::from_raw_parts(row_ptr, w as usize * 4) };
                let dst = &mut rgba[y * w as usize * 4..(y + 1) * w as usize * 4];
                for x in 0..w as usize {
                    let i = x * 4;
                    dst[i] = src[i + 2];
                    dst[i + 1] = src[i + 1];
                    dst[i + 2] = src[i];
                    dst[i + 3] = 255;
                }
            }
            unsafe { GdipBitmapUnlockBits(bmp, &mut bd) };
            Some((w, h, rgba))
        } else {
            None
        };
        unsafe { GdipDisposeImage(bmp) };
        out
    }

    fn save_rgba_png(&self, path: &Path, width: u32, height: u32, rgba: &[u8]) -> bool {
        const PIXEL_FORMAT_32BPP_ARGB: i32 = 0x0026_200A;
        if rgba.len() < (width * height * 4) as usize {
            return false;
        }
        let mut bgra = vec![0u8; (width * height * 4) as usize];
        for i in (0..bgra.len()).step_by(4) {
            bgra[i] = rgba[i + 2];
            bgra[i + 1] = rgba[i + 1];
            bgra[i + 2] = rgba[i];
            bgra[i + 3] = 255;
        }
        let mut bmp: *mut c_void = std::ptr::null_mut();
        let stride = (width * 4) as i32;
        if unsafe {
            GdipCreateBitmapFromScan0(
                width as i32,
                height as i32,
                stride,
                PIXEL_FORMAT_32BPP_ARGB,
                bgra.as_mut_ptr(),
                &mut bmp,
            )
        } != 0
            || bmp.is_null()
        {
            return false;
        }
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let saved = unsafe { GdipSaveImageToFile(bmp, wide.as_ptr(), &PNG_ENCODER_CLSID, std::ptr::null()) } == 0;
        unsafe { GdipDisposeImage(bmp) };
        saved
    }
}

impl Drop for GdiplusSession {
    fn drop(&mut self) {
        unsafe { GdiplusShutdown(self.0) };
    }
}

fn resolve_loading_dir() -> Option<PathBuf> {
    if let Ok(v) = std::env::var("LARP_LOADING_DIR") {
        let p = PathBuf::from(v.trim());
        if !v.trim().is_empty() {
            return Some(p);
        }
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(bin) = exe.parent()
    {
        if let Some(root) = bin.parent() {
            return Some(root.join("loading"));
        }
        return Some(bin.join("loading"));
    }
    None
}

fn resolve_native_capture_dir() -> Option<PathBuf> {
    resolve_loading_dir().map(|d| d.join("native"))
}

fn resolve_game_splash() -> Option<PathBuf> {
    if let Ok(v) = std::env::var("LARP_GAME_DIR") {
        let p = PathBuf::from(v.trim()).join("xbs_splash.png");
        if p.is_file() {
            return Some(p);
        }
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(root) = exe.parent().and_then(|b| b.parent())
        && let Ok(txt) = std::fs::read_to_string(root.join("game-dir.txt"))
        && let Some(line) = txt.lines().next()
    {
        let clean = line.trim().trim_start_matches('\u{feff}').trim_matches('"');
        let p = PathBuf::from(clean).join("xbs_splash.png");
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

struct Rng(u64);

impl Rng {
    fn seeded() -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x9E37_79B9_7F4A_7C15);
        let pid = u64::from(std::process::id()).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        let stack_addr = (&nanos as *const u64 as usize) as u64;
        Self(nanos ^ pid ^ stack_addr.rotate_left(17) ^ 0x94D0_49BB_1331_11EB)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn next_f32(&mut self) -> f32 {
        ((self.next_u64() >> 40) as f32) / ((1u32 << 24) as f32)
    }

    fn shuffle<T>(&mut self, slice: &mut [T]) {
        for i in (1..slice.len()).rev() {
            let j = (self.next_u64() as usize) % (i + 1);
            slice.swap(i, j);
        }
    }

    fn random_motion(&mut self) -> Motion {
        let zoom_in = (self.next_u64() & 1) == 0;
        let z_lo = 1.015 + self.next_f32() * 0.015;
        let z_hi = 1.060 + self.next_f32() * 0.025;
        let (zoom_from, zoom_to) = if zoom_in { (z_lo, z_hi) } else { (z_hi, z_lo) };
        let dx = (self.next_f32() * 2.0 - 1.0) * 0.014;
        let dy = (self.next_f32() * 2.0 - 1.0) * 0.008;
        Motion {
            zoom_from,
            zoom_to,
            pan_from: [-dx, -dy],
            pan_to: [dx, dy],
        }
    }
}

fn sample_bilinear(src: &[u8], sw: u32, sh: u32, fx: f32, fy: f32) -> [f32; 3] {
    let fx = fx.clamp(0.0, (sw - 1) as f32);
    let fy = fy.clamp(0.0, (sh - 1) as f32);
    let x0 = fx.floor() as u32;
    let y0 = fy.floor() as u32;
    let x1 = (x0 + 1).min(sw - 1);
    let y1 = (y0 + 1).min(sh - 1);
    let tx = fx - x0 as f32;
    let ty = fy - y0 as f32;
    let px = |x: u32, y: u32| {
        let i = ((y * sw + x) * 4) as usize;
        [f32::from(src[i]), f32::from(src[i + 1]), f32::from(src[i + 2])]
    };
    let c00 = px(x0, y0);
    let c10 = px(x1, y0);
    let c01 = px(x0, y1);
    let c11 = px(x1, y1);
    std::array::from_fn(|k| {
        let top = c00[k] + (c10[k] - c00[k]) * tx;
        let bot = c01[k] + (c11[k] - c01[k]) * tx;
        top + (bot - top) * ty
    })
}

fn compose_cover_16_9(src: &[u8], sw: u32, sh: u32) -> Vec<u8> {
    if sw == SLIDE_W && sh == SLIDE_H && src.len() == (SLIDE_W * SLIDE_H * 4) as usize {
        return src.to_vec();
    }
    let mut out = vec![0u8; (SLIDE_W * SLIDE_H * 4) as usize];
    let dst_ar = SLIDE_W as f32 / SLIDE_H as f32;
    let src_ar = sw as f32 / sh as f32;
    let (crop_w, crop_h, ox, oy) = if src_ar >= dst_ar {
        let cw = sh as f32 * dst_ar;
        (cw, sh as f32, (sw as f32 - cw) * 0.5, 0.0)
    } else {
        let ch = sw as f32 / dst_ar;
        (sw as f32, ch, 0.0, (sh as f32 - ch) * 0.5)
    };
    for y in 0..SLIDE_H {
        let sy = oy + ((y as f32 + 0.5) / SLIDE_H as f32) * crop_h - 0.5;
        let row = (y * SLIDE_W * 4) as usize;
        for x in 0..SLIDE_W {
            let sx = ox + ((x as f32 + 0.5) / SLIDE_W as f32) * crop_w - 0.5;
            let [r, g, b] = sample_bilinear(src, sw, sh, sx, sy);
            let i = row + (x * 4) as usize;
            out[i] = r.round().clamp(0.0, 255.0) as u8;
            out[i + 1] = g.round().clamp(0.0, 255.0) as u8;
            out[i + 2] = b.round().clamp(0.0, 255.0) as u8;
            out[i + 3] = 255;
        }
    }
    out
}

fn make_procedural_twilight_slide(variant: usize) -> Vec<u8> {
    let palettes: [([f32; 3], [f32; 3], [f32; 3]); 4] = [
        ([54.0, 20.0, 74.0], [186.0, 64.0, 134.0], [253.0, 142.0, 128.0]),
        ([24.0, 22.0, 68.0], [116.0, 46.0, 132.0], [72.0, 188.0, 214.0]),
        ([42.0, 16.0, 56.0], [156.0, 56.0, 122.0], [244.0, 114.0, 174.0]),
        ([20.0, 32.0, 66.0], [76.0, 48.0, 118.0], [238.0, 132.0, 152.0]),
    ];
    let (top, mid, bot) = palettes[variant % palettes.len()];
    let mut out = vec![0u8; (SLIDE_W * SLIDE_H * 4) as usize];
    let sun_x = match variant % 4 {
        0 => 0.68,
        1 => 0.32,
        2 => 0.55,
        _ => 0.42,
    };
    let sun_y = 0.56f32;
    for y in 0..SLIDE_H {
        let v = y as f32 / (SLIDE_H - 1) as f32;
        let base: [f32; 3] = if v < 0.55 {
            let t = v / 0.55;
            std::array::from_fn(|k| top[k] + (mid[k] - top[k]) * t)
        } else {
            let t = (v - 0.55) / 0.45;
            std::array::from_fn(|k| mid[k] + (bot[k] - mid[k]) * t)
        };
        let row = (y * SLIDE_W * 4) as usize;
        for x in 0..SLIDE_W {
            let u = x as f32 / (SLIDE_W - 1) as f32;
            let dx = (u - sun_x) * 1.77;
            let dy = v - sun_y;
            let glow = (-((dx * dx + dy * dy) * 7.5)).exp() * 0.45;
            let i = row + (x * 4) as usize;
            out[i] = (base[0] + 255.0 * glow).round().clamp(0.0, 255.0) as u8;
            out[i + 1] = (base[1] + 160.0 * glow).round().clamp(0.0, 255.0) as u8;
            out[i + 2] = (base[2] + 190.0 * glow).round().clamp(0.0, 255.0) as u8;
            out[i + 3] = 255;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_screen_classifier_and_png_roundtrip_work() {
        // 1. Flat Account Picker (#20202C) must be rejected.
        let (w, h) = (640u32, 360u32);
        let pitch = (w * 4).next_multiple_of(256);
        let mut flat = vec![0u8; (pitch * h) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = (y * pitch + x * 4) as usize;
                flat[i] = 32;
                flat[i + 1] = 32;
                flat[i + 2] = 44;
                flat[i + 3] = 255;
            }
        }
        assert!(classify_native_loading_frame(&flat, w, h, pitch, DXGI_FORMAT_R8G8B8A8_UNORM.0).is_none());
        assert!(!frame_has_native_artwork(&flat, w, h, pitch, DXGI_FORMAT_R8G8B8A8_UNORM.0));

        // 1b. Pure black and white-on-black disclaimer text must also NOT trip native-art stop latch.
        let mut disclaimer = vec![0u8; (pitch * h) as usize];
        for y in (h / 2 - 20)..(h / 2 + 20) {
            for x in (w / 4)..(3 * w / 4) {
                let i = (y * pitch + x * 4) as usize;
                disclaimer[i] = 235;
                disclaimer[i + 1] = 235;
                disclaimer[i + 2] = 235;
                disclaimer[i + 3] = 255;
            }
        }
        assert!(classify_native_loading_frame(&disclaimer, w, h, pitch, DXGI_FORMAT_R8G8B8A8_UNORM.0).is_none());
        assert!(!frame_has_native_artwork(&disclaimer, w, h, pitch, DXGI_FORMAT_R8G8B8A8_UNORM.0));

        // 2. Native title loading screen (#20202C top bar + vivid colorful illustration) must pass both.
        let mut art = flat.clone();
        for y in 28..(h - 24) {
            for x in 0..w {
                let i = (y * pitch + x * 4) as usize;
                let warm = x < w / 2;
                art[i] = if warm { 245 } else { 42 };
                art[i + 1] = if warm { 148 } else { 188 };
                art[i + 2] = if warm { 92 } else { 226 };
                art[i + 3] = 255;
            }
        }
        let fp = classify_native_loading_frame(&art, w, h, pitch, DXGI_FORMAT_R8G8B8A8_UNORM.0)
            .expect("native loading screen must be detected");
        assert!(frame_has_native_artwork(&art, w, h, pitch, DXGI_FORMAT_R8G8B8A8_UNORM.0));
        assert_eq!(fingerprint_diff(&fp, &fp), 0.0);

        // 2b. Full-bleed native loading artwork (without #20202C top bar) must still trigger stop latch.
        let mut full_bleed = vec![0u8; (pitch * h) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = (y * pitch + x * 4) as usize;
                let left = x < w / 2;
                full_bleed[i] = if left { 210 } else { 30 };
                full_bleed[i + 1] = if left { 110 } else { 150 };
                full_bleed[i + 2] = if left { 140 } else { 210 };
                full_bleed[i + 3] = 255;
            }
        }
        assert!(classify_native_loading_frame(&full_bleed, w, h, pitch, DXGI_FORMAT_R8G8B8A8_UNORM.0).is_none());
        assert!(frame_has_native_artwork(&full_bleed, w, h, pitch, DXGI_FORMAT_R8G8B8A8_UNORM.0));

        // 3. GDI+ PNG save -> decode roundtrip.
        let gdip = GdiplusSession::start().expect("GDI+ available");
        let tmp = std::env::temp_dir().join(format!("hurricane_loading_test_{}.png", std::process::id()));
        let mut rgba = vec![0u8; (64 * 64 * 4) as usize];
        for px in rgba.chunks_exact_mut(4) {
            px[0] = 253;
            px[1] = 116;
            px[2] = 175;
            px[3] = 255;
        }
        assert!(gdip.save_rgba_png(&tmp, 64, 64, &rgba), "PNG save succeeded");
        let (dw, dh, decoded) = gdip.decode_rgba(&tmp).expect("PNG decoded back");
        let _ = std::fs::remove_file(&tmp);
        assert_eq!((dw, dh), (64, 64));
        assert_eq!(&decoded[0..4], &[253, 116, 175, 255]);

        // 4. Subtle Ken Burns motion range.
        let mut rng = Rng::seeded();
        let m = rng.random_motion();
        let (z0, _) = m.sample(0.0);
        let (z1, _) = m.sample(1.0);
        assert!((z0 - z1).abs() > 0.01);
    }
}

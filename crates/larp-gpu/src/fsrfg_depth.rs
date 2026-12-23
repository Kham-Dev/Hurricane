//! Pre-pass for AMD FSR 3.1 Frame Generation: camera-motion depth compensation,
//! smooth outgoing-edge motion-vector clamping, and screen-locked car-shadow
//! stabilization.
//!
//! Why all three are needed:
//! 1. **Car / character rear ghosting (depth compensation):**
//!    FSR 3.1's `ReconstructPrevDepth` pass builds the previous frame's depth buffer
//!    by splatting *current-frame* depth `Z_t` backward along each pixel's motion
//!    vector and keeping the nearest depth (`InterlockedMax` on reversed-Z).
//!    When the camera translates forward (driving/running), static road/ground pixels
//!    uncovered behind the camera-locked car/character have moved *closer* (`Z_t < Z_car`),
//!    even though in frame `t - 1` they were strictly *behind* the car (`Z_{t-1} > Z_car`).
//!    Splatted with raw `Z_t`, the uncovered road overwrites the car in
//!    `ReconstructedDepthPreviousFrame`, so `ComputeDepthClip` misses the disocclusion
//!    and blends the car's tail lights/bumper/exhaust onto the road behind it.
//!    Reprojecting static-world pixels to their exact frame `t - 1` device depth `prev_ndc.z`
//!    while keeping foreground objects (`||mv_game|| ~ 0`) at `Z_t` fixes disocclusion
//!    without pausing frame generation.
//!
//! 2. **Flashing / smeared screen-edge border ring (outgoing-edge MV clamping):**
//!    For pixels leaving the left, right, or bottom edge of the screen during forward
//!    motion, `mv_uv` points inward by ~80-100 px. FSR 3.1's `computeGameFieldMvs`
//!    pulls all primary splats inward by `0.5 * |mv|`, leaving an 80-100 px empty
//!    border ring filled only by secondary MVs where `uv - 0.5 * mv` lands off-screen
//!    (`fCurrColorGame.fBilinearWeightSum == 0`). AMD's `ffx_frameinterpolation.h`
//!    then hard-snaps to 100% previous frame (`prev[uv + 0.5 * mv]`) — ignoring
//!    disocclusion and pulling un-vignetted interior pixels (and even the car's rear
//!    bumper) into the dark vignetted outer border, causing a sharp strobing border
//!    box around the screen edges on every generated frame.
//!    Smoothly scaling outgoing MV components by a C-infinity direction-preserving
//!    factor `(1 + r^4)^(-1/4)` relative to `1.7 * d_edge` guarantees 100% dense
//!    primary splat coverage right to pixel `0` / `W-1` / `H-1` and keeps both
//!    `fCurrColorGame` and `ComputeDisocclusionMask`'s `iSamplePosCurrent` strictly
//!    on-screen, eliminating the border box and edge tearing while leaving >90% of
//!    the screen interior untouched.
//!
//! 3. **Car-shadow flicker behind the car (screen-locked shadow stabilization):**
//!    The player car's shadow is cast flat onto the static road, so shadowed asphalt
//!    and lit asphalt share identical depth (no depth discontinuity) and carry the
//!    road's huge backward motion vector `mv_road`. AMD's `ffx_frameinterpolation.h`
//!    blends Game MVs vs Optical Flow using hue-only `NormalizedDot3`, which is blind
//!    to brightness on gray asphalt (`NormalizedDot3(dark_gray, light_gray) ~ 1.0`).
//!    FSR 3.1 FG therefore drags the dark car shadow backward along `mv_road` on every
//!    generated frame and snaps it back under the car on every real frame.
//!    For static-world moving pixels whose smoothed perceptual luminance stays steady
//!    at the same screen spot (`L_curr(uv) ~ L_prev(uv)`) while being much darker than
//!    their motion-connected road sample (`L_prev(uv + mv)` or steady `L_curr(uv - mv)`),
//!    we damp `out_vectors` toward `0` and keep `out_depth` at the nearer current-frame
//!    depth `d` (which causes AMD's `ComputeDisocclusionMask` to mark the newly lit
//!    road behind the shadow as disoccluded). World-locked shadows and lane lines move
//!    with `mv_road`, so their motion-connected samples match and stay untouched.

use std::mem::ManuallyDrop;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::s;

use crate::host;

const DEPTH_OUT_FORMAT: DXGI_FORMAT = DXGI_FORMAT_R32_FLOAT;
const MV_OUT_FORMAT: DXGI_FORMAT = DXGI_FORMAT_R16G16_FLOAT;
const LUMA_OUT_FORMAT: DXGI_FORMAT = DXGI_FORMAT_R16_FLOAT;
const REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
const WRITE: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
const VIEWS_PER_SLOT: u32 = 7;
const MAX_SLOTS: usize = 6;
/// Outgoing-edge half-MV slope bound (`k = 0.85` -> full MV bound `2 * k = 1.7 * d_edge`).
/// Guarantees `f'(y) <= 1 + k = 1.85 < 2.0` (dense 2x2 bilinear splat coverage with zero
/// empty border ring) and keeps both `uv_interp - 0.5 * mv` and `uv_interp - mv` on screen.
const EDGE_MV_LIMIT_FACTOR: f32 = 1.7;

/// Reversed-Z nearer-depth bias applied to screen-locked car-shadow road pixels
/// (`d_shadow = min(d * SHADOW_DEPTH_BIAS, 0.999)` -> `Z_shadow ~ Z / 1.18 ~ 0.85 * Z`).
/// Necessary because on flat ground `Z_t(shadow) == Z_{t-1}(road_behind_shadow)` (zero depth
/// jump), so without a virtual foreground bias AMD's `ComputeDisocclusionMask` (`Ksep` ~ 4-5.5%
/// of `Z`) never marks the newly lit road behind the shadow as disoccluded.
const SHADOW_DEPTH_BIAS: f32 = 1.18;

const SOURCE: &str = r#"
cbuffer Constants : register(b0) {
    row_major float4x4 curr_to_prev;
    uint2 render_size;
    uint2 mv_size;
    float2 mv_scale;
    uint flags; // bit 0: vectors_at_output, bit 1: has_prev_camera, bit 2: write_vectors,
                // bit 3: has_curr_color, bit 4: has_prev_luma, bit 5: color_is_linear
    float edge_limit_factor;
    uint2 color_size;
    float shadow_depth_bias;
    uint _pad;
};

Texture2D<float>    in_depth      : register(t0);
Texture2D<float2>   in_vectors    : register(t1);
Texture2D<float4>   in_curr_color : register(t2);
Texture2D<float>    in_prev_luma  : register(t3);
RWTexture2D<float>  out_depth     : register(u0);
RWTexture2D<float2> out_vectors   : register(u1);
RWTexture2D<float>  out_luma      : register(u2);

float rgb_to_luma(float3 rgb, bool is_linear) {
    float3 c = max(rgb, 0.0);
    float y = dot(c, float3(0.2126, 0.7152, 0.0722));
    if (is_linear) {
        y = sqrt(y / (y + 1.0));
    }
    return saturate(y);
}

float load_curr_luma_px(float2 uv, bool is_linear) {
    int2 p = clamp(int2(uv * float2(color_size)), int2(0, 0), int2(color_size) - int2(1, 1));
    return rgb_to_luma(in_curr_color.Load(int3(p, 0)).rgb, is_linear);
}

float sample_curr_luma(float2 uv, bool is_linear) {
    float2 step_uv = 1.5 / float2(render_size);
    float c = load_curr_luma_px(uv, is_linear) * 2.0;
    c += load_curr_luma_px(uv + float2(step_uv.x, 0.0), is_linear);
    c += load_curr_luma_px(uv - float2(step_uv.x, 0.0), is_linear);
    c += load_curr_luma_px(uv + float2(0.0, step_uv.y), is_linear);
    c += load_curr_luma_px(uv - float2(0.0, step_uv.y), is_linear);
    return c * (1.0 / 6.0);
}

float sample_prev_luma_bilinear(float2 uv) {
    float2 pos = uv * float2(render_size) - 0.5;
    int2 p0 = int2(floor(pos));
    float2 f = frac(pos);
    int2 hi = int2(render_size) - int2(1, 1);
    int2 p00 = clamp(p0, int2(0, 0), hi);
    int2 p10 = clamp(p0 + int2(1, 0), int2(0, 0), hi);
    int2 p01 = clamp(p0 + int2(0, 1), int2(0, 0), hi);
    int2 p11 = clamp(p0 + int2(1, 1), int2(0, 0), hi);
    float v00 = in_prev_luma.Load(int3(p00, 0));
    float v10 = in_prev_luma.Load(int3(p10, 0));
    float v01 = in_prev_luma.Load(int3(p01, 0));
    float v11 = in_prev_luma.Load(int3(p11, 0));
    return lerp(lerp(v00, v10, f.x), lerp(v01, v11, f.x), f.y);
}

[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x >= render_size.x || id.y >= render_size.y) return;

    float2 uv = (float2(id.xy) + 0.5) / float2(render_size);
    bool vectors_at_output = (flags & 1u) != 0u;
    bool has_prev_camera   = (flags & 2u) != 0u;
    bool write_vectors     = (flags & 4u) != 0u;
    bool has_curr_color    = (flags & 8u) != 0u;
    bool has_prev_luma     = (flags & 16u) != 0u;
    bool color_is_linear   = (flags & 32u) != 0u;

    float l_curr = 0.0;
    if (has_curr_color) {
        l_curr = sample_curr_luma(uv, color_is_linear);
        out_luma[id.xy] = l_curr;
    }

    // Read game motion vector and convert to UV and render-pixel units
    // (matching AMD ffx_frameinterpolation.cpp: mv_uv = raw * (mv_scale / mv_size)).
    int2 mv_pos = vectors_at_output
        ? int2(uv * float2(mv_size))
        : int2(id.xy);
    mv_pos = clamp(mv_pos, int2(0, 0), int2(mv_size) - int2(1, 1));
    float2 mv_raw = in_vectors.Load(int3(mv_pos, 0));
    float2 mv_uv  = mv_raw * (mv_scale / float2(mv_size));
    float2 mv_game_px = mv_uv * float2(render_size);

    // Smooth direction-preserving clamp on outgoing screen-edge motion so FSR 3.1's
    // primary MV splat (`uv + 0.5 * mv`) covers the entire screen with zero empty
    // border ring and `fCurrColorGame` never misses off-screen.
    float edge_scale = 1.0;
    if (edge_limit_factor > 0.0) {
        float lim_x = (mv_uv.x < 0.0) ? (edge_limit_factor * (1.0 - uv.x)) : (edge_limit_factor * uv.x);
        float lim_y = (mv_uv.y < 0.0) ? (edge_limit_factor * (1.0 - uv.y)) : (edge_limit_factor * uv.y);
        float rx = abs(mv_uv.x) / max(lim_x, 1e-5);
        float ry = abs(mv_uv.y) / max(lim_y, 1e-5);
        float r = max(rx, ry);
        float r2 = r * r;
        // (1 + r^4)^(-1/4) = rsqrt(sqrt(1 + r^4)), strictly in (0, 1].
        edge_scale = (r > 64.0) ? (1.0 / r) : rsqrt(sqrt(1.0 + r2 * r2));
    }

    float d = in_depth.Load(int3(id.xy, 0));

    // Preserve sky / far plane / exact near plane or stationary-camera frames untouched.
    if (!has_prev_camera || d <= 1e-6 || d >= 1.0 - 1e-6) {
        if (write_vectors) {
            out_vectors[id.xy] = mv_raw * edge_scale;
        }
        out_depth[id.xy] = d;
        return;
    }

    // Reproject current pixel into previous frame clip space assuming static world geometry.
    float4 clip = float4(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, d, 1.0);
    float4 prev_clip = mul(clip, curr_to_prev);
    if (prev_clip.w <= 1e-6) {
        if (write_vectors) {
            out_vectors[id.xy] = mv_raw * edge_scale;
        }
        out_depth[id.xy] = d;
        return;
    }
    float3 prev_ndc = prev_clip.xyz / prev_clip.w;
    float d_prev = clamp(prev_ndc.z, 1e-6, 1.0 - 1e-6);

    float2 uv_prev_cam = prev_ndc.xy * float2(0.5, -0.5) + 0.5;
    float2 mv_static_px = (uv_prev_cam - uv) * float2(render_size);

    // Shift depth toward frame (t - 1) ONLY for static-world pixels whose game MV
    // matches camera-only reprojection and that actually moved on screen.
    float mv_diff_px = length(mv_game_px - mv_static_px);
    float mv_len_px  = length(mv_game_px);
    float static_match = 1.0 - smoothstep(1.5, 4.5, mv_diff_px);
    float moving_match = smoothstep(0.75, 2.5, mv_len_px);
    float base_weight  = static_match * moving_match;

    // Foreground MV-disocclusion check: for moving static-world pixels (e.g. newly
    // uncovered asphalt behind a car's low rear diffuser or motorcycle wheel), trace
    // back to where this patch sat in frame (t - 1). If that spot holds a foreground
    // object with a strongly different motion vector (e.g. stationary player vehicle
    // vs fast-moving road) at similar/nearer depth, push `out_depth` slightly deeper
    // so AMD's `ComputeDisocclusionMask` rejects `prev_color(bumper)` cleanly.
    float fg_disocc = 0.0;
    if (write_vectors && base_weight > 0.01 && edge_scale > 0.35) {
        float2 uv_prev_chk = uv + mv_uv;
        if (uv_prev_chk.x >= 0.0 && uv_prev_chk.x <= 1.0 && uv_prev_chk.y >= 0.0 && uv_prev_chk.y <= 1.0) {
            int2 prev_mv_pos = clamp(int2(uv_prev_chk * float2(mv_size)), int2(0, 0), int2(mv_size) - int2(1, 1));
            float2 mv_at_prev_raw = in_vectors.Load(int3(prev_mv_pos, 0));
            float2 mv_at_prev_px  = mv_at_prev_raw * (mv_scale / float2(mv_size)) * float2(render_size);
            float mv_sep_px = length(mv_game_px - mv_at_prev_px);

            int2 prev_d_pos = clamp(int2(uv_prev_chk * float2(render_size)), int2(0, 0), int2(render_size) - int2(1, 1));
            float d_at_prev = in_depth.Load(int3(prev_d_pos, 0));

            float sep_w   = smoothstep(6.0, 14.0, mv_sep_px);
            float depth_w = smoothstep(d_prev * 0.85, d_prev * 0.96, d_at_prev) * step(1e-5, d_at_prev);
            fg_disocc = base_weight * sep_w * depth_w * smoothstep(0.35, 0.75, edge_scale);
        }
    }

    // Screen-locked car lighting stabilization (dark daytime shadows AND bright night
    // underglow/taillight pools cast by a screen-locked vehicle onto moving road).
    float shadow_lock = 0.0;
    if (has_curr_color && has_prev_luma && write_vectors && base_weight > 0.01 && edge_scale > 0.35) {
        float l_prev_here = in_prev_luma.Load(int3(id.xy, 0));
        float static_err  = abs(l_curr - l_prev_here);
        float static_tol  = max(l_curr, l_prev_here) * 0.25 + 0.022;
        float screen_locked = 1.0 - smoothstep(static_tol, static_tol * 2.0, static_err);

        if (screen_locked > 0.01) {
            float mismatch = 0.0;

            // Leading / bumper edge: where this road patch came from (`uv + mv`) had different lighting.
            float2 uv_prev_mv = uv + mv_uv;
            if (uv_prev_mv.x >= 0.0 && uv_prev_mv.x <= 1.0 && uv_prev_mv.y >= 0.0 && uv_prev_mv.y <= 1.0) {
                float l_prev_warped = sample_prev_luma_bilinear(uv_prev_mv);
                float diff_vs_prev = abs(l_prev_warped - l_curr);
                float thresh_prev = min(l_curr, l_prev_warped) * 0.25 + 0.024;
                mismatch = max(mismatch, smoothstep(thresh_prev, thresh_prev * 1.8, diff_vs_prev));
            }

            // Trailing edge: check both full step (`uv - mv`) and half step (`uv - 0.5 * mv`)
            // so pools near the bottom of the screen (where `uv - mv` falls off-screen) still lock.
            float2 uv_next_full = uv - mv_uv;
            bool full_in = (uv_next_full.x >= 0.0 && uv_next_full.x <= 1.0 && uv_next_full.y >= 0.0 && uv_next_full.y <= 1.0);
            float2 uv_next_mv = full_in ? uv_next_full : (uv - 0.5 * mv_uv);
            if (uv_next_mv.x >= 0.0 && uv_next_mv.x <= 1.0 && uv_next_mv.y >= 0.0 && uv_next_mv.y <= 1.0) {
                float l_curr_next = sample_curr_luma(uv_next_mv, color_is_linear);
                float l_prev_next = sample_prev_luma_bilinear(uv_next_mv);
                float next_err = abs(l_curr_next - l_prev_next);
                float next_tol = max(l_curr_next, l_prev_next) * 0.25 + 0.022;
                float next_locked = 1.0 - smoothstep(next_tol, next_tol * 2.0, next_err);
                float diff_vs_next = abs(l_curr_next - l_prev_here);
                float thresh_next = min(l_prev_here, l_curr_next) * 0.25 + 0.024;
                mismatch = max(mismatch, next_locked * smoothstep(thresh_next, thresh_next * 1.8, diff_vs_next));
            }

            shadow_lock = base_weight * screen_locked * mismatch * smoothstep(0.35, 0.75, edge_scale) * (1.0 - fg_disocc);
        }
    }

    float mv_keep = edge_scale * (1.0 - shadow_lock);
    if (write_vectors) {
        out_vectors[id.xy] = mv_raw * mv_keep;
    }

    // For normal static road, shift depth to frame (t - 1) (`d_prev`); where a foreground
    // silhouette just uncovered this road pixel (`fg_disocc`), push reversed-Z depth deeper
    // so AMD's `ComputeDisocclusionMask` rejects `prev_color(bumper)` cleanly. For screen-locked
    // car shadows/underglow, apply a small nearer bias so AMD sees a clean edge step.
    float alpha = base_weight * mv_keep;
    float d_road = lerp(d, d_prev, alpha);
    d_road = lerp(d_road, d_road * 0.65, fg_disocc);
    float d_shadow = min(d * shadow_depth_bias, 0.999);
    out_depth[id.xy] = lerp(d_road, d_shadow, shadow_lock);
}
"#;

#[repr(C)]
struct Constants {
    curr_to_prev: [[f32; 4]; 4],
    render_size: [u32; 2],
    mv_size: [u32; 2],
    mv_scale: [f32; 2],
    flags: u32,
    edge_limit_factor: f32,
    color_size: [u32; 2],
    shadow_depth_bias: f32,
    _pad: u32,
}

const WORDS: u32 = (size_of::<Constants>() / 4) as u32;

fn parse_toggle_default_on(raw: Option<&str>) -> bool {
    !matches!(
        raw.map(str::trim).map(str::to_ascii_lowercase).as_deref(),
        Some("0" | "off" | "false" | "no")
    )
}

/// Whether the FSR 3.1 depth/edge pre-pass is enabled (`LARP_FSR_FG_DEPTH_COMP`, default on).
pub(crate) fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        let on = parse_toggle_default_on(std::env::var("LARP_FSR_FG_DEPTH_COMP").ok().as_deref());
        if !on {
            tracing::info!("FSR frame generation: depth/edge pre-pass off (LARP_FSR_FG_DEPTH_COMP=0)");
        }
        on
    })
}

/// Whether screen-locked car-shadow stabilization inside the FSR 3.1 pre-pass is enabled
/// (`LARP_FSR_FG_SHADOW_FIX`, default on).
pub(crate) fn shadow_fix_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        let on = parse_toggle_default_on(std::env::var("LARP_FSR_FG_SHADOW_FIX").ok().as_deref());
        if !on {
            tracing::info!("FSR frame generation: car-shadow stabilization off (LARP_FSR_FG_SHADOW_FIX=0)");
        }
        on
    })
}

fn depth_srv_format(fmt: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    match fmt {
        DXGI_FORMAT_R32_TYPELESS | DXGI_FORMAT_R32_FLOAT => Some(DXGI_FORMAT_R32_FLOAT),
        DXGI_FORMAT_R16_TYPELESS | DXGI_FORMAT_R16_UNORM => Some(DXGI_FORMAT_R16_UNORM),
        DXGI_FORMAT_R24G8_TYPELESS | DXGI_FORMAT_R24_UNORM_X8_TYPELESS => Some(DXGI_FORMAT_R24_UNORM_X8_TYPELESS),
        DXGI_FORMAT_R32G8X24_TYPELESS | DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS => Some(DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS),
        _ => None,
    }
}

fn mv_srv_format(fmt: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    match fmt {
        DXGI_FORMAT_R16G16_TYPELESS | DXGI_FORMAT_R16G16_FLOAT => Some(DXGI_FORMAT_R16G16_FLOAT),
        DXGI_FORMAT_R32G32_TYPELESS | DXGI_FORMAT_R32G32_FLOAT => Some(DXGI_FORMAT_R32G32_FLOAT),
        DXGI_FORMAT_R16G16B16A16_TYPELESS | DXGI_FORMAT_R16G16B16A16_FLOAT => Some(DXGI_FORMAT_R16G16B16A16_FLOAT),
        DXGI_FORMAT_R32G32B32A32_TYPELESS | DXGI_FORMAT_R32G32B32A32_FLOAT => Some(DXGI_FORMAT_R32G32B32A32_FLOAT),
        _ => None,
    }
}

/// Maps `pictures.kept`'s DXGI format to an SRV format plus whether shader reads
/// return linear light (`true` for `_SRGB` and `R16G16B16A16_FLOAT`) vs perceptually
/// encoded `[0, 1]` values (`false` for SDR `_UNORM` and HDR10 PQ `R10G10B10A2_UNORM`).
fn color_srv_format(fmt: DXGI_FORMAT) -> Option<(DXGI_FORMAT, bool)> {
    match fmt {
        DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_R8G8B8A8_TYPELESS => Some((DXGI_FORMAT_R8G8B8A8_UNORM, false)),
        DXGI_FORMAT_R8G8B8A8_UNORM_SRGB => Some((DXGI_FORMAT_R8G8B8A8_UNORM_SRGB, true)),
        DXGI_FORMAT_B8G8R8A8_UNORM | DXGI_FORMAT_B8G8R8A8_TYPELESS => Some((DXGI_FORMAT_B8G8R8A8_UNORM, false)),
        DXGI_FORMAT_B8G8R8A8_UNORM_SRGB => Some((DXGI_FORMAT_B8G8R8A8_UNORM_SRGB, true)),
        DXGI_FORMAT_R10G10B10A2_UNORM | DXGI_FORMAT_R10G10B10A2_TYPELESS => Some((DXGI_FORMAT_R10G10B10A2_UNORM, false)),
        DXGI_FORMAT_R16G16B16A16_FLOAT | DXGI_FORMAT_R16G16B16A16_TYPELESS => Some((DXGI_FORMAT_R16G16B16A16_FLOAT, true)),
        _ => None,
    }
}

struct Slot {
    depth: ID3D12Resource,
    vectors: ID3D12Resource,
    luma: ID3D12Resource,
    sent: u64,
}

/// Persistent compute pipeline and ring-buffered output textures for FSR 3.1.
pub(crate) struct DepthComp {
    root: ID3D12RootSignature,
    pipeline: ID3D12PipelineState,
    heap: ID3D12DescriptorHeap,
    step: u32,
    tex_size: [u32; 2],
    slots: Vec<Slot>,
    last_luma_slot: Option<usize>,
    last_luma_render_size: Option<[u32; 2]>,
    failed: bool,
}

// SAFETY: D3D12 objects owned exclusively under `dlssfg::PRESENTING`'s mutex.
unsafe impl Send for DepthComp {}

pub(crate) struct Inputs<'a> {
    pub depth: &'a ID3D12Resource,
    pub vectors: &'a ID3D12Resource,
    pub curr_color: Option<&'a ID3D12Resource>,
    pub curr_to_prev: Option<[[f32; 4]; 4]>,
    pub render_size: [u32; 2],
    pub mv_size: [u32; 2],
    pub mv_scale: [f32; 2],
    pub vectors_at_output: bool,
    pub reset: bool,
}

pub(crate) struct Recorded {
    pub depth: ID3D12Resource,
    pub vectors: Option<ID3D12Resource>,
    pub luma: ID3D12Resource,
    pub prev_luma: Option<ID3D12Resource>,
    pub slot_index: usize,
    pub prev_luma_slot: Option<usize>,
    pub wrote_luma: bool,
    pub render_size: [u32; 2],
}

impl DepthComp {
    fn new(device: &ID3D12Device, tex_size: [u32; 2]) -> Result<Self, String> {
        let ranges = [
            D3D12_DESCRIPTOR_RANGE {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
                NumDescriptors: 4,
                BaseShaderRegister: 0,
                OffsetInDescriptorsFromTableStart: 0,
                ..Default::default()
            },
            D3D12_DESCRIPTOR_RANGE {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
                NumDescriptors: 3,
                BaseShaderRegister: 0,
                OffsetInDescriptorsFromTableStart: 4,
                ..Default::default()
            },
        ];
        let table = D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                    NumDescriptorRanges: ranges.len() as u32,
                    pDescriptorRanges: ranges.as_ptr(),
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        };
        let root = host::root_signature_from_params(device, &[host::root_param_constants(0, WORDS), table])
            .map_err(|e| format!("depth_comp root signature: {e}"))?;
        let code = host::compile(SOURCE, s!("main"), s!("cs_5_1"))
            .map_err(|e| format!("depth_comp shader: {e}"))?;
        let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: ManuallyDrop::new(Some(root.clone())),
            CS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: code.as_ptr().cast(),
                BytecodeLength: code.len(),
            },
            ..Default::default()
        };
        // SAFETY: shader bytecode and root signature live through PSO creation.
        let pipeline = unsafe { device.CreateComputePipelineState(&desc) };
        drop(ManuallyDrop::into_inner(desc.pRootSignature));
        let pipeline = pipeline.map_err(|e| format!("depth_comp pipeline: {e}"))?;
        // SAFETY: plain descriptor heap creation on the host device.
        let (heap, step) = unsafe {
            let heap: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: MAX_SLOTS as u32 * VIEWS_PER_SLOT,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .map_err(|e| format!("depth_comp descriptor heap: {e}"))?;
            let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
            (heap, step)
        };
        Ok(Self {
            root,
            pipeline,
            heap,
            step,
            tex_size,
            slots: Vec::with_capacity(MAX_SLOTS),
            last_luma_slot: None,
            last_luma_render_size: None,
            failed: false,
        })
    }

    fn make_texture(device: &ID3D12Device, size: [u32; 2], format: DXGI_FORMAT) -> Result<ID3D12Resource, String> {
        let props = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(size[0]),
            Height: size[1],
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let mut texture: Option<ID3D12Resource> = None;
        // SAFETY: plain committed texture creation on the host device.
        unsafe {
            device
                .CreateCommittedResource(&props, D3D12_HEAP_FLAG_NONE, &desc, REST, None, &mut texture)
                .map_err(|e| format!("depth_comp texture {size:?} fmt {}: {e}", format.0))?;
        }
        let tex = texture.ok_or_else(|| "missing depth_comp texture".to_owned())?;
        crate::hostmem::committed(crate::hostmem::Pool::FrameGen, &props, &tex);
        Ok(tex)
    }

    /// Ensures the pipeline exists and matches `depth`'s dimensions, then records
    /// depth compensation, outgoing-edge MV clamping, and screen-locked shadow
    /// stabilization onto `list`, leaving the returned textures in
    /// `NON_PIXEL_SHADER_RESOURCE` (`STATE_COMPUTE_READ`).
    pub(crate) fn record(
        slot_opt: &mut Option<Self>,
        device: &ID3D12Device,
        list: &ID3D12GraphicsCommandList,
        finished: u64,
        inp: &Inputs<'_>,
    ) -> Option<Recorded> {
        if !enabled() {
            return None;
        }
        if inp.render_size[0] == 0 || inp.render_size[1] == 0 || inp.mv_size[0] == 0 || inp.mv_size[1] == 0 {
            return None;
        }
        let valid_matrix = inp.curr_to_prev.filter(|m| m.iter().flatten().all(|v| v.is_finite()));
        // SAFETY: live D3D12 input resources.
        let (depth_desc, mv_desc) = unsafe { (inp.depth.GetDesc(), inp.vectors.GetDesc()) };
        let depth_fmt = depth_srv_format(depth_desc.Format)?;
        let mv_fmt = mv_srv_format(mv_desc.Format)?;
        let tex_size = [u32::try_from(depth_desc.Width).ok()?, depth_desc.Height];
        let mv_tex_size = [u32::try_from(mv_desc.Width).ok()?, mv_desc.Height];
        if tex_size[0] < inp.render_size[0] || tex_size[1] < inp.render_size[1] {
            return None;
        }
        let write_vectors = !inp.vectors_at_output && mv_tex_size == tex_size;
        if valid_matrix.is_none() && !write_vectors {
            return None;
        }

        let color_info = if shadow_fix_enabled() {
            inp.curr_color.and_then(|res| {
                // SAFETY: live D3D12 color texture (`pictures.kept` in `NON_PIXEL_SHADER_RESOURCE`).
                let desc = unsafe { res.GetDesc() };
                let (srv_fmt, is_linear) = color_srv_format(desc.Format)?;
                let dims = [u32::try_from(desc.Width).ok()?, desc.Height];
                (dims[0] > 0 && dims[1] > 0).then_some((res, srv_fmt, is_linear, dims))
            })
        } else {
            None
        };

        let need_new = match slot_opt.as_ref() {
            Some(s) if s.failed => return None,
            Some(s) => s.tex_size != tex_size,
            None => true,
        };
        if need_new {
            match Self::new(device, tex_size) {
                Ok(made) => *slot_opt = Some(made),
                Err(err) => {
                    static WARNED: AtomicBool = AtomicBool::new(false);
                    if !WARNED.swap(true, Relaxed) {
                        tracing::warn!(%err, "FSR frame generation: depth/edge pre-pass unavailable; using raw inputs");
                    }
                    if let Some(s) = slot_opt.as_mut() {
                        s.failed = true;
                    }
                    return None;
                }
            }
        }
        let state = slot_opt.as_mut()?;

        let prev_luma_slot = if !inp.reset
            && color_info.is_some()
            && state.last_luma_render_size == Some(inp.render_size)
        {
            state.last_luma_slot.filter(|&i| i < state.slots.len())
        } else {
            None
        };

        // Pick an idle slot without aliasing `prev_luma_slot` (read in this same dispatch).
        let slot_index = match state
            .slots
            .iter()
            .enumerate()
            .position(|(i, s)| s.sent <= finished && Some(i) != prev_luma_slot)
        {
            Some(i) => i,
            None => {
                if state.slots.len() >= MAX_SLOTS {
                    return None;
                }
                let depth_tex = match Self::make_texture(device, tex_size, DEPTH_OUT_FORMAT) {
                    Ok(t) => t,
                    Err(err) => {
                        static WARNED: AtomicBool = AtomicBool::new(false);
                        if !WARNED.swap(true, Relaxed) {
                            tracing::warn!(%err, "FSR frame generation: depth slot allocation failed");
                        }
                        return None;
                    }
                };
                let vectors_tex = match Self::make_texture(device, tex_size, MV_OUT_FORMAT) {
                    Ok(t) => t,
                    Err(err) => {
                        static WARNED: AtomicBool = AtomicBool::new(false);
                        if !WARNED.swap(true, Relaxed) {
                            tracing::warn!(%err, "FSR frame generation: MV slot allocation failed");
                        }
                        return None;
                    }
                };
                let luma_tex = match Self::make_texture(device, tex_size, LUMA_OUT_FORMAT) {
                    Ok(t) => t,
                    Err(err) => {
                        static WARNED: AtomicBool = AtomicBool::new(false);
                        if !WARNED.swap(true, Relaxed) {
                            tracing::warn!(%err, "FSR frame generation: luma slot allocation failed");
                        }
                        return None;
                    }
                };
                state.slots.push(Slot {
                    depth: depth_tex,
                    vectors: vectors_tex,
                    luma: luma_tex,
                    sent: 0,
                });
                state.slots.len() - 1
            }
        };

        let out_depth = state.slots[slot_index].depth.clone();
        let out_vectors = state.slots[slot_index].vectors.clone();
        let out_luma = state.slots[slot_index].luma.clone();
        let prev_luma = prev_luma_slot.map(|i| state.slots[i].luma.clone());

        let identity = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ];
        let mut flags = u32::from(inp.vectors_at_output);
        if valid_matrix.is_some() {
            flags |= 1 << 1;
        }
        if write_vectors {
            flags |= 1 << 2;
        }
        let (color_size, wrote_luma) = if let Some((_, _, is_linear, dims)) = color_info {
            flags |= 1 << 3;
            if prev_luma.is_some() {
                flags |= 1 << 4;
            }
            if is_linear {
                flags |= 1 << 5;
            }
            (dims, true)
        } else {
            ([1, 1], false)
        };
        let constants = Constants {
            curr_to_prev: valid_matrix.unwrap_or(identity),
            render_size: inp.render_size,
            mv_size: inp.mv_size,
            mv_scale: inp.mv_scale.map(|v| if v == 0.0 { 1.0 } else { v }),
            flags,
            edge_limit_factor: EDGE_MV_LIMIT_FACTOR,
            color_size,
            shadow_depth_bias: SHADOW_DEPTH_BIAS,
            _pad: 0,
        };
        let gx = inp.render_size[0].div_ceil(8);
        let gy = inp.render_size[1].div_ceil(8);

        // SAFETY: slot `slot_index` is idle (`sent <= finished`) and distinct from
        // `prev_luma_slot`; all SRV inputs rest in `NON_PIXEL_SHADER_RESOURCE`;
        // outputs transition REST -> WRITE -> REST.
        unsafe {
            let base = slot_index as u32 * VIEWS_PER_SLOT * state.step;
            let cpu = |i: u32| D3D12_CPU_DESCRIPTOR_HANDLE {
                ptr: state.heap.GetCPUDescriptorHandleForHeapStart().ptr + (base + i * state.step) as usize,
            };
            let gpu = D3D12_GPU_DESCRIPTOR_HANDLE {
                ptr: state.heap.GetGPUDescriptorHandleForHeapStart().ptr + u64::from(base),
            };
            let srv = |fmt: DXGI_FORMAT| D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: fmt,
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2D: D3D12_TEX2D_SRV {
                        MipLevels: 1,
                        ..Default::default()
                    },
                },
            };
            let uav = |fmt: DXGI_FORMAT| D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: fmt,
                ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Texture2D: D3D12_TEX2D_UAV::default(),
                },
            };
            device.CreateShaderResourceView(inp.depth, Some(&srv(depth_fmt)), cpu(0));
            device.CreateShaderResourceView(inp.vectors, Some(&srv(mv_fmt)), cpu(1));
            if let Some((color_res, color_fmt, _, _)) = color_info {
                device.CreateShaderResourceView(color_res, Some(&srv(color_fmt)), cpu(2));
            } else {
                device.CreateShaderResourceView(inp.depth, Some(&srv(depth_fmt)), cpu(2));
            }
            if let Some(prev_res) = prev_luma.as_ref() {
                device.CreateShaderResourceView(prev_res, Some(&srv(LUMA_OUT_FORMAT)), cpu(3));
            } else {
                device.CreateShaderResourceView(inp.depth, Some(&srv(depth_fmt)), cpu(3));
            }
            device.CreateUnorderedAccessView(&out_depth, None, Some(&uav(DEPTH_OUT_FORMAT)), cpu(4));
            device.CreateUnorderedAccessView(&out_vectors, None, Some(&uav(MV_OUT_FORMAT)), cpu(5));
            device.CreateUnorderedAccessView(&out_luma, None, Some(&uav(LUMA_OUT_FORMAT)), cpu(6));

            list.SetDescriptorHeaps(&[Some(state.heap.clone())]);
            list.SetComputeRootSignature(&state.root);
            list.SetPipelineState(&state.pipeline);
            list.SetComputeRoot32BitConstants(0, WORDS, (&raw const constants).cast(), 0);
            list.SetComputeRootDescriptorTable(1, gpu);
            list.ResourceBarrier(&[
                host::transition(&out_depth, REST, WRITE),
                host::transition(&out_vectors, REST, WRITE),
                host::transition(&out_luma, REST, WRITE),
            ]);
            list.Dispatch(gx, gy, 1);
            list.ResourceBarrier(&[
                host::transition(&out_depth, WRITE, REST),
                host::transition(&out_vectors, WRITE, REST),
                host::transition(&out_luma, WRITE, REST),
            ]);
        }

        static HEARTBEAT: AtomicBool = AtomicBool::new(false);
        if !HEARTBEAT.swap(true, Relaxed) {
            tracing::info!(
                size = format_args!("{}x{}", tex_size[0], tex_size[1]),
                render = format_args!("{}x{}", inp.render_size[0], inp.render_size[1]),
                depth_fmt = depth_desc.Format.0,
                mv_fmt = mv_desc.Format.0,
                edge_clamp = write_vectors,
                shadow_fix = wrote_luma,
                shadow_bias = SHADOW_DEPTH_BIAS,
                "FSR frame generation: depth compensation + outgoing-edge MV clamp + shadow stabilization active"
            );
        }

        Some(Recorded {
            depth: out_depth,
            vectors: write_vectors.then_some(out_vectors),
            luma: out_luma,
            prev_luma,
            slot_index,
            prev_luma_slot,
            wrote_luma,
            render_size: inp.render_size,
        })
    }

    /// Marks the slot(s) recorded on the latest submitted list with its fence value
    /// and advances luma history only once the list actually submitted.
    pub(crate) fn mark_sent(&mut self, rec: &Recorded, sent: u64) {
        if let Some(slot) = self.slots.get_mut(rec.slot_index) {
            slot.sent = sent;
        }
        if let Some(prev) = rec.prev_luma_slot
            && let Some(slot) = self.slots.get_mut(prev)
        {
            slot.sent = slot.sent.max(sent);
        }
        if rec.wrote_luma {
            self.last_luma_slot = Some(rec.slot_index);
            self.last_luma_render_size = Some(rec.render_size);
        } else {
            self.last_luma_slot = None;
            self.last_luma_render_size = None;
        }
    }

    /// Clones the descriptor heap so `Presenting::retire` keeps it alive until the GPU fence passes.
    pub(crate) fn heap_clone(&self) -> ID3D12DescriptorHeap {
        self.heap.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edge_clamp_scale(uv: [f64; 2], mv_uv: [f64; 2], limit_factor: f64) -> f64 {
        let lim_x = if mv_uv[0] < 0.0 { limit_factor * (1.0 - uv[0]) } else { limit_factor * uv[0] };
        let lim_y = if mv_uv[1] < 0.0 { limit_factor * (1.0 - uv[1]) } else { limit_factor * uv[1] };
        let rx = mv_uv[0].abs() / lim_x.max(1e-5);
        let ry = mv_uv[1].abs() / lim_y.max(1e-5);
        let r = rx.max(ry);
        let r2 = r * r;
        1.0 / (1.0 + r2 * r2).powf(0.25)
    }

    /// CPU mirror of the HLSL depth compensation + edge clamp formula for deterministic math verification.
    fn compensate_pixel(
        curr_to_prev: &[[f64; 4]; 4],
        uv: [f64; 2],
        d: f64,
        mv_game_px: [f64; 2],
        render_size: [f64; 2],
    ) -> (f64, [f64; 2]) {
        let mv_uv = [mv_game_px[0] / render_size[0], mv_game_px[1] / render_size[1]];
        let edge_scale = edge_clamp_scale(uv, mv_uv, f64::from(EDGE_MV_LIMIT_FACTOR));
        let mv_out_px = [mv_game_px[0] * edge_scale, mv_game_px[1] * edge_scale];
        if d <= 1e-6 || d >= 1.0 - 1e-6 {
            return (d, mv_out_px);
        }
        let clip = [uv[0] * 2.0 - 1.0, 1.0 - uv[1] * 2.0, d, 1.0];
        let mut prev = [0.0; 4];
        for c in 0..4 {
            prev[c] = (0..4).map(|r| clip[r] * curr_to_prev[r][c]).sum();
        }
        if prev[3] <= 1e-6 {
            return (d, mv_out_px);
        }
        let ndc = [prev[0] / prev[3], prev[1] / prev[3], prev[2] / prev[3]];
        let d_prev = ndc[2].clamp(1e-6, 1.0 - 1e-6);
        let uv_prev = [ndc[0] * 0.5 + 0.5, 0.5 - ndc[1] * 0.5];
        let mv_static_px = [(uv_prev[0] - uv[0]) * render_size[0], (uv_prev[1] - uv[1]) * render_size[1]];

        let smoothstep = |e0: f64, e1: f64, x: f64| {
            let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
            t * t * (3.0 - 2.0 * t)
        };
        let mv_diff_px = ((mv_game_px[0] - mv_static_px[0]).powi(2) + (mv_game_px[1] - mv_static_px[1]).powi(2)).sqrt();
        let mv_len_px = (mv_game_px[0].powi(2) + mv_game_px[1].powi(2)).sqrt();
        let alpha = (1.0 - smoothstep(1.5, 4.5, mv_diff_px)) * smoothstep(0.75, 2.5, mv_len_px) * edge_scale;
        (d + (d_prev - d) * alpha, mv_out_px)
    }

    #[test]
    fn forward_driving_shifts_static_road_behind_car_while_keeping_car_untouched() {
        let near = 0.15_f64;
        let far = 10000.0_f64;
        let fov = 0.47109_f64;
        let render = [1712.0, 960.0];
        let aspect = render[0] / render[1];
        let sx = 1.0 / ((fov / 2.0).tan() * aspect);
        let sy = 1.0 / (fov / 2.0).tan();
        let a = near / (far - near);
        let b = near * far / (far - near);
        let to_clip = [[sx, 0.0, 0.0, 0.0], [0.0, sy, 0.0, 0.0], [0.0, 0.0, a, -1.0], [0.0, 0.0, b, 0.0]];
        let from_clip = [[1.0 / sx, 0.0, 0.0, 0.0], [0.0, 1.0 / sy, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0 / b], [0.0, 0.0, -1.0, a / b]];
        let mul = |x: &[[f64; 4]; 4], y: &[[f64; 4]; 4]| {
            let mut out = [[0.0; 4]; 4];
            for r in 0..4 {
                for c in 0..4 {
                    out[r][c] = (0..4).map(|k| x[r][k] * y[k][c]).sum();
                }
            }
            out
        };
        let to_world_curr = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, -1.2, 1.0]];
        let from_world_prev = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]];
        let curr_to_prev = mul(&mul(&mul(&from_clip, &to_world_curr), &from_world_prev), &to_clip);

        let depth_of_z = |z: f64| -a + b / z;
        let z_of_depth = |d: f64| b / (d + a);

        // 1. Player car rear bumper at Z = 4.0 m, screen-locked (mv_game = 0).
        let d_car = depth_of_z(4.0);
        let (d_car_out, _) = compensate_pixel(&curr_to_prev, [0.5, 0.80], d_car, [0.0, 0.0], render);
        assert!((z_of_depth(d_car_out) - 4.0).abs() < 1e-6, "car depth must remain 4.0 m");

        // 2. Uncovered road behind car (interior y=0.86, away from screen edge) at Z_t = 3.4 m (< Z_car = 4.0 m!).
        let road_uv = [0.5, 0.86];
        let d_road = depth_of_z(3.4);
        let clip = [road_uv[0] * 2.0 - 1.0, 1.0 - road_uv[1] * 2.0, d_road, 1.0];
        let mut prev = [0.0; 4];
        for c in 0..4 {
            prev[c] = (0..4).map(|r| clip[r] * curr_to_prev[r][c]).sum();
        }
        let uv_prev = [(prev[0] / prev[3]) * 0.5 + 0.5, 0.5 - (prev[1] / prev[3]) * 0.5];
        let mv_road_px = [(uv_prev[0] - road_uv[0]) * render[0], (uv_prev[1] - road_uv[1]) * render[1]];
        assert!(mv_road_px[1] < -50.0, "road MV must point strongly upward into car: {mv_road_px:?}");

        let (d_road_out, _) = compensate_pixel(&curr_to_prev, road_uv, d_road, mv_road_px, render);
        let z_road_out = z_of_depth(d_road_out);
        assert!(z_road_out > 4.4, "road must shift from 3.4 m to behind car (>4.4 m), got {z_road_out}");
        assert!(d_car_out > d_road_out, "car must beat road in reversed-Z InterlockedMax");
    }

    #[test]
    fn outgoing_edge_mv_clamp_keeps_splat_dense_and_all_samples_on_screen() {
        // Driving forward: road near bottom edge has strong upward MV (mv_y = -0.14 UV).
        let mv_in = [0.0, -0.14];
        let h = 960_usize;
        let mut prev_interp_y = -1.0_f64;
        for py in 750..h {
            let y = (py as f64 + 0.5) / h as f64;
            let s = edge_clamp_scale([0.5, y], mv_in, f64::from(EDGE_MV_LIMIT_FACTOR));
            let mv_y = mv_in[1] * s;
            let y_interp = y + 0.5 * mv_y;
            let y_curr = y_interp - 0.5 * mv_y;
            let y_disocc_curr = y_interp - mv_y;
            assert!(y_interp >= 0.0 && y_interp <= 1.0, "y_interp out of bounds at py={py}: {y_interp}");
            assert!(y_curr >= 0.0 && y_curr <= 1.0, "y_curr out of bounds at py={py}: {y_curr}");
            assert!(y_disocc_curr < 1.0, "disocclusion curr sample off-screen at py={py}: {y_disocc_curr}");
            if prev_interp_y >= 0.0 {
                let step_px = (y_interp - prev_interp_y) * h as f64;
                assert!(step_px > 0.0 && step_px < 1.95, "non-dense splat step {step_px} at py={py}");
            }
            prev_interp_y = y_interp;
        }
        assert!(prev_interp_y > 0.998, "primary splat must reach bottom edge, ended at {prev_interp_y}");

        // Interior pixel well away from edges stays >99% untouched.
        assert!(edge_clamp_scale([0.5, 0.65], [0.02, -0.05], f64::from(EDGE_MV_LIMIT_FACTOR)) > 0.995);

        // Entering-edge motion (e.g. object entering right edge, mv_x > 0 at uv.x = 0.99) stays untouched.
        assert!(edge_clamp_scale([0.99, 0.5], [0.08, 0.0], f64::from(EDGE_MV_LIMIT_FACTOR)) > 0.999);

        // Diagonal corner motion preserves exact vector angle (direction).
        let diag = [-0.11, -0.13];
        let s = edge_clamp_scale([0.97, 0.96], diag, f64::from(EDGE_MV_LIMIT_FACTOR));
        assert!(s < 0.6 && s > 0.1);
        assert!(((diag[0] * s) / (diag[1] * s) - diag[0] / diag[1]).abs() < 1e-12);
    }

    #[test]
    fn shader_formats_map_all_typeless_depth_and_mv_formats() {
        assert_eq!(depth_srv_format(DXGI_FORMAT_R32G8X24_TYPELESS), Some(DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS));
        assert_eq!(depth_srv_format(DXGI_FORMAT_R32_TYPELESS), Some(DXGI_FORMAT_R32_FLOAT));
        assert_eq!(depth_srv_format(DXGI_FORMAT_R24G8_TYPELESS), Some(DXGI_FORMAT_R24_UNORM_X8_TYPELESS));
        assert_eq!(depth_srv_format(DXGI_FORMAT_R16_TYPELESS), Some(DXGI_FORMAT_R16_UNORM));
        assert_eq!(mv_srv_format(DXGI_FORMAT_R16G16_FLOAT), Some(DXGI_FORMAT_R16G16_FLOAT));
        assert_eq!(mv_srv_format(DXGI_FORMAT_R32G32_FLOAT), Some(DXGI_FORMAT_R32G32_FLOAT));
        assert_eq!(color_srv_format(DXGI_FORMAT_R8G8B8A8_UNORM), Some((DXGI_FORMAT_R8G8B8A8_UNORM, false)));
        assert_eq!(color_srv_format(DXGI_FORMAT_R8G8B8A8_UNORM_SRGB), Some((DXGI_FORMAT_R8G8B8A8_UNORM_SRGB, true)));
        assert_eq!(color_srv_format(DXGI_FORMAT_R10G10B10A2_UNORM), Some((DXGI_FORMAT_R10G10B10A2_UNORM, false)));
        assert_eq!(color_srv_format(DXGI_FORMAT_R16G16B16A16_FLOAT), Some((DXGI_FORMAT_R16G16B16A16_FLOAT, true)));
        assert_eq!(WORDS, 28);
        assert!(parse_toggle_default_on(None));
        assert!(parse_toggle_default_on(Some("1")));
        assert!(!parse_toggle_default_on(Some("0")));
        assert!(!parse_toggle_default_on(Some("off")));
    }

    #[test]
    fn shadow_lock_isolates_car_shadow_and_leaves_world_shadows_and_road_untouched() {
        let smoothstep = |e0: f64, e1: f64, x: f64| {
            let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
            t * t * (3.0 - 2.0 * t)
        };
        let eval_lock = |l_curr: f64, l_prev_here: f64, l_prev_warped: f64, l_curr_next: f64, l_prev_next: f64| {
            let static_err = (l_curr - l_prev_here).abs();
            let static_tol = l_curr.max(l_prev_here) * 0.25 + 0.022;
            let screen_locked = 1.0 - smoothstep(static_tol, static_tol * 2.0, static_err);

            let thresh_prev = l_curr * 0.25 + 0.020;
            let m_prev = smoothstep(thresh_prev, thresh_prev * 1.8, l_prev_warped - l_curr);

            let next_err = (l_curr_next - l_prev_next).abs();
            let next_tol = l_curr_next.max(l_prev_next) * 0.25 + 0.022;
            let next_locked = 1.0 - smoothstep(next_tol, next_tol * 2.0, next_err);
            let thresh_next = l_prev_here * 0.25 + 0.020;
            let m_next = next_locked * smoothstep(thresh_next, thresh_next * 1.8, l_curr_next - l_prev_here);

            screen_locked * m_prev.max(m_next)
        };

        // 1. Player car's dark shadow under/beside bumper (leading edge: warped prev is bright car/road).
        let lock_lead = eval_lock(0.04, 0.042, 0.18, 0.04, 0.04);
        assert!(lock_lead > 0.99, "leading edge of car shadow must lock: {lock_lead}");

        // 1b. Dusk soft shadow on dim asphalt (l_shadow=0.07 vs l_lit=0.14).
        let lock_dusk = eval_lock(0.07, 0.072, 0.14, 0.07, 0.07);
        assert!(lock_dusk > 0.99, "dusk soft car shadow must lock: {lock_dusk}");

        // 2. Trailing edge of a long side car shadow (warped prev is still dark shadow, next road is steady lit).
        let lock_trail = eval_lock(0.04, 0.04, 0.04, 0.18, 0.18);
        assert!(lock_trail > 0.99, "trailing edge of car shadow must lock: {lock_trail}");

        // 3. World-locked tree shadow moving down the road (at leading edge prev_here was lit, warped prev was dark).
        let lock_tree_lead = eval_lock(0.04, 0.18, 0.04, 0.18, 0.18);
        assert!(lock_tree_lead < 0.01, "world tree shadow leading edge must stay untouched: {lock_tree_lead}");

        // 4. World-locked tree shadow interior (all connected samples dark).
        let lock_tree_mid = eval_lock(0.04, 0.04, 0.04, 0.04, 0.04);
        assert_eq!(lock_tree_mid, 0.0, "world tree shadow interior must stay untouched");

        // 5. Uniform sunlit road asphalt and painted white lane line moving with road.
        assert_eq!(eval_lock(0.18, 0.18, 0.18, 0.18, 0.18), 0.0);
        assert_eq!(eval_lock(0.65, 0.18, 0.65, 0.18, 0.18), 0.0);

        // 6. Bright headlights on road (brighter than warped sample -> never locked).
        assert_eq!(eval_lock(0.60, 0.60, 0.15, 0.15, 0.15), 0.0);

        // 7. Virtual foreground depth bias exceeds AMD's ComputeDepthClip Ksep threshold (>5.5% of Z at 4K).
        let near = 0.05_f64;
        let far = 10000.0_f64;
        let a = near / (far - near);
        let b = near * far / (far - near);
        let z_road = 3.9_f64;
        let d_road = -a + b / z_road;
        let d_shadow = (d_road * f64::from(SHADOW_DEPTH_BIAS)).min(0.999);
        let z_shadow = b / (d_shadow + a);
        let sep_ratio = (z_road - z_shadow) / z_shadow;
        assert!(sep_ratio > 0.15, "depth bias must exceed AMD Ksep (~0.055 at 4K), got {sep_ratio}");
    }

    #[test]
    fn hlsl_compute_shader_compiles_cleanly() {
        assert!(!SOURCE.contains("rsqrt(rsqrt"), "rsqrt(rsqrt(x)) is x^(+1/4), not x^(-1/4)");
        assert!(SOURCE.contains("rsqrt(sqrt(1.0 + r2 * r2))"));
        let code = host::compile(SOURCE, s!("main"), s!("cs_5_1")).expect("HLSL compile");
        assert!(!code.is_empty());
    }
}

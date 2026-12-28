// DLSS Ray Reconstruction guide conversion + shared-memory depth-aware 3x3 HDR firefly clamp (src/render/rr.rs).
// Compile: dxc -nologo -T cs_6_0 -E main -O3 -Qstrip_reflect -Qstrip_debug -Fo guides.dxil guides.hlsl
//
// EnvBRDFApprox2 follows NVIDIA's Ray Tracing Gems Ch. 32 approximation.
#define SKY_HIT 64.0
#define ROUGH_CUTOFF 0.48
#define FADE_START 0.36
#define MIN_HIT 0.12
#define DEPTH_EDGE 0.04
#define DEPTH_EDGE_MIN 0.08
#define FLAG_FIREFLY 64u
#define FLAG_FIREFLY_STRONG 128u
#define FLAG_HALF_HIT 1024u
#define FLAG_FULL_HIT 2048u

float valid_f(float value, float fallback)
{
    return isfinite(value) && value >= 0.0 ? value : fallback;
}

float3 valid3(float3 v)
{
    return float3(valid_f(v.x, 0.0), valid_f(v.y, 0.0), valid_f(v.z, 0.0));
}

float4 sanitize_color(float4 c)
{
    return float4(
        valid_f(c.r, 0.0),
        valid_f(c.g, 0.0),
        valid_f(c.b, 0.0),
        isfinite(c.a) ? c.a : 1.0
    );
}

float linear_depth(float d, bool inverted, float near_plane, float far_plane)
{
    float rz = inverted ? d : 1.0 - d;
    if (!(rz > 1e-6) || !isfinite(rz))
        return 0.0;
    return (near_plane * far_plane) / (near_plane + rz * (far_plane - near_plane));
}

cbuffer Constants : register(b0) {
    uint width;
    uint height;
    float nov;
    uint camera;
    float3 right;
    float scale_x;
    float3 up;
    float scale_y;
    float3 back;
    // bit 0: hit distance bound; 1: mask made; 2: depth; 3: depth inverted;
    // 4: engine reactive mask; 5: transparency mask; 6: firefly clamp; 7: firefly strong;
    // 10: half-res hit distance snapshot; 11: full-res hit distance snapshot
    uint flags;
    uint hit_width;
    uint hit_height;
    float near_plane;
    float far_plane;
};
Texture2D<float4> albedo_in : register(t0);
Texture2D<float4> normals_in : register(t1);
Texture2D<float4> rough_in : register(t2);
Texture2D<float4> specular_in : register(t3);
Texture2D<float> hit_in : register(t4);
Texture2D<float4> color_in : register(t5);
Texture2D<float> depth_in : register(t6);
Texture2D<float> reactive_in : register(t7);
Texture2D<float> transparency_in : register(t8);
RWTexture2D<float4> albedo_out : register(u0);
RWTexture2D<float4> specular_out : register(u1);
RWTexture2D<float4> normals_out : register(u2);
RWTexture2D<float> hit_out : register(u3);
RWTexture2D<unorm float> reactive_out : register(u4);
RWTexture2D<float4> color_out : register(u5);

groupshared float2 shared_taps[64];
groupshared float2 shared_ff[100];
groupshared float shared_hit_full[100];
groupshared uint shared_glossy;

float hit_distance(Texture2D<float> hit_tex, Texture2D<float> depth_tex, uint2 id, uint2 size, uint2 hit_size,
    float rough, bool has_hit, bool has_depth, bool inverted, float near_p, float far_p)
{
    float hit = SKY_HIT;
    if (!has_hit || !(rough < ROUGH_CUTOFF) || hit_size.x == 0u || hit_size.y == 0u)
        return hit;
    int2 hit_max = int2(int(hit_size.x) - 1, int(hit_size.y) - 1);
    int2 full_max = int2(int(size.x) - 1, int(size.y) - 1);
    float2 uv = (float2(id) + 0.5) / float2(size);
    int2 hc = clamp(int2(floor(uv * float2(hit_size))), int2(0, 0), hit_max);
    float zc = has_depth ? linear_depth(depth_tex[id], inverted, near_p, far_p) : 0.0;
    float eps = zc > 0.0 ? max(zc * DEPTH_EDGE, DEPTH_EDGE_MIN) : 1e9;
    float inv_sum = 0.0;
    float w_sum = 0.0;
    [unroll] for (int dy = -2; dy <= 2; ++dy)
    {
        [unroll] for (int dx = -2; dx <= 2; ++dx)
        {
            int2 q = clamp(hc + int2(dx, dy), int2(0, 0), hit_max);
            float raw = hit_tex.Load(int3(q, 0));
            float d = abs(raw);
            if (!isfinite(raw) || d <= 0.001)
                continue;
            float w = (dx == 0 && dy == 0) ? 3.0 : 1.0 / (1.0 + 0.5 * float(dx * dx + dy * dy));
            if (has_depth && zc > 0.0 && (dx != 0 || dy != 0))
            {
                int2 dq = clamp(int2(((2u * uint2(q) + 1u) * size - 1u) / (2u * hit_size)), int2(0, 0), full_max);
                float zq = linear_depth(depth_tex.Load(int3(dq, 0)), inverted, near_p, far_p);
                if (zq <= 0.0 || abs(zq - zc) > eps)
                    continue;
            }
            inv_sum += w / clamp(d, MIN_HIT, SKY_HIT);
            w_sum += w;
        }
    }
    if (inv_sum > 0.0)
        hit = lerp(SKY_HIT, clamp(w_sum / inv_sum, MIN_HIT, SKY_HIT),
            saturate((ROUGH_CUTOFF - rough) / (ROUGH_CUTOFF - FADE_START)));
    return hit;
}

float2 sample_tap(Texture2D<float> hit_tex, Texture2D<float> depth_tex, int2 q, uint2 hit_size,
    bool has_depth, bool inverted, float near_p, float far_p)
{
    q = clamp(q, int2(0, 0), int2(int(hit_size.x) - 1, int(hit_size.y) - 1));
    float raw = hit_tex.Load(int3(q, 0));
    float d = abs(raw);
    float z = 0.0;
    [branch] if (has_depth)
        z = linear_depth(depth_tex.Load(int3(2 * q, 0)), inverted, near_p, far_p);
    return float2(!isfinite(raw) || d <= 0.001 ? 0.0 : d, z);
}

float hit_shared(uint2 at, float zc, float rough, bool has_depth)
{
    float hit = SKY_HIT;
    if (!(rough < ROUGH_CUTOFF))
        return hit;
    int2 hc = int2(at / 2u) + 2;
    bool edges = has_depth && zc > 0.0;
    float eps = zc > 0.0 ? max(zc * DEPTH_EDGE, DEPTH_EDGE_MIN) : 1e9;
    float inv_sum = 0.0;
    float w_sum = 0.0;
    [unroll] for (int dy = -2; dy <= 2; ++dy)
    {
        [unroll] for (int dx = -2; dx <= 2; ++dx)
        {
            float2 tap = shared_taps[(hc.y + dy) * 8 + hc.x + dx];
            bool centre = dx == 0 && dy == 0;
            float w = centre ? 3.0 : 1.0 / (1.0 + 0.5 * float(dx * dx + dy * dy));
            bool other = !centre && edges && (tap.y <= 0.0 || abs(tap.y - zc) > eps);
            w = tap.x == 0.0 || other ? 0.0 : w;
            inv_sum += w / clamp(tap.x, MIN_HIT, SKY_HIT);
            w_sum += w;
        }
    }
    if (inv_sum > 0.0)
        hit = lerp(SKY_HIT, clamp(w_sum / inv_sum, MIN_HIT, SKY_HIT),
            saturate((ROUGH_CUTOFF - rough) / (ROUGH_CUTOFF - FADE_START)));
    return hit;
}

// Fast 3x3 depth-aware bilateral hit-distance filter in LDS for full-res reflections (hit_size == size).
float hit_full_shared(uint2 at, float zc, float rough, bool has_depth)
{
    float hit = SKY_HIT;
    if (!(rough < ROUGH_CUTOFF))
        return hit;
    int2 hc = int2(at) + 1;
    bool edges = has_depth && zc > 0.0;
    float eps = zc > 0.0 ? max(zc * DEPTH_EDGE, DEPTH_EDGE_MIN) : 1e9;
    float inv_sum = 0.0;
    float w_sum = 0.0;
    [unroll] for (int dy = -1; dy <= 1; ++dy)
    {
        [unroll] for (int dx = -1; dx <= 1; ++dx)
        {
            uint idx = uint((hc.y + dy) * 10 + hc.x + dx);
            float d = shared_hit_full[idx];
            bool centre = dx == 0 && dy == 0;
            float w = centre ? 3.0 : 1.0 / (1.0 + 0.5 * float(dx * dx + dy * dy));
            float zq = shared_ff[idx].y;
            bool other = !centre && edges && (zq <= 0.0 || abs(zq - zc) > eps);
            w = d == 0.0 || other ? 0.0 : w;
            inv_sum += w / clamp(d, MIN_HIT, SKY_HIT);
            w_sum += w;
        }
    }
    if (inv_sum > 0.0)
        hit = lerp(SKY_HIT, clamp(w_sum / inv_sum, MIN_HIT, SKY_HIT),
            saturate((ROUGH_CUTOFF - rough) / (ROUGH_CUTOFF - FADE_START)));
    return hit;
}

// Shared-memory depth-aware 3x3 HDR firefly clamp before DLSS-RR.
// Continuous surfaces (>=5 depth-matched neighbors) clamp against the 3rd-highest
// same-surface neighbor; depth discontinuities fall back to global max2 so thin
// 1-pixel wires, frames, and distant lights stay intact. Preserves hue.
float4 clamp_firefly_shared(uint2 at, uint2 id, float rough, float zc)
{
    float4 c = sanitize_color(color_in.Load(int3(id, 0)));
    if (!(zc > 0.0) || zc >= 200.0)
        return c;
    float cm = max(c.r, max(c.g, c.b));
    if (cm <= 0.0004)
        return c;
    float eps = max(0.05, 0.02 * zc);
    float all_max1 = 0.0;
    float all_max2 = 0.0;
    float s_max1 = 0.0;
    float s_max2 = 0.0;
    float s_max3 = 0.0;
    int same_count = 0;
    int2 hc = int2(at) + 1;
    [unroll] for (int dy = -1; dy <= 1; ++dy) {
        [unroll] for (int dx = -1; dx <= 1; ++dx) {
            if (dx == 0 && dy == 0) continue;
            float2 tap = shared_ff[uint((hc.y + dy) * 10 + hc.x + dx)];
            if (tap.x < 0.0) continue;
            float nm = tap.x;
            if (nm > all_max1) {
                all_max2 = all_max1;
                all_max1 = nm;
            } else if (nm > all_max2) {
                all_max2 = nm;
            }
            float zq = tap.y;
            if (zq > 0.0 && abs(zq - zc) <= eps) {
                same_count++;
                if (nm > s_max1) {
                    s_max3 = s_max2;
                    s_max2 = s_max1;
                    s_max1 = nm;
                } else if (nm > s_max2) {
                    s_max3 = s_max2;
                    s_max2 = nm;
                } else if (nm > s_max3) {
                    s_max3 = nm;
                }
            }
        }
    }
    float ref_v = (same_count >= 5) ? s_max3 : all_max2;
    bool strong = (flags & FLAG_FIREFLY_STRONG) != 0u;
    float t = saturate((rough - 0.10) / 0.30);
    float ratio = strong ? lerp(1.8, 1.25, t) : lerp(2.5, 1.5, t);
    float floor_v = strong ? lerp(0.005, 0.0006, t) : lerp(0.008, 0.0012, t);
    float cap = max(ref_v * ratio, floor_v);
    if (cm > cap && cm > 1e-6)
        c.rgb *= (cap / cm);
    return c;
}

float3 oct24(float3 gba) {
    uint3 b = (uint3)round(saturate(gba) * 255.0);
    uint p = b.x | (b.y << 8) | (b.z << 16);
    float2 e = float2((float)(p & 0xfff), (float)((p >> 12) & 0xfff)) / 2047.5 - 1.0;
    float3 n = float3(e, 1.0 - abs(e.x) - abs(e.y));
    float t = saturate(-n.z);
    n.x -= n.x >= 0.0 ? t : -t;
    n.y -= n.y >= 0.0 ? t : -t;
    return n;
}

float3 EnvBRDFApprox2(float3 SpecularColor, float alpha, float NoV) {
    NoV = saturate(abs(NoV));
    float4 X;
    X.x = 1.f;
    X.y = NoV;
    X.z = NoV * NoV;
    X.w = NoV * X.z;
    float4 Y;
    Y.x = 1.f;
    Y.y = alpha;
    Y.z = alpha * alpha;
    Y.w = alpha * Y.z;
    float2x2 M1 = float2x2(0.99044f, -1.28514f, 1.29678f, -0.755907f);
    float3x3 M2 = float3x3(1.f, 2.92338f, 59.4188f, 20.3225f, -27.0302f, 222.592f, 121.563f, 626.13f, 316.627f);
    float2x2 M3 = float2x2(0.0365463f, 3.32707f, 9.0632f, -9.04756f);
    float3x3 M4 = float3x3(1.f, 3.59685f, -1.36772f, 9.04401f, -16.3174f, 9.22949f, 5.56589f, 19.7886f, -20.2123f);
    float bias = dot(mul(M1, X.xy), Y.xy) * rcp(dot(mul(M2, X.xyw), Y.xyw));
    float scale = dot(mul(M3, X.xy), Y.xy) * rcp(dot(mul(M4, X.xzw), Y.xyw));
    bias *= saturate(SpecularColor.g * 50);
    return mad(SpecularColor, max(0, scale), max(0, bias));
}

float view_angle(uint2 pixel, float3 n) {
    float n_dot_v = nov;
    if (camera != 0) {
        float2 ndc = float2(((float)pixel.x + 0.5) / width * 2.0 - 1.0, 1.0 - ((float)pixel.y + 0.5) / height * 2.0);
        float3 ray = normalize(ndc.x / scale_x * right + ndc.y / scale_y * up - back);
        n_dot_v = dot(n, -ray);
    }
    return n_dot_v;
}

void load_ff_texel(uint t, int2 tile_org, bool inverted)
{
    int2 p = tile_org + int2(int(t % 10u), int(t / 10u));
    if (p.x >= 0 && p.y >= 0 && p.x < int(width) && p.y < int(height)) {
        float4 nc = sanitize_color(color_in.Load(int3(p, 0)));
        float nm = max(nc.r, max(nc.g, nc.b));
        float z = linear_depth(depth_in.Load(int3(p, 0)), inverted, near_plane, far_plane);
        shared_ff[t] = float2(nm, z);
    } else {
        shared_ff[t] = float2(-1.0, 0.0);
    }
}

void load_hit_full_texel(uint t, int2 tile_org, bool need_depth, bool inverted)
{
    int2 p = tile_org + int2(int(t % 10u), int(t / 10u));
    if (p.x >= 0 && p.y >= 0 && p.x < int(hit_width) && p.y < int(hit_height)) {
        float raw = hit_in.Load(int3(p, 0));
        float d = abs(raw);
        shared_hit_full[t] = (!isfinite(raw) || d <= 0.001) ? 0.0 : d;
        if (need_depth) {
            shared_ff[t].y = linear_depth(depth_in.Load(int3(p, 0)), inverted, near_plane, far_plane);
        }
    } else {
        shared_hit_full[t] = 0.0;
        if (need_depth) {
            shared_ff[t].y = 0.0;
        }
    }
}

[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID, uint3 group : SV_GroupID, uint3 at : SV_GroupThreadID, uint index : SV_GroupIndex)
{
    bool has_hit = (flags & 1u) != 0u;
    bool has_depth = (flags & 4u) != 0u;
    bool inverted = (flags & 8u) != 0u;
    bool do_firefly = (flags & FLAG_FIREFLY) != 0u;
    bool half_hit = (flags & FLAG_HALF_HIT) != 0u;
    bool full_hit = (flags & FLAG_FULL_HIT) != 0u;
    int2 tile_org = int2(group.xy * 8u) - 1;

    [branch] if (do_firefly && has_depth) {
        load_ff_texel(index, tile_org, inverted);
        if (index < 36u) {
            load_ff_texel(index + 64u, tile_org, inverted);
        }
        GroupMemoryBarrierWithGroupSync();
    }

    float rough = 2.0;
    float zc = 0.0;
    if (id.x < width && id.y < height) {
        if ((flags & 2u) != 0u) {
            float bias;
            if ((flags & 16u) != 0u) {
                bias = saturate(reactive_in[id.xy]);
            } else {
                float3 c = color_in[id.xy].rgb;
                float3 safe = all(isfinite(c)) ? max(c, 0.0) : float3(0.0, 0.0, 0.0);
                float luma = dot(safe, float3(0.2126, 0.7152, 0.0722));
                bias = saturate((luma - 4.0) / 12.0) * 0.85;
            }
            if ((flags & 32u) != 0u) {
                bias = max(bias, saturate(transparency_in[id.xy]));
            }
            reactive_out[id.xy] = bias;
        }
        float4 normal_texel = normals_in[id.xy];
        float4 albedo_texel = albedo_in[id.xy];
        float3 albedo = albedo_texel.rgb;
        float3 specular = specular_in[id.xy].rgb;
        if (!any(normal_texel) && !any(albedo) && !any(specular)) {
            albedo_out[id.xy] = float4(0.5, 0.5, 0.5, 1.0);
            specular_out[id.xy] = float4(0.0, 0.0, 0.0, 1.0);
            normals_out[id.xy] = float4(0.0, 0.0, 0.0, 0.0);
            hit_out[id.xy] = SKY_HIT;
            if (do_firefly) {
                color_out[id.xy] = sanitize_color(color_in.Load(int3(id.xy, 0)));
            }
        } else {
            albedo = valid3(albedo);
            specular = valid3(specular);
            bool normal_ok = all(isfinite(normal_texel)) && !any(normal_texel < 0.0);
            float3 n = oct24(normal_texel.gba);
            float length_squared = dot(n, n);
            n = normal_ok && length_squared > 1e-12 ? n * rsqrt(length_squared) : float3(0.0, 0.0, 1.0);
            float rough_texel = rough_in[id.xy][0];
            float roughness = saturate(rough_texel);
            roughness = 1.0 - roughness;
            roughness = normal_ok && isfinite(rough_texel) ? roughness : 1.0;
            rough = roughness;
            if (do_firefly) {
                if (has_depth) {
                    zc = shared_ff[(at.y + 1u) * 10u + (at.x + 1u)].y;
                    color_out[id.xy] = clamp_firefly_shared(at.xy, id.xy, roughness, zc);
                } else {
                    color_out[id.xy] = sanitize_color(color_in.Load(int3(id.xy, 0)));
                }
            }
            float3 x2 = saturate(specular) * saturate(specular);
            specular = x2 * (2.0 - x2);
            uint mat_id = ((uint)round(saturate(albedo_texel.a) * 255.0)) & 31u;
            if (mat_id == 19u || mat_id == 21u || mat_id == 22u) {
                specular = specular.rrr;
            } else if (mat_id == 6u) {
                specular = (0.0464609563 * max(0.5, saturate(21.5234489 * specular.x))).xxx;
            }
            float n_dot_v = view_angle(id.xy, n);
            specular = EnvBRDFApprox2(specular, roughness * roughness, n_dot_v);
            albedo_out[id.xy] = float4(albedo, 1.0);
            specular_out[id.xy] = float4(valid3(specular), 1.0);
            normals_out[id.xy] = float4(n, roughness);
        }
    }

    float hit = SKY_HIT;
    [branch] if (half_hit) {
        if (index == 0u) {
            shared_glossy = 0u;
        }
        GroupMemoryBarrierWithGroupSync();
        if (rough < ROUGH_CUTOFF) {
            InterlockedOr(shared_glossy, 1u);
        }
        GroupMemoryBarrierWithGroupSync();
        [branch] if (shared_glossy != 0u) {
            shared_taps[index] = sample_tap(hit_in, depth_in, int2(group.xy * 4u + at.xy) - 2, uint2(hit_width, hit_height),
                has_depth, inverted, near_plane, far_plane);
        }
        GroupMemoryBarrierWithGroupSync();
        [branch] if (has_depth && rough < ROUGH_CUTOFF && !do_firefly) {
            zc = linear_depth(depth_in[id.xy], inverted, near_plane, far_plane);
        }
        hit = hit_shared(at.xy, zc, rough, has_depth);
    } else if (full_hit) {
        if (index == 0u) {
            shared_glossy = 0u;
        }
        GroupMemoryBarrierWithGroupSync();
        if (rough < ROUGH_CUTOFF) {
            InterlockedOr(shared_glossy, 1u);
        }
        GroupMemoryBarrierWithGroupSync();
        [branch] if (shared_glossy != 0u) {
            bool need_depth = has_depth && !do_firefly;
            load_hit_full_texel(index, tile_org, need_depth, inverted);
            if (index < 36u) {
                load_hit_full_texel(index + 64u, tile_org, need_depth, inverted);
            }
            GroupMemoryBarrierWithGroupSync();
            if (need_depth && rough < ROUGH_CUTOFF) {
                zc = shared_ff[(at.y + 1u) * 10u + (at.x + 1u)].y;
            }
            hit = hit_full_shared(at.xy, zc, rough, has_depth);
        }
    } else if (has_hit && rough < ROUGH_CUTOFF) {
        hit = hit_distance(hit_in, depth_in, id.xy, uint2(width, height), uint2(hit_width, hit_height),
            rough, true, has_depth, inverted, near_plane, far_plane);
    }
    if (rough <= 1.0) {
        hit_out[id.xy] = hit;
    }
}

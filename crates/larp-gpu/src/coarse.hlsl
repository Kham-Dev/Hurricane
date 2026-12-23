// Adaptive Variable Rate Shading map (16x16 detail analysis per tile, supporting
// both 16x16 hardware tiles on NVIDIA and 8x8 hardware tiles on AMD RDNA 2+).
Texture2D<float4> Picture : register(t0);
RWTexture2D<uint> Rate : register(u0);
RWByteAddressBuffer Light : register(u1);
SamplerState Linear : register(s0);
cbuffer C : register(b0) {
    uint2 RenderSize; // deferred pass render resolution (matches VRS viewport)
    float Limit;      // perceptual luma/color threshold in 0..255 steps
    uint Turn;        // ring index (0..2) for temporal auto-exposure
    uint TileDiv;     // 1 for 16x16 HW tiles (NVIDIA), 2 for 8x8 HW tiles (AMD)
};
groupshared float3 Quad[81];
groupshared uint Over[2];
groupshared int Bright;

[numthreads(9, 9, 1)]
void main(uint3 at : SV_GroupThreadID, uint3 tile : SV_GroupID, uint i : SV_GroupIndex) {
    float2 uv = (tile.xy * 16.0 + at.xy * 2.0 + 1.0) / float2(RenderSize);
    float3 c = Picture.SampleLevel(Linear, saturate(uv), 0).rgb;
    c = min(max(c, 0.0), 60000.0);
    if (i < 2) Over[i] = 0;
    if (i == 2) Bright = 0;
    uint2 tiles = (RenderSize + 15) / 16;
    float middle = exp2(asint(Light.Load(4 * ((Turn + 2) % 3))) / (256.0 * max(tiles.x * tiles.y, 1u)));
    float3 t = c * (0.12 / max(middle, 1e-6));
    Quad[i] = 255.0 * pow(t / (1.0 + t), 1.0 / 2.2);
    GroupMemoryBarrierWithGroupSync();
    if (all(at.xy < 8)) {
        float3 dx = abs(Quad[i + 1] - Quad[i]);
        float3 dy = abs(Quad[i + 9] - Quad[i]);
        if (max(dx.x, max(dx.y, dx.z)) > Limit) InterlockedAdd(Over[0], 1);
        if (max(dy.x, max(dy.y, dy.z)) > Limit) InterlockedAdd(Over[1], 1);
        InterlockedAdd(Bright, int(4.0 * log2(max(dot(c, float3(0.2126, 0.7152, 0.0722)), 1e-6))));
    }
    GroupMemoryBarrierWithGroupSync();
    if (i == 0) {
        // Allow <=5% (3 of 64) 2x2 quads to exceed threshold along an axis before dropping to 1x.
        // D3D12_SHADING_RATE: X2=4, Y2=1, 2x2=5, 1x1=0.
        uint rate = (Over[0] <= 3 ? 4u : 0u) + (Over[1] <= 3 ? 1u : 0u);
        uint2 base = tile.xy * TileDiv;
        for (uint oy = 0; oy < TileDiv; ++oy) {
            for (uint ox = 0; ox < TileDiv; ++ox) {
                Rate[base + uint2(ox, oy)] = rate;
            }
        }
        Light.InterlockedAdd(4 * Turn, Bright);
        if (all(tile.xy == 0)) Light.Store(4 * ((Turn + 1) % 3), 0);
    }
}

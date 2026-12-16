// eae3498e6553afa8, compute: CS_CalcRasterClassificationListCounts (the count pass of b8f3f7979d6bbc50).
// Dual-mode build:
// - Default (`RWBuffer<uint>`): matches Stage-1 classifiers with LARP_CLASSIFIER_UINT=1 (AMD).
// - `-DLARP_TILE_LIST_FLOAT4`: restores the 88bfe4b8 [WaveSize(32)] ballot-reduction RWBuffer<float4>
//   pass matching Stage-1 classifiers with LARP_CLASSIFIER_UINT=0 (NVIDIA/Intel).

#include "view_heap_layout.hlsli"

#ifdef LARP_TILE_LIST_FLOAT4
// Optimizations vs translated DXIL (2,331 IR lines, WaveSize=64 emulated -> ~120 IR lines, native WaveSize=32):
// - Switches to native [WaveSize(32)] on Ampere SM86 (eliminating Wave64 emulation overhead).
// - Eliminates 800 serial single-thread LDS stores (25-thread parallel init of 100-byte groupshared histogram).
// - Eliminates 400-iteration single-thread serial reduction loop (uses WaveActiveBitOr sparse wave ballot + InterlockedAdd).
// - Eliminates 25 serial single-thread global UAV stores (25-thread coalesced parallel write).
// - Eliminates 30-op 64-bit software division/modulo for tile (x, y) coordinates.

cbuffer UserData : register(b0, space0)
{
    uint4 ud[2];
};

ByteAddressBuffer t_tables : register(t252, space1);
ByteAddressBuffer t_shifts : register(t253, space1);

static const uint NULL_VIEW_SLOT = NULL_SLOT;
static const uint SHIFT_MAX_SLOT = 2097151u;
static const uint RAW_MAX_OFFSET = 2147483584u;

uint table_word(uint table_base, uint byte_off)
{
    return t_tables.Load(((table_base + byte_off) >> 5u) << 2u);
}

ByteAddressBuffer open_cbv(uint table_base, uint byte_off, out uint base_off)
{
    uint w = table_word(table_base, byte_off);
    bool hi = (w >> 31u) != 0u;
    base_off = hi ? (w << 4u) : 0u;
    uint slot = min(hi ? HEAP_VIEW_SLOT : w, NULL_VIEW_SLOT);
    ByteAddressBuffer buf = ResourceDescriptorHeap[slot];
    return buf;
}

ByteAddressBuffer open_raw(uint table_base, uint byte_off, out uint base_off)
{
    uint w = table_word(table_base, byte_off);
    bool hi = (w >> 31u) != 0u;
    base_off = hi ? (w << 4u) : t_shifts.Load(min(w, SHIFT_MAX_SLOT) << 2u);
    uint slot = min(hi ? HEAP_VIEW_SLOT : w, NULL_VIEW_SLOT);
    ByteAddressBuffer buf = ResourceDescriptorHeap[slot];
    return buf;
}

RWByteAddressBuffer open_rw_raw(uint table_base, uint byte_off, out uint base_off)
{
    uint w = table_word(table_base, byte_off);
    bool hi = (w >> 31u) != 0u;
    base_off = hi ? (w << 4u) : t_shifts.Load(min(w, SHIFT_MAX_SLOT) << 2u);
    uint slot = min(w, NULL_VIEW_SLOT);
    RWByteAddressBuffer buf = ResourceDescriptorHeap[slot];
    return buf;
}

uint raw_off(uint base_off, uint off)
{
    uint sum = base_off + off;
    return min((sum < base_off) ? off : sum, RAW_MAX_OFFSET);
}

groupshared uint g_counts[25];
groupshared uint g_tid0_valid;

[WaveSize(32)]
[numthreads(1024, 1, 1)]
void main(uint3 gid : SV_GroupID, uint tid : SV_GroupIndex)
{
    const uint groupId = gid.x + ud[1].z;
    const uint tab0    = ud[1].x;
    const uint tab1    = ud[1].y;

    // Load uniform dispatch constants (flags, totalTiles, tilesX).
    uint cbBase;
    ByteAddressBuffer cb = open_cbv(tab1, 96u, cbBase);
    uint3 c0 = cb.Load3(cbBase);
    const uint flags      = c0.x;
    const uint totalTiles = c0.y;
    const uint tilesX     = max(c0.z, 1u);

    // Uniform early-out if the entire 1024-tile group is beyond totalTiles.
    if ((groupId << 10u) >= totalTiles)
    {
        return;
    }

    // Parallel clear of the 25-bin groupshared histogram.
    if (tid < 25u)
    {
        g_counts[tid] = 0u;
    }

    uint dimBase;
    ByteAddressBuffer dimBuf = open_raw(tab1, 0u, dimBase);
    float2 screenSize = asfloat(dimBuf.Load2(raw_off(dimBase, 68u)));

    const uint tileIdx = (groupId << 10u) + tid;
    const uint tileY   = tileIdx / tilesX;
    const uint tileX   = tileIdx - tileY * tilesX;

    const bool valid =
        (tileIdx < totalTiles) &&
        (screenSize.x > (float)(tileX << 4u)) &&
        (screenSize.y > (float)(tileY << 4u));

    if (tid == 0u)
    {
        g_tid0_valid = valid ? 1u : 0u;
    }

    // Classify this tile into up to two bins (0..15 and 18..21).
    uint mask = 0u;
    if (valid)
    {
        uint classSlot = min(table_word(tab0, 1920u), NULL_VIEW_SLOT);
        RWBuffer<float4> classBuf = ResourceDescriptorHeap[classSlot];
        uint bufIdx = min((totalTiles << 1u) + tileIdx, 134217727u);
        uint val = asuint(classBuf[bufIdx].x);

        if ((val & 1u) != 0u)
        {
            const uint flag8 = (flags >> 8u) & 1u;
            const bool b10   = ((val >> 10u) & 1u) != 0u;
            const bool b11   = ((val >> 11u) & 1u) != 0u;
            const bool condX = (((val & 16u) | flag8) != 0u) && ((val & 512u) == 0u);

            uint clsA;
            if ((val & 2u) == 0u)
            {
                clsA = (b11 ? 9u : 0u) + (b10 ? 6u : (condX ? 3u : 1u));
            }
            else
            {
                clsA = (b11 ? 9u : 0u) + (b10 ? (condX ? 5u : 4u) : (condX ? 2u : 0u));
            }
            mask = 1u << clsA;

            if ((val & 8196u) != 0u)
            {
                uint clsB = (((val >> 13u) & 1u) != 0u ? 20u : 18u) + ((val >> 6u) & 1u);
                mask |= (1u << clsB);
            }
        }
    }

    GroupMemoryBarrierWithGroupSync();

    // Sparse wave-level ballot reduction: iterate ONLY over bins active in this 32-lane wave.
    uint waveMask = WaveActiveBitOr(mask);
    while (waveMask != 0u)
    {
        uint bin = firstbitlow(waveMask);
        waveMask &= waveMask - 1u;
        uint cnt = WaveActiveCountBits((mask & (1u << bin)) != 0u);
        if (WaveIsFirstLane())
        {
            InterlockedAdd(g_counts[bin], cnt);
        }
    }

    GroupMemoryBarrierWithGroupSync();

    // Coalesced 25-thread parallel write of the group's 25 bin counts.
    if (tid < 25u && g_tid0_valid != 0u)
    {
        uint outBase;
        RWByteAddressBuffer outBuf = open_rw_raw(tab1, 64u, outBase);
        uint byteOff = groupId * 100u + (tid << 2u);
        outBuf.Store(raw_off(outBase, byteOff), g_counts[tid]);
    }
}
#else
cbuffer UserData : register(b0, space0) { uint4 ud[2]; };   // ud[1].x table 0, .y table 1, .z Other(260)

ByteAddressBuffer table_lists : register(t252, space1);
ByteAddressBuffer view_shifts : register(t253, space1);

static const uint MAX_BYTE = 2147483584u;
static const uint MAX_ELEMENT = 134217727u;

groupshared uint counts[25];

uint list_word(uint table, uint b) { return table_lists.Load(((table + b) >> 5u) << 2u); }
uint view_shift(uint e) { return view_shifts.Load(min(e, 2097151u) << 2u); }

[numthreads(1024, 1, 1)]
void main(uint3 group_id : SV_GroupID, uint t : SV_GroupIndex)
{
    uint4 u = ud[1u];
    uint table0 = u.x;
    uint table1 = u.y;
    uint group = group_id.x + u.z;

    if (t < 25u)
        counts[t] = 0u;
    GroupMemoryBarrierWithGroupSync();

    // Table 1 +0x60, constants: .x flags, .y the tile count, .z tiles in a row.
    uint ce = list_word(table1, 96u);
    bool ce_heap = (ce >> 31u) != 0u;
    ByteAddressBuffer cv = ResourceDescriptorHeap[min(ce_heap ? HEAP_VIEW_SLOT : ce, NULL_SLOT)];
    uint4 k = cv.Load4(min(ce_heap ? (ce << 4u) : 0u, MAX_BYTE));
    uint count = k.y;
    uint width = k.z;                           // as the console and b8f3: no clamp
    RWBuffer<uint> words = ResourceDescriptorHeap[min(list_word(table0, 1920u), NULL_SLOT)];

    // Table 1 +0x0: the floats at bytes 68 and 72, the picture's size.
    uint se = list_word(table1, 0u);
    uint ss = view_shift(se);
    ByteAddressBuffer sv = ResourceDescriptorHeap[min(se, NULL_SLOT)];
    float edge_x = asfloat(sv.Load(68u + ss));
    float edge_y = asfloat(sv.Load(72u + ss));

    uint gid = (group << 10u) + t;
    bool live = edge_x > float((gid % width) << 4u) && edge_y > float((gid / width) << 4u) && gid < count;

    uint word = live ? words[min((count << 1u) + gid, MAX_ELEMENT)] : 0u;

    // 0x138-0x280: its classes, at most two, as a mask.
    uint mask = 0u;
    if (live && (word & 1u) != 0u)
    {
        bool b10 = ((word >> 10u) & 1u) != 0u;
        bool b11 = ((word >> 11u) & 1u) != 0u;
        bool b13 = ((word >> 13u) & 1u) != 0u;
        bool a = (word & 0x200u) == 0u && ((word & 16u) | ((k.x >> 8u) & 1u)) != 0u;   // 0x154, 0x168, 0x1c4
        uint c0;
        if ((word & 2u) == 0u)                  // 0x1cc
        {
            if (b11) c0 = b10 ? 15u : (a ? 12u : 10u);                                    // 0x1d8, 0x1e0
            else c0 = b10 ? 6u : (a ? 3u : 1u);                                           // 0x1ec, 0x1f4
        }
        else
        {
            if (b11) c0 = a ? (b10 ? 14u : 11u) : (b10 ? 13u : 9u);                       // 0x208-0x21c
            else c0 = a ? (b10 ? 5u : 2u) : (b10 ? 4u : 0u);                              // 0x228, 0x230
        }
        mask = 1u << c0;                        // 0x25c, 0x270
        if ((word & 0x2004u) != 0u)             // 0x190, 0x1b0, 0x240
        {
            uint c1 = (((word >> 6u) & 1u) | 18u) + (b13 ? 2u : 0u);                      // 0x244-0x254
            mask |= 1u << c1;                   // 0x278, 0x280
        }
    }
    [unroll]
    for (uint c = 0u; c < 25u; c += 1u)
    {
        if ((mask & (1u << c)) != 0u)
            InterlockedAdd(counts[c], 1u);
    }
    GroupMemoryBarrierWithGroupSync();

    uint gid0 = group << 10u;
    bool live0 = edge_x > float((gid0 % width) << 4u) && edge_y > float((gid0 / width) << 4u) && gid0 < count;
    if (live0 && t < 25u)
    {
        uint be = list_word(table1, 64u);
        uint bs = view_shift(be);
        RWByteAddressBuffer bv = ResourceDescriptorHeap[min(be, NULL_SLOT)];
        uint off = group * 100u + (t << 2u);
        uint off_s = off + bs;
        bv.Store(min(off_s < bs ? off : off_s, MAX_BYTE), counts[t]);
    }
}
#endif

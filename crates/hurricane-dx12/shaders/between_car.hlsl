// Marks the player's car for AMD's frame generation (src/render/between_car.rs).
//
//   dxc -T cs_6_0 -E main -O3 -D PASS=0 -Fo between_car_0.dxil between_car.hlsl      and so on, to PASS=6
//
// Player vehicle & on-foot shadow-mask chain for FSR Frame Generation.
//
// The stencil marks every vehicle alike (0x42 body, 0x41 person, 0x40 other),
// so the car is the still body pixel nearest to where the chase camera holds
// it (Anchor); bodies at about its depth seed the mark, which then spreads
// over vehicle pixels until the depth jumps. Around the car's box the field
// also marks a fading zone where its shadow can fall.
//
// Without a car the player on foot is looked for: the
// camera holds the character too while the ground goes by, so the shadow has
// the same trouble. On foot too a person has the vehicles' bit in the stencil
// (0x41, hair 0x45: seen in the game's own frames). The player is the nearest
// person about where the camera holds the character that stays on the screen
// while the ground at both sides goes by. The mark is 2, and the field gets
// the shadow's zone alone. Arms and legs swing, so no pixel is held as a car's
// body is.
//
// PASS 0 NEAREST, 1 MARK, 2 ROWS, 3 COLUMNS, 4 FIELD, 5 BOX, 6 UNDER, run as
// NEAREST, MARK, ROWS/COLUMNS, BOX, UNDER, FIELD.

#define ROOT "RootConstants(num32BitConstants = 16, b0), DescriptorTable(SRV(t0, numDescriptors = 4), UAV(u0, numDescriptors = 4))"

Texture2D<uint2> Stencil : register(t0);
Texture2D<float2> Motion : register(t1);
Texture2D<float> Depth : register(t2);
Texture2D<uint> MarkBefore : register(t3);   // the previous frame's mark
RWTexture2D<uint> Mark : register(u0);       // this frame's mark, render size
RWTexture2D<float2> Field : register(u1);    // the distortion field, render size
RWTexture2D<uint> Nearest : register(u2);    // at 1, 0: how near the player on foot is, 0 none; at 2, 0: the same for FIELD, 0 with a car; at 0, 0: the candidate nearest Anchor, packed, complemented; in rows 1 and 2, which rows
                                             // and which columns of the picture have a mark: the others are left alone
RWTexture2D<uint> Box : register(u3);        // 8x1: the mark's least x and y, most x and y; then those of the previous frame's

cbuffer Settings : register(b0)
{
    uint2 RenderSize;
    uint2 VectorsSize;    // the part of the motion vector texture in use
    float2 MotionScale;   // motion vectors to pixels of VectorsSize
    uint StencilBits;     // the stencil bits of anything a vehicle is made of
    uint SeedMask;        // (stencil & SeedMask) == SeedValue: a vehicle's body
    uint SeedValue;
    uint DepthInverted;   // 1: depth 1 is near
    uint BeforeValid;     // 0: no previous frame's mark (reset): the field's y is its x
    float Unit;           // the field's value for a marked pixel: under half a pixel
    float ZoneUnit;       // one pixel: the zone is 0.26 to 0.38 of it, for its weight
    float Zoom;           // from the previous frame to this: the field of view's change (1 none)
    float FollowShare;    // what moves at most this share of the road's motion is held by the camera (0: nothing is)
    float FootShare;      // the same for the player on foot (0: not looked for)
}

// The zoom, 16 bits in the field's row 0 (x, highest first, 0 or Unit), for
// the patched passes; it covers 1 +- ZoomRange.
static const uint ZoomBits = 16;
static const float ZoomRange = 0.1f;

uint ZoomCode()
{
    return uint(clamp(round((Zoom - 1.0f) * (32768.0f / ZoomRange)) + 32768.0f, 1.0f, 65534.0f));
}

// How far the zoom moves a pixel still against the camera (the car), in render pixels.
float ZoomPx(int2 p)
{
    return length(float2(p) + 0.5f - 0.5f * float2(RenderSize)) * abs(1.0f - 1.0f / max(Zoom, 0.5f));
}

// The most a car pixel may move between real frames, in render pixels.
static const float StillPx = 4.0f;
// A pixel that the previous frame's mark has may move so far: over a kerb, in a
// hard turn or at a low rate the car goes further than StillPx from one frame to
// the next, and without a seed that frame's picture has the ghost again.
static const float HeldPx = 24.0f;
// The road's motion is read here, at both sides of the car, in fractions of the screen.
static const float2 RoadAt[2] = { float2(0.1f, 0.95f), float2(0.9f, 0.95f) };
// Where the chase camera holds the car, in fractions of the screen.
static const float2 Anchor = float2(0.5f, 0.75f);
// No seed further from Anchor than this, in fractions of the screen's height.
static const float AnchorReach = 0.15f;
// Seeds: candidates within this ratio of distance from the camera of the nearest to Anchor.
static const float SeedDepthRatio = 1.25f;
// Neighbours further apart in distance than this ratio are not joined.
static const float JumpRatio = 1.04f;
// The field reaches this far past the mark, in render pixels (bilinear
// lookups, anti-aliased outline).
static const int Dilate = 2;
// A strip under the body, which the stencil leaves out (underside, contact
// shadow): BelowShare of the height plus half the road's motion, at most
// MostBelowShare. Its weight falls from 1 at the body to 0, stored as 0.41 to
// 0.43 of a pixel, or 0.44 to 0.46 in x, where it is also the shadow's zone.
static const float BelowShare = 0.025f;
static const float MostBelowShare = 0.12f;

float StripLevel(float weight, bool zone)
{
    return Unit * ((zone ? 0.44f : 0.41f) + 0.02f * saturate(weight)) / 0.49f;
}

// The strip also fades out sideways past the body, by this share of its depth.
static const float SideShare = 0.5f;
static const int SideLeastPx = 4;
static const int SideMostPx = 32;
// UNDER: with the road moving at least this fast (render pixels per real
// frame), what under the car moves at most this share of it moves with the car.
static const float UnderLeastRoadPx = 12.0f;
static const float UnderStillShare = 0.2f;

// A pixel's motion between real frames, in render pixels.
float MotionPx(int2 p)
{
    const float2 toVectors = float2(VectorsSize) / float2(RenderSize);
    const uint2 v = min(uint2((float2(p) + 0.5f) * toVectors), VectorsSize - 1);
    return length(Motion.Load(int3(v, 0)) * MotionScale / toVectors);
}

bool NoBox(uint4 box) { return box.x > box.z || box.y > box.w; }

// The road's motion just under the car, in render pixels: 0 without a box.
float RoadMotionPx(uint4 box)
{
    if (NoBox(box))
        return 0.0f;
    const int2 under = int2((box.x + box.z) / 2, min(box.w + uint(BelowShare * float(RenderSize.y)) + 2, RenderSize.y - 1));
    return MotionPx(under);
}

// How far below the body the strip reaches, in render pixels.
int BelowPx(uint4 box)
{
    const float height = float(RenderSize.y);
    return int(min(BelowShare * height + 0.5f * RoadMotionPx(box), MostBelowShare * height) + 0.5f);
}

// Whether a mark with this box can be within Dilate of p. (UNDER marks below the box, not beside it.)
bool Reaches(uint4 box, int2 p)
{
    const int below = int(MostBelowShare * float(RenderSize.y)) + 1;
    return !NoBox(box) && all(p >= int2(box.xy) - Dilate) && all(p <= int2(box.zw) + int2(0, below) + Dilate);
}

uint4 LoadBox() { return uint4(Box[uint2(0, 0)], Box[uint2(1, 0)], Box[uint2(2, 0)], Box[uint2(3, 0)]); }
// The shadow's zone: the car's box grown by these shares of its width to the
// sides, and of its height above and below.
static const float ZoneSides = 0.8f;
static const float ZoneAbove = 0.3f;
static const float ZoneBelow = 1.0f;

uint StencilAt(int2 p) { return Stencil.Load(int3(p, 0)).g; }
bool Vehicle(int2 p) { return (StencilAt(p) & StencilBits) != 0; }
bool Body(int2 p) { return (StencilAt(p) & SeedMask) == SeedValue; }

// Proportional to 1 / distance with either depth direction: only ratios are used.
float Nearness(int2 p)
{
    const float z = Depth.Load(int3(p, 0));
    return max(DepthInverted != 0 ? z : 1.0f - z, 1e-12f);
}

bool Joined(float a, float b) { return max(a, b) <= min(a, b) * JumpRatio; }

bool Still(int2 p) { return MotionPx(p) <= StillPx + ZoomPx(p); }

float FromAnchor(uint2 p) { return length(float2(p) + 0.5f - Anchor * float2(RenderSize)); }

// How far off this frame's box the previous frame's mark is looked for, in render pixels.
static const int Slack = 8;

bool MarkedAt(int2 q, bool previous)
{
    return previous ? MarkBefore.Load(int3(q, 0)) == 1 : Mark[q] == 1;
}

// The strip's weight at p (0 none), from the nearest marked pixel above in
// this column or up to `side` columns away (sampled, at most 17).
float StripWeight(int2 p, uint4 box, int below, int side, bool previous)
{
    const float span = float(max(below - Dilate, 1));
    const int step = max(1, side / 8);
    const int least = int(box.x) - Dilate - Slack;
    const int most = int(box.z) + Dilate + Slack;
    const int taps = side / step;
    float best = 0.0f;
    // From the middle out (0, 1, -1, 2, ...): the nearer columns weigh most and cut the search short.
    for (int j = 0; j <= 2 * taps; ++j)
    {
        const int k = ((j & 1) != 0 ? (j + 1) / 2 : -(j / 2)) * step;
        const int x = p.x + k;
        const float across = 1.0f - float(abs(k)) / float(side + 1);
        if (x < max(least, 0) || x > min(most, int(RenderSize.x) - 1) || across <= best)
            continue;
        for (int up = Dilate + 1; up <= below; ++up)
        {
            const float weight = (1.0f - float(up - Dilate - 1) / span) * across;
            if (weight <= best)
                break;
            if (MarkedAt(int2(x, max(p.y - up, 0)), previous))
            {
                best = weight;
                break;
            }
        }
    }
    return best;
}

bool Held(int2 p)
{
    return BeforeValid != 0 && MarkBefore.Load(int3(p, 0)) == 1 && MotionPx(p) <= HeldPx + ZoomPx(p);
}

// Without a mark of the previous frame (the first one after a break, a car that
// was lost once): at speed the road goes many times as far as the car the camera
// follows, while a car that is not followed goes about as far as the road. The
// slower side counts; a vehicle there says nothing.
bool Followed(int2 p)
{
    if (FollowShare <= 0.0f)
        return false;
    float road = 1e9f;
    [unroll]
    for (uint k = 0; k < 2; ++k)
    {
        const int2 at = int2(RoadAt[k] * float2(RenderSize));
        if (!Vehicle(at))
            road = min(road, MotionPx(at));
    }
    return road < 1e9f && MotionPx(p) <= min(FollowShare * road, HeldPx) + ZoomPx(p);
}

bool Candidate(uint2 p)
{
    return FromAnchor(p) <= AnchorReach * float(RenderSize.y) && Body(int2(p)) && (Still(int2(p)) || Held(int2(p)) || Followed(int2(p)));
}

// Distance from Anchor in the high 12 bits, nearness in the low 20.
uint Pack(uint2 p)
{
    const uint distance = min(uint(round(FromAnchor(p))), 4095u);
    return (distance << 20) | (asuint(Nearness(int2(p))) >> 11);
}

float PackedNearness(uint packed) { return asfloat((packed & 0xfffffu) << 11); }

// The player on foot. Where the camera holds the character, in fractions of
// the screen, and how far from there it is looked for, in fractions of the
// screen's height.
static const float2 FootAnchor = float2(0.5f, 0.62f);
static const float2 FootReach = float2(0.35f, 0.4f);
// Slower ground than this per real frame leaves no shadow behind.
static const float FootLeastRoad = 0.004f;   // (of the screen's height)
// What was marked in the frame before may go this share of the ground's way: a
// body that runs sways. (The ground has another stencil, so this may be much.)
static const float FootHeldShare = 0.5f;
// How near it may be, as a share of the ground low at the screen's sides:
// nearer are a first person's hands, farther is the background.
static const float FootNearest = 3.0f;
static const float FootFarthest = 0.2f;
// What is so much nearer or farther than the character is not part of it.
static const float FootDepthRatio = 1.6f;
// The shadow's zone, from the lowest mark, in heights of the mark.
static const float FootSides = 2.2f;
static const float FootAbove = 1.2f;
static const float FootBelow = 1.2f;

bool Person(int2 p) { return (StencilAt(p) & 0x43u) == 0x41u; }

bool OnFoot(int2 p)
{
    if (FootShare <= 0.0f || any(abs(float2(p) + 0.5f - FootAnchor * float2(RenderSize)) > FootReach * float(RenderSize.y)) || !Person(p))
        return false;
    float road = 1e9f;
    float ground = 0.0f;
    [unroll]
    for (uint k = 0; k < 2; ++k)
    {
        const int2 at = int2(RoadAt[k] * float2(RenderSize));
        if (!Vehicle(at))
        {
            road = min(road, MotionPx(at));
            ground = max(ground, Nearness(at));
        }
    }
    const float near = Nearness(p);
    const bool held = BeforeValid != 0 && MarkBefore.Load(int3(p, 0)) == 2;
    return road < 1e9f && road >= FootLeastRoad * float(RenderSize.y) && near <= ground * FootNearest && near >= ground * FootFarthest
        && MotionPx(p) <= (held ? FootHeldShare : FootShare) * road + 2.0f + ZoomPx(p);
}

bool AsNear(float a, float b) { return max(a, b) <= min(a, b) * FootDepthRatio; }

#if PASS == 0

groupshared uint GroupNearest;
groupshared uint GroupFoot;

[RootSignature(ROOT)]
[numthreads(8, 8, 1)]
void main(uint2 p : SV_DispatchThreadID, uint t : SV_GroupIndex)
{
    if (t == 0)
    {
        GroupNearest = 0;
        GroupFoot = 0;
    }
    if (p.x == 0)
        Nearest[uint2(p.y, 1)] = 0;
    if (p.y == 0)
        Nearest[uint2(p.x, 2)] = 0;
    // The next BOX starts from none.
    if (all(p == 0))
    {
        [unroll]
        for (uint k = 0; k < 4; ++k)
            Box[uint2(4 + k, 0)] = Box[uint2(k, 0)];
        Box[uint2(0, 0)] = 0xffffffffu;
        Box[uint2(1, 0)] = 0xffffffffu;
        Box[uint2(2, 0)] = 0u;
        Box[uint2(3, 0)] = 0u;
    }
    GroupMemoryBarrierWithGroupSync();
    if (all(p < RenderSize) && Candidate(p))
    {
        uint ignored;
        InterlockedMax(GroupNearest, ~Pack(p), ignored);
    }
    if (all(p < RenderSize) && OnFoot(int2(p)))
    {
        uint ignored;
        InterlockedMax(GroupFoot, asuint(Nearness(int2(p))), ignored);
    }
    GroupMemoryBarrierWithGroupSync();
    if (t == 0 && GroupNearest != 0)
    {
        uint ignored;
        InterlockedMax(Nearest[uint2(0, 0)], GroupNearest, ignored);
    }
    if (t == 0 && GroupFoot != 0)
    {
        uint ignored;
        InterlockedMax(Nearest[uint2(1, 0)], GroupFoot, ignored);
    }
}

#elif PASS == 1

[RootSignature(ROOT)]
[numthreads(8, 8, 1)]
void main(uint2 p : SV_DispatchThreadID)
{
    if (any(p >= RenderSize))
        return;
    const uint nearest = Nearest[uint2(0, 0)];
    bool seed = false;
    if (nearest != 0 && Candidate(p))
    {
        const float a = Nearness(int2(p));
        const float b = PackedNearness(~nearest);
        seed = max(a, b) <= min(a, b) * SeedDepthRatio;
    }
    Mark[p] = seed ? 1u : 0u;
    if (seed)
    {
        Nearest[uint2(p.y, 1)] = 1;
        Nearest[uint2(p.x, 2)] = 1;
    }
    // (No row and no column is told of it: it does not spread.)
    const uint foot = Nearest[uint2(1, 0)];
    if (nearest == 0 && foot != 0 && OnFoot(int2(p)) && AsNear(Nearness(int2(p)), asfloat(foot)))
        Mark[p] = 2u;
}

#elif PASS == 2 || PASS == 3

// One line per group, 4 pixels a thread. A run's start is the prefix maximum
// of run starts; a marked pixel flags its run, and the whole run is marked.
static const uint LineThreads = 1024;
static const uint PerThread = 4;
groupshared int Carry[LineThreads];
groupshared uint Runs[LineThreads * PerThread / 32];

int2 LinePixel(uint lineIndex, uint i)
{
#if PASS == 2
    return int2(i, lineIndex);
#else
    return int2(lineIndex, i);
#endif
}

[RootSignature(ROOT)]
[numthreads(1024, 1, 1)]
void main(uint3 group : SV_GroupID, uint t : SV_GroupIndex)
{
    const uint lineIndex = group.x;
#if PASS == 2
    const uint length = min(RenderSize.x, LineThreads * PerThread);
#else
    const uint length = min(RenderSize.y, LineThreads * PerThread);
#endif
    int start[PerThread];
    bool vehicle[PerThread];
    int run = -1;
    const uint first = t * PerThread;
    // A line without a mark stays as it is: most of them, and all of them on foot.
    if (Nearest[uint2(lineIndex, PASS - 1)] == 0)
        return;
    bool before = first > 0 && first - 1 < length && Vehicle(LinePixel(lineIndex, first - 1));
    float beforeNear = before ? Nearness(LinePixel(lineIndex, first - 1)) : 0.0f;
    [unroll]
    for (uint k = 0; k < PerThread; ++k)
    {
        const uint i = first + k;
        vehicle[k] = i < length && Vehicle(LinePixel(lineIndex, i));
        const float near = vehicle[k] ? Nearness(LinePixel(lineIndex, i)) : 0.0f;
        if (vehicle[k] && (!before || !Joined(near, beforeNear)))
            run = int(i);
        start[k] = run;
        before = vehicle[k];
        beforeNear = near;
    }
    if (t < LineThreads * PerThread / 32)
        Runs[t] = 0;
    Carry[t] = run;
    GroupMemoryBarrierWithGroupSync();
    for (uint offset = 1; offset < LineThreads; offset <<= 1)
    {
        const int earlier = t >= offset ? Carry[t - offset] : -1;
        GroupMemoryBarrierWithGroupSync();
        Carry[t] = max(Carry[t], earlier);
        GroupMemoryBarrierWithGroupSync();
    }
    const int carried = t > 0 ? Carry[t - 1] : -1;
    [unroll]
    for (uint m = 0; m < PerThread; ++m)
    {
        start[m] = max(start[m], carried);
        if (vehicle[m] && Mark[LinePixel(lineIndex, first + m)] != 0)
        {
            uint ignored;
            InterlockedOr(Runs[uint(start[m]) >> 5], 1u << (uint(start[m]) & 31), ignored);
        }
    }
    GroupMemoryBarrierWithGroupSync();
    [unroll]
    for (uint n = 0; n < PerThread; ++n)
    {
        if (vehicle[n] && ((Runs[uint(start[n]) >> 5] >> (uint(start[n]) & 31)) & 1) != 0)
        {
            Mark[LinePixel(lineIndex, first + n)] = 1u;
            Nearest[uint2(first + n, 4 - PASS)] = 1;
        }
    }
}

#elif PASS == 4

[RootSignature(ROOT)]
[numthreads(8, 8, 1)]
void main(uint2 p : SV_DispatchThreadID)
{
    // The next frame's NEAREST starts from none.
    if (all(p == 0))
    {
        Nearest[uint2(0, 0)] = 0;
        Nearest[uint2(1, 0)] = 0;
    }
    if (any(p >= RenderSize))
        return;
    bool now = false;
    bool before = false;
    const uint foot = Nearest[uint2(2, 0)];
    const uint4 all4 = LoadBox();
    const uint4 box = foot != 0 ? uint4(0xffffffffu, 0xffffffffu, 0u, 0u) : all4;
    const int middle = int(box.y + box.w) / 2;
    const int2 last = int2(RenderSize) - 1;
    const bool nearNow = Reaches(box, int2(p));
    const bool nearBefore = BeforeValid != 0 && Reaches(uint4(Box[uint2(4, 0)], Box[uint2(5, 0)], Box[uint2(6, 0)], Box[uint2(7, 0)]), int2(p));
    for (int y = -Dilate; y <= Dilate && (nearNow || nearBefore); ++y)
    {
        for (int x = -Dilate; x <= Dilate; ++x)
        {
            const int2 q = clamp(int2(p) + int2(x, y), int2(0, 0), last);
            now = now || (nearNow && Mark[q] == 1);
            before = before || (nearBefore && MarkBefore.Load(int3(q, 0)) == 1);
        }
    }
    const int below = BelowPx(box);
    const int side = clamp(int(SideShare * float(below)), SideLeastPx, SideMostPx);
    const bool body = now;
    const bool bodyBefore = before;
    float weightNow = 0.0f;
    float weightBefore = 0.0f;
    // Near the box only (the previous frame's mark may lie a little off it).
    if (!NoBox(box) && int(p.y) > int(box.y) && int(p.y) <= int(box.w) + below + Slack
        && int(p.x) >= int(box.x) - side - Slack && int(p.x) <= int(box.z) + side + Slack)
    {
        if (!body)
            weightNow = StripWeight(int2(p), box, below, side, false);
        if (!bodyBefore && BeforeValid != 0)
            weightBefore = StripWeight(int2(p), box, below, side, true);
    }
    now = body || weightNow > 0.0f;
    before = bodyBefore || weightBefore > 0.0f;
    float zone = 0.0f;
    if (!now)
    {
        if (box.x <= box.z && box.y <= box.w)
        {
            const float2 size = float2(box.zw - box.xy) + 1.0f;
            const float2 at = float2(p) + 0.5f;
            // How far past the box, as a share of the growth on that side.
            const float2 lead = max(float2(box.xy) - at, 0.0f) / (size * float2(ZoneSides, ZoneAbove));
            const float2 trail = max(at - (float2(box.zw) + 1.0f), 0.0f) / (size * float2(ZoneSides, ZoneBelow));
            const float past = max(max(lead.x, lead.y), max(trail.x, trail.y));
            zone = saturate(2.0f * (1.0f - past));
            // Not over traffic, which moves on its own.
            if (zone > 0.0f && Vehicle(int2(p)))
                zone = 0.0f;
        }
    }
    if (foot != 0 && !NoBox(all4) && !now && !before)
    {
        const float height = float(all4.w - all4.y) + 1.0f;
        const float2 off = float2(p) + 0.5f - float2(0.5f * float(all4.x + all4.z) + 0.5f, float(all4.w) + 1.0f);
        const float past = max(abs(off.x) / (FootSides * height), off.y > 0.0f ? off.y / (FootBelow * height) : -off.y / (FootAbove * height));
        zone = saturate(3.0f * (1.0f - past));
        if (zone > 0.0f)
        {
            // The ground about the character, and nothing far behind it.
            zone *= smoothstep(0.25f, 0.4f, Nearness(int2(p)) / asfloat(foot));
            bool body = false;
            for (int j = -Dilate; j <= Dilate && !body; ++j)
            {
                for (int i = -Dilate; i <= Dilate; ++i)
                {
                    const int2 q = clamp(int2(p) + int2(i, j), int2(0, 0), last);
                    body = body || Vehicle(q) || (BeforeValid != 0 && MarkBefore.Load(int3(q, 0)) == 2);
                }
            }
            if (body)
                zone = 0.0f;
        }
    }
    float2 field;
    field.x = body ? Unit : (now ? StripLevel(weightNow, true) : (zone > 0.0f ? ZoneUnit * (0.26f + 0.12f * zone) : 0.0f));
    if (BeforeValid == 0)
        field.y = body || now ? (body ? Unit : StripLevel(weightNow, false)) : 0.0f;
    else
        field.y = bodyBefore ? Unit : (before ? StripLevel(weightBefore, false) : 0.0f);
    // The car's lower edge (exhausts, hitch, the bumper's underside) where one
    // frame's mark reaches lower than the other's (the car bounced or turned,
    // or only one frame's mark took them in): body in one frame and the strip
    // under the body in the other. Body in both, so the car hold covers them
    // and they cut no hole in the shadow. Only below the box's middle: the
    // strip lies under the body, and the car's outline elsewhere is left
    // alone.
    const bool lower = !NoBox(box) && int(p.y) >= middle;
    if (lower && body && before && !bodyBefore)
        field.y = Unit;
    if (lower && bodyBefore && now && !body)
        field.x = Unit;
    if (p.y == 0 && p.x < ZoomBits)
        field = float2(((ZoomCode() >> (ZoomBits - 1 - p.x)) & 1u) != 0 ? Unit : 0.0f, 0.0f);
    Field[p] = field;
}

#elif PASS == 5

groupshared uint GroupBox[4];

[RootSignature(ROOT)]
[numthreads(8, 8, 1)]
void main(uint2 p : SV_DispatchThreadID, uint t : SV_GroupIndex)
{
    if (t == 0)
    {
        GroupBox[0] = 0xffffffffu;
        GroupBox[1] = 0xffffffffu;
        GroupBox[2] = 0u;
        GroupBox[3] = 0u;
    }
    GroupMemoryBarrierWithGroupSync();
    if (all(p < RenderSize) && Mark[p] != 0)
    {
        uint ignored;
        InterlockedMin(GroupBox[0], p.x, ignored);
        InterlockedMin(GroupBox[1], p.y, ignored);
        InterlockedMax(GroupBox[2], p.x, ignored);
        InterlockedMax(GroupBox[3], p.y, ignored);
    }
    GroupMemoryBarrierWithGroupSync();
    if (t == 0 && GroupBox[0] <= GroupBox[2])
    {
        uint ignored;
        InterlockedMin(Box[uint2(0, 0)], GroupBox[0], ignored);
        InterlockedMin(Box[uint2(1, 0)], GroupBox[1], ignored);
        InterlockedMax(Box[uint2(2, 0)], GroupBox[2], ignored);
        InterlockedMax(Box[uint2(3, 0)], GroupBox[3], ignored);
    }
}

#elif PASS == 6

// Below the car's middle: vehicle pixels at the car's depth (exhaust, hitch),
// and at speed whatever stays with the car, join the mark.
[RootSignature(ROOT)]
[numthreads(8, 8, 1)]
void main(uint2 p : SV_DispatchThreadID)
{
    const uint foot = Nearest[uint2(0, 0)] == 0 ? Nearest[uint2(1, 0)] : 0u;
    if (all(p == 0))
        Nearest[uint2(2, 0)] = foot;
    if (any(p >= RenderSize))
        return;
    const uint4 box = LoadBox();
    if (foot != 0)
    {
        // Arms and legs that swing, however fast.
        const float2 size = float2(box.zw - box.xy) + 1.0f;
        const float2 at = float2(p) + 0.5f;
        if (!NoBox(box) && at.x >= float(box.x) - 0.3f * size.x && at.x <= float(box.z) + 1.0f + 0.3f * size.x
            && at.y >= float(box.y) - 0.1f * size.y && at.y <= float(box.w) + 1.0f + 0.3f * size.y && Person(int2(p)) && AsNear(Nearness(int2(p)), asfloat(foot)))
            Mark[p] = 2u;
        return;
    }
    if (NoBox(box) || p.x < box.x || p.x > box.z || p.y < (box.y + box.w) / 2 || int(p.y) > int(box.w) + BelowPx(box))
        return;
    if (Mark[p] != 0)
        return;
    // Whatever its motion vectors say: the title may give them none.
    const uint nearest = Nearest[uint2(0, 0)];
    if (nearest != 0 && Vehicle(int2(p)))
    {
        const float a = Nearness(int2(p));
        const float b = PackedNearness(~nearest);
        if (max(a, b) <= min(a, b) * SeedDepthRatio)
        {
            Mark[p] = 1u;
            return;
        }
    }
    const float road = RoadMotionPx(box);
    if (road >= UnderLeastRoadPx && MotionPx(int2(p)) <= max(StillPx, UnderStillShare * road) + ZoomPx(int2(p)))
        Mark[p] = 1u;
}

#endif

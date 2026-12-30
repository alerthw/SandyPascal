// The motion vectors the upscaler is given while the camera stands still: a copy of the title's in which the small
// ones of what sways in place are left out (foliage.rs says why). With COUNT defined it also counts what it saw.

cbuffer Given : register(b0)
{
    float2 scale;  // a vector times this is in pixels of the render size
    float2 limits; // up to the first a vector is left out, from the second on it stays as it is
    uint2 size;    // the part of the textures in use
    uint2 spare;
};

Texture2D<float2> vectors : register(t0);
Texture2D<uint2> marks : register(t1); // the stencil plane, in the second component
RWTexture2D<float2> calm : register(u0);

// The low three bits of the stencil name what owns the pixel; this bit says that it moves by itself.
static const uint MOVES = 0x40;
static const uint PLANTS = 3;
// The types nobody owns, a bit for each: things (0), ground (4) and the one without a name (7).
static const uint IN_PLACE = 1u << 0 | 1u << 4 | 1u << 7;

#ifdef COUNT
// The frames counted, then by type the pixels and those that move, then what may be calmed by its speed.
RWByteAddressBuffer counts : register(u1);
#define PIXELS 1
#define MOVING 9
#define SPEEDS 17
#define COUNTS 22
groupshared uint sums[COUNTS];
#endif

[numthreads(8, 8, 1)]
void main(uint3 at : SV_DispatchThreadID, uint3 group : SV_GroupID, uint place : SV_GroupIndex)
{
    float2 v = vectors[at.xy];
    uint mark = marks[at.xy].g;
    uint type = mark & 7;
    bool sways = type == PLANTS || ((IN_PLACE >> type & 1) != 0 && (mark & MOVES) == 0);
    float speed = length(v * scale);
    calm[at.xy] = sways ? v * smoothstep(limits.x, limits.y, speed) : v;

#ifdef COUNT
    uint i;
    if (place == 0)
    {
        for (i = 0; i < COUNTS; i++)
            sums[i] = 0;
    }
    GroupMemoryBarrierWithGroupSync();
    if (all(at.xy < size))
    {
        InterlockedAdd(sums[PIXELS + type], 1);
        if (speed > 0.01)
        {
            InterlockedAdd(sums[MOVING + type], 1);
            if (sways)
                InterlockedAdd(sums[SPEEDS + (speed > 0.05) + (speed > 0.1) + (speed > 0.2) + (speed > 0.4)], 1);
        }
    }
    GroupMemoryBarrierWithGroupSync();
    if (place == 0)
    {
        sums[0] = all(group.xy == 0) ? 1 : 0;
        for (i = 0; i < COUNTS; i++)
        {
            if (sums[i] != 0)
                counts.InterlockedAdd(i * 4, sums[i]);
        }
    }
#endif
}

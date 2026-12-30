// The water's mirror, steadier: recorded right after the title's filter over time of the water's rays (program
// 9a33a94e28209a2f), with everything as that program had it bound, over the same tiles.
//
// The title sends one ray for each 2 x 2 pixels and takes half of its light at once: now = (last + ray) / 2, all weighted down
// by their brightness. Where a tree crown stands before the sky it is chance whether a ray meets a leaf, and one ray alone
// decides the pixel. Here the pixel gets the mean of the 3 x 3 rays around in the place of its own one: now + (mean - ray) / 2,
// as far as hits and misses mix among the rays around. Where all of them met something, or none did, nothing is written and
// the title's own result stands, to the bit.
//
// Compiled ahead with dxc -T cs_6_6 -E main -HV 2021 -O3 -Qstrip_reflect into water_calm.dxil (`water_calm.rs`).

cbuffer Group : register(b0, space0) { uint4 ud[3]; };
cbuffer Title : register(b128, space1) { float4 c[52]; };
ByteAddressBuffer picked : register(t252, space1);
ByteAddressBuffer scales : register(t0, space2);
ByteAddressBuffer lens : register(t1, space2);
Texture2D<float4> rays : register(t3, space2);
Texture2D<float4> ways : register(t4, space2);
Texture2D<float4> normals : register(t9, space2);
Texture2D<float4> exposure : register(t10, space2);
Buffer<float> tiles : register(t11, space2);

static const uint NO_RAY = 0x20000000;
// With one ray in eight and more of the other kind among the 5 x 5, the mean of the 3 x 3 is taken whole.
static const float GATE = 4;
// The part of the title's weight by brightness the mean is taken with. With all of it the mirror gets a little darker, as a mean
// of more rays leans more to the dark ones.
static const float EVEN = 0.75;
// How far apart (in radians) the ways of two rays are that one counts for the other by a third.
static const float WAVES = 0.02;
// As many times as bright as the mean of the rays around: a light, not a leaf in the sun.
static const float LAMP = 3;

float light(float3 x) { return dot(x, float3(0.2125, 0.7154, 0.0721)); }

// Light that a mean can be made of. The title passes over a ray that is black or not a number; in a mean, one ray that is not a number
// would make all the pixels around it black.
bool sound(float3 x) { return all(isfinite(x)) && any(x != 0); }

// The pixel of a 2 x 2 block whose turn it is to have its ray: the title's own draw.
uint2 asked(uint2 even)
{
    const uint k = 1664525, l = 1013904223;
    uint a = l + even.y * k, b = l + (a + even.x) * k, m = b * k + a;
    m ^= m >> 16;
    uint x = ((b >> 16) ^ b) + m * k, y = x * k + m;
    return even + uint2((((x >> 16) ^ x) + asuint(c[34].x)) & 1, (((y >> 16) ^ y) + asuint(c[34].y)) & 1);
}

// The byte at which the raw buffer of register t begins in its view: two bits for each, from the top of the word.
uint start(uint t) { return ((ud[2].w >> (30 - 2 * t)) & 3) << 2; }

// The way of the eye to the middle of a pixel, as the title makes it.
float3 seen(uint2 pixel)
{
    const uint first = start(1);
    const float4 a = lens.Load<float4>(8 + first), b = lens.Load<float4>(24 + first);
    const float3 d = lens.Load<float3>(40 + first);
    const float2 p = float2(2 * c[5].z * (pixel.x + 0.5) - 1, 1 - 2 * c[5].w * (pixel.y + 0.5));
    return normalize(float3(a.z * p.x + a.w * p.y + b.x, b.y * p.x + b.z * p.y + b.w, d.x * p.x + d.y * p.y + d.z));
}

// Where the ray of a block goes: turned back by the wave at its pixel.
float3 mirrored(float3 eye, int2 block)
{
    const uint3 v = uint3(normals.Load(int3(asked(uint2(block) << 1), 0)).xyz * 255 + 0.5);
    const uint bits = v.x | v.y << 8 | v.z << 16;
    float3 n = float3(float2(bits & 4095, bits >> 12) * (2.0 / 4095) - 1, 0);
    n.z = 1 - abs(n.x) - abs(n.y);
    const float under = saturate(-n.z);
    n.x += n.x >= 0 ? -under : under;
    n.y += n.y >= 0 ? -under : under;
    return reflect(eye, normalize(n));
}

// The slot in the heap of a view that is bound through the table alone, by its place there.
uint view(uint at) { return picked.Load(((ud[1].y >> 5) << 2) + at) & 0x0fffffff; }

[numthreads(8, 8, 1)]
void main(uint3 group : SV_GroupID, uint3 local : SV_GroupThreadID)
{
    // Rays of half the picture's size and a filter that runs: the only case the above is true of.
    if (!(c[2].x < c[5].x) || asuint(c[39].y) == 0) return;
    const uint tile = asuint(tiles.Load(min(group.x + ud[2].z, 134217727)));
    const int2 at = int2(tile & 0xffff, tile >> 16) + int2(local.xy), size = int2(c[2].xy);
    if (any(at >= size)) return;
    Texture2D<uint4> kinds = ResourceDescriptorHeap[view(24)];
    const float into = scales.Load<float>(start(0)), out_of = scales.Load<float>(4 + start(0));
    const float weight = c[9].x * exposure.Load(int3(0, 0, 0)).x;

    // How many of the rays around met something: 5 x 5 of them.
    float others = 0, hits = 0;
    for (int j = -2; j <= 2; j++)
        for (int i = -2; i <= 2; i++)
        {
            const int2 p = at + int2(i, j);
            if ((i == 0 && j == 0) || any(p < 0) || any(p >= size) || (kinds.Load(int3(p, 0)).x & NO_RAY)) continue;
            others += 1;
            hits += ways.Load(int3(p, 0)).x >= 0 ? 1 : 0;
        }
    const float mixed = saturate((1 - abs(2 * hits / max(1, others) - 1)) * GATE);
    // (A block without a ray of its own was filled in by the title from others: left as it is.)
    if (others < 8 || mixed == 0 || (kinds.Load(int3(at, 0)).x & NO_RAY)) return;
    const float3 own = rays.Load(int3(at, 0)).xyz * into;
    if (!sound(own)) return;

    // The mean of the 3 x 3 rays: those of waves that mirror another way count less, so ripples stay.
    const uint2 pixel = asked(uint2(at) << 1);
    const float3 eye = seen(pixel), way = mirrored(eye, at);
    float3 sum = own / (1 + weight * EVEN * light(own));
    float count = 1;
    for (int k = 0; k < 9; k++)
    {
        const int2 p = at + int2(k % 3, k / 3) - 1;
        if (k == 4 || any(p < 0) || any(p >= size) || (kinds.Load(int3(p, 0)).x & NO_RAY)) continue;
        const float3 x = rays.Load(int3(p, 0)).xyz * into;
        if (!sound(x)) continue;
        const float like = exp((dot(way, mirrored(eye, p)) - 1) * (2 / (WAVES * WAVES)));
        sum += x / (1 + weight * EVEN * light(x)) * like;
        count += like;
    }

    const bool thin = asuint(c[42].x) != 0;
    float3 was;
    if (thin)
    {
        RWTexture2D<uint> image = ResourceDescriptorHeap[view(72)];
        const uint v = image[pixel];
        was = float3(v & 511, (v >> 9) & 511, (v >> 18) & 511) * exp2(float(v >> 27) - 24);
    }
    else
    {
        RWTexture2D<float4> image = ResourceDescriptorHeap[view(64)];
        was = image[pixel].xyz;
    }
    if (!sound(was)) return;
    const float3 held = was;
    was /= out_of;
    const float3 now = was / (1 + weight * light(was)), ray = own / (1 + weight * light(own));
    float3 mean = sum / count;
    mean /= max(1e-3, 1 - weight * EVEN * light(mean));
    // A lamp among the leaves is met by few rays, and a mean by weight would put it out: a ray that met it counts as it is.
    if (ways.Load(int3(at, 0)).x >= 0 && light(own) > LAMP * light(mean)) return;
    mean /= 1 + weight * light(mean);
    // now = (last + ray) / 2, so this is (last + mean) / 2: a change is followed as fast as by the title.
    float3 made = max(0, now + 0.5 * mixed * (mean - ray));
    made = made / max(1e-3, 1 - weight * light(made)) * out_of;
    if (thin)
    {
        RWTexture2D<uint> image = ResourceDescriptorHeap[view(72)];
        const float3 v = clamp(made, 0, 65408.0);
        const uint e = 0x7f800000 & (0x07804000 + asuint(max(max(max(1.52588e-05, v.x), v.y), v.z)));
        image[pixel] = (asuint(asfloat(e) + v.z) << 18) | ((e << 4) + 0x10000000) | (asuint(asfloat(e) + v.y) << 9) | (511 & asuint(asfloat(e) + v.x));
    }
    else
    {
        // The card cuts what it is given to an 11-11-10 picture's steps, and the mirror would lose light with each picture:
        // half a step more, where what the title wrote says that it is one.
        const uint3 cut = uint3(0x1ffff, 0x1ffff, 0x3ffff);
        if (all((asuint(held) & cut) == 0)) made = asfloat(asuint(made) + (cut + 1) / 2);
        RWTexture2D<float4> image = ResourceDescriptorHeap[view(64)];
        image[pixel] = float4(made, 0);
    }
}

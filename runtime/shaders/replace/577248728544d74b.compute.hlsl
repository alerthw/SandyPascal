// From Tequila (nerofrizzy, recompdev; d2f9bf1), GPL-3.0-or-later.
// 577248728544d74b, compute: volumetric (fog/cloud) upsample and composite. Each lane is one full-res pixel of
// an 8x8 tile; it upsamples the half-res transmittance (t2) and in-scatter (t3) beside the half-res depth (t4)
// with a jittered 4-tap edge test, a 9-tap depth-aware fallback and a froxel-volume fallback (t6/t8), applies
// the exposure, an optional per-material height-fog blend, and composites into u0 (rgb = old * T + I, a = old.a
// * max(T) + luma(I)).
//
// Interface: the translation's promoted one (`.cbvs`, `.srvs`, `.tsrvs`, `.tuavs` beside this file restate the
// translator's promotions for this program), plus the view-heap slot of table 0 entry 23 through t252:
// - b0 space0: user data 8 dwords: ud[1].x table 0 (`Table`), ud[1].z the raw-view biases (`.srvs` shift 6);
// - b128 space1 = table 0 entry 101 (rows 26, 27, 79, 80, 145, 184), b129 space1 = table 1 entry 7 (row 12);
// - t15..t12 space2 raw table views of constants (table 1 entry 0; table 0 entries 6, 8, 9), bias 2 bits each from bit 0;
// - t0, t1 space2 raw table views (table 0 entries 1, 16), bias 2 bits each from bit 30 down;
// - t2..t11 space2 typed table views, u0 space2 the target (table 1 entry 6); s0, s1 the immediate samplers.
//
// The original replacement retained the translation's arithmetic order. `precise` keeps DXC from
// reassociating (it turned `(w + 1) - d` into `(1 - d) + w` and `t * (j * a)` into `(j * t) * a`). On NVIDIA
// it costs nothing measurable: FMad is fused either way and fdiv rounds the same fast or not (checked on the
// RTX 4080); its only effect there is that the host compiler leaves the multiplies and adds as written.
// Where the host compiler reassociates the translation's own fast multiplies (the bit-set copy's exposure),
// the code here does the same, so the output matches what runs today. A driver that leaves a precise FMad
// unfused (DXIL allows it) would round those FMads once more than the translation does (1 ulp, not NVIDIA's).
// - The console program holds the pass twice: once for pixels whose tile-mask bit (t9, bit y & 15) is clear,
//   once for those where it is set and the second depth (t11) is not in front. The copies differ only in
//   which polarity of the table 0 entry 23 bit lets the height-fog blend in and in the view type the
//   translation reads that texture with; here they are one pass with that flag (half the code).
// - The console lane of a host lane is taken from the wave's first SV_GroupIndex (aligned to 32) plus the
//   lane, in place of the translation's LDS counter, store, barrier and atomic. Each host wave of 32 still
//   holds 32 consecutive console lanes, so every quad (the derivative source of the SampleGrad calls) is the
//   same four pixels.
// - The 9-tap loop takes its signed offsets from two packed constants in the original order.
// Where outputs may differ from the translation: the derivative reads (QuadReadLaneAt) of a quad whose lanes
// do not all run them, as in the translation (a lane that left the 9-tap loop early or took the other path).
// The values read from such a lane are whatever its register holds, in the translation too. Quads that
// straddle the two console copies (one lane bit-clear, one bit-set) now run the reads with every lane live.
//
// Original replacement checked offline on an RTX 4080 against the runtime translation
// (W6 cache, both variants, and this tree's translator): the same inputs
// (random textures with mips, constants, biases, both copies, sky, 4-tap, 9-tap and froxel fallbacks,
// height-fog blend), 256x128 pixels, several seeds. Every pixel of a quad whose four lanes take the same path
// is bit-identical; every pixel that differs (also on fully random data) is in a quad whose lanes take
// different paths at the derivative reads.
//
// Original DXIL (dxc -dumpbin), translation (W6 cache 1,770 / this tree 1,655 instructions) -> 713 instructions,
// 100 -> 51 memory reads (texture 60 -> 27, raw 26 -> 15, cbuffer 14 -> 9), 1 -> 0 barriers, 60 -> 18 quad
// reads, 88-96 -> 19 selects, 114 -> 38 blocks, peak live SSA values 41 -> 38, container 20,316 / 19,364 ->
// 10,272 bytes.

#include "view_heap_layout.hlsli"

cbuffer UserData : register(b0, space0)
{
    uint4 ud[2];
};

cbuffer Cb0e101 : register(b128, space1) // table 0 entry 101
{
    float4 cbM[185];
};

cbuffer Cb1e7 : register(b129, space1) // table 1 entry 7
{
    float4 cbS[13];
};

ByteAddressBuffer rawView  : register(t15, space2); // table 1 entry 0: view consts (scale @76, rays @16/28/40)
ByteAddressBuffer rawExpo  : register(t14, space2); // table 0 entry 6: exposure (x @0, y @4)
ByteAddressBuffer rawFroxel: register(t13, space2); // table 0 entry 8: froxel slice params (@576, @592)
ByteAddressBuffer rawFrame : register(t12, space2); // table 0 entry 9: mask size @900, frame @1520

ByteAddressBuffer matFlags : register(t0, space2);   // table 0 entry 1 (raw)
ByteAddressBuffer matIndex : register(t1, space2);   // table 0 entry 16 (raw)
Texture2D<float4> lowT     : register(t2, space2);   // table 1 entry 3: half-res transmittance (a: gather)
Texture2D<float4> lowI     : register(t3, space2);   // table 1 entry 2: half-res in-scatter
Texture2D<float4> lowZ     : register(t4, space2);   // table 1 entry 4: half-res depth
Texture2DArray<float4> noise : register(t5, space2); // table 0 entry 75: 64x64 noise
Texture3D<float4> volT     : register(t6, space2);   // table 0 entry 38: froxel transmittance
Texture2D<float4> gbufId   : register(t7, space2);   // table 0 entry 69: material id in zw
Texture3D<float4> volI     : register(t8, space2);   // table 0 entry 78: froxel in-scatter
Texture2D<uint4>  tileMask : register(t9, space2);   // table 0 entry 71
Texture2D<float4> depthA   : register(t10, space2);  // table 1 entry 1
Texture2D<float4> depthB   : register(t11, space2);  // table 1 entry 5
RWTexture2D<float4> target : register(u0, space2);   // table 1 entry 6

ByteAddressBuffer tables : register(t252, space1);

SamplerState s0 : register(s0, space0);
SamplerState s1 : register(s1, space0);

// Coarse quad derivatives as the translation forms them: (lane 1 - lane 0, lane 2 - lane 0).
float2 quad_grad(float v)
{
    float a = QuadReadLaneAt(v, 0u);
    return float2(QuadReadLaneAt(v, 1u) - a, QuadReadLaneAt(v, 2u) - a);
}

// The console's multiply where 0 * anything is 0 (`v_mul_legacy`).
float legacy_mul(float a, float r)
{
    precise float p = a * r;
    return a == 0.0f ? 0.0f : p;
}

// Signed 2-bit fields, MSB first: (-1,1) (1,1) (1,-1) (-1,-1) (-1,0) (0,1) (1,0) (0,-1) (0,0).
static const uint TAP_X = 0xd7c40000u;
static const uint TAP_Y = 0x5f130000u;

static const float K_GOLD   = asfloat(0x3f1e377au); // 0.618034
static const float K_BELOW1 = asfloat(0x3f7fffffu); // 0.99999994
static const float K_THIRD  = asfloat(0xbeaaaaabu); // -1/3
static const float K_EPS5   = asfloat(0x3727c5acu); // 1e-5
static const float K_EPS4   = asfloat(0x38d1b717u); // 1e-4
static const float K_LUM_R  = asfloat(0x3e59999au); // 0.2125
static const float K_LUM_G  = asfloat(0x3f372474u); // 0.7154
static const float K_LUM_B  = asfloat(0x3d93a92au); // 0.0721

[WaveSize(32)]
[numthreads(64, 1, 1)]
void main(uint3 gid : SV_GroupID, uint gi : SV_GroupIndex)
{
    const uint sh = ud[1].z;
    const uint lane = (WaveReadLaneFirst(gi) & 32u) | WaveGetLaneIndex();
    const uint x = (gid.x << 3) + (lane & 7u);
    const uint y = (gid.y << 3) + (lane >> 3);
    const uint bit = 1u << (y & 15u);
    const uint b128 = (sh & 3u) << 2;
    const uint b131 = (sh >> 4) & 12u;

    const uint2 maskSize = rawFrame.Load2(900u + b131);
    const uint mx = min(maskSize.x - 1u, x);
    const uint my = min(maskSize.y - 1u, gid.y >> 1); // Eight rows per group, sixteen per mask bitfield.
    const float d = depthA.Load(int3(x, y, 0)).x;
    const bool isB = (tileMask.Load(int3(mx, my, 0)).x & bit) != 0u;
    precise float Z0 = cbM[26].z * (1.0f / ((cbM[26].w + 1.0f) - d));
    const bool sky = 0.0f >= d;

    if (isB)
    {
        const float2 c = asfloat(rawView.Load2(8u + b128));
        const float d2 = depthB.Load(int3(x, y, 0)).x;
        precise float z2 = c.x * (1.0f / ((c.y + 1.0f) - d2));
        // The rejected path has T = 1, I = 0 and zero luma. Leave the target untouched.
        if (z2 > Z0)
            return;
    }

    const float2 scale = asfloat(rawView.Load2(76u + b128));
    precise float u = scale.x * (0.5f + float(x));
    precise float v = scale.y * (0.5f + float(y));
    float3 T, I; // transmittance and exposed in-scatter
    {
        // Jittered footprint of the 4-tap test.
        const float4 g = lowT.GatherAlpha(s0, float2(u, v));
        const float n0 = noise.Load(int4(x & 63u, y & 63u, 0, 0)).x;
        const float n1 = noise.Load(int4(y & 63u, x & 63u, 0, 0)).x;
        const float frame = float(rawFrame.Load(1520u + b131) & 15u);
        const float2 texel = cbM[27].xy;
        const float4 c79 = cbM[79];
        const float4 c80 = cbM[80];
        precise float fade = mad(c80.x - c79.y, saturate(mad(Z0, c80.y, c80.z)), c79.y - c79.x);
        // The positive affine map is monotone, including its rounding.
        precise float gmax = mad(3.0f, max(max(g.x, g.y), max(g.z, g.w)), 1.0f);
        precise float j0 = frac(mad(K_GOLD, frame, n0));
        precise float j1 = frac(mad(K_GOLD, frame, n1));
        j0 = j0 >= 1.0f ? K_BELOW1 : j0;
        j1 = j1 >= 1.0f ? K_BELOW1 : j1;
        precise float amp = mad(fade, mad(K_THIRD, min(3.0f, -1.0f + gmax), 1.0f), c79.x);
        precise float ox = texel.x * (j0 * amp);
        precise float oy = texel.y * (j1 * amp);

        // Depth to compare with: the view depth, or for sky pixels the nearer exit of the ray from a sphere.
        precise float Z = Z0;
        if (sky)
        {
            const float cw = cbM[145].w;
            const float rz = cbS[12].z;
            const float4 r16 = asfloat(rawView.Load4(16u + b128));
            const float4 r32 = asfloat(rawView.Load4(32u + b128));
            const float r48 = asfloat(rawView.Load(48u + b128));
            precise float ny = mad(v, -2.0f, 1.0f);
            precise float nx = mad(u, 2.0f, -1.0f);
            precise float twoC = cw + cw;
            precise float rr = ((cw + 1.0f) + max(rz, 0.0f)) - rz;
            precise float q = mad(rr, rr, -(cw * cw));
            precise float dx = mad(r16.x, nx, mad(ny, r16.y, r16.z));
            precise float dy = mad(r32.z, nx, mad(ny, r32.w, r48));
            precise float bq = mad(rr, dy, rr * dy);
            precise float dz = mad(r16.w, nx, mad(ny, r32.x, r32.y));
            precise float a = mad(dy, dy, mad(dx, dx, dz * dz));
            const bool aNz = 0.0f < a; // sum of squares
            precise float disc = mad(bq, bq, (-4.0f * a) * q);
            const bool hit = (0.0f <= disc) && aNz;
            // A miss previously selected two negative roots, hence twoC.
            Z = twoC;
            if (hit)
            {
                precise float sq = sqrt(disc);
                precise float inv = 1.0f / (a + a);
                precise float t0 = legacy_mul(-bq - sq, inv);
                precise float t1 = legacy_mul(sq - bq, inv);
                if (!((0.0f > t0) && (0.0f > t1)))
                    Z = min(min(twoC, t0), t1);
            }
        }

        // 4-tap edge test at the jittered corners: (uL, vT) (uR, vT) (uR, vB) (uL, vB).
        precise float uL = mad(-0.5f, ox, u);
        precise float vT = mad(0.5f, oy, v);
        precise float uR = mad(0.5f, ox, u);
        precise float vB = mad(-0.5f, oy, v);
        const float2 gL = quad_grad(uL);
        const float2 gT = quad_grad(vT);
        const float2 gR = quad_grad(uR);
        const float2 gB = quad_grad(vB);
        const float thr = asfloat(rawView.Load(56u + b128));
        const bool far = thr < Z;
        float2 tp[4] = { float2(uL, vT), float2(uR, vT), float2(uR, vB), float2(uL, vB) };
        float2 tdx[4] = { float2(gL.x, gT.x), float2(gR.x, gT.x), float2(gR.x, gB.x), float2(gL.x, gB.x) };
        float2 tdy[4] = { float2(gL.y, gT.y), float2(gR.y, gT.y), float2(gR.y, gB.y), float2(gL.y, gB.y) };
        bool edge[4];
        bool anyEdge = false;
        [unroll]
        for (uint i = 0; i < 4u; ++i)
        {
            const float s = lowZ.SampleGrad(s1, tp[i], tdx[i], tdy[i]).x;
            precise float diff = abs(s - Z);
            precise float w = (!far || thr >= s) ? diff : 0.0f;
            precise float rel = w * (1.0f / max(K_EPS5, s));
            edge[i] = 0.25f > rel;
            anyEdge = anyEdge || edge[i];
        }

        float3 sumT = float3(0.0f, 0.0f, 0.0f);
        float3 sumI = float3(0.0f, 0.0f, 0.0f);
        precise float n = 0.0f;
        if (anyEdge)
        {
            [unroll]
            for (uint i = 0; i < 4u; ++i)
            {
                if (edge[i])
                {
                    n = 1.0f + n;
                    sumI = lowI.SampleGrad(s1, tp[i], tdx[i], tdy[i]).xyz + sumI;
                    sumT = lowT.SampleGrad(s1, tp[i], tdx[i], tdy[i]).xyz + sumT;
                }
            }
        }
        else
        {
            [loop]
            for (uint shift = 0; shift < 18u; shift += 2u)
            {
                const float ofx = float(int(TAP_X << shift) >> 30);
                const float ofy = float(int(TAP_Y << shift) >> 30);
                precise float pu = mad(texel.x, ofx, u);
                precise float pv = mad(texel.y, ofy, v);
                const float2 gu = quad_grad(pu);
                const float2 gv = quad_grad(pv);
                const float s = lowZ.SampleGrad(s1, float2(pu, pv), float2(gu.x, gv.x), float2(gu.y, gv.y)).x;
                precise float rel = abs(s - Z) * (1.0f / max(K_EPS5, s));
                if (0.25f > rel)
                {
                    sumI = lowI.SampleGrad(s1, float2(pu, pv), float2(gu.x, gv.x), float2(gu.y, gv.y)).xyz + sumI;
                    n = 1.0f + n;
                    sumT = lowT.SampleGrad(s1, float2(pu, pv), float2(gu.x, gv.x), float2(gu.y, gv.y)).xyz + sumT;
                    if (n == 4.0f)
                    {
                        break;
                    }
                }
            }
        }

        const float2 ex = asfloat(rawExpo.Load2(sh & 12u));
        if (0.0f < n)
        {
            // n is 1..4. A positive finite scale and +0 addend preserve the
            // legacy multiply's +0 for either sign of a zero sum.
            precise float rn = 1.0f / n;
            precise float3 avgT = mad(sumT, rn, 0.0f);
            precise float3 avgI = mad(sumI, rn, 0.0f);
            T = avgT;
            I = avgI;
        }
        else
        {
            // No tap kept (only the 9-tap path gets here): the froxel volumes at the depth's slice.
            const uint b130 = (sh >> 2) & 12u;
            const float2 f592 = asfloat(rawFroxel.Load2(592u + b130));
            precise float w = 0.0f;
            if (!(f592.x == 0.0f))
            {
                precise float zr = 1.0f / asfloat(rawFroxel.Load(576u + b130));
                precise float zs = saturate(legacy_mul(Z, zr));
                w = f592.x * log2(mad(zs, f592.y, 1.0f));
            }
            const float3 vi = volI.SampleLevel(s1, float3(u, v, w), 0.0f).xyz;
            T = volT.SampleLevel(s1, float3(u, v, w), 0.0f).xyz;
            I = ex.y * vi;
        }

        // Exposure: y * (x * I), in the bit-set pass (x * y) * I, as the host compiler evaluates the
        // translation's fast multiplies in each copy (measured on the RTX 4080; header).
        if (isB)
        {
            precise float e = ex.x * ex.y;
            I = float3(e * I.x, e * I.y, e * I.z);
        }
        else
        {
            I = float3(ex.y * (ex.x * I.x), ex.y * (ex.x * I.y), ex.y * (ex.x * I.z));
        }

        // Height-fog blend for materials whose flags ask for it, where the table 0 entry 23 bit of this
        // pixel's mask texel is clear (bit-clear pass) or set (bit-set pass).
        const float4 c184 = cbM[184];
        if (!sky && c184.x > 0.0f)
        {
            // Non-sky lanes still have Z == Z0.
            const float2 idf = gbufId.Load(int3(x, y, 0)).zw;
            const uint id = (uint(255.0f * idf.y) << 8) | uint(255.0f * idf.x);
            if (65535u != id)
            {
                const uint bi = (sh >> 26) & 12u;
                const uint rec = matIndex.Load(min(id * 48u + 12u, 2147483584u - bi) + bi);
                const uint flags = matFlags.Load(((rec >> 16) << 5) + 4u + ((sh >> 28) & 12u));
                if ((flags & 0x8004u) == 4u)
                {
                    const uint slot = min(tables.Load(((ud[1].x >> 5) << 2) + 92u), NULL_SLOT);
                    uint bits;
                    if (isB)
                    {
                        Texture2D<uint4> m = ResourceDescriptorHeap[slot];
                        bits = m.Load(int3(mx, my, 0)).x;
                    }
                    else
                    {
                        Texture2D<float4> m = ResourceDescriptorHeap[slot];
                        bits = asuint(m.Load(int3(mx, my, 0)).x);
                    }
                    if (((bits & bit) != 0u) == isB)
                    {
                        precise float span = max(K_EPS4, c184.w - c184.z);
                        precise float f = mad(c184.y - 1.0f, saturate((Z - c184.z) * (1.0f / span)), 1.0f);
                        precise float keep = mad(-f, c184.x, 1.0f);
                        precise float add = c184.x * f;
                        I = float3(keep * I.x, keep * I.y, keep * I.z);
                        T = float3(mad(add, 1.0f - T.x, T.x), mad(add, 1.0f - T.y, T.y), mad(add, 1.0f - T.z, T.z));
                    }
                }
            }
        }
    }

    const float4 o = target[uint2(x, y)];
    precise float lum = mad(K_LUM_B, I.z, mad(K_LUM_R, I.x, K_LUM_G * I.y));
    target[uint2(x, y)] = float4(mad(o.x, T.x, I.x), mad(o.y, T.y, I.y), mad(o.z, T.z, I.z),
        mad(o.w, max(max(T.x, T.y), T.z), lum));
}

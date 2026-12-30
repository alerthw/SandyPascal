// From LumeGX (SonicRaT; 4cd580f), GPL-3.0-or-later.
// fd46520032208bed, compute: the auto-exposure luminance histogram. One console group (64 x 1, one wave of 64) a
// 64 x 64 tile of the scene, 32 bins of the tile's log luminance, stored to texels (group x, group y, bin) of a
// 3-D target. Written by hand from the translation's DXIL (the semantics below are its reading); no wave
// operation, so the host's wave size does not matter (the driver picks wave32: 64 VGPRs, 16 waves a group).
//
// What the console program does.
// - Views (table A = user-data dword 5, table B = dword 4): A+0x00 a 2-D texture of constants (texel (4, 0):
//   .y Lmin, .z Lmax; texels (2, 0) and (3, 0): .xyz grade inputs); A+0x20 the scene colour and A+0x40 a second
//   colour, both sampled with s0 at LOD 0; A+0x60 the 3-D target; A+0x80 a constant view, 16 rows c0..c15;
//   B+0x80 a raw buffer whose first dword is the exposure scale.
// - Pixels: thread t (a = t & 7, b = t >> 3) takes the 64 pixels x = 64 gx + a + 8 j, y = 64 gy + b + 8 i,
//   i, j in 0..7; a pixel with x >= c15.z or y >= c15.w (unsigned) does nothing (partial tiles).
// - Colour: u = c15.x (x + 0.5), v = c15.y (y + 0.5) (the console's multiply: a zero operand gives 0); a grade
//   made of a row factor (depends on y) and a column factor (depends on x) from c5..c14 and texels (2, 0),
//   (3, 0), times the scene colour at (u, v). With c0.x != 0 (bits) it is blended towards the second colour by
//   saturate(c0.y w + c0.x), w = 0, or with c2.w != 0 (bits) a vignette weight from c1, c3, c4 (an exponential
//   ease) times c2.w.
// - Luminance: the colour times the exposure scale, Rec. 709 weights, clamped to [Lmin, Lmax]; t = (log2(L +
//   1e-8) - log2(Lmin + 1e-8)) / max(1e-8, log2(Lmax + 1e-8) - log2(Lmin + 1e-8)). With s = 31 saturate(t), f
//   its fraction, bin0 = min(uint(s), 31) and bin1 = min(bin0 + 1, 31) get the packed words
//   (uint(512 t (1 - f)) << 16) | uint(512 (1 - f)) and (uint(512 t f) << 16) | uint(512 f), the low half of each
//   cut to 16 bits, by LDS adds into the thread's own 32 words.
// - Reduction: thread t < 32 reads bin t of the 64 threads' words in thread order 0..63 and keeps two floats,
//   W += lo / 512 and S += ((lo / 512) log2(Lmin') (1 / range) + hi / 512) (1 / (1 / range)); it stores (S, W,
//   S, S) to texel (gx, gy, t).
//
// What is ours, and why it is the same.
// - The words are integer sums, so any order of the adds gives the same word (mod 2^32). The only float sums
//   are the reduction's, over the 64 per-thread words in thread order. A thread's words depend only on which
//   pixels it took: the class (x & 7, y & 7) of the tile. Here a group of 512 threads takes the same tile;
//   thread n works for class c = n & 63 (x & 7 = c & 7, y & 7 = c >> 3) on tile row (c >> 3) + 8 (n >> 6) and
//   columns (c & 7) + 8 j, j = 0..7, and adds into class c's words. Class c's words are the console thread
//   t = c's words, bit for bit; the reduction reads them in the same order with the same operations, so the
//   stored texels are the console's.
// - Every float operation is the translation's, in its order and form (`precise`: no reassociation,
//   contraction or folding by dxc; the driver gets the same FMad, Saturate, FMax, Log, Exp, Frc and fdiv). What
//   depends only on the group, a tile row or a tile column is computed once: the row terms (v, the row factor,
//   the vignette's row term) by threads 0-63 and the column terms (u, the column factor, the vignette's column
//   terms) by threads 64-127 into LDS, before the pixels. The translation recomputes per pixel the grade's 36
//   fma/max/add, three log2, a reciprocal, two texel loads, three descriptor reads and the exposure load. The
//   vignette's two exp2 are one, its argument chosen by the same test (the other result is never used).
// - LDS: class c's word for bin k at dword 33 c + k (8448 bytes) and the 64 row and 64 column terms (2816
//   bytes). The lanes of one add are 32 distinct classes, so with a common bin they fall in 32 distinct banks;
//   the console's layout (32 words a thread, stride 32) put every lane with a common bin in one bank. The
//   reduction's lanes are 32 bins of one class: distinct banks. Its 64 steps are unrolled (64 LDS loads).
// - Bounds: every pixel of the tile is computed and those at x >= c15.z or y >= c15.w skip only the adds (the
//   translation skips the pixel; nothing else it does has an effect), so a thread's eight samples issue
//   together.
// - Not the console's: the order of the adds into a word (integer, no effect), and which host thread computes a
//   pixel. Bit identity of the per-pixel floats rests on the driver compiling each op as it compiles the
//   translation's (RGA gfx1010: both use v_mad_f32/v_mac_f32 for FMad, v_rcp_f32 for 1/x).
//
// Bindings: the translation's: user data b0 space0, 8 dwords (4: table B, 5: table A); t252, t253 space1; s0
// space0; the views from the heap at the slots the table lists give (README "Descriptors").

#include "view_heap_layout.hlsli"

#define P precise

cbuffer UserData : register(b0, space0) { uint4 ud[2]; };

ByteAddressBuffer table_lists : register(t252, space1);
ByteAddressBuffer view_shifts : register(t253, space1);
SamplerState s0 : register(s0, space0);

static const uint MAX_BYTE = 2147483584u;

// ---- views ----
uint entry(uint table, uint b) { return table_lists.Load(((table + b) >> 5u) << 2u); }

// A constant view: its rows as raw bytes (README "Descriptors").
float4 cbv_row(uint e, uint row)
{
    bool placed = (e >> 31u) != 0u;
    ByteAddressBuffer b = ResourceDescriptorHeap[min(placed ? HEAP_VIEW_SLOT : e, NULL_SLOT)];
    return asfloat(b.Load4((min((placed ? (e << 4u) : 0u) + (row << 4u), MAX_BYTE) >> 2u) << 2u));
}

// A raw buffer view's first dword: the heap view at e << 4 where placed, else the view's shift (t253).
float raw_first(uint e)
{
    bool placed = (e >> 31u) != 0u;
    ByteAddressBuffer b = ResourceDescriptorHeap[min(placed ? HEAP_VIEW_SLOT : e, NULL_SLOT)];
    uint at = placed ? (e << 4u) : view_shifts.Load(min(e, 2097151u) << 2u);
    return asfloat(b.Load((min(at, MAX_BYTE) >> 2u) << 2u));
}

// ---- the translation's arithmetic ----
float lmul(float a, float b) { P float p = a * b; P float r = (a == 0.0f || b == 0.0f) ? 0.0f : p; return r; }   // v_mul_legacy
float fma_(float a, float b, float c) { P float r = mad(a, b, c); return r; }
float add_(float a, float b) { P float r = a + b; return r; }
float sub_(float a, float b) { P float r = a - b; return r; }
float sat(float x) { P float r = saturate(x); return r; }
float max_(float a, float b) { P float r = max(a, b); return r; }
float min_(float a, float b) { P float r = min(a, b); return r; }
float rcp_(float x) { P float r = 1.0f / x; return r; }

static const float EPS = asfloat(0x322BCC77u);    // 1e-8
static const float EASE = asfloat(0x3F7F8034u);   // 0.998050...
static const float LR = asfloat(0x3E59999Au);     // 0.2126
static const float LG = asfloat(0x3F372474u);     // 0.7152
static const float LB = asfloat(0x3D93A92Au);     // 0.0722
static const float W512 = 1.953125e-03f;          // 1 / 512

// LDS: class c, bin k at 33 c + k; the tile's row and column terms.
groupshared uint hist[64u * 33u];
groupshared float4 row_terms[64];   // v, the row factor
groupshared float row_vig[64];      // c15.y (y + 0.5) - c1.y
groupshared float4 col_terms[64];   // u, the column factor
groupshared float2 col_vig[64];     // c3.z (u - c1.x), c3.x (u - c1.x)

[numthreads(512, 1, 1)]
void main(uint3 gid : SV_GroupID, uint n : SV_GroupIndex)
{
    [unroll] for (uint z = 0u; z < 5u; z++) {
        uint k = n + (z << 9u);
        if (k < 64u * 33u) hist[k] = 0u;
    }

    // ---- the group's constants ----
    uint ta = ud[1].y;
    uint tb = ud[1].x;
    Texture2D<float4> consts = ResourceDescriptorHeap[min(entry(ta, 0x00u), NULL_SLOT)];
    Texture2D<float4> scene = ResourceDescriptorHeap[min(entry(ta, 0x20u), NULL_SLOT)];
    Texture2D<float4> other = ResourceDescriptorHeap[min(entry(ta, 0x40u), NULL_SLOT)];
    uint ce = entry(ta, 0x80u);
    float4 c0 = cbv_row(ce, 0u), c1 = cbv_row(ce, 1u), c2 = cbv_row(ce, 2u), c3 = cbv_row(ce, 3u);
    float4 c4 = cbv_row(ce, 4u), c15 = cbv_row(ce, 15u);
    float scale = raw_first(entry(tb, 0x80u));
    float2 lim = consts.Load(int3(4, 0, 0)).yz;   // Lmin, Lmax
    float log_lo = log2(add_(EPS, lim.x));
    float inv = rcp_(max_(EPS, sub_(log2(add_(EPS, lim.y)), log_lo)));

    // ---- the tile's row (threads 0-63) and column (64-127) terms ----
    if (n < 128u) {
        float4 c5 = cbv_row(ce, 5u), c6 = cbv_row(ce, 6u), c7 = cbv_row(ce, 7u), c8 = cbv_row(ce, 8u);
        float4 c9 = cbv_row(ce, 9u), c10 = cbv_row(ce, 10u), c11 = cbv_row(ce, 11u), c12 = cbv_row(ce, 12u);
        float4 c13 = cbv_row(ce, 13u), c14 = cbv_row(ce, 14u);
        float3 p2 = consts.Load(int3(2, 0, 0)).xyz;
        float3 p3 = consts.Load(int3(3, 0, 0)).xyz;
        float m = c14.x;
        uint k = n & 63u;
        if (n < 64u) {
            // The row factor's corners (the translation's %321-%329, %336-%341, %345-%349, %358-%362, %369-%386).
            float3 ga = float3(max_(m, fma_(c8.z, p2.x, c5.x)), max_(m, fma_(c8.z, p2.x, c5.y)), max_(m, fma_(c8.z, p2.x, c5.z)));
            float3 gb = float3(max_(m, fma_(c9.x, p2.z, c7.x)), max_(m, fma_(c9.x, p2.z, c7.y)), max_(m, fma_(c9.x, p2.z, c7.z)));
            float3 gc = float3(max_(m, fma_(c8.w, p2.y, c6.x)), max_(m, fma_(c8.w, p2.y, c6.y)), max_(m, fma_(c8.w, p2.y, c6.z)));
            uint y = (gid.y << 6u) + k;
            float fy = add_(0.5f, float(y));
            float v = lmul(c15.y, fy);
            float r280 = sat(add_(c5.w, sat(lmul(c8.y, v))));
            float r290 = sat(sub_(sat(lmul(c8.x, sat(fma_(c15.y, fy, -c6.w)))), c7.w));
            float3 row;
            [unroll] for (uint q = 0u; q < 3u; q++) {
                float gg = fma_(c13.z, fma_(add_(gb[q], ga[q]), 0.5f, -gc[q]), gc[q]);
                float lo = fma_(sub_(gg, ga[q]), r280, ga[q]);
                row[q] = fma_(sub_(fma_(sub_(gb[q], gg), r290, gg), lo), v, lo);
            }
            row_terms[k] = float4(v, row);
            row_vig[k] = fma_(c15.y, fy, -c1.y);
        } else {
            // The column factor's corners (%330-%335, %342-%344, %351-%356, %363-%376, %379-%392).
            float3 gd = float3(max_(m, fma_(c12.w, p3.x, c9.y)), max_(m, fma_(c12.w, p3.x, c9.z)), max_(m, fma_(c12.w, p3.x, c9.w)));
            float3 ge = float3(max_(m, fma_(c13.y, p3.z, c11.y)), max_(m, fma_(c13.y, p3.z, c11.z)), max_(m, fma_(c13.y, p3.z, c11.w)));
            float3 gf = float3(max_(m, fma_(c13.x, p3.y, c10.y)), max_(m, fma_(c13.x, p3.y, c10.z)), max_(m, fma_(c13.x, p3.y, c10.w)));
            uint x = (gid.x << 6u) + k;
            float fx = add_(0.5f, float(x));
            float u = lmul(c15.x, fx);
            float r318 = sat(sub_(sat(lmul(c12.y, sat(fma_(c15.x, fx, -c11.x)))), c12.x));
            float r320 = sat(add_(c10.x, sat(lmul(c12.z, u))));
            float3 colf;
            [unroll] for (uint q = 0u; q < 3u; q++) {
                float gh = fma_(c13.w, fma_(add_(ge[q], gd[q]), 0.5f, -gf[q]), gf[q]);
                float lo = fma_(sub_(gh, gd[q]), r320, gd[q]);
                colf[q] = fma_(sub_(fma_(sub_(ge[q], gh), r318, gh), lo), u, lo);
            }
            col_terms[k] = float4(u, colf);
            float d = sub_(u, c1.x);
            col_vig[k] = float2(lmul(c3.z, d), lmul(c3.x, d));
        }
    }

    GroupMemoryBarrierWithGroupSync();

    // ---- the pixels: class c = n & 63, tile row (c >> 3) + 8 (n >> 6), columns (c & 7) + 8 j ----
    uint c = n & 63u;
    uint ty = (c >> 3u) + ((n >> 6u) << 3u);
    bool row_in = (gid.y << 6u) + ty < asuint(c15.w);
    uint wide = asuint(c15.z);
    uint xb = (gid.x << 6u) + (c & 7u);
    float4 rt = row_terms[ty];
    float v = rt.x;
    bool blend = asuint(c0.x) != 0u;
    bool vignette = asuint(c2.w) != 0u;

    float3 col[8];
    [unroll] for (uint j = 0u; j < 8u; j++) {
        float4 ct = col_terms[(c & 7u) + (j << 3u)];
        float3 s = scene.SampleLevel(s0, float2(ct.x, v), 0.0f).xyz;
        [unroll] for (uint q = 0u; q < 3u; q++)
            col[j][q] = lmul(lmul(rt[q + 1u], s[q]), ct[q + 1u]);
    }

    if (blend) {
        float r249 = row_vig[ty];
        [unroll] for (uint j = 0u; j < 8u; j++) {
            uint tx = (c & 7u) + (j << 3u);
            float w = 0.0f;
            if (vignette) {
                float2 cv = col_vig[tx];
                float ry = lmul(c1.w, fma_(c3.w, r249, cv.x));
                float rx = lmul(c1.z, fma_(c3.y, r249, cv.y));
                float p = max_(0.0f, lmul(c4.w, fma_(rx, rx, fma_(ry, ry, -c4.x))));
                bool near = 1.0f > p;
                float e = exp2(near ? fma_(p, -10.0f, 0.0f) : fma_(add_(-2.0f, p), 10.0f, 0.0f));
                float ease = near ? sub_(1.0f, e) : add_(EASE, 0.0f < add_(-1.0f, p) ? e : 0.0f);
                w = lmul(c2.w, ease);
            }
            float k = sat(fma_(sat(max_(w, w)), c0.y, c0.x));
            float3 o = other.SampleLevel(s0, float2(col_terms[tx].x, v), 0.0f).xyz;
            [unroll] for (uint q = 0u; q < 3u; q++)
                col[j][q] = fma_(sub_(o[q], col[j][q]), k, col[j][q]);
        }
    }

    // ---- luminance, bins, adds ----
    uint base = c * 33u;
    [unroll] for (uint j = 0u; j < 8u; j++) {
        float l = fma_(lmul(scale, col[j].y), LG, 0.0f);
        l = fma_(LR, lmul(scale, col[j].x), l);
        l = fma_(LB, lmul(scale, col[j].z), l);
        float t = lmul(inv, sub_(log2(add_(EPS, min_(max_(lim.x, l), lim.y))), log_lo));
        float t512 = fma_(t, 512.0f, 0.0f);
        float s31 = fma_(sat(max_(t, t)), 31.0f, 0.0f);
        float f = frac(s31);
        float g = sub_(1.0f, f);
        uint bin0 = min(uint(s31), 31u);
        uint bin1 = min(bin0 + 1u, 31u);
        uint add0 = (uint(lmul(t512, g)) << 16u) | (uint(fma_(g, 512.0f, 0.0f)) & 0xFFFFu);
        uint add1 = (uint(lmul(t512, f)) << 16u) | (uint(fma_(f, 512.0f, 0.0f)) & 0xFFFFu);
        if (row_in && xb + (j << 3u) < wide) {
            InterlockedAdd(hist[base + bin0], add0);
            InterlockedAdd(hist[base + bin1], add1);
        }
    }

    GroupMemoryBarrierWithGroupSync();

    // ---- the reduction: bin n over the classes in the console's thread order ----
    if (n < 32u) {
        float range = rcp_(inv);
        float sw = 0.0f, sl = 0.0f;
        [unroll] for (uint t = 0u; t < 64u; t++) {
            uint w = hist[t * 33u + n];
            float lo = float(w & 0xFFFFu);
            float hi = float(w >> 16u);
            sw = fma_(W512, lo, sw);
            sl = fma_(fma_(lmul(fma_(lo, W512, 0.0f), log_lo), inv, fma_(hi, W512, 0.0f)), range, sl);
        }
        RWTexture3D<float4> target = ResourceDescriptorHeap[min(entry(ta, 0x60u), NULL_SLOT)];
        target[uint3(gid.x, gid.y, n)] = float4(sl, sw, sl, sl);
    }
}

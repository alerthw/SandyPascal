// mvfg.hlsl - larp's own frame generation from the title's motion vectors and depth (crate::mvfg). Ported from the
// PS5 frame generator of the same title (ps5-mvfg fork, native/m3b3/mvfg.comp); the rules and their numbers were tuned
// there against real frames. One source, compiled once per pass with PASS defined.
//
// Convention: motion vectors in render pixels after the title's scale, pointing from frame B (the newer, t = 1) to
// frame A (the older, t = 0): A(p + m(p)) = B(p). Depth is kept as rz, 1 at the near plane and 0 at the far one
// (the title's own depth where it is inverted, else 1 - depth), so "farther" is "smaller" in every comparison.
//
// passes: 1 prep (B's motion dilated by nearest depth), 0 clear (keys and level 0, before each generated frame),
// 2 scatter keys (B's texels to time t, 2x2 footprint, the nearest wins), 3 scatter motion (the winners),
// 4 pyramid down (farthest valid child), 5 pyramid up (holes take the parent), 6 resolve at the picture's size
// (compiled a second time with BETWEEN defined: its other way, told there; and that way a second time with LETTERS:
// its rule for letters gives way to lights);
// 7 the title's interface put back over a frame generated from pictures without it (crate::mvfg::interface).

cbuffer Constants : register(b0)
{
    uint2 rsz;      // the size of B's motion and depth in use (render pixels)
    uint2 rszA;     // A's
    uint2 osz;      // the picture's size
    float2 vscale;  // B's motion vectors to render pixels
    float2 vscaleA; // A's
    float t;        // this generated frame's time, 0 (A) to 1 (B)
    uint level;     // passes 4 and 5: the finer level of the two
    uint flags;
    float nearp;    // the near and far plane distances
    float farp;
    uint pad0;
};

// flags
#define F_DEPTH_INVERTED 1u
#define F_HDR 2u       // the picture is linear scRGB (half float), not display-encoded
#define F_SHOW_B 4u    // no history (first frame, reset): the generated frame is B
#define F_NOGAP 8u
#define F_NOEDGE 16u
#define F_NOSHADE 32u
#define F_NOCORE 64u
#define F_NOBOTH 128u
#define F_MVFLIP 256u  // the title's vectors point the other way
#define F_NOFRINGE 0x80000000u

Texture2D<float4> frameA : register(t0);
Texture2D<float4> frameB : register(t1);
Texture2D<float4> depthB : register(t2);
Texture2D<float4> mvB : register(t3);
Texture2D<float4> depthA : register(t4);
Texture2D<float4> mvA : register(t5);
RWTexture2D<float4> dil : register(u0);
RWBuffer<uint> keys : register(u1);
RWTexture2D<float4> lvl[7] : register(u2);
RWTexture2D<float4> outImg : register(u9);
SamplerState linearClamp : register(s0);

float rz_of(float d) { return (flags & F_DEPTH_INVERTED) != 0u ? d : 1.0 - d; }
float meters(float rz)
{
    const float n = min(nearp, farp), f = max(nearp, farp);
    const float far_inf = n / max(rz, 1e-9);
    const float finite = n * f / (n + max(rz, 0.0) * (f - n));
    return rz <= 0.0 ? 1e5 : ((f > 1e6 || f <= n) ? far_inf : finite);
}
float2 mv_of(Texture2D<float4> tex, int2 q, float2 s)
{
    const float2 m = tex.Load(int3(q, 0)).xy * s;
    return (flags & F_MVFLIP) != 0u ? -m : m;
}
float rzB(int2 q) { return rz_of(depthB.Load(int3(clamp(q, int2(0, 0), int2(rsz) - 1), 0)).x); }
float rzA(int2 q) { return rz_of(depthA.Load(int3(clamp(q, int2(0, 0), int2(rszA) - 1), 0)).x); }
float2 mB(int2 q) { return mv_of(mvB, clamp(q, int2(0, 0), int2(rsz) - 1), vscale); }
float2 mA(int2 q) { return mv_of(mvA, clamp(q, int2(0, 0), int2(rszA) - 1), vscaleA); }

#if PASS == 1 // ---------------- prep: dilate B's motion by nearest depth ----------------
// The texels in the order the second rule reads them: the one itself, its eight neighbors, the eight 2 texels away.
static const int2 AROUND[17] = {
    int2(0, 0), int2(1, 0), int2(1, 1), int2(0, 1), int2(-1, 1), int2(-1, 0), int2(-1, -1), int2(0, -1), int2(1, -1),
    int2(2, 0), int2(2, 2), int2(0, 2), int2(-2, 2), int2(-2, 0), int2(-2, -2), int2(0, -2), int2(2, -2) };
// Which of them the first rule reads, row by row: of equally near ones the first in this order gives the motion.
static const uint ROWS[9] = { 6, 7, 8, 5, 0, 1, 4, 3, 2 };
[numthreads(8, 8, 1)] void main(uint3 id : SV_DispatchThreadID)
{
    const int2 o = int2(id.xy);
    if (o.x >= int(rsz.x) || o.y >= int(rsz.y))
        return;
    // The depths alone decide; motion is read only for the texels it is taken from.
    float ds[17];
    int i;
    [unroll] for (i = 0; i < 9; ++i)
        ds[i] = rzB(o + AROUND[i]);
    float bd = -1.0;
    uint nearest = 0u;
    [unroll] for (i = 0; i < 9; ++i)
    {
        const uint k = ROWS[i];
        if (ds[k] > bd)
        {
            bd = ds[k];
            nearest = k;
        }
    }
    float2 bm = bd > -1.0 ? mB(o + AROUND[nearest]) : float2(0.0, 0.0);
    // An object's edge texels carry a mix of its motion and the background's; they scattered half-way into the gap
    // beside it as a streak in the object's color. Where something clearly farther is within 2 texels, take, of the
    // texels about as near as the nearest, the one whose motion differs most from that farther thing's.
    if (bd > 0.0 && (flags & F_NOEDGE) == 0u)
    {
        [unroll] for (i = 9; i < 17; ++i)
            ds[i] = rzB(o + AROUND[i]);
        float fd = 1e30;
        uint farthest = 0u;
        [unroll] for (i = 1; i < 17; ++i)
        {
            if (max(ds[i], 0.0) < fd)
            {
                fd = max(ds[i], 0.0);
                farthest = uint(i);
            }
        }
        const float zn = meters(bd), zf = meters(fd);
        [branch] if (zf > zn * 1.2 + 0.1)
        {
            const float2 fm = mB(o + AROUND[farthest]);
            float best = -1.0;
            [unroll] for (i = 0; i < 17; ++i)
            {
                [branch] if (ds[i] > bd * 0.9)
                {
                    const float2 m = mB(o + AROUND[i]);
                    const float e = length(m - fm);
                    if (e > best)
                    {
                        best = e;
                        bm = m;
                    }
                }
            }
        }
    }
    dil[o] = float4(bm, max(bd, 0.0), 1.0);
}
#elif PASS == 0 // ---------------- clear: keys and level 0 ----------------
[numthreads(8, 8, 1)] void main(uint3 id : SV_DispatchThreadID)
{
    const int2 o = int2(id.xy);
    if (o.x >= int(rsz.x) || o.y >= int(rsz.y))
        return;
    keys[uint(o.y) * rsz.x + uint(o.x)] = 0u;
    lvl[0][o] = float4(0.0, 0.0, 0.0, 0.0);
}
#elif PASS == 2 || PASS == 3 // ---------------- scatter: B's texels to their place at time t ----------------
void splat(float2 pos, uint key, float4 v)
{
    const int2 f = int2(floor(pos));
    for (int j = 0; j < 4; ++j)
    {
        const int2 q = f + int2(j & 1, j >> 1);
        if (q.x < 0 || q.y < 0 || q.x >= int(rsz.x) || q.y >= int(rsz.y))
            continue;
        const uint i = uint(q.y) * rsz.x + uint(q.x);
#if PASS == 2
        uint was;
        InterlockedMax(keys[i], key, was);
#else
        if (keys[i] == key)
            lvl[0][q] = v;
#endif
    }
}
[numthreads(8, 8, 1)] void main(uint3 id : SV_DispatchThreadID)
{
    const int2 o = int2(id.xy);
    if (o.x >= int(rsz.x) || o.y >= int(rsz.y))
        return;
    const float4 v = dil[o];
    if (v.w < 0.5)
        return;
    // The nearest texel wins a place, but depth is B's, and the road just behind a car has come nearer since the time
    // being generated: depths within 20 % tie (log steps), and of those the slower texel wins - what stands still on
    // screen is what was in front.
    uint key = 1u; // the sky (depth 0) still counts
    if (v.z > 0.0)
    {
        const int q = max(int(floor((log2(v.z) + 40.0) * 3.8018)), 0); // 1 / log2(1.2)
        key = ((uint(q) << 8) | uint(255 - min(int(length(v.xy)), 255))) + 1u;
    }
    splat(float2(o) + (1.0 - t) * v.xy, key, float4(v.xy, v.z, 1.0));
}
#elif PASS == 4 // ---------------- pyramid down: each cell = its farthest valid child ----------------
[numthreads(8, 8, 1)] void main(uint3 id : SV_DispatchThreadID)
{
    uint sw, sh, dw, dh;
    lvl[level].GetDimensions(sw, sh);
    lvl[level + 1].GetDimensions(dw, dh);
    const int2 o = int2(id.xy);
    if (o.x >= int(dw) || o.y >= int(dh))
        return;
    float4 best = float4(0.0, 0.0, 0.0, 0.0);
    float bd = 1e30;
    for (int j = 0; j < 4; ++j)
    {
        const int2 q = o * 2 + int2(j & 1, j >> 1);
        if (q.x >= int(sw) || q.y >= int(sh))
            continue;
        const float4 v = lvl[level][q];
        if (v.w > 0.5 && v.z < bd)
        {
            bd = v.z;
            best = v;
        }
    }
    lvl[level + 1][o] = best;
}
#elif PASS == 5 // ---------------- pyramid up: a hole takes its parent ----------------
[numthreads(8, 8, 1)] void main(uint3 id : SV_DispatchThreadID)
{
    uint fw, fh, pw, ph;
    lvl[level].GetDimensions(fw, fh);
    lvl[level + 1].GetDimensions(pw, ph);
    const int2 o = int2(id.xy);
    if (o.x >= int(fw) || o.y >= int(fh))
        return;
    if (lvl[level][o].w > 0.5)
        return;
    const float4 p = lvl[level + 1][min(o / 2, int2(pw, ph) - 1)];
    if (p.w > 0.5)
        lvl[level][o] = float4(p.xyz, 1.0);
}
#elif PASS == 6 // ---------------- resolve: the generated frame at time t ----------------
// Colors are worked on in "8-bit units", 0..255 of a display encoding (as stored for the title's 8-bit pictures, PQ
// for a linear HDR one), so every threshold means what it meant on the PS5.
//
// With PLAIN defined this is the program of the usual case alone, an 8-bit picture with every rule on: the same picture
// in half the time. The compiler works out both sides of a choice like "HDR or not", so the general program also
// encodes every color it reads as PQ, and throws that away.
#ifdef BETWEEN
#define PLAIN
#endif
#ifdef PLAIN
#define RULE(off) true
#define ALL_AT_ONCE [unroll]
#else
#define RULE(off) ((flags & (off)) == 0u)
#define ALL_AT_ONCE
#endif
float3 pq_encode(float3 lin)
{
    const float3 y = pow(max(lin * (80.0 / 10000.0), 0.0), 0.1593017578);
    return pow((0.8359375 + 18.8515625 * y) / (1.0 + 18.6875 * y), 78.84375);
}
float3 pq_decode(float3 e)
{
    const float3 p = pow(max(e, 0.0), 1.0 / 78.84375);
    return pow(max(p - 0.8359375, 0.0) / (18.8515625 - 18.6875 * p), 1.0 / 0.1593017578) * (10000.0 / 80.0);
}
// APART: how far two stored colors are apart, in those units.
#ifdef PLAIN
float4 enc(float4 c) { return c * 255.0; }
// (the difference first, as the driver has it in the general program: one of exactly 24 levels is on the other side of
// a threshold below when each color is scaled before)
#define APART(a, b) (abs(a.rgb - b.rgb) * 255.0)
#else
float4 enc(float4 c) { return (flags & F_HDR) != 0u ? float4(pq_encode(c.rgb) * 255.0, c.a) : c * 255.0; }
#define APART(a, b) abs(enc(a).rgb - enc(b).rgb)
#endif
float4 stored(Texture2D<float4> s, int2 q) { return s.Load(int3(clamp(q, int2(0, 0), int2(osz) - 1), 0)); }
float4 between(Texture2D<float4> s, float2 q) { return s.SampleLevel(linearClamp, q / float2(osz), 0.0); }
float4 fetch(Texture2D<float4> s, int2 q) { return enc(stored(s, q)); }
float3 lp5(Texture2D<float4> s, float2 q)
{
    const int2 c = int2(q);
    float3 a = float3(0.0, 0.0, 0.0);
    ALL_AT_ONCE for (int k = 0; k < 5; ++k)
    {
        const int2 off = k == 0 ? int2(0, 0) : int2((k & 1) != 0 ? 8 : -8, k > 2 ? 8 : -8);
        a += fetch(s, c + off).rgb;
    }
    return a / 5.0;
}
float4 out_of(float3 c, float a)
{
#ifndef PLAIN
    if ((flags & F_HDR) != 0u)
        return float4(pq_decode(c / 255.0), a);
#endif
    return float4(saturate(c / 255.0), a / 255.0);
}
// is a texel next to this one clearly nearer than zP? (a background sample taken right beside something nearer
// carries its color: soft edges)
bool near_edge(bool inA_, int2 q, float zP)
{
#ifdef PLAIN
    // All four at once: one read after the other, each waited for, takes longer than the reads that are saved.
    static const int2 BESIDE[4] = { int2(1, 0), int2(-1, 0), int2(0, 1), int2(0, -1) };
    float4 z;
    int i;
    [unroll] for (i = 0; i < 4; ++i)
        z[i] = inA_ ? rzA(q + BESIDE[i]) : rzB(q + BESIDE[i]);
    bool nearer = false;
    [unroll] for (i = 0; i < 4; ++i)
        nearer = nearer || meters(z[i]) < zP * 0.8 - 0.1;
    return nearer;
#else
    for (int k = 0; k < 4; ++k)
    {
        const int2 n = q + (k == 0 ? int2(1, 0) : k == 1 ? int2(-1, 0) : k == 2 ? int2(0, 1) : int2(0, -1));
        if (meters(inA_ ? rzA(n) : rzB(n)) < zP * 0.8 - 0.1)
            return true;
    }
    return false;
#endif
}
#ifdef BETWEEN // ---------------- the other way to fill the generated frame (the live switch "between") ----------------
// Every second picture on the screen is a generated one: what it lacks of its neighbors' detail and light goes and comes
// back many times a second. Against drawn pictures whose right middle is known, and real ones moved by known amounts,
// the first way lost up to three tenths of the finest detail wherever a movement ends between two texels (the bilinear
// filter, in both pictures), with it up to three hundredths of the light, and left ragged outlines around leaves. Here:
// - both pictures are read through a sharper filter, held within the four nearest texels, so it draws no halos;
// - where the two disagree though both should show the place, B's own motion is tried beside the one spread from the
//   nearest thing around, and taken if the two agree better by it;
// - of two things that move alike neither has uncovered the other, whatever their depths;
// - light is added up as light, and where the two differ the sum gets back the contrast each of them has;
// - the rules for what stands still on the screen ask for more than equal brightness: leaves have that by chance.
// Taking one of two pictures that disagree, in place of their mean, was measured too: the newer is the right one half
// the time, and it flickers more.
static const float SHARP = 0.6; // the cubic's: 0.5 is Catmull-Rom's; this came nearest to the real pictures moved

// Both pictures where a movement takes them, each through a cubic of 4 x 4 texels in five bilinear reads (its corners,
// next to nothing, left out), and what the reads tell of the surroundings: the sums, squares and products of their
// green. (Sums, not the reads: values kept are what costs here.)
struct Pair
{
    float3 a, b;
    float sa, sb, saa, sbb, sab;
};
void cubic_at(float2 q, out float2 lo, out float2 mid, out float2 hi, out float2 w_lo, out float2 w_mid, out float2 w_hi)
{
    const float2 px = 1.0 / float2(osz), base = floor(q - 0.5) + 0.5, f = q - base, g = SHARP * f * (1.0 - f);
    w_lo = -g * (1.0 - f);
    w_mid = 1.0 + g; // the two middle texels of a row or column, in one read
    w_hi = -g * f;
    lo = (base - 1.0) * px;
    mid = (base + f * (SHARP + f * (3.0 - 2.0 * SHARP - (2.0 - SHARP) * f)) / w_mid) * px;
    hi = (base + 2.0) * px;
}
void add(inout Pair r, float2 at_a, float w_a, float2 at_b, float w_b)
{
    const float3 x = frameA.SampleLevel(linearClamp, at_a, 0.0).rgb, y = frameB.SampleLevel(linearClamp, at_b, 0.0).rgb;
    r.a += x * w_a;
    r.b += y * w_b;
    r.sa += x.g;
    r.sb += y.g;
    r.saa += x.g * x.g;
    r.sbb += y.g * y.g;
    r.sab += x.g * y.g;
}
Pair take(float2 q_a, float2 q_b)
{
    float2 la, ma, ha, a0, a1, a2, lb, mb, hb, b0, b1, b2;
    cubic_at(q_a, la, ma, ha, a0, a1, a2);
    cubic_at(q_b, lb, mb, hb, b0, b1, b2);
    Pair r = (Pair)0;
    add(r, float2(ma.x, la.y), a1.x * a0.y, float2(mb.x, lb.y), b1.x * b0.y);
    add(r, float2(la.x, ma.y), a0.x * a1.y, float2(lb.x, mb.y), b0.x * b1.y);
    add(r, ma, a1.x * a1.y, mb, b1.x * b1.y);
    add(r, float2(ha.x, ma.y), a2.x * a1.y, float2(hb.x, mb.y), b2.x * b1.y);
    add(r, float2(ma.x, ha.y), a1.x * a2.y, float2(mb.x, hb.y), b1.x * b2.y);
    r.a /= 1.0 - (a1.x - 1.0) * (a1.y - 1.0); // the corners' share
    r.b /= 1.0 - (b1.x - 1.0) * (b1.y - 1.0);
    return r;
}
void nearest4(Texture2D<float4> s, float2 q, out float3 lo, out float3 hi)
{
    const float2 at = floor(q + 0.5) / float2(osz);
    const float4 r = s.GatherRed(linearClamp, at), g = s.GatherGreen(linearClamp, at), b = s.GatherBlue(linearClamp, at);
    lo = float3(min(min(r.x, r.y), min(r.z, r.w)), min(min(g.x, g.y), min(g.z, g.w)), min(min(b.x, b.y), min(b.z, b.w)));
    hi = float3(max(max(r.x, r.y), max(r.z, r.w)), max(max(g.x, g.y), max(g.z, g.w)), max(max(b.x, b.y), max(b.z, b.w)));
}
// meters() the other way round: the stored depth of a distance (of none: more than any)
float depth_of(float z)
{
    const float n = min(nearp, farp), f = max(nearp, farp);
    return z <= 0.0 ? 1e30 : ((f > 1e6 || f <= n) ? n / z : max((n * f / z - n) / (f - n), 0.0));
}
#endif
[numthreads(8, 8, 1)] void main(uint3 id : SV_DispatchThreadID)
{
    const int2 p = int2(id.xy);
    if (p.x >= int(osz.x) || p.y >= int(osz.y))
        return;
    if ((flags & F_SHOW_B) != 0u)
    {
        outImg[p] = frameB.Load(int3(p, 0));
        return;
    }
    const float2 sc = float2(osz) / float2(rsz);
    const float2 scA = float2(osz) / float2(rszA);
    const int2 r = clamp(int2(float2(p) / sc), int2(0, 0), int2(rsz) - 1);
    float4 v = lvl[0][r];
    // no motion found at any pyramid level (a band wider than the coarsest cell where the scene enters the frame while
    // turning): B's own motion here
    if (v.w < 0.5)
        v = float4(mB(r), rzB(r), 1.0);
    const bool hole = keys[uint(r.y) * rsz.x + uint(r.x)] == 0u;
    // A gap because B's part has left the frame, not because something covers it (at speed: a line and a box along the
    // bottom and right): B's own motion continued past the frame edge, followed back to the last place inside the frame.
    bool offB = false;
    if (hole && RULE(F_NOCORE))
    {
        float2 M = v.xy;
        const float2 pr = (float2(p) + 0.5) / sc, rlim = float2(rsz);
        for (int it = 0; it < 4 && !offB; ++it)
        {
            const float2 d = (1.0 - t) * M;
            float2 q = pr - d;
            const bool out_ = !(all(q >= float2(0.0, 0.0)) && all(q < rlim));
            if (out_)
            {
                float s = 1.0;
                if (q.x < 0.5)
                    s = min(s, (pr.x - 0.5) / max(d.x, 1e-3));
                if (q.x > rlim.x - 0.5)
                    s = min(s, (pr.x - (rlim.x - 0.5)) / min(d.x, -1e-3));
                if (q.y < 0.5)
                    s = min(s, (pr.y - 0.5) / max(d.y, 1e-3));
                if (q.y > rlim.y - 0.5)
                    s = min(s, (pr.y - (rlim.y - 0.5)) / min(d.y, -1e-3));
                q = pr - max(s, 0.0) * d;
            }
            const int2 iq = clamp(int2(q), int2(0, 0), int2(rsz) - 1);
            const float2 n = mB(iq);
            if (out_ && length(n - M) < 0.25 * length(M) + 2.0)
            {
                offB = true;
                v.xyz = float3(n, rzB(iq));
            }
            M = n;
        }
    }
    // A gap (nothing of B lands here: it was hidden in B, so it is background). The pyramid's fill often hands it the
    // motion of the object that left, a block-shaped ghost beside the character on camera turns. Candidates: that fill,
    // then A's own motion followed to this place; a candidate is valid when A, where it lands, moves the way it
    // assumes; of the valid ones the farthest wins.
    if (hole && !offB && RULE(F_NOGAP))
    {
        float2 cm = v.xy;
        float3 best = v.xyz, near_ = v.xyz;
        float best_z = -1.0, near_r = 1e30;
        for (int it = 0; it < 5; ++it)
        {
            const float2 q = ((float2(p) + 0.5) / sc + t * cm) * (sc / scA);
            const bool in_ = all(q >= float2(0.0, 0.0)) && all(q < float2(rszA));
            const int2 iq = clamp(int2(q), int2(0, 0), int2(rszA) - 1);
            const float2 am = mA(iq);
            const float ad = rzA(iq);
            const float rr = length(am - cm);
            if (in_ && rr < near_r)
            {
                near_r = rr;
                near_ = float3(cm, ad);
            }
            if (in_ && rr < max(2.0, 0.25 * length(cm)) && meters(ad) > best_z)
            {
                best_z = meters(ad);
                best = float3(cm, ad);
            }
            cm = am;
        }
        v.xyz = best_z >= 0.0 ? best : near_;
    }
#ifdef BETWEEN
    const float2 c = float2(p) + 0.5;
    float2 m = v.xy * sc;
    float2 qA = c + t * m;
    float2 qB = c - (1.0 - t) * m;
    Pair two = take(qA, qB);
    // The motion here may be that of something nearer beside it (prep spreads it a texel, the scatter another). Not in a
    // gap: there B does not show the place, and the two have to disagree.
    const float off = two.saa + two.sbb - 2.0 * two.sab; // the five squared differences between them
    [branch] if (!hole && off > 5.0 * (16.0 / 255.0) * (16.0 / 255.0))
    {
        const float2 own = mB(int2(qB / sc)), m2 = own * sc, a2 = c + t * m2, b2 = c - (1.0 - t) * m2;
        [branch] if (dot(own - v.xy, own - v.xy) > 0.25 && all(min(a2, b2) >= 0.0) && all(max(a2, b2) < float2(osz)))
        {
            // (Three plain reads of each, and the two beside the place sharpen it: as good as take(), and wherever
            // there are leaves some pixel of every group comes here, so all of them pay for it.)
            const float2 px = 1.0 / float2(osz), beside = float2(1.25, 0.5) * px, pa = a2 * px, pb = b2 * px;
            const float3 x = frameA.SampleLevel(linearClamp, pa, 0.0).rgb;
            const float3 y = frameB.SampleLevel(linearClamp, pb, 0.0).rgb;
            const float2 xs = float2(frameA.SampleLevel(linearClamp, pa + beside, 0.0).g,
                                     frameA.SampleLevel(linearClamp, pa - beside, 0.0).g);
            const float2 ys = float2(frameB.SampleLevel(linearClamp, pb + beside, 0.0).g,
                                     frameB.SampleLevel(linearClamp, pb - beside, 0.0).g);
            const float3 e = float3(x.g - y.g, xs - ys);
            if (dot(e, e) / 3.0 < off / 5.0 * (0.75 * 0.75))
            {
                two.a = x * (1.3 - 0.15 * (xs.x + xs.y) / max(x.g, 0.01));
                two.b = y * (1.3 - 0.15 * (ys.x + ys.y) / max(y.g, 0.01));
                m = m2;
                qA = a2;
                qB = b2;
                v.xyz = float3(own, rzB(int2(b2 / sc)));
            }
        }
    }
    float3 loA, hiA, loB, hiB;
    nearest4(frameA, qA, loA, hiA);
    nearest4(frameB, qB, loB, hiB);
    const float4 sA = float4(clamp(two.a, loA, hiA), 1.0), cA = enc(sA);
    const float4 sB = float4(clamp(two.b, loB, hiB), 1.0), cB = enc(sB);
#else
    const float2 m = v.xy * sc;
    const float2 c = float2(p) + 0.5;
    const float2 qA = c + t * m;
    const float2 qB = c - (1.0 - t) * m;
    const float4 sA = between(frameA, qA), cA = enc(sA);
    const float4 sB = between(frameB, qB), cB = enc(sB);
#endif
    const float2 lim = float2(osz);
    const bool inA = all(qA >= float2(0.0, 0.0)) && all(qA < lim);
    const bool inB = all(qB >= float2(0.0, 0.0)) && all(qB < lim);
    bool visA = inA;
    float softA = 1.0; // A's share, lowered step by step as A's own motion disagrees (a hard switch showed as outlines)
    float2 mA_land = float2(1e4, 1e4); // A's own motion where the A sample lands (unknown: huge)
    const bool visB0 = !hole && inB;
#ifdef BETWEEN
    float alike = 1.0;
#endif
    if (visA)
    {
        // is the point hidden in A by something nearer, or did A show something much farther there?
        const int2 ra = clamp(int2(qA / scA), int2(0, 0), int2(rszA) - 1);
        mA_land = mA(ra);
        const float zA = meters(rzA(ra)), zP = meters(v.z);
        // the far limit grows with the motion: a road rushing at the camera is 2-3 m farther in A than in B
        const float far_k = RULE(F_NOCORE) ? length(m) / 150.0 : 0.0;
        visA = zA > zP * 0.97 - 0.05 && zA < zP * (1.3 + far_k) + 1.0;
#ifdef BETWEEN
        // Another depth there, but the same motion: a leaf the jitter met in one picture and missed in the other, or a
        // movement the vectors leave out. B alone was a guess, right half the time.
        if (!visA && visB0)
        {
            alike = saturate(3.0 - 2.0 * length(mA_land - v.xy)); // all of it to 1 pixel, none from 1.5
            visA = alike > 0.0;
        }
#endif
        // a car's bumper and the road under it are almost equally far: compare A's own motion there too
        if (visA && visB0)
        {
            const float lim_m = max(4.0, 0.6 * length(v.xy));
            softA = 1.0 - saturate((length(mA_land - v.xy) - lim_m) / (0.5 * lim_m));
        }
    }
    const float dA0 = rzA(int2(float2(p) / scA));
    bool visB = visB0;
    // the character's outline as a hairline in the sky on both sides on camera turns: one sample lands right beside
    // the character in its frame and carries the soft edge; the other frame has a clean sample: use that one alone
    if (visA && visB && RULE(F_NOFRINGE))
    {
#ifdef BETWEEN // (the same, asked of the depths as they are stored)
        const float over = depth_of(meters(v.z) * 0.8 - 0.1);
        const int2 iA = int2(qA / scA), iB = int2(qB / sc);
        const int2 dx = int2(1, 0), dy = int2(0, 1);
        const bool eA = max(max(rzA(iA + dx), rzA(iA - dx)), max(rzA(iA + dy), rzA(iA - dy))) > over;
        const bool eB = max(max(rzB(iB + dx), rzB(iB - dx)), max(rzB(iB + dy), rzB(iB - dy))) > over;
#else
        const float zE = meters(v.z);
        const bool eA = near_edge(true, int2(qA / scA), zE);
        const bool eB = near_edge(false, int2(qB / sc), zE);
#endif
        if (eA && !eB)
            visA = false;
        else if (eB && !eA)
            visB = false;
    }
    // near the edge of the frame a sample fades out, so the line where one frame stops having the scene does not show
    const float few = RULE(F_NOCORE) ? 200.0 : 48.0;
    const float toA = min(min(qA.x, lim.x - qA.x), min(qA.y, lim.y - qA.y)), fA = saturate(toA / few);
    const float toB = min(min(qB.x, lim.x - qB.x), min(qB.y, lim.y - qB.y)), fB = saturate(toB / few);
#ifdef BETWEEN
    const float shA = visA ? (1.0 - t) * softA * alike * max(fA, 0.02) : 0.0;
#else
    const float shA = visA ? (1.0 - t) * softA * max(fA, 0.02) : 0.0;
#endif
    const float shB = visB ? t * max(fB, 0.02) : 0.0;
    // neither usable: if only one of the two samples is inside the frame, take that one
    const float wNone = inA != inB ? (inA ? 1.0 : 0.0) : 1.0 - t;
    const float wA = (shA + shB) > 0.0 ? shA / (shA + shB) : wNone;
#ifdef BETWEEN
    float4 o;
    {
        const float wB = 1.0 - wA;
        // the squares stand for the light (a display's curve is about 2.2)
        const float3 mix_ = cA.rgb * wA + cB.rgb * wB, light = sqrt(cA.rgb * cA.rgb * wA + cB.rgb * cB.rgb * wB);
        // The mean of two different patterns has less contrast than either. How much is lost is told by the spread of
        // the reads around the place in A, in B and in their mean; only as far as the two samples themselves differ,
        // because the reads lie differently in A and in B and disagree a little even about the same thing. (One factor
        // for the three colors: contrast among leaves is light and shade.)
        const float sA2 = two.saa - two.sa * two.sa * 0.2, sB2 = two.sbb - two.sb * two.sb * 0.2;
        const float sAB = two.sab - two.sa * two.sb * 0.2;
        const float lost = sqrt((sA2 * wA + sB2 * wB + 2e-5)
                                / (sA2 * wA * wA + sB2 * wB * wB + 2.0 * sAB * wA * wB + 2e-5));
        const float d = (cA.g - cB.g) / 255.0;
        const float more = (clamp(lost, 1.0, 1.4142) - 1.0) * saturate(20.0 * d * d / (sA2 + sB2 + 2e-5));
        const float from_mean = (mix_.g - (two.sa + two.sb) * 25.5) / max(mix_.g, 8.0);
        o = float4(clamp(light * (1.0 + more * from_mean), min(loA, loB) * 255.0, max(hiA, hiB) * 255.0), 255.0);
    }
#else
    float4 o = cA * wA + cB * (1.0 - wA);
#endif
    const float4 sa0 = stored(frameA, p), a0 = enc(sa0), sb0 = stored(frameB, p), b0 = enc(sb0);
    const float3 dd = APART(sa0, sb0);
    const float du = max(dd.r, max(dd.g, dd.b));
    // Shading that stays in place on screen while the ground under it moves (the car's shadow, its contact strip): the
    // title's motion is the ground's, so the warp carries lit road into the shadow and the dark strip down the road.
    // Where only one frame gives the sample, or the two disagree, and the same place is about equally bright in both
    // real frames, take that place itself.
    if (RULE(F_NOSHADE))
    {
        bool want = false;
        float kdis = 1.0;
        if (visA && visB && wA > 0.05 && wA < 0.95 && RULE(F_NOCORE | F_NOBOTH))
        {
            const float3 dw3 = APART(sA, sB);
            kdis = saturate((max(dw3.r, max(dw3.g, dw3.b)) - 10.0) / 10.0);
#ifdef PLAIN
            if (min(toA, toB) < few) // (the compiler takes "min(fA, fB) < 1.0" for always true in this program)
#else
            if (min(fA, fB) < 1.0)
#endif
                kdis = max(kdis, saturate((abs(wA - 0.5) * 2.0 - 0.1) / 0.8));
            want = kdis > 0.0;
        }
        else if (wA <= 0.05 && !hole && inA && inB)
#ifdef BETWEEN // (what covers the place in A has to stand on the screen while this moves: the car does, no leaf)
            want = length(mA_land) * sc.x < 16.0 && (length(m) < 1.5 || length(mA_land - v.xy) > 0.6 * length(v.xy));
#else
            want = length(mA_land) * sc.x < 16.0;
#endif
        else if (wA >= 0.95 && hole && inA)
        {
            want = !inB;
            if (inB)
            {
                const float2 mBq = mB(int2(qB / sc));
                want = length(mBq - v.xy) < 0.35 * length(v.xy) + 2.0;
                // B moves faster there than the guess: followed with B's own motion, this place is past the frame edge
                if (!want && RULE(F_NOCORE))
                {
                    const float2 u = c - (1.0 - t) * mBq * sc;
                    want = !(all(u >= float2(0.0, 0.0)) && all(u < lim));
                }
            }
        }
        if (want)
        {
#ifdef BETWEEN
            // Not only equally bright on the whole: texel by texel, too, the place has to agree better than the moved
            // one does. (Else leaves in a slow turn were drawn twice, a tenth of them.)
            float3 A0 = a0.rgb, B0 = b0.rgb;
            float each = du;
            [unroll] for (int j = 0; j < 4; ++j)
            {
                const int2 at = p + int2((j & 1) != 0 ? 8 : -8, (j & 2) != 0 ? 8 : -8);
                const float3 x = fetch(frameA, at).rgb, y = fetch(frameB, at).rgb, e = abs(x - y);
                A0 += x;
                B0 += y;
                each += max(e.r, max(e.g, e.b));
            }
            A0 /= 5.0;
            B0 /= 5.0;
            const float3 d0 = abs(A0 - B0), dm = abs(cA.rgb - cB.rgb);
            float kst = kdis * (1.0 - saturate((max(d0.r, max(d0.g, d0.b)) - 6.0) / 6.0));
            if (visA && visB)
                kst *= saturate(2.0 - 2.0 * (each / 5.0) / max(max(dm.r, max(dm.g, dm.b)), 10.0));
#else
            const float3 A0 = lp5(frameA, float2(p)), B0 = lp5(frameB, float2(p));
            const float3 d0 = abs(A0 - B0);
            const float kst = kdis * (1.0 - saturate((max(d0.r, max(d0.g, d0.b)) - 6.0) / 6.0));
#endif
            if (kst > 0.0 && RULE(F_NOCORE))
                o.rgb = lerp(o.rgb, a0.rgb * (1.0 - t) + b0.rgb * t, kst);
            else if (kst > 0.0)
            {
                const float3 Aw = lp5(frameA, qA), Bw = lp5(frameB, qB);
                o.rgb = clamp(o.rgb + kst * ((A0 * (1.0 - t) + B0 * t) - (Aw * wA + Bw * (1.0 - wA))), 0.0, 255.0);
            }
        }
    }
    // B's part is past the frame edge and A, where the sample lands, shows something that stands still on screen (the
    // car): neither frame has this place, so the same place in both
    if (offB && inA && length(mA_land) * sc.x < 24.0 && length(mA_land - v.xy) > 0.6 * length(v.xy))
        o = a0 * (1.0 - t) + b0 * t;
    // a thin near thing (a pole, a wire) passing between its places in A and B: both frames show the far background
    const float zA0 = meters(dA0), zB0 = meters(rzB(r)), z0 = min(zA0, zB0);
    const bool thin = visA && visB && z0 > 15.0 && meters(v.z) < z0 * 0.9;
    // text that is not in the title's interface plane (subtitles): the place and at least three of its four neighbors
    // 2 px away unchanged between A and B
    bool text_here = false;
#ifdef LETTERS // (where the motion brings what the place shows, there is nothing to ask: most of an even ground)
    const float3 other = abs(o.rgb - (a0.rgb + b0.rgb) * 0.5);
    [branch] if (du < 2.5 && max(other.r, max(other.g, other.b)) >= 2.5 && length(m) > 2.0 && !thin)
#else
    if (du < 2.5 && length(m) > 2.0 && !thin)
#endif
    {
        int ns = 0;
#ifdef BETWEEN
        bool passed = false;
#endif
        for (int k = 0; k < 4; ++k)
        {
            const int2 n = p + (k == 0 ? int2(2, 0) : k == 1 ? int2(-2, 0) : k == 2 ? int2(0, 2) : int2(0, -2));
            const float3 dn = APART(stored(frameA, n), stored(frameB, n));
            ns += max(dn.r, max(dn.g, dn.b)) < 2.5 ? 1 : 0;
#ifdef BETWEEN
            // A lamp or a bright line that moves over an even ground leaves such places too, between where it was and
            // where it is, and was torn there. But beside those one of the two pictures shows what the place itself
            // does; beside a letter neither does.
            const float3 la = abs(fetch(frameA, n).rgb - a0.rgb), lb = abs(fetch(frameB, n).rgb - a0.rgb);
            if (max(dn.r, max(dn.g, dn.b)) >= 2.5 && min(max(la.r, max(la.g, la.b)), max(lb.r, max(lb.g, lb.b))) < 8.0)
                passed = true;
#endif
        }
        text_here = ns >= 3;
#ifdef BETWEEN // a thin letter has two such neighbors, along its stroke; then three of the four right beside the place
        text_here = text_here && !passed;
        [branch] if (ns == 2 && !passed)
        {
            int beside = 0;
            [unroll] for (int j = 0; j < 4; ++j)
            {
                const int2 n = p + (j == 0 ? int2(1, 0) : j == 1 ? int2(-1, 0) : j == 2 ? int2(0, 1) : int2(0, -1));
                const float3 dn = abs(fetch(frameA, n).rgb - fetch(frameB, n).rgb);
                beside += max(dn.r, max(dn.g, dn.b)) < 2.5 ? 1 : 0;
            }
            text_here = beside >= 3;
        }
#endif
#ifdef LETTERS // ---- the live switch "letters" ----
        // Between the two places of a light that moves over an even dark ground both pictures show that ground, just as
        // if a letter stood there: a light narrower than its way was missing from every second picture. But what stands
        // on the screen does not move with the scene. So the place is looked for where B's own motion there takes it,
        // in both pictures. Found: this is the scene, and what the motion brings is right, if both pictures bring the
        // same and it is no letter itself. A letter, a bar, a mask is not found there and stays, as before.
        [branch] if (text_here)
        {
            const float2 own = mB(r) * sc;
            const bool canA = all(c + own >= 2.0) && all(c + own < lim - 2.0);
            const bool canB = all(c - own >= 2.0) && all(c - own < lim - 2.0);
            const float3 apart = abs(cA.rgb - cB.rgb);
            const float3 hereA = abs(enc(between(frameA, c + own)).rgb - b0.rgb);
            const float3 hereB = abs(enc(between(frameB, c - own)).rgb - a0.rgb);
            // (as far away in A as in B: else something else was here in A, a car behind a letter, and that the street
            // it uncovered is at rest says nothing about the letter)
            bool scene = (canA || canB) && max(zA0, zB0) < z0 * 1.25 && max(apart.r, max(apart.g, apart.b)) < 24.0
                         && (!canA || max(hereA.r, max(hereA.g, hereA.b)) < 6.0)
                         && (!canB || max(hereB.r, max(hereB.g, hereB.b)) < 6.0);
            [branch] if (scene)
            {
                // The strokes of a word, the ticks of a scale, two lines of a text are found again one step away, too,
                // where the step is as long as they lie apart. But a light has left the place it is taken from when the
                // other picture is made, and a letter has not: at both places the pictures have to differ, by a good part
                // of what tells the light from the ground here. (The places anew from m: qA and qB kept until here cost
                // 0.05 ms a picture.)
                const float2 fromA = c + t * m, fromB = c - (1.0 - t) * m;
                const float3 leftA = abs(enc(between(frameA, fromA)).rgb - enc(between(frameB, fromA)).rgb);
                const float3 leftB = abs(enc(between(frameB, fromB)).rgb - enc(between(frameA, fromB)).rgb);
                const float left = min(max(leftA.r, max(leftA.g, leftA.b)), max(leftB.r, max(leftB.g, leftB.b)));
                scene = left > 0.3 * max(other.r, max(other.g, other.b));
            }
            text_here = !scene;
        }
#endif
    }
    if (text_here)
        o = (a0 + b0) * 0.5;
    // overlays the vectors do not describe: both warped samples valid but clearly disagreeing while the same place
    // barely changed -> the same place
    else if (visA && visB && !thin)
    {
        const float3 dwv = APART(sA, sB);
        const float dw = max(dwv.r, max(dwv.g, dwv.b));
#ifdef BETWEEN
        // (and barely means not at all, or its four neighbors 2 px away have barely changed either: in leaves and waves
        // a single texel does that by chance)
        [branch] if (du < 0.25 * dw && du < 24.0 && dw > 48.0)
        {
            float most = 0.0;
            [branch] if (du >= 2.5)
            {
                [unroll] for (int k = 0; k < 4; ++k)
                {
                    const int2 n = p + (k == 0 ? int2(2, 0) : k == 1 ? int2(-2, 0) : k == 2 ? int2(0, 2) : int2(0, -2));
                    const float3 dn = abs(fetch(frameA, n).rgb - fetch(frameB, n).rgb);
                    most = max(most, max(dn.r, max(dn.g, dn.b)));
                }
            }
            if (most < 24.0)
                o = a0 * (1.0 - t) + b0 * t;
        }
#else
        if (du < 0.25 * dw && du < 24.0 && dw > 48.0)
            o = a0 * (1.0 - t) + b0 * t;
#endif
    }
    outImg[p] = out_of(o.rgb, b0.a);
}
#elif PASS == 7 // ---------------- interface: the title's interface over a generated frame ----------------
// (crate::mvfg::interface) frameA the title's picture, frameB the same without its interface (crate::hudless): the
// generated frame was made from pictures without it, so where the two differ the interface is put back from the
// picture, unmoved, in proportion to the difference (its edges and translucent parts partly).
[numthreads(8, 8, 1)] void main(uint3 id : SV_DispatchThreadID)
{
    const int2 p = int2(id.xy);
    if (p.x >= int(osz.x) || p.y >= int(osz.y))
        return;
    const float4 shown = frameA.Load(int3(p, 0));
    const float3 bare = frameB.Load(int3(p, 0)).rgb;
    const float3 d = abs(shown.rgb - bare);
    float w = max(d.r, max(d.g, d.b));
    if ((flags & F_HDR) != 0u)
        w /= max(1.0, max(max(shown.r, max(shown.g, shown.b)), max(bare.r, max(bare.g, bare.b))));
    w = saturate(w * 64.0);
    if (w > 0.0)
        outImg[p] = lerp(outImg[p], shown, w);
}
#endif

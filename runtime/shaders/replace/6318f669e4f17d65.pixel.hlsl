// From Tequila (nerofrizzy, recompdev; d2f9bf1), GPL-3.0-or-later.
// PS_CompositeNMB_97148495_Wrapped, paired with 7affbd5bbaa830f3.
// The promoted tables are enumerated in .cbvs/.srvs/.tsrvs. Dword 10 can
// be occupied by the host, so the three raw-view shifts live in dword 11.
// All the console readfirstlane sources are uniform (constant coordinates
// in the meter texture or element zero of the exposure buffer).
cbuffer UserData : register(b0, space0) { uint4 ud[3]; };
cbuffer Composite : register(b128, space1) { float4 c[85]; };
cbuffer Display : register(b129, space1) { float4 display[4]; };
cbuffer Camera : register(b130, space1) { float4 camera[5]; };

ByteAddressBuffer grades   : register(t128, space1);
ByteAddressBuffer frame    : register(t129, space1);
ByteAddressBuffer scale    : register(t130, space1);

Texture2DArray<float4> noise     : register(t0, space2);
Texture2D<float4> meter         : register(t1, space2);
Texture1D<float4> curve         : register(t2, space2);
Texture1D<float4> compensation  : register(t3, space2);
Buffer<float4> exposureWeights  : register(t4, space2);
Buffer<float4> film             : register(t5, space2);
Texture1D<float4> vignette      : register(t6, space2);
Texture3D<float4> gradeB        : register(t7, space2);
Texture2D<float4> blurred       : register(t8, space2);
Texture2D<float4> layer         : register(t9, space2);
Texture3D<float4> baseGrade     : register(t10, space2);
Texture3D<float4> gradeA        : register(t11, space2);
Texture2D<float4> localAverage  : register(t12, space2);
Texture3D<float4> outputGrade   : register(t13, space2);
Texture2D<float4> depth         : register(t14, space2);
Texture2D<float4> overlay       : register(t15, space2);
Texture2D<float4> gradeMask     : register(t16, space2);
Texture2D<float4> alternate     : register(t17, space2);
Texture3D<float4> localGrid     : register(t18, space2);
Texture2D<float4> scene         : register(t19, space2);
Texture2D<float4> bloom         : register(t20, space2);

SamplerState s0 : register(s0, space0);
SamplerState s1 : register(s1, space0);
SamplerState s2 : register(s2, space0);

uint srv_bias(uint index)
{
    return ((ud[2].w >> (index * 2u)) & 3u) << 2u;
}

// Targeted NaN/Inf guards matching 7c649c422f6208e4.pixel.hlsl (non-bloom reads remain
// unclamped so bright horizon/boundary samples are never distorted by an indiscriminate clamp).
// Bit-exact IEEE-754 integer classification prevents DXC from emitting isSpecialFloat calls or
// folding guards away when non-guarded math uses fast-math contraction.
bool is_finite_f(float v)
{
    return (asuint(v) & 0x7fffffffu) < 0x7f800000u;
}

bool all_finite_rgb(float3 v)
{
    uint3 b = asuint(v) & 0x7fffffffu;
    return max(max(b.x, b.y), b.z) < 0x7f800000u;
}

// HDR color: non-finite pixel -> 0; finite values capped at 65504 (negative values kept).
float3 finite_hdr(float3 v)
{
    return all_finite_rgb(v) ? min(v, 65504.0f) : float3(0.0f, 0.0f, 0.0f);
}

// Bloom: non-finite (including +Inf) or negative texel -> 0; finite values capped at 65504.
// Previously image_value clamped +Inf bloom to 65504 (white blowout) and kept negative ringing.
// In IEEE-754 uint ordering, [0x00000000, 0x7f7fffff] is exact finite [+0.0, +FLT_MAX]; -0.0 maps to +0.0.
float3 finite_bloom(float3 v)
{
    uint3 b = asuint(v);
    return max(max(b.x, b.y), b.z) < 0x7f800000u
        ? min(v, 65504.0f)
        : float3(0.0f, 0.0f, 0.0f);
}

// Auto-exposure blurred scene average: zero NaN and clamp negatives/Inf without collapsing +Inf
// sun averages to 0 (which would drive exposure upward).
float3 finite_blurred(float3 v)
{
    return select((asuint(v) & 0x7fffffffu) > 0x7f800000u, 0.0f, clamp(v, 0.0f, 65504.0f));
}

// These products explicitly test the left operand even when the right
// operand (a reciprocal or logarithm) may be infinite.
float guarded_mul(float x, float y)
{
    return x == 0.0f ? 0.0f : x * y;
}

float3 guarded_mul(float3 x, float3 y)
{
    return select(x == 0.0f, 0.0f, x * y);
}

float luma(float3 rgb)
{
    return mad(0.0721f, rgb.b, mad(0.2125f, rgb.r, 0.7154f * rgb.g));
}

// Median, including when the two endpoints are reversed.
float median(float x, float2 ends)
{
    return max(min(x, ends.x), min(max(x, ends.x), ends.y));
}

float3 gradient(float3 samples, float3 low, float3 mid, float3 high,
                float3 weights, float blend, float2 ramps, float pos)
{
    low  = max(c[50].x, mad(weights.x, samples.x, low));
    mid  = max(c[50].x, mad(weights.y, samples.y, mid));
    high = max(c[50].x, mad(weights.z, samples.z, high));
    mid = mad(blend, mad(high + low, 0.5f, -mid), mid);
    float3 a = mad(mid - low, ramps.x, low);
    float3 b = mad(high - mid, ramps.y, mid);
    return mad(b - a, pos, a);
}

float3 spatial_gain(float2 uv, float3 rgb, float3 meterV, float3 meterH)
{
    float2 vr = saturate(float2(c[41].w + saturate(c[44].y * uv.y),
        saturate(c[44].x * saturate(uv.y - c[42].w)) - c[43].w));
    float3 v = gradient(meterV,
        c[41].xyz, c[42].xyz, c[43].xyz, float3(c[44].zw, c[45].x), c[49].z, vr, uv.y);

    float2 hr = saturate(float2(c[46].x + saturate(c[48].z * uv.x),
        saturate(c[48].y * saturate(uv.x - c[47].x)) - c[48].x));
    float3 h = gradient(meterH,
        c[45].yzw, c[46].yzw, c[47].yzw, float3(c[48].w, c[49].xy), c[49].w, hr, uv.x);
    return rgb * (v * h);
}

float radius(float2 uv, float4 origin, float4 basis, float4 falloff)
{
    float2 d = uv - origin.xy;
    float2 p = origin.zw * mad(basis.yw, d.y, basis.xz * d.x);
    return falloff.w * mad(p.x, p.x, mad(p.y, p.y, -falloff.x));
}

float radial_weight(float2 uv)
{
    float x = max(0.0f, radius(uv, c[37], c[39], c[40]));
    // Cap exponent so extreme radii cannot overflow exp2() to +Inf and poison rgb with NaN/Inf.
    bool inner = x < 1.0f;
    float power = exp2(inner ? -10.0f * x : min(mad(10.0f, x, -20.0f), 120.0f));
    // Exactly at the boundary the outer contribution is zero.
    float outer = x > 1.0f ? power : 0.0f;
    float ramp = inner ? 1.0f - power : 0.998049974f + outer;
    return c[38].w * ramp;
}

float compensation_at(float ev, float4 limits, float invRange)
{
    float x = median(ev, limits.xy) - limits.x;
    float u = guarded_mul(x, invRange);
    return median(compensation.SampleLevel(s1, u, 0).x, limits.zw);
}

float adjust_ev(float ev)
{
    // Order endpoints so NaN never selects the maximum EV when c[66].xy is reversed.
    float lo = min(c[66].x, c[66].y);
    float hi = max(c[66].x, c[66].y);
    ev = is_finite_f(ev) ? clamp(ev, lo, hi) : (ev > 0.0f ? hi : lo);
    float adjusted = mad(c[66].w * abs(ev), sign(ev), ev);
    return clamp(c[66].z + adjusted, lo, hi);
}

float exposure(float3 tc, float baseEV, float gain, float lum)
{
    bool metered = asuint(c[65].x) != 0u;
    float2 weights = saturate(metered ? exposureWeights[0].xy : c[62].zw);
    if ((asuint(weights.x) | asuint(weights.y)) == 0u)
        return tc.z;

    float3 avg = finite_blurred(blurred.Sample(s1, tc.xy).rgb);
    float2 luminance = float2(median(luma(gain * avg), c[67].yz), lum);
    float2 ev;
    if (metered)
    {
        ev = log2(max(0.0f, c[64].x * rcp(max(1.0e-6f, luminance))));
        float2 offset = c[64].zz;
        if (asuint(c[64].w) == 0u)
        {
            float invRange = rcp(c[63].y - c[63].x);
            offset.x = compensation_at(ev.x, c[63], invRange);
            offset.y = compensation_at(ev.y, c[63], invRange);
        }
        ev = mad(c[64].y, offset, ev);
    }
    else
    {
        float2 logLum = log2(max(0.0f, c[56].w + luminance));
        ev = mad(c[56].y * 0.693147182f, logLum, mad(c[57].x, luminance, c[56].z - 10.0f));
    }

    float combined = mad(weights.x, adjust_ev(ev.x) - baseEV, baseEV);
    float outExp = exp2(mad(weights.y, adjust_ev(ev.y) - combined, combined));
    return is_finite_f(outExp) ? outExp : (is_finite_f(tc.z) ? tc.z : 1.0f);
}

float local_exposure(float3 tc, float lum)
{
    float2 bounds = meter.Load(int3(4, 0, 0)).yz;
    float2 limits = log2(max(1.0e-8f, 1.0e-8f + bounds));
    float logLum = log2(max(1.0e-8f, 1.0e-8f + lum));
    float zScale = 0.96875f * rcp(max(1.0e-8f, limits.y - limits.x));
    float z = mad(logLum, zScale, mad(-zScale, limits.x, 0.015625f));
    float2 grid = localGrid.Sample(s1, float3(tc.xy, z)).xy;
    float avg = localAverage.Sample(s1, tc.xy).x;
    // Positive floats sort as uint. Subtraction wraps values below the floor
    // out of [0.001, +Inf], also rejecting both signs of NaN and all negatives.
    const uint floorBits = asuint(0.001f);
    bool bad_grid = asuint(grid.y) - floorBits > 0x7f800000u - floorBits;
    float local = bad_grid ? avg : guarded_mul(grid.x, rcp(grid.y));
    float ev = log2(max(1.0e-6f, tc.z));
    float total = ev + logLum;
    float center = mad(c[61].x, avg - local, local + ev);
    float delta = 2.47393107f + center;
    float detail = mad(c[60].w, total - center, -2.47393107f - total);
    float outLocal = exp2(mad(delta > 0.0f ? c[60].z : c[60].y, delta, detail));
    return is_finite_f(outLocal) ? min(outLocal, 65504.0f) : 1.0f;
}

float3 film_curve(float3 color)
{
    float4 a = film[0];
    float4 b = film[1];
    float3 x = max(0.0f, color);
    float3 denom = mad(mad(x, a.x, a.y), x, b.z);
    float3 numer = mad(mad(x, a.x, b.x), x, b.y);
    // Avoid denom == 0 (or non-finite) -> rcp(0) = +Inf -> saturate(+Inf) = 1.0f (pure white).
    uint3 db = asuint(denom) & 0x7fffffffu;
    bool3 safe = (db != 0u) & (db < 0x7f800000u);
    return saturate(mad(numer, select(safe, rcp(denom), 0.0f), -b.w) * a.z);
}

float apply_curve(float x, float2 slopes)
{
    bool below = c[83].x > x;
    if (below || c[83].y < x)
    {
        float2 endpoint = select(below, c[83].xz, c[83].yw);
        return mad(select(below, slopes.x, slopes.y), x - endpoint.x, endpoint.y);
    }
    return curve.SampleLevel(s1, mad(c[80].y, x, c[80].z), 0).x;
}

float grade_weight(float z, float4 range, float bias)
{
    float nearWeight = (z - range.x) * range.y;
    float farWeight = -range.w * (z - range.z) + 1.0f;
    return saturate(saturate(range.z > z ? nearWeight : farWeight) + bias);
}

float3 grade(float3 color, float2 uv)
{
    float3 coords = mad(0.0692640767f, log2(0.00310505205f + color), 0.592205286f);
    float3 rgb = baseGrade.SampleLevel(s1, coords, 0).rgb;
    uint off = srv_bias(0);
    if (asint(grades.Load(off)) > 0)
    {
        float z = 0.0f;
        [branch] if (c[0].z != 0.0f)
        {
            float d = depth.SampleLevel(s0, uv, 0).x;
            z = c[0].z * rcp((c[0].w + 1.0f) - d);
        }
        float4 a = asfloat(grades.Load4(off + 16));
        float4 b = asfloat(grades.Load4(off + 32));
        float2 tail = asfloat(grades.Load2(off + 48));
        float wa = grade_weight(z, a, b.x);
        float wb = grade_weight(z, float4(b.yzw, tail.x), tail.y);

        float3 mask = gradeMask.Sample(s1, uv).rgb;
        float strength = mad(0.0722f, mask.b, mad(0.2126f, mask.r, 0.7152f * mask.g));
        coords = mad(0.969696999f, rgb, 0.0151515156f);
        float3 first = gradeA.SampleLevel(s1, coords, 0).rgb;
        rgb = mad(first - rgb, wa, rgb);
        coords = mad(0.969696999f, rgb, 0.0151515156f);
        float3 second = gradeB.SampleLevel(s1, coords, 0).rgb;
        rgb = mad((second - rgb) * wb, strength, rgb);
    }

    float invSize = rcp(c[82].z);
    float span = guarded_mul(c[82].z - 1.0f, invSize);
    float3 linearColor = mad(0.18f, exp2(mad(14.0f, rgb, -5.85728216f)), 1.0e-7f);
    coords = mad(span * 0.0714285746f, log2(linearColor), mad(span, 0.595086694f, 0.5f * invSize));
    return outputGrade.SampleLevel(s1, coords, 0).rgb;
}

float3 graded_path(float3 color, float3 tc, float lum, float gain, float2 jitter)
{
    float local = 1.0f;
    if (asuint(c[60].x) != 0u)
        local = local_exposure(tc, lum);

    float2 uv = mad(camera[4].xy * c[4].y, jitter, tc.xy);
    float3 glow = finite_bloom(bloom.Sample(s2, uv).rgb);
    float3 x = finite_hdr(max(0.0f, mad(c[4].x, gain * glow, local * color) * tc.z));
    if (asuint(c[82].y) != 0u)
    {
        float3 normalized = guarded_mul(x, rcp(c[82].x).xxx);
        float3 power = guarded_mul(c[81].www, log2(normalized));
        x = guarded_mul(c[82].xxx, exp2(power));
    }
    if (asuint(c[80].x) != 0u)
    {
        float2 slopes = c[84].xy;
        x = float3(apply_curve(x.r, slopes), apply_curve(x.g, slopes), apply_curve(x.b, slopes));
    }
    return grade(x, tc.xy);
}

float3 apply_vignette(float3 rgb, float2 uv)
{
    float r = saturate(radius(uv, c[33], c[35], c[36]));
    float weight = c[34].w * vignette.Sample(s1, r).w;
    float strength = c[36].z;
    // The two ordered compares are distinct for NaN; bit-test NaN so fast-math cannot merge them.
    bool not_le_one = ((asuint(strength) & 0x7fffffffu) > 0x7f800000u) || (strength > 1.0f);
    if (not_le_one)
        rgb = guarded_mul(rgb, rcp(strength + rgb));

    float3 tint = strength > 1.0f ? clamp(c[34].rgb, 0.0f, 0.5f) : c[34].rgb;
    rgb = mad(tint - rgb, weight, rgb);
    if (strength > 1.0f)
        rgb = (strength * rgb) * rcp(max(1.0e-6f, 1.0f - rgb));
    return rgb;
}

float3 display_curve(float3 rgb)
{
    float3 power = guarded_mul(display[3].xxx, log2(rgb));
    float3 high = mad(exp2(power), display[3].y, -display[3].z);
    return select(rgb < 0.0031308f, display[2].w * rgb, high);
}

float3 low_light(float3 rgb, float lum)
{
    float3 xyz = float3(0.5149f, 0.2654f, 0.0248f) * rgb.r;
    xyz = mad(float3(0.3244f, 0.6704f, 0.1248f), rgb.g, xyz);
    xyz = mad(float3(0.1607f, 0.0642f, 0.8504f), rgb.b, xyz);
    xyz = max(float3(0.01f, 0, 0), xyz);
    float ratio = mad(xyz.z + xyz.y, rcp(xyz.x), 1.0f);
    float intensity = mad(ratio, 1.33f, -1.68f) * xyz.y;
    float amount = saturate(mad(rcp(max(1.0e-6f, 0.04f + lum)), 0.04f * c[70].x, c[70].y));
    float3 tinted = c[69].rgb * c[69].w;
    return mad(mad(intensity, tinted, -rgb), amount, rgb);
}

float4 main(noperspective float4 pos : SV_Position,
            linear float4 tc : TEXCOORD0, linear float baseEV : TEXCOORD1) : SV_Target0
{
    // Hoist uniform buffer and meter loads ahead of dependent ALU to overlap with scene/layer fetches.
    float gain = asfloat(scale.Load(srv_bias(2)));
    uint slice = frame.Load(1520u + srv_bias(1)) & 31u;
    float3 meterV = meter.Load(int3(2, 0, 0)).xyz;
    float3 meterH = meter.Load(int3(3, 0, 0)).xyz;

    float2 uv = tc.xy;
    uint2 pixel = uint2(pos.xy) & 63u;
    float3 source = scene.Sample(s1, uv).rgb;
    float4 over = layer.SampleLevel(s2, uv, 0);
    float dither = mad(noise.Load(int4(pixel, slice, 0)).x, 2.0f, -1.0f);

    float3 rgb = spatial_gain(uv, mad(1.0f - over.a, source, over.rgb), meterV, meterH);

    float4 radialTint = c[38];
    bool radial = asuint(radialTint.w) != 0u;
    float weight = radial ? radial_weight(uv) : 0.0f;
    if (asuint(c[5].x) != 0u)
    {
        float amount = saturate(mad(saturate(weight), c[5].y, c[5].x));
        float3 alt = alternate.Sample(s1, uv).rgb;
        rgb = mad(alt - rgb, amount, rgb);
    }

    rgb = finite_hdr(gain * rgb);
    float lum = luma(rgb);
    if (radial)
        rgb = mad(mad(radialTint.rgb, rgb, -rgb), weight, rgb);

    // Raster positions are nonnegative. The two paths use the same noise
    // texel for bloom jitter and final dither, including the frame mask.
    bool graded = asuint(c[81].y) != 0u;
    if (graded)
    {
        float other = mad(noise.Load(int4(pixel.yx, slice, 0)).x, 2.0f, -1.0f);
        rgb = graded_path(rgb, tc.xyz, lum, gain, float2(dither, other));
    }
    else
    {
        rgb = film_curve(rgb * exposure(tc.xyz, baseEV, gain, lum));
    }

    if (asuint(c[34].w) != 0u)
        rgb = apply_vignette(rgb, uv);
    if (!graded)
        rgb = display_curve(rgb);

    rgb = low_light(rgb, lum);
    if (asuint(c[72].w) != 0u)
    {
        float2 denom = mad(c[73].yz - c[73].xw, uv, c[73].xw);
        float2 coord = mad(c[72].z * (uv - 0.5f), rcp(denom.yx), 0.5f - c[72].xy);
        float3 texel = overlay.Sample(s1, coord).rgb;
        rgb = mad(c[72].w, texel - rgb, rgb);
    }

    bool shaped = asuint(display[0].w) != 0u;
    if (shaped)
        dither = (1.0f - sqrt(max(0.0f, 1.0f - abs(dither)))) * sign(dither);
    float4 result = float4(mad(c[24].rgb, dither, rgb), luma(rgb));
    return shaped ? result : saturate(result);
}

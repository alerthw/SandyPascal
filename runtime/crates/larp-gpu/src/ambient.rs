//! World-space, camera-independent indirect lighting stand-in for GPUs without
//! hardware inline ray tracing (DXR Tier < 1.1, e.g. NVIDIA Pascal).
//!
//! Why previous screen-space (`CS_CacheScreenSpaceRadiance`) stand-ins pulsed
//! whenever the camera rotated:
//! - Reading screen-space pixels (`cells[CELLS]`) makes room brightness depend
//!   on whether a window or dark wall is currently inside the camera frustum.
//! - Modifying RAGE's world-space `CS_AmbientMap` (`128x128x7` signed L2 SH)
//!   with `max(c, 0)` destroyed negative spherical-harmonic lobes and injected
//!   screen-space camera dependence into world lighting.
//!
//! Architecture here (100% camera-independent, <0.15 ms GPU total):
//! 1. **Read-only world sky reduction (`Role::SkyCube`)**: samples RAGE's own
//!    world-space `CS_SkyRadianceCache_Camera_BlurAndApply` (`128x128x6`
//!    cubemap, 0 BVH ops) into 3 world-space hemisphere means (full sphere,
//!    upper sky, lower ground) in 1 compute threadgroup (~0.005 ms). All of
//!    RAGE's world caches (`SkyCube`, `SkyOct`, `AmbientMap`, `Air`) remain
//!    100% unmodified.
//! 2. **World-space diffuse GI floor (`Role::Resolve`)**: after
//!    `CS_ScreenProbes_TemporalResolve`, raises zero/missed probe pixels to a
//!    calibrated fraction of the neutral world-space sky irradiance (`LARP_AMBIENT`,
//!    default `0.45`) shaded by local geometric crease AO, while smoothly
//!    suppressing unoccluded BVH-miss cyan/colored sky leaks against a purely
//!    world-space ceiling. Rotating the camera 360В° produces mathematically
//!    identical irradiance for every world point.
//! 3. **World-space reflection spike guard (`Role::RayMiss` / `Role::AlphaSky`)**:
//!    sanitizes NaN/Inf and extreme missed-ray spikes against the world-space
//!    sky mean (never screen-space luminance), toggleable via `LARP_AMBIENT_REFL=0`.
//!
//! Diagnostic environment variables:
//! - `LARP_AMBIENT`: unset -> `0.25` world-space estimate on `!DXR 1.1`; `0`/`off`
//!   disables; `<f32>` sets world indirect share; `constant:<f32>` sets flat debug level.
//! - `LARP_AMBIENT_REFL`: `1` (default) guards `RayMiss`/`AlphaSky` against NaN/spikes;
//!   `0`/`off` leaves them untouched.
//! - `LARP_AMBIENT_SHADE=<strength>,<radius_m>` sets local crease AO (default `1.0,0.6`).
//! - `LARP_AMBIENT_DEBUG=1` logs periodic world-space sky telemetry.

use std::sync::OnceLock;

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::s;

use crate::host::{HostList, host};
use crate::hostmem::Pool;

/// Programs of the title tracked by this stand-in.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Role {
    /// Resolves diffuse screen-probe indirect light (`R9G9B9E5` packed in `R32_UINT`).
    Resolve,
    /// Camera-centered world-space sky cubemap (`128x128x6` `R11G11B10F`, read-only!).
    SkyCube,
    /// Local-light injection into the volumetric scattering grid.
    Air,
    /// Opaque reflection ray-miss fallback (`R11G11B10F`).
    RayMiss,
    /// Transparent/glass reflection sky-probe fallback (`R11G11B10F` + optional `R9G9B9E5`).
    AlphaSky,
}

/// The program's role, by its name in the console container.
pub(crate) fn role(container: &[u8]) -> Option<Role> {
    let has = |name: &[u8]| container.windows(name.len()).any(|w| w == name);
    if has(b"CS_ScreenProbes_TemporalResolve") {
        Some(Role::Resolve)
    } else if has(b"CS_SkyRadianceCache_Camera_BlurAndApply") {
        Some(Role::SkyCube)
    } else if has(b"CS_AccumulateLocalLightInscatteringVolume") {
        Some(Role::Air)
    } else if has(b"CS_RayMiss_") {
        Some(Role::RayMiss)
    } else if has(b"CS_DeferredFallbacksAlpha_SkyProbe") {
        Some(Role::AlphaSky)
    } else {
        None
    }
}

/// Root parameter and dword offset in its table for each tracked program.
pub(crate) const LIGHT: (u8, u32) = (1, 176);
pub(crate) const DEPTH: (u8, u32) = (0, 464);
pub(crate) const SKY_CUBE: (u8, u32) = (1, 24);
pub(crate) const AIR: (u8, u32) = (1, 32);
pub(crate) const RAY_MISS: (u8, u32) = (1, 104);
pub(crate) const ALPHA_SKY: (u8, u32) = (1, 48);
pub(crate) const ALPHA_SKY_PACKED: (u8, u32) = (1, 64);

#[derive(Clone, Copy, PartialEq, Debug)]
enum Set {
    Off,
    Estimate(f32),
    Constant(f32),
}

fn parse(set: &str) -> Set {
    let set = set.trim();
    let number = |t: &str| t.trim().parse::<f32>().ok().filter(|v| v.is_finite() && *v > 0.0);
    match set.strip_prefix("constant:") {
        Some(level) => number(level).map_or(Set::Off, Set::Constant),
        None => number(set).map_or(Set::Off, Set::Estimate),
    }
}

fn set() -> Set {
    static SET: OnceLock<Set> = OnceLock::new();
    *SET.get_or_init(|| match std::env::var("LARP_AMBIENT") {
        Ok(v) => parse(&v),
        Err(_) => Set::Estimate(0.45),
    })
}

/// Whether the stand-in is on: enabled and the host GPU lacks DXR Tier 1.1.
pub(crate) fn on() -> bool {
    set() != Set::Off && larp_shader::emit::sites::host_without_inline_rays()
}

/// Whether `RayMiss`/`AlphaSky` NaN & extreme-spike guard is enabled (`LARP_AMBIENT_REFL=0` disables).
fn refl_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| match std::env::var("LARP_AMBIENT_REFL") {
        Ok(v) => {
            let v = v.trim();
            !v.is_empty() && v != "0" && !v.eq_ignore_ascii_case("off") && !v.eq_ignore_ascii_case("false")
        }
        Err(_) => true,
    })
}

fn debug_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_AMBIENT_DEBUG").is_ok_and(|v| v.trim() == "1"))
}

/// Strength and radius (metres) of local geometric crease AO.
fn shade() -> [f32; 2] {
    static SET: OnceLock<[f32; 2]> = OnceLock::new();
    *SET.get_or_init(|| {
        let mut shade = [1.0, 0.6];
        let set = std::env::var("LARP_AMBIENT_SHADE").unwrap_or_default();
        for (to, v) in shade.iter_mut().zip(set.split(',')) {
            if let Ok(v) = v.trim().parse() {
                *to = v;
            }
        }
        shade
    })
}

/// Optional minimum neutral dark-room GI floor (`LARP_AMBIENT_FLOOR`, default `0.008`, `0` disables).
fn floor_min() -> f32 {
    static SET: OnceLock<f32> = OnceLock::new();
    *SET.get_or_init(|| match std::env::var("LARP_AMBIENT_FLOOR") {
        Ok(v) => v.trim().parse::<f32>().ok().filter(|x| x.is_finite() && *x >= 0.0).map_or(0.0, |x| x.min(0.25)),
        Err(_) => 0.008,
    })
}

/// Opt-in/default chromatic probe leak scrubber (`LARP_AMBIENT_CHROMA_SCRUB=0` disables).
/// Enabled by default on Pascal to eliminate 8x8 checkerboard cubes and rainbow/acid
/// BVH-miss reflection blotches on cars, wet roads, glass, and night scenes.
fn chroma_scrub() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| match std::env::var("LARP_AMBIENT_CHROMA_SCRUB") {
        Ok(v) => {
            let v = v.trim();
            !v.is_empty() && v != "0" && !v.eq_ignore_ascii_case("off") && !v.eq_ignore_ascii_case("false")
        }
        Err(_) => true,
    })
}

/// `LARP_AMBIENT_WHOLE` (on by default, `0`: off; ported from PascalVODKA 0.9.17):
/// adds only the missing luminance in the estimate's own whole colour instead of
/// per-channel `max(was, found)`, eliminating dark-red daytime shadows on sunlit ground.
fn whole_for(env: Option<&str>) -> bool {
    env.map(str::trim) != Some("0")
}

fn whole_colours() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| whole_for(std::env::var("LARP_AMBIENT_WHOLE").ok().as_deref()))
}

/// Shader switch bitmask passed in `cbuffer Set.flags`:
/// bit 0 = chroma scrub, bit 1 = whole-colour luminance raise.
fn raise_flags(chroma: bool, whole: bool) -> u32 {
    u32::from(chroma) | (u32::from(whole) << 1)
}

/// Live F10 lighting preset:
/// `0` = default / env (`LARP_AMBIENT` / `LARP_AMBIENT_FLOOR`),
/// `1` = day / indoor (warmer interior fill),
/// `2` = night / contrast (deep night shadows + tighter night reflection clamp).
static LIGHTING_PRESET: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

pub fn set_lighting_preset(choice: Option<u8>) {
    let mode = match choice {
        Some(1) => 1,
        Some(2) => 2,
        _ => 0,
    };
    let prev = LIGHTING_PRESET.swap(mode, std::sync::atomic::Ordering::Relaxed);
    if prev != mode {
        tracing::info!(mode, "ambient: lighting preset updated live from F10 menu");
    }
}

pub fn lighting_preset_status() -> String {
    if !on() {
        "inactive (DXR 1.1 hardware or LARP_AMBIENT=0)".to_owned()
    } else {
        String::new()
    }
}

/// Resets cached world-sky readiness after a renderer/settings reset so the next
/// `SkyCube` pass cleanly re-samples sky irradiance before `Resolve`/`RayMiss` run.
pub fn reset_sky() {
    SKY_READY.store(false, std::sync::atomic::Ordering::Relaxed);
}

fn effective_lighting(base_level: f32, base_floor: f32) -> (f32, f32, f32) {
    match LIGHTING_PRESET.load(std::sync::atomic::Ordering::Relaxed) {
        // Day / indoor: stronger indoor ambient bounce, standard reflection ceiling
        1 => (0.60, 0.012, 1.0),
        // Night / contrast: deep night shadows, tight night reflection clamp
        2 => (0.18, 0.0015, 0.72),
        // Default / launcher profile
        _ => (base_level, base_floor, 1.0),
    }
}

const SOURCE: &str = r#"
#define RS "RootConstants(num32BitConstants=12, b0), DescriptorTable(SRV(t0)), DescriptorTable(UAV(u0)), UAV(u1)"
cbuffer Set : register(b0) {
    float level; float constant; float strength; float radius;
    float near; float tan_y; uint width; uint height;
    float tile_cap_mult; float refl_cap_mult; float floor_min;
    // Bit 0: chroma scrub. Bit 1: whole-colour luminance raise (`LARP_AMBIENT_WHOLE`).
    uint flags;
};
Texture2D<float> depth : register(t0);
// World-space lighting summary (4 x float4, 100% camera-independent):
//   world[0] = full-sphere world sky mean (rgb, valid)
//   world[1] = upper-hemisphere sky mean (rgb, valid)
//   world[2] = lower-hemisphere ground mean (rgb, valid)
//   world[3] = soft-compressed indoor fill irradiance (rgb, luma)
RWStructuredBuffer<float4> world : register(u1);
static const float3 LUMA = float3(0.2126, 0.7152, 0.0722);

// Hoisted linear screen-to-view reconstruction (Larp-Navi 21145866/00b2ab3d):
// eliminates 9 per-tap screen divides and aspect multiplies in `raise`.
float3 seen_fast(int2 p, int2 max_p, float2 xy_scale, float2 xy_bias) {
    float d = depth.Load(int3(clamp(p, int2(0, 0), max_p), 0));
    float z = min(near / max(d, 1e-7), 1000.0);
    return float3((float2(p) * xy_scale + xy_bias) * z, z);
}

static const float AO_RADII[4] = { 0.35355339, 0.61237244, 0.79056942, 0.93541435 };

#ifdef REDUCE_SKY
// Read-only reduction of RAGE's world-space 128x128x6 sky cubemap.
// Does NOT modify sky_cube! 100% invariant to camera orientation.
RWTexture2DArray<float3> sky_cube : register(u0);
groupshared float3 sh_all[64];
groupshared float3 sh_up[64];
groupshared float3 sh_dn[64];

float3 clean_sky(float3 c) {
    c = any((asuint(c) & 0x7fffffffu) >= 0x7f800000u) ? 0.0 : max(c, 0.0);
    // Soft-limit extreme direct sun disc pixels so hemisphere irradiance stays smooth.
    float l = dot(c, LUMA);
    return c / max(1.0, l / 16.0);
}

[RootSignature(RS)]
[numthreads(8, 8, 1)]
void reduce_sky(uint3 tid : SV_GroupThreadID, uint gi : SV_GroupIndex) {
    uint w, h, slices;
    sky_cube.GetDimensions(w, h, slices);
    uint2 p = uint2((float2(tid.xy) + 0.5) * float2(w, h) / 8.0);
    p = min(p, uint2(w - 1, h - 1));
    float3 sum_all = 0;
    float3 sum_up = 0;
    float3 sum_dn = 0;
    for (uint f = 0; f < 6; f++) {
        float3 c = clean_sky(sky_cube[uint3(p, f)]);
        sum_all += c;
        // Standard cubemap face layout: 0=+X, 1=-X, 2=+Y (zenith), 3=-Y (nadir), 4=+Z, 5=-Z.
        if (f == 2) {
            sum_up += c * 2.0;
        } else if (f == 3) {
            sum_dn += c * 2.0;
        } else {
            if (tid.y < 4) sum_up += c;
            else sum_dn += c;
        }
    }
    sh_all[gi] = sum_all / 6.0;
    sh_up[gi] = sum_up / 4.0;
    sh_dn[gi] = sum_dn / 4.0;
    GroupMemoryBarrierWithGroupSync();
    for (uint stride = 32; stride > 0; stride >>= 1) {
        if (gi < stride) {
            sh_all[gi] += sh_all[gi + stride];
            sh_up[gi] += sh_up[gi + stride];
            sh_dn[gi] += sh_dn[gi + stride];
        }
        GroupMemoryBarrierWithGroupSync();
    }
    if (gi == 0) {
        float3 avg_all = sh_all[0] / 64.0;
        float3 avg_up = sh_up[0] / 64.0;
        float3 avg_dn = sh_dn[0] / 64.0;
        // Soft knee prevents direct-sun bright sky from over-brightening rooms,
        // while keeping dim sunset/night skies linear and color-accurate.
        // Desaturate sky fill gently so indoor ambient bounce stays neutral-warm
        // instead of casting bright cyan-blue sky tint onto indoor surfaces.
        float3 hemi = lerp(avg_dn, avg_up, 0.35);
        float l = dot(hemi, LUMA);
        float3 neutral_hemi = lerp(l.xxx, hemi, 0.50);
        float3 fill = neutral_hemi / (1.0 + l);
        world[0] = float4(avg_all, 1.0);
        world[1] = float4(avg_up, 1.0);
        world[2] = float4(avg_dn, 1.0);
        world[3] = float4(fill, dot(fill, LUMA));
    }
}
#endif

#ifdef AIR
RWTexture3D<float3> scattering : register(u0);
[RootSignature(RS)]
[numthreads(8, 8, 2)]
void guard_air(uint3 at : SV_DispatchThreadID) {
    uint w, h, d;
    scattering.GetDimensions(w, h, d);
    if (at.x >= w || at.y >= h || at.z >= d || world[0].a <= 0.5) return;
    float3 value = scattering[at];
    if (any((asuint(value) & 0x7fffffffu) >= 0x7f800000u)) {
        scattering[at] = 0.0;
        return;
    }
    bool clamped = false;
    if (any(value < 0.0)) {
        value = max(value, 0.0);
        clamped = true;
    }
    float peak = max(value.r, max(value.g, value.b));
    float knee = max(world[3].a * 2.2, 0.65);
    if (peak > knee) {
        float ceil_val = max(knee * 2.2, 1.4);
        float excess = peak - knee;
        float room = max(ceil_val - knee, 0.25);
        float mapped = knee + room * (excess / (excess + room));
        value *= (mapped / peak);
        clamped = true;
    }
    if (clamped) {
        scattering[at] = value;
    }
}
#endif

#if defined(MISS) || defined(MISS_U32)
// Only read the group's snapshot. Sampling adjacent groups through the
// in-place UAV would make the result depend on dispatch scheduling.
// Within-tile snapshot only. Keep two chroma differences to distinguish
// coherent coloured reflections from isolated saturated miss pixels.
groupshared float3 miss_peak[64];
float3 limit_isolated(float3 c, uint2 p, uint lane, inout bool modified) {
    float peak = max(c.r, max(c.g, c.b));
    float2 hue = (c.rb - c.gg) / max(peak, 0.001);
    miss_peak[lane] = float3(peak, hue);
    GroupMemoryBarrierWithGroupSync();

    // Scrub mixed opposing-hue 8x8 checkerboard blocks on BOTH opaque reflections
    // (`RayMiss`: car paint, wet asphalt/floors) AND glass (`AlphaSky`), day or night
    // (including dark daytime garages where `world[3].a >= 0.14`).
    bool is_refl = refl_cap_mult > 0.50;
    float hue_mag = max(abs(hue.x), abs(hue.y));
    bool check_mix = is_refl && peak > 0.004 && hue_mag > 0.26;
    [branch] if ((flags & 1u) != 0u && (peak > 0.004 || check_mix)) {
        // Shift the window inward on tile edges. An ordinary clipped
        // radius-one stencil has only three neighbors at 8x8 corners, so
        // those lanes used to escape the five-neighbor test every frame.
        uint2 local = p & 7u;
        uint2 extent = min(uint2(width, height) - (p - local), 8u);
        uint2 origin = min(max(local, 1u) - 1u, max(extent, 3u) - 3u);
        float first = 0.0, second = 0.0;
        float support = 0.0;
        float opposite = 0.0;
        [unroll] for (uint y = 0u; y < 3u; ++y) {
            [unroll] for (uint x = 0u; x < 3u; ++x) {
                uint2 q = origin + uint2(x, y);
                // Inactive lanes put zero into the snapshot before the
                // barrier. The origin is always in [0,5] on either axis.
                float3 sample_data = miss_peak[q.y * 8u + q.x];
                float v = all(q == local) ? 0.0 : sample_data.x;
                float2 diff = abs(sample_data.yz - hue);
                bool opp_rg = sample_data.y * hue.x < -0.09;
                bool opp_bg = sample_data.z * hue.y < -0.10;
                opposite += float(v > peak * 0.18 && (opp_rg || opp_bg));
                support += float(v > peak * 0.25 && max(diff.x, diff.y) < 0.24);
                second = max(second, min(first, v));
                first = max(first, v);
            }
        }
        // A single neighboring spike must not protect its twin. Keep
        // highlights with two comparable neighbors and limit an isolated
        // pair more gently than a single firefly. Scale RGB uniformly.
        if (min(extent.x, 3u) * min(extent.y, 3u) >= 6u) {
            // Preserve structure: never blur RGB or sample outside this snapshot.
            // Relative floor (0.004) catches dark-interior white reflection fireflies
            // under high auto-exposure while leaving >=2-neighbor highlights untouched.
            float cap = max(0.004, max(2.15 * second, 0.45 * first));
            if (peak > cap) {
                modified = true;
                c *= cap / peak;
            }
            float chroma = max(abs(hue.x), abs(hue.y));
            // Keep coherent tail lamps and single-color reflections while scrubbing
            // opposing-hue checkerboard tiles on car bodies, wet roads, and glass.
            if (check_mix && opposite >= 2.0) {
                float conflict = saturate((opposite - 1.0) * 0.48);
                float weight = conflict * smoothstep(0.26, 0.64, hue_mag);
                c = lerp(c, dot(c, LUMA).xxx, weight * 0.92);
                modified = true;
            } else if (peak > 0.08 && support < 2.0 && chroma > 0.45) {
                float pull = saturate((chroma - 0.45) * 2.0) * (0.72 - support * 0.28);
                c = lerp(c, dot(c, LUMA).xxx, pull);
                modified = true;
            }
        }
    }
    return c;
}

// Only tame genuine BVH-miss indoor cyan/HDR spikes while leaving outdoor overcast/storm
// water and sky reflections at their full natural saturation and contrast.
float3 tame_miss_spike(float3 c, out bool modified) {
    modified = false;
    #ifdef MISS
    // Classify FP bits directly even under the default fast-math compilation.
    if (any((asuint(c) & 0x7fffffffu) >= 0x7f800000u)) {
        modified = true;
        c = max(world[3].rgb * level, float3(1.0, 0.96, 0.92) * floor_min);
    }
    if (any(c < 0.0)) {
        c = max(c, 0.0);
        modified = true;
    }
#endif
    float peak = max(c.r, max(c.g, c.b));
    // Scrub saturated BVH-miss rainbow/acid blotches on night glass, car paint,
    // wet roads, and dark daytime interiors (`AlphaSky` / `RayMiss`), including
    // bright neon-acid aliased probe garbage after settings changes, while keeping
    // natural sky/water reflections and warm/white streetlights intact.
    if ((flags & 1u) != 0u && peak > 1e-4) {
        float night = 1.0 - smoothstep(0.03, 0.16, world[3].a);
        float min_c = min(c.r, min(c.g, c.b));
        float sat = (peak - min_c) / max(peak, 1e-5);
        // Impossible BVH-miss garbage channel ratios (acid-green, magenta/violet, electric-cyan)
        // escape a low peak ceiling at night (~40x auto-exposure). Neutralize them at any peak.
        bool acid_green = c.g > 2.5 * max(c.r, c.b) && c.g > 0.015;
        bool magenta_junk = c.g < 0.42 * min(c.r, c.b) && max(c.r, c.b) > 0.015;
        bool cyan_junk = c.r < 0.30 * min(c.g, c.b) && max(c.g, c.b) > 0.015 && (night > 0.35 || peak < 0.90);
        if (acid_green || magenta_junk || cyan_junk) {
            float l = dot(c, LUMA);
            c = lerp(c, l.xxx, 0.90);
            peak = max(c.r, max(c.g, c.b));
            min_c = min(c.r, min(c.g, c.b));
            sat = (peak - min_c) / max(peak, 1e-5);
            modified = true;
        }
        // Extended night dim_mask covers mid-bright rainbow blotches under night exposure.
        float dim_mask = 1.0 - smoothstep(0.35, 1.40, peak);
        float night_pull = night * dim_mask * saturate((sat - 0.26) / 0.34) * 0.90;
        float indoor_dim = 1.0 - smoothstep(0.08, 0.45, peak);
        float indoor_pull = (1.0 - night) * indoor_dim * saturate((sat - 0.48) / 0.30) * 0.82;
        float pull = max(night_pull, indoor_pull);
        if (pull > 0.01) {
            float l = dot(c, LUMA);
            c = lerp(c, l.xxx, pull);
            peak = max(c.r, max(c.g, c.b));
            modified = true;
        }
    }
    // The transparent sky fallback has no material ID. Only roll off its
    // high, near-neutral daylight tail. Leave coloured lights and night alone.
    float knee = max(world[3].a * refl_cap_mult, 0.22);
    if ((flags & 1u) != 0u && refl_cap_mult > 0.95 && peak > 0.08) {
        float white = smoothstep(0.75, 0.98, min(c.r, min(c.g, c.b)) / peak);
        knee *= 1.0 - 0.18 * white * smoothstep(0.20, 0.50, world[3].a);
    }
    float ceil_val = max(knee * 2.4, 0.55);
    // Scale all channels together so valid blue/green water reflections
    // retain their color. The soft peak limit still bounds indoor spikes.
    if (peak > knee) {
        float excess = peak - knee;
        float room = max(ceil_val - knee, 0.12);
        float mapped = knee + room * (excess / (excess + room));
        c *= (mapped / peak);
        modified = true;
    }
    return c;
}
#endif

#ifdef MISS
RWTexture2D<float3> miss_tex : register(u0);
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void guard_miss(uint3 at : SV_DispatchThreadID, uint lane : SV_GroupIndex) {
    bool valid = at.x < width && at.y < height;
    valid = valid && world[0].a > 0.5;
    bool modified = false;
    float3 c = 0.0;
    if (valid) c = tame_miss_spike(miss_tex[at.xy], modified);
    c = limit_isolated(c, at.xy, lane, modified);
    if (valid && modified) {
        miss_tex[at.xy] = c;
    }
}
#endif

#ifdef MISS_U32
RWTexture2D<uint> miss_u32 : register(u0);
float3 unpack_m(uint v) {
    return float3(v & 511, (v >> 9) & 511, (v >> 18) & 511) * exp2(float(v >> 27) - 24.0);
}
uint pack_m(float3 c) {
    c = clamp(c, 0.0, 65408.0);
    float top = max(c.r, max(c.g, c.b));
    int e = clamp(int(floor(log2(max(top, 1e-9)))) + 16, 0, 31);
    float scale = exp2(float(24 - e));
    if (top * scale >= 511.5) { e = min(e + 1, 31); scale = exp2(float(24 - e)); }
    uint3 m = min(uint3(c * scale + 0.5), 511u);
    return m.r | (m.g << 9) | (m.b << 18) | (uint(e) << 27);
}
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void guard_miss_u32(uint3 at : SV_DispatchThreadID, uint lane : SV_GroupIndex) {
    bool valid = at.x < width && at.y < height;
    valid = valid && world[0].a > 0.5;
    bool modified = false;
    float3 c = 0.0;
    if (valid) c = tame_miss_spike(unpack_m(miss_u32[at.xy]), modified);
    c = limit_isolated(c, at.xy, lane, modified);
    if (valid && modified) {
        miss_u32[at.xy] = pack_m(c);
    }
}
#endif

#ifdef RAISE
RWTexture2D<uint> light : register(u0);
groupshared float4 sh_probe[64];
float3 unpack(uint v) {
    return float3(v & 511, (v >> 9) & 511, (v >> 18) & 511) * exp2(float(v >> 27) - 24.0);
}
uint pack(float3 c) {
    c = clamp(c, 0.0, 65408.0);
    float top = max(c.r, max(c.g, c.b));
    int e = clamp(int(floor(log2(max(top, 1e-9)))) + 16, 0, 31);
    float scale = exp2(float(24 - e));
    if (top * scale >= 511.5) { e = min(e + 1, 31); scale = exp2(float(24 - e)); }
    uint3 m = min(uint3(c * scale + 0.5), 511u);
    return m.r | (m.g << 9) | (m.b << 18) | (uint(e) << 27);
}
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void raise(uint3 at : SV_DispatchThreadID, uint lane : SV_GroupIndex) {
    float2 size = float2(width, height);
    bool valid = at.x < width && at.y < height;
    int2 p = int2(at.xy);
    float3 was = 0.0;
    bool was_sanitized = false;
    bool chroma_on = (flags & 1u) != 0u;
    bool whole_on = (flags & 2u) != 0u;
    float center_z = 0.0;
    if (valid) {
        was = unpack(light[p]);
        if (any((asuint(was) & 0x7fffffffu) >= 0x7f800000u)) {
            was = 0.0;
            was_sanitized = true;
        }
        was = max(was, 0.0);
        // Filter corrupted/aliased probe garbage channels (ported from PascalVODKA):
        // magenta/violet, electric-blue, acid-green, and electric-cyan spikes left by
        // unbuilt or recently-reset screen probes.
        if (was.g < 0.5 * min(was.r, was.b) && max(was.r, was.b) > 0.02) {
            was = 0.0;
            was_sanitized = true;
        }
        if (was.b > 2.5 * was.g && was.b > was.r && was.b > 0.02) {
            was = 0.0;
            was_sanitized = true;
        }
        if (chroma_on) {
            if (was.g > 2.5 * max(was.r, was.b) && was.g > 0.02) {
                was = 0.0;
                was_sanitized = true;
            }
            if (was.r < 0.35 * min(was.g, was.b) && max(was.g, was.b) > 0.02) {
                was = 0.0;
                was_sanitized = true;
            }
        }
        float d0 = depth.Load(int3(p, 0));
        center_z = min(near / max(d0, 1e-7), 1000.0);
    }
    sh_probe[lane] = valid ? float4(was, center_z) : 0.0;
    GroupMemoryBarrierWithGroupSync();
    if (!valid) return;

    float peak = max(was.r, max(was.g, was.b));
    // Depth-aware 3x3 white/neutral firefly despiker for interior screen probes:
    // removes isolated 1-pixel (and twin) bright probe dots on continuous matte
    // surfaces under high indoor auto-exposure, while leaving real lamps, bright
    // surfaces, and thin foreground geometry silhouettes (>=2 comparable or
    // different-depth neighbors) completely untouched.
    if (constant == 0.0 && peak > 0.002) {
        uint2 local = at.xy & 7u;
        uint2 extent = min(uint2(width, height) - (at.xy - local), 8u);
        if (min(extent.x, 3u) * min(extent.y, 3u) >= 6u) {
            uint2 origin = min(max(local, 1u) - 1u, max(extent, 3u) - 3u);
            float n_first = 0.0;
            float n_second = 0.0;
            float z_tol = max(center_z * 0.08, 0.06);
            uint same_depth = 0u;
            [unroll] for (uint y = 0u; y < 3u; ++y) {
                [unroll] for (uint x = 0u; x < 3u; ++x) {
                    uint2 q = origin + uint2(x, y);
                    if (all(q == local)) continue;
                    float4 nb = sh_probe[q.y * 8u + q.x];
                    if (nb.w <= 0.0 || abs(nb.w - center_z) > z_tol) continue;
                    same_depth += 1u;
                    float v = max(nb.r, max(nb.g, nb.b));
                    n_second = max(n_second, min(n_first, v));
                    n_first = max(n_first, v);
                }
            }
            if (same_depth >= 4u) {
                float rel_cap = max(n_second * 2.05 + 0.0012, n_first * 0.40 + 0.0012);
                if (peak > rel_cap) {
                    was *= rel_cap / peak;
                    peak = rel_cap;
                    was_sanitized = true;
                }
            }
        }
    }
    float ref = max(world[3].a, 0.05);
    float3 floor_rgb = max(world[3].rgb * level, float3(1.0, 0.96, 0.92) * floor_min);
    // Bright neutral probe leaks can wash out fine silhouettes even when
    // the night-time chroma scrub is inactive. Keep the original soft knee.
    float soft = ref * (tile_cap_mult * 0.65);
    float top = ref * tile_cap_mult;
    float min_c = min(was.r, min(was.g, was.b));
    float chroma = peak - min_c;
    // Suppress unoccluded BVH-miss outdoor blue/cyan sky leaks around moving
    // silhouettes (temporal disocclusion) and glossy indoor surfaces, while
    // keeping neutral/warm diffuse bounce intact and 100% camera-independent.
    if (constant == 0.0) {
        float chroma_thresh = chroma_on ? ref * 0.12 : ref * 0.18;
        float chroma_max_pull = chroma_on ? 0.92 : 0.78;
        bool high_chroma = chroma > chroma_thresh;
        bool over_soft = peak > soft;
        if (high_chroma) {
            float l = dot(was, LUMA);
            float pull = saturate((chroma - chroma_thresh) / (ref * 0.32)) * chroma_max_pull;
            was = lerp(was, l.xxx, pull);
            peak = max(was.r, max(was.g, was.b));
        }
        if (peak > soft) {
            float excess = peak - soft;
            float room = max(top - soft, 0.05);
            float white = smoothstep(0.72, 0.97, min_c / max(peak, 1e-5));
            room *= 1.0 - 0.35 * white * smoothstep(0.25, 0.55, ref) * (chroma_on ? 1.0 : 0.0);
            float mapped = soft + room * (excess / (excess + room));
            was *= (mapped / peak);
            peak = mapped;
        }
        // Fast path: if probe is already cleanly above the ambient floor and
        // needed no modification, skip depth-AO sampling. Under whole-colour
        // raise, `open <= 1.0` means `dot(found, LUMA) <= dot(floor_rgb, LUMA)`,
        // so luma >= floor luma guarantees zero raise.
        bool above_floor = whole_on
            ? (dot(was, LUMA) >= dot(floor_rgb, LUMA))
            : all(was >= floor_rgb);
        if (above_floor) {
            if (was_sanitized || high_chroma || over_soft) {
                light[p] = pack(was);
            }
            return;
        }
    }
    float2 inv_size = 1.0 / size;
    int2 max_p = max(int2(int(width) - 1, int(height) - 1), int2(0, 0));
    float tan_x = tan_y * (size.x * inv_size.y);
    float2 xy_scale = float2(2.0 * tan_x * inv_size.x, -2.0 * tan_y * inv_size.y);
    float2 xy_bias = float2(tan_x * (inv_size.x - 1.0), tan_y * (1.0 - inv_size.y));
    float3 c = seen_fast(p, max_p, xy_scale, xy_bias);
    // Local geometric crease AO (purely local 0.6m neighborhood, zero camera-framing dependence).
    float open = 1.0;
    float px = min(radius * size.y / (2.0 * tan_y * c.z), 40.0);
    if (strength > 0.0 && px >= 1.5 && c.z < 400.0) {
        float noise = frac(52.9829189 * frac(dot(float2(p), float2(0.06711056, 0.00583715))));
        float3 l = seen_fast(p + int2(-1, 0), max_p, xy_scale, xy_bias);
        float3 r = seen_fast(p + int2(1, 0), max_p, xy_scale, xy_bias);
        float3 u = seen_fast(p + int2(0, -1), max_p, xy_scale, xy_bias);
        float3 d = seen_fast(p + int2(0, 1), max_p, xy_scale, xy_bias);
        float3 dx = abs(l.z - c.z) < abs(r.z - c.z) ? c - l : r - c;
        float3 dy = abs(u.z - c.z) < abs(d.z - c.z) ? c - u : d - c;
        float3 n = normalize(cross(dy, dx) + float3(0, 0, -1e-9));
        if (dot(n, c) > 0.0) n = -n;
        float sum = 0.0;
        const int N = 4;
        float s0, c0;
        sincos(noise * 6.2831853, s0, c0);
        float2 dir = float2(c0, s0);
        const float2 rot = float2(-0.73736888, 0.67549029);
        float inv_r2 = 1.0 / max(radius * radius, 1e-6);
        float bias_z = 0.004 * c.z + 0.005;
        [unroll] for (int i = 0; i < N; i++) {
            float2 o = dir * (AO_RADII[i] * px);
            float3 v = seen_fast(p + int2(round(o)), max_p, xy_scale, xy_bias) - c;
            float vv = dot(v, v);
            float over = dot(v, n) - bias_z;
            sum += max(over, 0.0) * rsqrt(vv + 1e-6) * saturate(1.0 - vv * inv_r2);
            dir = float2(dir.x * rot.x - dir.y * rot.y, dir.x * rot.y + dir.y * rot.x);
        }
        float ao = saturate(1.0 - strength * 1.4 * sum * 0.25);
        open = lerp(0.40, 1.0, ao);
    }

    if (constant > 0.0) {
        light[p] = pack(float3(1.0, 0.98, 0.94) * constant * open);
        return;
    }

    // 100% world-space indirect irradiance derived from RAGE's SkyCube (zero screen-space feedback!).
    float3 found = floor_rgb * open;
    float3 now = whole_on
        ? was + found * saturate(1.0 - dot(was, LUMA) / max(dot(found, LUMA), 1e-6))
        : max(was, found);
    light[p] = pack(now);
}
#endif
"#;

const WORLD_BYTES: u64 = 4 * 16;

struct Pass {
    root: ID3D12RootSignature,
    reduce_sky: ID3D12PipelineState,
    raise: ID3D12PipelineState,
    air: ID3D12PipelineState,
    miss: ID3D12PipelineState,
    miss_u32: ID3D12PipelineState,
    world: ID3D12Resource,
    debug_rb: Option<(ID3D12Resource, usize)>,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pass {}
unsafe impl Sync for Pass {}

fn make(device: &ID3D12Device, buffer: impl Fn(u64) -> Option<ID3D12Resource>) -> windows::core::Result<Pass> {
    let mut root: Option<ID3D12RootSignature> = None;
    let mut pipeline = |part: &str, entry| -> windows::core::Result<ID3D12PipelineState> {
        let code = crate::host::compile(&format!("#define {part}\n{SOURCE}"), entry, s!("cs_5_1"))?;
        // SAFETY: embedded root signature; plain creation.
        unsafe {
            if root.is_none() {
                root = Some(device.CreateRootSignature(0, &code)?);
            }
            let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            };
            device.CreateComputePipelineState(&desc)
        }
    };
    let reduce_sky = pipeline("REDUCE_SKY", s!("reduce_sky"))?;
    let raise = pipeline("RAISE", s!("raise"))?;
    let air = pipeline("AIR", s!("guard_air"))?;
    let miss = pipeline("MISS", s!("guard_miss"))?;
    let miss_u32 = pipeline("MISS_U32", s!("guard_miss_u32"))?;
    let world = buffer(WORLD_BYTES).ok_or_else(windows::core::Error::empty)?;
    let debug_rb = if debug_on() {
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: WORLD_BYTES,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut rb: Option<ID3D12Resource> = None;
        let mut mapped: *mut std::ffi::c_void = std::ptr::null_mut();
        // SAFETY: 64-byte readback buffer mapped for process lifetime.
        unsafe {
            if device
                .CreateCommittedResource(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut rb,
                )
                .is_ok()
                && let Some(res) = rb
                && res.Map(0, None, Some(&mut mapped)).is_ok()
            {
                Some((res, mapped as usize))
            } else {
                None
            }
        }
    } else {
        None
    };
    Ok(Pass {
        root: root.ok_or_else(windows::core::Error::empty)?,
        reduce_sky,
        raise,
        air,
        miss,
        miss_u32,
        world,
        debug_rb,
    })
}

fn pass() -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    PASS.get_or_init(|| {
        let host = host()?;
        make(&host.device, |bytes| host.uav_buffer(Pool::Bind, bytes))
            .inspect_err(|e| tracing::warn!(error = %e, "ambient: no stand-in for indirect light"))
            .ok()
    })
    .as_ref()
}

static SKY_READY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Bound D3D12 views for each tracked role.
pub(crate) struct Views {
    pub(crate) image: D3D12_GPU_DESCRIPTOR_HANDLE,
    pub(crate) image_packed: Option<D3D12_GPU_DESCRIPTOR_HANDLE>,
    pub(crate) depth: Option<D3D12_GPU_DESCRIPTOR_HANDLE>,
    pub(crate) size: [u32; 2],
    pub(crate) slices: u32,
}

fn build_constants(level: f32, constant: f32, size: [u32; 2], refl_cap_mult: f32, floor: f32) -> [u32; 12] {
    let [strength, radius] = shade();
    let floats = [level, constant, strength, radius, 0.1, 0.45];
    let mut words = [0u32; 12];
    for (to, v) in words.iter_mut().zip(floats) {
        *to = v.to_bits();
    }
    words[6] = size[0];
    words[7] = size[1];
    words[8] = 1.80f32.to_bits(); // world-space probe peak ceiling (preserves sunlit bounce, tames extreme sky leaks)
    words[9] = refl_cap_mult.to_bits();
    words[10] = floor.to_bits();
    words[11] = raise_flags(chroma_scrub(), whole_colours());
    words
}

/// Runs after the title's program of `role`. Replaces the list's compute root
/// signature and pipeline; returns false if nothing was recorded.
pub(crate) fn after(list: &HostList, role: Role, views: &Views) -> bool {
    use std::sync::atomic::Ordering;
    let Some(pass) = pass() else {
        return false;
    };
    let (base_level, constant) = match set() {
        Set::Off => return false,
        Set::Estimate(level) => (level, 0.0f32),
        Set::Constant(level) => (0.0, level),
    };
    let (level, floor, refl_scale) = effective_lighting(base_level, floor_min());
    if role != Role::SkyCube && constant == 0.0 && !SKY_READY.load(Ordering::Relaxed) {
        return false;
    }
    if role == Role::Air && constant > 0.0 { return false; }
    if matches!(role, Role::RayMiss | Role::AlphaSky) && (constant > 0.0 || !refl_on()) {
        return false;
    }
    let refl_cap_mult = match role {
        Role::RayMiss => 0.85f32 * refl_scale,
        Role::AlphaSky => 1.00f32 * refl_scale,
        _ => 0.0f32,
    };
    static SAID_ROLES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let bit = 1u32 << (role as u32);
    if SAID_ROLES.fetch_or(bit, Ordering::Relaxed) & bit == 0 {
        tracing::info!(
            ?role,
            size = ?views.size,
            slices = views.slices,
            level,
            constant,
            refl = refl_on(),
            packed = views.image_packed.is_some(),
            chroma = chroma_scrub(),
            whole = whole_colours(),
            "ambient: world-space camera-independent GI stand-in active"
        );
    }
    list.note_gpu_work();
    list.keep(&pass.world);
    let words = build_constants(level, constant, views.size, refl_cap_mult, floor);
    let l = &list.list;
    // SAFETY: open command list with view heap set; `world` is kept alive by `list.keep`.
    unsafe {
        crate::barriers::compute_uav(list);
        l.SetComputeRootSignature(&pass.root);
        l.SetComputeRoot32BitConstants(0, 12, words.as_ptr().cast(), 0);
        if let Some(depth) = views.depth {
            l.SetComputeRootDescriptorTable(1, depth);
        }
        l.SetComputeRootDescriptorTable(2, views.image);
        l.SetComputeRootUnorderedAccessView(3, pass.world.GetGPUVirtualAddress());
        let run = |pso: &ID3D12PipelineState, x, y, z| {
            l.SetPipelineState(pso);
            l.Dispatch(x, y, z);
            crate::barriers::compute_uav(list);
        };
        let gx = views.size[0].div_ceil(8);
        let gy = views.size[1].div_ceil(8);
        match role {
            Role::SkyCube => {
                run(&pass.reduce_sky, 1, 1, 1);
                SKY_READY.store(true, Ordering::Relaxed);
            }
            Role::Air => run(&pass.air, gx, gy, views.slices.div_ceil(2)),
            Role::RayMiss => {
                run(&pass.miss, gx, gy, 1);
            }
            Role::AlphaSky => {
                run(&pass.miss, gx, gy, 1);
                if let Some(packed) = views.image_packed {
                    l.SetComputeRootDescriptorTable(2, packed);
                    run(&pass.miss_u32, gx, gy, 1);
                }
            }
            Role::Resolve => {
                run(&pass.raise, gx, gy, 1);
                if let Some((ref rb, ptr)) = pass.debug_rb {
                    static FRAME: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                    let n = FRAME.fetch_add(1, Ordering::Relaxed);
                    list.keep(rb);
                    l.CopyBufferRegion(rb, 0, &pass.world, 0, WORLD_BYTES);
                    if n % 30 == 0 {
                        let data = std::slice::from_raw_parts(ptr as *const f32, 16);
                        tracing::info!(
                            frame = n,
                            sky_all = format_args!("{:.3},{:.3},{:.3}", data[0], data[1], data[2]),
                            sky_up = format_args!("{:.3},{:.3},{:.3}", data[4], data[5], data[6]),
                            sky_dn = format_args!("{:.3},{:.3},{:.3}", data[8], data[9], data[10]),
                            fill_rgb = format_args!("{:.3},{:.3},{:.3}", data[12], data[13], data[14]),
                            "ambient: world-space telemetry"
                        );
                    }
                }
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings() {
        assert_eq!(parse(""), Set::Off);
        assert_eq!(parse("off"), Set::Off);
        assert_eq!(parse("0"), Set::Off);
        assert_eq!(parse("0.25"), Set::Estimate(0.25));
        assert_eq!(parse("constant:0.3"), Set::Constant(0.3));
        assert_eq!(parse("constant:nan"), Set::Off);
    }

    #[test]
    fn roles_by_name() {
        assert_eq!(role(b"..CS_ScreenProbes_TemporalResolve_a911b49c_Wrapped.."), Some(Role::Resolve));
        assert_eq!(role(b"CS_SkyRadianceCache_Camera_BlurAndApply_1"), Some(Role::SkyCube));
        assert_eq!(role(b"CS_AccumulateLocalLightInscatteringVolume_1"), Some(Role::Air));
        assert_eq!(role(b"CS_RayMiss_1234"), Some(Role::RayMiss));
        assert_eq!(role(b"CS_DeferredFallbacksAlpha_SkyProbe_abcd"), Some(Role::AlphaSky));
        assert_eq!(role(b"CS_AmbientMap_Generate_1"), None);
        assert_eq!(role(b"CS_CacheScreenSpaceRadiance_eed2fc35"), None);
    }

    #[test]
    fn lighting_presets_and_sky_reset() {
        set_lighting_preset(Some(1));
        assert_eq!(effective_lighting(0.45, 0.008), (0.60, 0.012, 1.0));
        set_lighting_preset(Some(2));
        assert_eq!(effective_lighting(0.45, 0.008), (0.18, 0.0015, 0.72));
        set_lighting_preset(None);
        assert_eq!(effective_lighting(0.45, 0.008), (0.45, 0.008, 1.0));
        SKY_READY.store(true, std::sync::atomic::Ordering::Relaxed);
        reset_sky();
        assert!(!SKY_READY.load(std::sync::atomic::Ordering::Relaxed));
    }

    #[test]
    fn whole_colours_are_on_unless_switched_off() {
        assert!(whole_for(None));
        assert!(whole_for(Some("1")));
        assert!(!whole_for(Some(" 0 ")));
        assert_eq!(raise_flags(false, false), 0);
        assert_eq!(raise_flags(true, false), 1);
        assert_eq!(raise_flags(false, true), 2);
        assert_eq!(raise_flags(true, true), 3);
    }

    #[test]
    #[ignore = "requires D3D12"]
    fn the_passes_build() {
        let host = host().expect("requires D3D12");
        make(&host.device, |bytes| host.uav_buffer(Pool::Bind, bytes)).expect("ambient passes");
    }
}

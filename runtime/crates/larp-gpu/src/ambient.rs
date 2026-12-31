//! A stand-in for the indirect light the title traces rays for.
//!
//! With the ray-tracing structure builder off (`crate::pipeline::builder_runs`)
//! the title's rays find nothing. Its program that resolves the diffuse light
//! of its screen probes (`CS_ScreenProbes_TemporalResolve_*`) then leaves the
//! sky's light outdoors, nothing indoors (walls are black where no lamp or
//! sun reaches) and, in blocks of the picture's tiles, what the probes'
//! memory held. Right after that program the light is raised to an estimate
//! and bounded by a multiple of it.
//!
//! That a stand-in can be put there, and in which of the program's images,
//! is beloooo's find (VIctory-Belobug-AMD, 06031237, 4f45ab88, cd9f78ce,
//! GPL-3.0-or-later), which puts a constant there, shaded in creases from the
//! scene's depth. The estimate here is worked out from the frame instead, so
//! it follows the hour, the room and its lamps by itself: the light the
//! visible surfaces send out (the title keeps it for its own screen traces:
//! `CS_CacheScreenSpaceRadiance`, the frame before) is averaged in 64x36
//! cells, and every point gets the mean of the cells weighted by the share of
//! its surroundings they cover, as a directional value (first-order harmonics
//! at 160x90 points, taken between them by depth).
//!
//! What it assumes: what is not on screen sends out what is (with a slow
//! mean of the last seconds, so that turning into a dark corner is not black
//! at once). No occlusion but the creases'.
//!
//! With the builder running the title's rays find something and its traced
//! diffuse light is its own; but while the structures its rays walk are
//! partly wrong, that light flickers and goes black indoors (walls and
//! ceilings under lit lamps). `LARP_AMBIENT_RT=<least>,<most>` (off by
//! default, [`rt_band`]) keeps the diffuse stand-in on with rays too, and
//! keeps what the resolve left between `least` and `most` times the
//! estimate (`LARP_AMBIENT`'s share: without one, or with a constant,
//! the band does nothing); reflections and the air stay the title's then,
//! and `LARP_PROBE_NEUTRAL` does not replace the traced light.
//! From avatarmanz/VIctory-7900XTX 77137b9 and 126acb3 (GPL-3.0-or-later),
//! which ships it at 0.7,1.5.
//!
//! `LARP_AMBIENT`:
//! - unset or `0`/`off`: the title's own output.
//! - a number: that share of the estimate (1: all of it).
//! - `constant:<level>`: the constant, as beloooo's fork has it.
//!
//! `LARP_PROBE_NEUTRAL=<level>` replaces diffuse screen-probe light with
//! neutral irradiance (positive finite, capped at 2; unset/0: unchanged).
//! This opt-in workaround removes stale flashing colour and valid indirect
//! colour alike. It follows only direct, nonempty diffuse resolves, requires
//! the existing stand-in to be enabled, and does not read depth or UI pixels.
//!
//! `LARP_AMBIENT_SCENE=<multiple>` (live `scene=`; unset or `0`: off, as
//! before) bounds the two light levels that are otherwise absolute, the
//! neutral fill and the `night` floor, by that multiple of the scene's slow
//! mean light (what the visible surfaces send out, averaged over a second or
//! two; [`scene`]). Both are in the probes' own units, which the title then
//! scales by its lux compression and its auto exposure: a constant that is a
//! soft fill at noon is a white sheet at night ([`scene`] has the numbers).
//! `LARP_AMBIENT_SCENE_DAY=<mean>` (live `scene_day=`) lets go of that bound
//! in bright scenes ([`scene_day`]), `LARP_AMBIENT_GLOSS_DAY` (`gloss_day=`)
//! of the one on glossy surfaces.
//! `LARP_AMBIENT_SHAPE=<share>` (0 to 2; live `shape=`; unset or `0`: off, as
//! before) gives that bounded neutral fill form in dark scenes, where it is
//! most of what is seen: creases, less light away from what is lit, a little
//! of the lamps' colour; nowhere brighter than the flat fill ([`shape`]).
//! `LARP_AMBIENT_GLOSS=<multiple>` (live `gloss=`; unset or `0`: off, as
//! before) keeps the sky that glossy surfaces reflect, for want of rays that
//! find the room, near the light of the room ([`gloss`]).
//! `LARP_AMBIENT_DIAG=1` logs, every 5 s, what the resolve's stand-in did and
//! what the light image held before and after it ([`diag_on`]).
//!
//! `LARP_AMBIENT_SHADE=<strength>,<radius in metres>` sets the creases.
//! `LARP_AMBIENT_ONCE=1`: one bounce of the title's own light, without the
//! stand-in's light coming back to it ([`once`]).
//!
//! The air of a room is lit by the same probes: without rays they hold the
//! sky's light indoors too, a brown veil at sunset. `LARP_AMBIENT_AIR`
//! bounds what the air scatters by a multiple of the light around.
//!
//! Reflections are traced too, at half the picture's size: rays the
//! title's screen-space march resolves (`CS_ResolveScreenSpace`) take the
//! light seen on screen; the others go to the structures, find nothing, and
//! `CS_RayMiss` gives each the sky's light from the sky's cube maps (in a
//! cutscene frame, capture haze2: 10 to 30 against 0.01 to 0.1 for the room
//! the eyes and floors are in, and blue). `LARP_AMBIENT_SPECULAR` puts in,
//! right after that program, the same estimate taken along the reflected
//! direction ([`Role::Miss`]); the screen-space resolve that comes next
//! still writes what it found over it.

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering as AtomicOrdering};

use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::s;

use crate::host::{HostList, host};

/// larp never builds the title's ray-tracing structures (LARP_RT_MISS): its rays find nothing.
fn builder_runs() -> bool {
    false
}

/// Programs of the title the stand-in follows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Role {
    /// Resolves the diffuse light.
    Resolve,
    /// Keeps the light visible surfaces send out.
    Radiance,
    /// Adds the lamps' light to what the air scatters (the last program
    /// that writes that volume before it is summed up along the view).
    Air,
    /// Gives the reflection rays that found nothing the sky's light
    /// (`CS_RayMiss`, not `CS_RayMiss_Volumetrics` nor the screen probes').
    Miss,
}

/// The program's part in this, by its name in the container.
pub(crate) fn role(container: &[u8]) -> Option<Role> {
    let has = |name: &[u8]| container.windows(name.len()).any(|w| w == name);
    if has(b"CS_ScreenProbes_TemporalResolve") {
        Some(Role::Resolve)
    } else if has(b"CS_CacheScreenSpaceRadiance") {
        Some(Role::Radiance)
    } else if has(b"CS_AccumulateLocalLightInscatteringVolume") {
        Some(Role::Air)
    } else if is_miss(container) {
        Some(Role::Miss)
    } else {
        None
    }
}

/// `CS_RayMiss_` and the eight hex digits of a variant's hash.
fn is_miss(container: &[u8]) -> bool {
    const NAME: &[u8] = b"CS_RayMiss_";
    container.windows(NAME.len() + 9).any(|w| {
        w.starts_with(NAME) && w[NAME.len()..NAME.len() + 8].iter().all(u8::is_ascii_hexdigit) && w[NAME.len() + 8] == b'_'
    })
}

/// Where the resolve writes the diffuse light (R9G9B9E5 as 32-bit integers)
/// and reads the scene's depth, and where the other writes the light of
/// visible surfaces: root parameter and place in its table, in dwords.
pub(crate) const LIGHT: (u8, u32) = (1, 176);
pub(crate) const DEPTH: (u8, u32) = (0, 464);
/// Where the resolve writes the light glossy surfaces reflect, packed as the
/// diffuse is, and unpacked, and its history (`shaders/replace/`
/// `34fb51b8a0312e82.compute.hlsl`, `uavTab1_608`, `_800` and `_768`: bytes);
/// then the same for a pixel's second reflecting layer, a clear coat, wetness
/// or light through skin and cloth (`_640` packed, `_672` unpacked), which kept
/// the sky at tens of times the room's light (nomesh-lowspec, sazory28).
pub(crate) const GLOSS: [(u8, u32); 5] = [(1, 152), (1, 200), (1, 192), (1, 160), (1, 168)];
pub(crate) const RADIANCE: (u8, u32) = (1, 16);
/// Where the light the air scatters is.
pub(crate) const AIR: (u8, u32) = (1, 32);
/// Where the miss program writes the reflected light (R11G11B10, half the
/// picture's size) and where it reads the depth it is given (a 32-bit depth
/// of the picture's size).
pub(crate) const MISS_LIGHT: (u8, u32) = (1, 104);
pub(crate) const MISS_DEPTH: (u8, u32) = (0, 1000);
/// The miss program's first root constant: which surfaces its rays are of.
pub(crate) const MISS_OPAQUE: u32 = 0;
pub(crate) const MISS_ALPHA: u32 = 1;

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

fn set_cell() -> &'static Mutex<Set> {
    static SET: OnceLock<Mutex<Set>> = OnceLock::new();
    SET.get_or_init(|| Mutex::new(parse(&std::env::var("LARP_AMBIENT").unwrap_or_default())))
}

/// The lighting preset chosen live in the F10 settings menu: 0 follows
/// `ambient-live.txt` (and `LARP_AMBIENT` / `LARP_AMBIENT_NIGHT`), 1 is Day /
/// indoor, 2 is Night / contrast. The live file's `preset_day=` and
/// `preset_night=` lines hold each pair as `<ambient>,<night>` (defaults
/// `6,0.9` and `1,0.01`), read again whenever the file changes.
static PRESET: AtomicU8 = AtomicU8::new(0);
static PRESET_DAY: [AtomicU32; 2] = [AtomicU32::new(6.0f32.to_bits()), AtomicU32::new(0.9f32.to_bits())];
static PRESET_NIGHT: [AtomicU32; 2] = [AtomicU32::new(1.0f32.to_bits()), AtomicU32::new(0.01f32.to_bits())];

fn preset_pair(preset: u8) -> Option<&'static [AtomicU32; 2]> {
    match preset {
        1 => Some(&PRESET_DAY),
        2 => Some(&PRESET_NIGHT),
        _ => None,
    }
}

fn preset_ambient(preset: u8) -> Option<Set> {
    let level = f32::from_bits(preset_pair(preset)?[0].load(AtomicOrdering::Relaxed));
    Some(if level > 0.0 { Set::Estimate(level) } else { Set::Off })
}

fn preset_night(preset: u8) -> Option<f32> {
    Some(f32::from_bits(preset_pair(preset)?[1].load(AtomicOrdering::Relaxed)))
}

/// F10 settings option `lighting_preset`: `None`/0 follows `ambient-live.txt`
/// (the launcher's profile), 1 is Day / indoor, 2 is Night / contrast. Takes
/// effect at once; the live file keeps updating the base values underneath.
pub fn set_lighting_preset(choice: Option<u8>) {
    let preset = match choice {
        Some(1) => 1,
        Some(2) => 2,
        _ => 0,
    };
    PRESET.store(preset, AtomicOrdering::Relaxed);
    match preset_pair(preset) {
        Some(pair) => {
            let ambient = f32::from_bits(pair[0].load(AtomicOrdering::Relaxed));
            let night = f32::from_bits(pair[1].load(AtomicOrdering::Relaxed));
            let name = if preset == 1 { "day / indoor" } else { "night / contrast" };
            tracing::info!(preset = name, ambient, night, "ambient lighting preset: updated live from F10 menu");
        }
        None => {
            let base = *set_cell().lock().unwrap_or_else(|e| e.into_inner());
            let night = f32::from_bits(night_cell().load(AtomicOrdering::Relaxed));
            tracing::info!(?base, night, "ambient lighting preset: following ambient-live.txt (updated live from F10 menu)");
        }
    }
}

fn parse_preset_pair(spec: &str) -> Option<(f32, f32)> {
    let (ambient, night) = spec.split_once(',')?;
    let ambient = match ambient.trim().to_ascii_lowercase().as_str() {
        "off" | "0" | "0.0" => Some(0.0),
        _ => ambient.trim().parse::<f32>().ok().filter(|v| v.is_finite() && *v > 0.0),
    }?;
    let night = night.trim().parse::<f32>().ok().filter(|v| v.is_finite() && *v >= 0.0)?;
    Some((ambient, night))
}

fn set_live_preset_pair(pair: &[AtomicU32; 2], spec: &str, name: &str) {
    match parse_preset_pair(spec) {
        Some((ambient, night)) => {
            pair[0].store(ambient.to_bits(), AtomicOrdering::Relaxed);
            pair[1].store(night.to_bits(), AtomicOrdering::Relaxed);
            tracing::info!(preset = name, ambient, night, "ambient lighting preset values: updated live");
        }
        None => tracing::warn!(preset = name, spec, "ambient lighting preset: expected <ambient>,<night> (for example 6,0.9), not used"),
    }
}

fn set() -> Set {
    if let Some(set) = preset_ambient(PRESET.load(AtomicOrdering::Relaxed)) {
        return set;
    }
    *set_cell().lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn set_live(spec: &str) {
    let parsed = parse(spec);
    *set_cell().lock().unwrap_or_else(|e| e.into_inner()) = parsed;
    tracing::info!(?parsed, "ambient stand-in: updated live from F1 menu");
}

/// Whether the stand-in runs after the title's program of `role`: set, and
/// the title's rays find nothing; or, with them, the band asked for, the
/// estimate on and the program one of the diffuse light's ([`runs`]). With
/// no stand-in set the builder is not asked (asking it can make its
/// pipelines).
pub(crate) fn on(role: Role) -> bool {
    watch_live();
    let set = set();
    if set == Set::Off && specular().is_none() {
        return false;
    }
    let builder = builder_runs();
    runs(role, true, matches!(set, Set::Estimate(_)), builder, builder && band_now().is_some())
}

/// `LARP_AMBIENT_LIVE=<file>` (larp port): the file is read again whenever it
/// changes (a thread of ours looks every half second), its `key=value` lines
/// setting the stand-in while the title runs: `ambient` (as `LARP_AMBIENT`;
/// `0`: off), `once`, `chroma` (`1`: on), `air`, `specular`, `hue`, `self`,
/// `calm`, `knee`, `least`, `most`, `night`, `scene`, `shape`, `gloss`, `whole` (as their variables). For trying
/// settings without a restart.
/// The trimmed value of an explicit `skip=` line in `ambient-live.txt`, if present.
fn live_skip_line(text: &str) -> Option<&str> {
    text.lines().find_map(|line| {
        line.split_once('=')
            .filter(|(key, _)| key.trim() == "skip")
            .map(|(_, value)| value.trim())
    })
}

fn watch_live() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let Some(path) = std::env::var_os("LARP_AMBIENT_LIVE").filter(|p| !p.is_empty()) else {
            return;
        };
        let path = std::path::PathBuf::from(path);
        let made = std::thread::Builder::new().name("larp-ambient-live".into()).spawn(move || {
            let mut seen = None;
            let mut live_skip_was_set = false;
            loop {
                let stamp = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
                if stamp.is_some() && stamp != seen {
                    seen = stamp;
                    if let Ok(text) = std::fs::read_to_string(&path) {
                        // `skip=<hash>,...`: optional live override (test builds). When the
                        // key is absent, LARP_SKIP_PIPELINES remains in effect; only clear an
                        // override this file set earlier.
                        let skip = live_skip_line(&text);
                        if skip.is_some() || live_skip_was_set {
                            crate::pipeline::set_live_skips(skip.unwrap_or(""));
                            live_skip_was_set = skip.is_some();
                        }
                        for line in text.lines() {
                            let Some((key, value)) = line.split_once('=') else { continue };
                            let value = value.trim();
                            match key.trim() {
                                "ambient" => {
                                    // The file wins over the variable from here on: say so once,
                                    // since a launcher's LARP_AMBIENT then no longer counts.
                                    static TOLD: std::sync::Once = std::sync::Once::new();
                                    let env = std::env::var("LARP_AMBIENT").unwrap_or_default();
                                    if parse(&env) != parse(value) {
                                        TOLD.call_once(|| {
                                            tracing::warn!(
                                                file = value,
                                                variable = %env,
                                                "ambient= in LARP_AMBIENT_LIVE overrides LARP_AMBIENT"
                                            );
                                        });
                                    }
                                    set_live(value);
                                }
                                "once" => set_once_live(value == "1"),
                                "air" => set_air_live(value),
                                "specular" => set_specular_live(value),
                                "chroma" => set_chroma_scrub_live(value == "1"),
                                "whole" => set_whole_live(value != "0"),
                                "hue" => set_hue_live(value),
                                "self" => set_self_live(value),
                                "calm" => set_calm_live(value),
                                "knee" => set_knee_live(value),
                                "night" => set_night_live(value),
                                "preset_day" => set_live_preset_pair(&PRESET_DAY, value, "day / indoor"),
                                "preset_night" => set_live_preset_pair(&PRESET_NIGHT, value, "night / contrast"),
                                "scene" => set_scene_live(value),
                                "scene_day" => set_scene_day_live(value),
                                "shape" => set_shape_live(value),
                                "gloss" => set_gloss_live(value),
                                "gloss_day" => set_gloss_day_live(value),
                                "evsoft" => crate::planes::set_exposure_soft_live(value),
                                "least" | "most" => set_bound_live(key.trim(), value),
                                "neutral" => set_neutral_live(value),
                                "raymiss" => {
                                    raymiss_keep_cell().store(value == "1", AtomicOrdering::Relaxed);
                                    tracing::info!(keep = value == "1", "reflections' miss program: updated live");
                                }
                                "replaced" => {
                                    miss_replaced_cell().store(value != "0", AtomicOrdering::Relaxed);
                                    tracing::info!(on = value != "0", "reflections' miss program left out where the stand-in replaces it: updated live");
                                }
                                _ => {}
                            }
                        }
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
        });
        if let Err(e) = made {
            tracing::warn!(error = %e, "no thread to read LARP_AMBIENT_LIVE");
        }
    });
}

fn raymiss_keep_cell() -> &'static AtomicBool {
    static KEEP: OnceLock<AtomicBool> = OnceLock::new();
    KEEP.get_or_init(|| AtomicBool::new(std::env::var_os("LARP_RAYMISS_KEEP").is_some_and(|v| v == "1")))
}

/// Whether the reflections' miss program is left out for opaque and
/// transparent surfaces (`crate::draw`'s `sky_miss_left_out`): yes unless
/// `LARP_RAYMISS_KEEP=1` or `raymiss=1` in `LARP_AMBIENT_LIVE`; and run
/// with `gloss=` set but the stand-in off (`ambient=0`), as [`miss_left_out`]
/// says.
pub(crate) fn skip_sky_miss() -> bool {
    watch_live();
    miss_left_out(raymiss_keep_cell().load(AtomicOrdering::Relaxed), gloss(), stand_in_off())
}

/// Whether the miss program is left out, from what it depends on. A profile
/// with `gloss=` leaves it out because the bound cleans its images in its
/// place. The bound comes from the scene's mean light, which only the
/// stand-in keeps up to date: with that off there is nothing to clean them
/// with, so the program runs and `ambient=0` shows the title's own light.
fn miss_left_out(keep: bool, gloss: f32, stand_in_off: bool) -> bool {
    !keep && !(gloss > 0.0 && stand_in_off)
}

/// Whether no stand-in is set at all (`ambient=0`, no `specular=`): [`on`] is
/// false for every role, and the scene's mean light is no longer kept.
fn stand_in_off() -> bool {
    set() == Set::Off && specular().is_none()
}

fn miss_replaced_cell() -> &'static AtomicBool {
    static ON: OnceLock<AtomicBool> = OnceLock::new();
    // Off unless asked (`LARP_RAYMISS_REPLACED=1`, or `replaced=1` live): the
    // stand-in leaves the sky's texels as they were, and with the program
    // left out nothing writes them again, so they keep the sky of the first
    // frames (a sunset's orange), which the title's resolve then spreads in
    // patches over cars and bins after the camera moves (7/12). No gain
    // measured against running the program (16.8 img/s either way).
    ON.get_or_init(|| AtomicBool::new(std::env::var_os("LARP_RAYMISS_REPLACED").is_some_and(|v| v == "1")))
}

/// Whether a kept miss program (`raymiss=1`) of opaque or transparent surfaces
/// may be left out when the reflections' stand-in records in its place
/// (`crate::draw`): with no share of the title's sky kept (`specular=<share>`
/// or `<share>,0`), the stand-in writes every texel but the sky's from its own
/// estimate (`reflect_light`: `lerp(found, was, 0)`), so the program's ~3 ms a
/// frame on a GTX 1080 (960x540) bought nothing but the sky's texels, which
/// keep what the screen-space passes found, as with `raymiss=0`. On unless
/// `LARP_RAYMISS_REPLACED=0` or `replaced=0` in `LARP_AMBIENT_LIVE`.
pub(crate) fn miss_replaced() -> bool {
    watch_live();
    miss_replaced_cell().load(AtomicOrdering::Relaxed) && matches!(specular(), Some(s) if s.sky == 0.0)
}

/// [`on`] from what it depends on: `any` stand-in set, the diffuse one an
/// `estimate`, the `builder` running, the `band` asked for. Frames where the
/// builder rests count as frames without rays, as for `LARP_AMBIENT`.
fn runs(role: Role, any: bool, estimate: bool, builder: bool, band: bool) -> bool {
    if builder {
        band && estimate && matches!(role, Role::Resolve | Role::Radiance)
    } else {
        any
    }
}

/// With ray tracing (`LARP_AMBIENT_RT=<least>,<most>`; unset: off, the
/// title's own light whenever the builder runs): the diffuse light the
/// title's resolve leaves is kept between `least` and `most` times the
/// estimate, its detail inside the band, its swings and black rooms not.
/// The estimate is `LARP_AMBIENT`'s share (`victory play` sets 0.8): with
/// it unset or a constant, the band does nothing, and says so once.
/// (77137b9's third field, a share of its own, is not taken.)
#[derive(Clone, Copy, PartialEq, Debug)]
struct Band {
    least: f32,
    most: f32,
}

/// What `LARP_AMBIENT_RT` is when only `LARP_AB` names it.
#[cfg(feature = "diagnostics")]
const BAND: Band = Band { least: 0.7, most: 1.5 };

fn parse_band(set: &str) -> Option<Band> {
    let mut parts = set.split(',').map(|p| p.trim().parse::<f32>().ok().filter(|v| v.is_finite() && *v >= 0.0));
    let least = parts.next().flatten()?;
    // The top is never under the floor; a missing top is four times, as without rays.
    let most = parts.next().flatten().unwrap_or(4.0).max(least).max(1e-3);
    Some(Band { least, most })
}

fn rt_band() -> Option<Band> {
    static SET: OnceLock<Option<Band>> = OnceLock::new();
    *SET.get_or_init(|| {
        let text = std::env::var("LARP_AMBIENT_RT").ok()?;
        let Some(band) = parse_band(&text) else {
            tracing::warn!(set = %text, "LARP_AMBIENT_RT is not <least>,<most>: no band");
            return None;
        };
        if !matches!(set(), Set::Estimate(_)) {
            tracing::warn!("LARP_AMBIENT_RT needs LARP_AMBIENT=<share> (the estimate): no band");
            return None;
        }
        if text.split(',').count() > 2 {
            tracing::warn!(set = %text, "LARP_AMBIENT_RT: only <least>,<most> are taken");
        }
        tracing::info!(least = band.least, most = band.most, "the stand-in keeps the traced indirect light in a band (LARP_AMBIENT_RT)");
        Some(band)
    })
}

/// The band now: with `LARP_AB` naming `LARP_AMBIENT_RT` (diagnostics
/// builds), on and off while the title runs, at its value or 0.7,1.5.
fn band_now() -> Option<Band> {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = None::<bool> {
        return on.then(|| rt_band().unwrap_or(BAND));
    }
    rt_band()
}

/// The multiples of the estimate the title's leftover light is kept
/// between ([`bounds_of`]).
fn bounds() -> (f32, f32) {
    let (least, most) = match band_now() {
        Some(band) => bounds_of(Some(band), builder_runs()),
        None => bounds_of(None, false),
    };
    let set_least = f32::from_bits(least_cell().load(AtomicOrdering::Relaxed));
    let set_most = f32::from_bits(most_cell().load(AtomicOrdering::Relaxed));
    let least = if set_least > 0.0 { set_least } else { least };
    (least, if set_most > 0.0 { set_most.max(least) } else { most })
}

/// `least=` / `most=` of the live file (`LARP_AMBIENT_LEAST`,
/// `LARP_AMBIENT_MOST`; 0 or unset: the band's, 1 and 4 without rays): the
/// floor and top of the title's own light, in multiples of the estimate.
/// A lower top: rooms darker by day (the sky the rays find through walls);
/// a higher one: more of the title's light outdoors.
fn least_cell() -> &'static AtomicU32 {
    static SET: OnceLock<AtomicU32> = OnceLock::new();
    SET.get_or_init(|| AtomicU32::new(parse_factor(&std::env::var("LARP_AMBIENT_LEAST").unwrap_or_default(), 0.0, 1.0e3).to_bits()))
}

fn most_cell() -> &'static AtomicU32 {
    static SET: OnceLock<AtomicU32> = OnceLock::new();
    SET.get_or_init(|| AtomicU32::new(parse_factor(&std::env::var("LARP_AMBIENT_MOST").unwrap_or_default(), 0.0, 1.0e3).to_bits()))
}

fn set_bound_live(which: &str, spec: &str) {
    let val = parse_factor(spec, 0.0, 1.0e3);
    let cell = if which == "least" { least_cell() } else { most_cell() };
    cell.store(val.to_bits(), AtomicOrdering::Relaxed);
    tracing::info!(which, val, "the title's own light kept between multiples of the estimate: updated live");
}

/// With rays and a band, the band's; else at least the estimate and at most
/// four times it.
fn bounds_of(band: Option<Band>, builder: bool) -> (f32, f32) {
    match band {
        Some(b) if builder => (b.least, b.most),
        _ => (1.0, 4.0),
    }
}

/// `LARP_AMBIENT_SPECULAR=<share>[,<sky>]`: reflections whose rays found
/// nothing take `share` of the estimate along the reflected direction
/// instead of the sky's light; `sky` (0 to 1, 0 if not given) of them stays
/// the title's sky, made no brighter than the estimate. Unset or 0: the
/// title's sky.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Specular {
    share: f32,
    sky: f32,
}

fn parse_specular(set: &str) -> Option<Specular> {
    let mut parts = set.split(',').map(|t| t.trim().parse::<f32>().ok().filter(|v| v.is_finite()));
    let share = parts.next().flatten().filter(|v| *v > 0.0)?;
    let sky = parts.next().flatten().map_or(0.0, |v| v.clamp(0.0, 1.0));
    Some(Specular { share, sky })
}

fn specular_cell() -> &'static Mutex<Option<Specular>> {
    static SET: OnceLock<Mutex<Option<Specular>>> = OnceLock::new();
    SET.get_or_init(|| Mutex::new(parse_specular(&std::env::var("LARP_AMBIENT_SPECULAR").unwrap_or_default())))
}

fn specular() -> Option<Specular> {
    *specular_cell().lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn set_specular_live(spec: &str) {
    let parsed = parse_specular(spec);
    *specular_cell().lock().unwrap_or_else(|e| e.into_inner()) = parsed;
    tracing::info!(?parsed, "ambient specular: updated live from F1 menu");
}

fn specular_alpha_cell() -> &'static AtomicBool {
    static ON: OnceLock<AtomicBool> = OnceLock::new();
    ON.get_or_init(|| AtomicBool::new(!std::env::var("LARP_AMBIENT_SPECULAR_ALPHA").is_ok_and(|v| v.trim() == "0")))
}

pub(crate) fn specular_alpha() -> bool {
    specular_alpha_cell().load(AtomicOrdering::Relaxed)
}

pub(crate) fn set_specular_alpha_live(on: bool) {
    specular_alpha_cell().store(on, AtomicOrdering::Relaxed);
    tracing::info!(on, "ambient specular alpha layer: updated live from F1 menu");
}

/// `LARP_AMBIENT_ONCE=1`: the estimate is one bounce of the light the
/// title's own lighting put there, not of the stand-in's too.
///
/// The light the visible surfaces send out (the estimate's source) is that of
/// the frame before, which the stand-in had raised: its own light comes back
/// to it, reflected. With a share `level` of what surfaces send out, and
/// surfaces sending out a share `a` of the light they get (`e` their own),
/// the light settles at `level * e / (1 - level * a)` instead of
/// `level * (a * l + e)`: at 0.8 and walls that send out 0.6, 1.9 times
/// one bounce, more near pale surfaces and lamps (the overexposed rooms).
/// With this switch the raise notes, at the 25 places of each cell that the
/// next keep reads, which share of the light there is the title's own; the
/// keep counts each place's light by that share. Light that is the
/// surface's own (lamps) is counted down as well where the stand-in raised
/// it: shortcut, no albedo to tell the two apart.
fn once_cell() -> &'static AtomicBool {
    static ON: OnceLock<AtomicBool> = OnceLock::new();
    ON.get_or_init(|| AtomicBool::new(std::env::var_os("LARP_AMBIENT_ONCE").is_some_and(|v| v == "1")))
}

fn once() -> bool {
    once_cell().load(AtomicOrdering::Relaxed)
}

pub(crate) fn set_once_live(on: bool) {
    once_cell().store(on, AtomicOrdering::Relaxed);
    tracing::info!(on, "ambient 1-bounce: updated live from F1 menu");
}

fn parse_air(spec: &str) -> f32 {
    spec.trim().parse().ok().filter(|v: &f32| v.is_finite() && *v > 0.0).unwrap_or(0.0)
}

fn air_cell() -> &'static AtomicU32 {
    static SET: OnceLock<AtomicU32> = OnceLock::new();
    SET.get_or_init(|| AtomicU32::new(parse_air(&std::env::var("LARP_AMBIENT_AIR").unwrap_or_default()).to_bits()))
}

/// The most the air scatters, as a multiple of the light around
/// (`LARP_AMBIENT_AIR=<multiple>`; unset or 0: what the title has).
fn air() -> f32 {
    f32::from_bits(air_cell().load(AtomicOrdering::Relaxed))
}

/// Whether the air's stand-in is asked for: off, its pass records nothing,
/// and that is not a failure.
pub(crate) fn air_on() -> bool {
    air() > 0.0
}

pub(crate) fn set_air_live(spec: &str) {
    let val = parse_air(spec);
    air_cell().store(val.to_bits(), AtomicOrdering::Relaxed);
    tracing::info!(val, "ambient fog cap: updated live from F1 menu");
}

fn chroma_scrub_cell() -> &'static AtomicBool {
    static ON: OnceLock<AtomicBool> = OnceLock::new();
    ON.get_or_init(|| AtomicBool::new(chroma_scrub_for(std::env::var_os("LARP_AMBIENT_CHROMA_SCRUB").as_deref())))
}

/// Opt-in chromatic probe-garbage scrub (`LARP_AMBIENT_CHROMA_SCRUB=1`; off
/// by default): drops acid-green and electric-cyan spikes left by unbuilt or
/// stale screen probes on thin foliage edges while preserving neutral daylight,
/// blue sky, coastal/deep water tones, warm lighting, and natural foliage
/// bounce.
fn chroma_scrub() -> bool {
    chroma_scrub_cell().load(AtomicOrdering::Relaxed)
}

pub(crate) fn set_chroma_scrub_live(on: bool) {
    chroma_scrub_cell().store(on, AtomicOrdering::Relaxed);
    tracing::info!(on, "ambient chroma scrub: updated live from F1 menu");
}

fn chroma_scrub_for(env: Option<&std::ffi::OsStr>) -> bool {
    env.is_some_and(|v| v == "1")
}

/// `LARP_AMBIENT_WHOLE` (on by default, `0`: off; live `whole=`): the raise
/// adds the brightness that is missing, whole colours at a time, and leaves
/// the title's own light alone where it is bright enough. Off, it takes the
/// larger of the two for each channel, as before: shade by day then had the
/// sky's blue and green and the sunlit ground's red, a dark red on orange
/// ground.
fn whole_cell() -> &'static AtomicBool {
    static ON: OnceLock<AtomicBool> = OnceLock::new();
    ON.get_or_init(|| AtomicBool::new(whole_for(std::env::var("LARP_AMBIENT_WHOLE").ok().as_deref())))
}

fn whole_for(env: Option<&str>) -> bool {
    env.map(str::trim) != Some("0")
}

fn set_whole_live(on: bool) {
    whole_cell().store(on, AtomicOrdering::Relaxed);
    tracing::info!(on, "ambient raise adds whole colours: updated live");
}

/// The raise's switches as the shader takes them: bit 0 the chroma scrub,
/// bit 1 whole colours.
fn raise_flags(chroma: bool, whole: bool) -> u32 {
    u32::from(chroma) | u32::from(whole) << 1
}

/// A factor from a variable or a live line: empty is `default`, anything
/// not a finite number from 0 to `top` is `default` too.
fn parse_factor(spec: &str, default: f32, top: f32) -> f32 {
    match spec.trim() {
        "" => default,
        s => s.parse().ok().filter(|v: &f32| v.is_finite() && (0.0..=top).contains(v)).unwrap_or(default),
    }
}

/// Without rays the stand-in's light comes back to it: the estimate is made
/// from what the surfaces sent out the frame before, which it had raised.
/// Where surfaces send back a share `a` of it, the light settles at
/// `level * e / (1 - level * a)` and runs away once `level * a` nears 1: on a
/// GTX 1080 (7/12) the inside of the first house went all red at 3.5 (wood and
/// lamps send back most of the red), the canal at night pink at 4.5.
///
/// `LARP_AMBIENT_HUE=<multiple>` (default 1.6; `0`: no bound): no channel of
/// the stand-in's light above that multiple of its luminance, so no colour
/// can run away on its own (warm lamp light is ~1.5, red running away 3+).
fn hue_cell() -> &'static AtomicU32 {
    static SET: OnceLock<AtomicU32> = OnceLock::new();
    SET.get_or_init(|| AtomicU32::new(parse_factor(&std::env::var("LARP_AMBIENT_HUE").unwrap_or_default(), 1.6, 100.0).to_bits()))
}

fn hue() -> f32 {
    f32::from_bits(hue_cell().load(AtomicOrdering::Relaxed))
}

pub(crate) fn set_hue_live(spec: &str) {
    let val = parse_factor(spec, 1.6, 100.0);
    hue_cell().store(val.to_bits(), AtomicOrdering::Relaxed);
    tracing::info!(val, "ambient hue bound: updated live");
}

/// `LARP_AMBIENT_SELF=<share>` (0 to 1, default 0.7; `0`: off): at the 25
/// places of each cell the keep reads, the raise notes the light it left
/// there; the keep takes that share of it back off what the place sends out
/// (no more than the place sends). Places a lamp or the sun lights send out
/// far more than the stand-in put there and keep nearly all of it; places
/// lit by the stand-in alone keep `1 - share` of it. What comes back to the
/// stand-in is then mostly the title's own light: the level can go higher
/// before it runs away. Unlike `once`, which counted every place down by the
/// share of the title's light (nothing at all where the probes' rays are
/// left out), lit places are not taken away.
fn self_cell() -> &'static AtomicU32 {
    static SET: OnceLock<AtomicU32> = OnceLock::new();
    SET.get_or_init(|| AtomicU32::new(parse_factor(&std::env::var("LARP_AMBIENT_SELF").unwrap_or_default(), 0.7, 1.0).to_bits()))
}

fn self_share() -> f32 {
    f32::from_bits(self_cell().load(AtomicOrdering::Relaxed))
}

pub(crate) fn set_self_live(spec: &str) {
    let val = parse_factor(spec, 0.7, 1.0);
    self_cell().store(val.to_bits(), AtomicOrdering::Relaxed);
    tracing::info!(val, "ambient own light taken back: updated live");
}

/// `LARP_AMBIENT_CALM=<share>` (0 to 0.95, default 0.7; `0`: off): the share
/// of each cell's estimate kept from the frames before, the rest from this
/// frame. Made afresh every frame from what is on the screen, the estimate
/// moved with every step (the character covering other cells, the self share
/// of the frame before): on a GTX 1080 (7/12) the light of a house across the
/// canal rose and fell by a quarter in half a second with nothing moving but
/// the trees. At 0.7 a change is two thirds through in three frames.
fn calm_cell() -> &'static AtomicU32 {
    static SET: OnceLock<AtomicU32> = OnceLock::new();
    SET.get_or_init(|| AtomicU32::new(parse_factor(&std::env::var("LARP_AMBIENT_CALM").unwrap_or_default(), 0.7, 0.95).to_bits()))
}

fn calm() -> f32 {
    f32::from_bits(calm_cell().load(AtomicOrdering::Relaxed))
}

pub(crate) fn set_calm_live(spec: &str) {
    let val = parse_factor(spec, 0.7, 0.95);
    calm_cell().store(val.to_bits(), AtomicOrdering::Relaxed);
    tracing::info!(val, "ambient estimate kept from the frames before: updated live");
}

/// `LARP_AMBIENT_KNEE=<light>` (`0`, the default: off): the level is given in
/// full in the dark and less as the scene's slow mean (what the surfaces send
/// out, before the level) grows, half of it where the mean is `knee`. A level
/// that lit the first house at night (6 on a GTX 1080, 7/12) made it far too
/// bright in daylight. For the diffuse light only the floor eases (the top
/// of the title's own light stays whole): outdoors by day a floor of 6 times
/// the estimate was above the title's steady sky light and the light followed
/// what the screen showed while driving.
fn knee_cell() -> &'static AtomicU32 {
    static SET: OnceLock<AtomicU32> = OnceLock::new();
    SET.get_or_init(|| AtomicU32::new(parse_factor(&std::env::var("LARP_AMBIENT_KNEE").unwrap_or_default(), 0.0, 1.0e6).to_bits()))
}

fn knee() -> f32 {
    f32::from_bits(knee_cell().load(AtomicOrdering::Relaxed))
}

pub(crate) fn set_knee_live(spec: &str) {
    let val = parse_factor(spec, 0.0, 1.0e6);
    knee_cell().store(val.to_bits(), AtomicOrdering::Relaxed);
    tracing::info!(val, "ambient level eased in bright scenes: updated live");
}

/// `LARP_AMBIENT_NIGHT=<light>` (`0`, the default: off; live `night=`): the
/// least light the raise leaves anywhere, whatever the screen shows, in the
/// title's units (a luminance), times the creases' shade. For outdoors at
/// night away from lamps, where the estimate is near nothing.
fn night_cell() -> &'static AtomicU32 {
    static SET: OnceLock<AtomicU32> = OnceLock::new();
    SET.get_or_init(|| AtomicU32::new(parse_factor(&std::env::var("LARP_AMBIENT_NIGHT").or_else(|_| std::env::var("LARP_AMBIENT_FLOOR")).unwrap_or_default(), 0.0, 1.0e6).to_bits()))
}

fn night() -> f32 {
    if let Some(night) = preset_night(PRESET.load(AtomicOrdering::Relaxed)) {
        return night;
    }
    f32::from_bits(night_cell().load(AtomicOrdering::Relaxed))
}

pub(crate) fn set_night_live(spec: &str) {
    let val = parse_factor(spec, 0.0, 1.0e6);
    night_cell().store(val.to_bits(), AtomicOrdering::Relaxed);
    tracing::info!(val, "the raise's own floor at night: updated live");
}

/// `LARP_AMBIENT_SCENE=<multiple>` (`0`, the default: off; live `scene=`):
/// the neutral fill (`neutral=`) and the `night` floor are each kept at or
/// under that multiple of the scene's slow mean light (the luminance of what
/// the visible surfaces send out, `SCENE_AT` in the shader, a slower mean
/// than the `knee`'s), on the card, with no read-back.
///
/// Why: both were absolute levels in the probes' units, and the title shows
/// that light times its lux compression `L` and its auto exposure. From the
/// phone measurements (a GTX 1080 Ti, noon and evening) `L * exposure` is
/// 256 * 1.97e-4 = 0.050 at noon and 10.7 * 0.205 = 2.19 in the evening: the
/// same `neutral=2` (or `night=0.9`) is shown some 40 times brighter after
/// dark, a soft fill by day and a white sheet at night (reported on a GTX
/// 1080 Ti: any `ambient` above 0, even 0.000001, turned night white and
/// `ambient=0` alone fixed it, as only the switch, not the share, reaches the
/// neutral pass). The scene's mean is
/// what the title's exposure follows, so a level bounded by it shows at about
/// the same brightness at any hour and in dark rooms by day. With the bound
/// above the constant (bright scenes) nothing changes.
///
/// The fill's own light sent back is taken off as the raise's is (`self`):
/// a room lit by nothing but the fill settles dark instead of feeding itself.
fn scene_cell() -> &'static AtomicU32 {
    static SET: OnceLock<AtomicU32> = OnceLock::new();
    SET.get_or_init(|| AtomicU32::new(parse_factor(&std::env::var("LARP_AMBIENT_SCENE").unwrap_or_default(), 0.0, 1.0e3).to_bits()))
}

fn scene() -> f32 {
    f32::from_bits(scene_cell().load(AtomicOrdering::Relaxed))
}

fn set_scene_live(spec: &str) {
    let val = parse_factor(spec, 0.0, 1.0e3);
    scene_cell().store(val.to_bits(), AtomicOrdering::Relaxed);
    tracing::info!(val, "neutral fill and night floor bounded by the scene's light: updated live");
}

/// `LARP_AMBIENT_SCENE_DAY=<mean>` (`0`, the default: off; live
/// `scene_day=`): the scene's slow mean light at which the bound of `scene` is
/// twice as loose as in the dark; ten times at three times that mean, a tenth
/// looser at a third of it ([`day_share`]).
///
/// Why: the bound was meant to leave daylight alone, but the mean is taken of
/// all that is on screen and without the fill's own light: on a GTX 1060 by
/// noon (`neutral=2`, `scene=6`) the fill was held to 15 to 45 % of its level,
/// and walls out of the sun went as dark as without it (a blue house front
/// nearly black), while at night the bound is what keeps lamps and windows
/// brighter than the fill. Day and night are some 40 times apart in the
/// mean, so a value between them parts the two.
fn scene_day_cell() -> &'static AtomicU32 {
    static SET: OnceLock<AtomicU32> = OnceLock::new();
    SET.get_or_init(|| AtomicU32::new(parse_factor(&std::env::var("LARP_AMBIENT_SCENE_DAY").unwrap_or_default(), 0.0, 1.0e3).to_bits()))
}

fn scene_day() -> f32 {
    f32::from_bits(scene_day_cell().load(AtomicOrdering::Relaxed))
}

fn set_scene_day_live(spec: &str) {
    let val = parse_factor(spec, 0.0, 1.0e3);
    scene_day_cell().store(val.to_bits(), AtomicOrdering::Relaxed);
    tracing::info!(val, "the scene's bound on the fill let go of in bright scenes: updated live");
}

/// `LARP_AMBIENT_GLOSS_DAY=<mean>` (`0`, the default: the shader's own
/// `GLOSS_DAY`; live `gloss_day=`): as [`scene_day`] for the bound on what
/// glossy surfaces reflect ([`gloss`]). Outdoors by day the sky is what they
/// reflect.
fn gloss_day_cell() -> &'static AtomicU32 {
    static SET: OnceLock<AtomicU32> = OnceLock::new();
    SET.get_or_init(|| AtomicU32::new(parse_factor(&std::env::var("LARP_AMBIENT_GLOSS_DAY").unwrap_or_default(), 0.0, 1.0e3).to_bits()))
}

fn gloss_day() -> f32 {
    f32::from_bits(gloss_day_cell().load(AtomicOrdering::Relaxed))
}

fn set_gloss_day_live(spec: &str) {
    let val = parse_factor(spec, 0.0, 1.0e3);
    gloss_day_cell().store(val.to_bits(), AtomicOrdering::Relaxed);
    tracing::info!(val, "the bound on glossy surfaces let go of in bright scenes: updated live");
}

/// How much looser a bound taken from the scene's mean light `mean` is than in
/// the dark, `day` being the mean where it is twice as loose (0: never). As
/// `day_share` in the shader.
fn day_share(mean: f32, day: f32) -> f32 {
    if day > 0.0 { 1.0 + (mean / day) * (mean / day) } else { 1.0 }
}

/// `LARP_AMBIENT_SHAPE=<share>` (0 to 2; `0`, the default: off; live
/// `shape=`): how much of its form the neutral fill gets where `scene` holds
/// it down (needs both `neutral` and `scene`).
///
/// Why: the fill is one colour at every pixel. By day it lies under the sun
/// and the sky and is hardly seen; at night, held at six times the scene's
/// mean, it is most of the light there is, and streets and rooms look flat:
/// no creases, alleys as light as the pavement under a lamp, no lamp's colour
/// on the wall beside it. With this the fill keeps its level near what is
/// lit, falls to `FILL_LEAST` of it away from there, darkens in the creases
/// and takes half of the colour of the light around ([`SOURCE`],
/// `shaped_fill`). From 1 to 2 it goes on to a contrasted night: a deeper
/// and steeper fall away from what is lit, and most of that light's colour.
///
/// It reads only the estimate, never what the title's probes left (the
/// coloured grain of #120), and no channel is ever above the flat fill's: it
/// cannot feed back more than the flat fill does. The form comes in by how
/// far `scene` holds the level down, so where it does not (daylight) the fill
/// is the flat one to the bit, and the gather does no work.
fn shape_cell() -> &'static AtomicU32 {
    static SET: OnceLock<AtomicU32> = OnceLock::new();
    SET.get_or_init(|| AtomicU32::new(parse_factor(&std::env::var("LARP_AMBIENT_SHAPE").unwrap_or_default(), 0.0, 2.0).to_bits()))
}

fn shape() -> f32 {
    f32::from_bits(shape_cell().load(AtomicOrdering::Relaxed))
}

fn set_shape_live(spec: &str) {
    let val = parse_factor(spec, 0.0, 2.0);
    shape_cell().store(val.to_bits(), AtomicOrdering::Relaxed);
    tracing::info!(val, "neutral fill's form in dark scenes: updated live");
}

/// `LARP_AMBIENT_GLOSS=<multiple>` (`0`, the default: off; live `gloss=`):
/// the most light opaque surfaces reflect of what the title's rays did not
/// find, as a multiple of the light around.
///
/// Why: without rays every reflection ray misses and takes the sky's light,
/// 10 to 30 where a room holds 0.01 to 0.1: wood floors, table tops and
/// counters indoors by day are covered by a grainy white film. It is bounded
/// in every light image the reflections' miss program writes ([`Role::Miss`];
/// with `raymiss=0` in the program's place, whose texels would else keep what
/// was there before: white specks, and embers after the camera moves), and in
/// what the resolve writes for rougher surfaces ([`GLOSS`]). What is under the
/// bound stays, and water, whose rays are left alone, stays the title's.
///
/// The bound is looser the brighter the scene (`GLOSS_DAY` in the shader), as
/// outdoors by day the sky is what is reflected.
fn gloss_cell() -> &'static AtomicU32 {
    static SET: OnceLock<AtomicU32> = OnceLock::new();
    SET.get_or_init(|| AtomicU32::new(parse_factor(&std::env::var("LARP_AMBIENT_GLOSS").unwrap_or_else(|_| {
        // Older profiles used a switch. Route explicit opt-in to the scene-aware limit.
        match std::env::var("LARP_AMBIENT_REFL").unwrap_or_default().trim() {
            "1" | "on" | "true" => "32".into(),
            _ => "0".into(),
        }
    }), 0.0, 1.0e3).to_bits()))
}

pub(crate) fn gloss() -> f32 {
    f32::from_bits(gloss_cell().load(AtomicOrdering::Relaxed))
}

/// Whether [`gloss`] alone sees to the miss program's light: set, no
/// estimate put in its place (`specular=`), and the stand-in on, which keeps
/// the scene's mean light the bound is taken from.
pub(crate) fn gloss_alone() -> bool {
    gloss() > 0.0 && specular().is_none() && !stand_in_off()
}

fn set_gloss_live(spec: &str) {
    let val = parse_factor(spec, 0.0, 1.0e3);
    gloss_cell().store(val.to_bits(), AtomicOrdering::Relaxed);
    tracing::info!(val, "sky in glossy surfaces bounded by the light around: updated live");
}

/// How an image of [`GLOSS`] or the miss program's holds its light.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Held {
    /// R9G9B9E5 as 32-bit integers.
    Packed,
    /// R11G11B10.
    Thin,
    /// Four halves.
    Wide,
}

/// How the image is held, if the bound can read and write it through `view`:
/// a plain 2D texture's first level in one of the three formats.
pub(crate) fn held(desc: &D3D12_RESOURCE_DESC, view: &crate::descriptor::View) -> Option<Held> {
    if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D || desc.SampleDesc.Count != 1 || desc.DepthOrArraySize != 1 {
        return None;
    }
    let of = match desc.Format.0 {
        42 => Held::Packed,
        26 => Held::Thin,
        10 => Held::Wide,
        _ => return None,
    };
    let words: Option<[u32; 4]> = match view {
        crate::descriptor::View::Unordered(_, _, words) => words.map(|w| [w[0], w[1], w[2], w[3]]),
        crate::descriptor::View::Placed(true, _, w) => Some([w[0], w[1], w[2], w[3]]),
        _ => return None,
    };
    words
        .is_none_or(|w| {
            let format = crate::resource::pc_format(w[0]);
            (format == 0 || format as i32 == desc.Format.0) && w[1] == 4 && w[2] == 0 && w[3] == 0
        })
        .then_some(of)
}

/// A fixed level (`neutral`, `night`) as the shader gives it: at most
/// `scene` times the scene's mean light `mean` (more in bright scenes with
/// `day`, [`day_share`]), or the level as it was with `scene` off. A mean that
/// is not a finite number counts as none.
fn scene_bounded(level: f32, scene: f32, day: f32, mean: f32) -> f32 {
    if scene <= 0.0 {
        return level;
    }
    let mean = if mean.is_finite() { mean.max(0.0) } else { 0.0 };
    level.min(scene * mean * day_share(mean, day))
}

/// Strength and radius of the creases' shade.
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

/// The title's near plane, in metres, and the tangent of half its usual
/// vertical field of view, as the passes take points from depth.
const NEAR: f32 = 0.1;
const TAN_Y: f32 = 0.45;

const SOURCE: &str = r#"
#define RS "RootConstants(num32BitConstants=24, b0), DescriptorTable(SRV(t0, flags=DESCRIPTORS_VOLATILE)), DescriptorTable(UAV(u0)), UAV(u1), UAV(u2)"
#define CX 64
#define CY 36
#define CELLS (CX * CY)
#define PX 160
#define PY 90
#if defined(GLOSS_PACKED) || defined(GLOSS_THIN) || defined(GLOSS_WIDE)
#define GLOSS
#endif
cbuffer Set : register(b0) {
    float level; float constant; float strength; float radius;
    float near; float tan_y; uint width; uint height;
    float follow; float most; float air; float once;
    // Bit 0: the chroma scrub. Bit 1: the raise adds whole colours (`whole`).
    uint flags;
    float least;
    float hue; float self_k;
    float calm; float knee;
    float night;
    // The neutral fill's and the night floor's bound, in multiples of the
    // scene's slow mean (`scene`; 0: off), and which of the diagnostic probe's
    // slots a probe writes (0 before the stand-in, 1 after).
    float scene; uint probe_slot;
    // How much form the neutral fill gets in dark scenes (`shape`; 0: flat).
    float shape;
    // The scene's mean light at which that bound, and the one on glossy
    // surfaces, are twice as loose as in the dark (0: never; GLOSS_DAY).
    float scene_day; float gloss_day;
};
Texture2D<float> depth : register(t0);
// Cells: the light they send out (then, at CELLS, the slow mean), from
// CELLS + 1 on where they are, from SHARES on the share of the title's own
// light at each of the 25 places of a cell the keep reads (x) and the light
// the raise left there (yzw; all 0: never written).
#define SHARES (2 * CELLS + 1)
// After the shares: the scene's slower mean (`scene`), a second or two of
// frames, near the pace of the title's own auto exposure.
#define SCENE_AT (SHARES + 25 * CELLS)
#define SCENE_FOLLOW 0.02
// Last: the luminance of the slow mean (x) and of the slower one (y), as the
// pass that keeps them leaves them; 0 before any was kept and where one is not
// a number. The passes over the whole picture read these two numbers, where
// each pixel read both means and worked them out again.
#define LUMA_AT (SCENE_AT + 1)
// After it: the cells' unclamped slow mean (rgb) and last frame's mean luma
// (w), then each cell's unclamped light, for `evenly()` (adapted from
// recompdev/tequila 2dc2158 `estimate.hlsl` via DanShag/deVIant-2 d12383c,
// GPL-3.0-or-later).
#define WHOLE (LUMA_AT + 1)
static const float LAMP_MOST = 6.0;
RWStructuredBuffer<float4> cells : register(u1);
// Three a point: red, green and blue, each a mean and a direction.
RWStructuredBuffer<float4> points : register(u2);
static const float3 LUMA = float3(0.2126, 0.7152, 0.0722);

// Energy clamped off bright lamps by `LAMP_MOST`, given back evenly across the
// frame without local pop-in flashes, bounded to 35% of the room mean so night
// neon and lamps never wash out dark shadows (deVIant-2 d12383c).
float3 evenly() {
    float4 w = cells[WHOLE];
    float4 m = cells[CELLS];
    if (w.a <= 0.0 || m.a <= 0.0) return 0.0;
    float3 mean_c = max(m.rgb, 0.0);
    float3 d = min(max(w.rgb - mean_c, 0.0), 0.35 * mean_c);
    return any(isnan(d)) || any(isinf(d)) ? 0.0 : d;
}

// Symmetric chroma clamp toward luminance (`hue`): stops one colour running
// away without clipping red and blue harder than green, which shifted warm
// white light green under `min(c, hue * luma)` (deVIant-2 d12383c).
float3 clamp_hue(float3 c) {
    if (hue <= 0.0) return c;
    float luma = dot(c, LUMA);
    float peak = max(c.r, max(c.g, c.b));
    float cap = hue * luma + 1e-6;
    if (peak <= cap) return c;
    float t = saturate((cap - luma) / max(peak - luma, 1e-6));
    return lerp(float3(luma, luma, luma), c, t);
}

// Smooth depth similarity weight (deVIant-2 d12383c).
float at_depth(float z, float at) {
    return 1.0 / (0.02 + abs(z - at) / max(at, 1e-4));
}

// The share of `level` given in a scene as bright as the slow mean says
// (`knee`): all of it in the dark, half where the mean is `knee`, less in
// daylight.
float lit_share() {
    float share = 1.0;
    [branch]
    if (knee > 0.0) share = knee / (knee + cells[LUMA_AT].x);
    return share;
}

// The scene's slow mean light, as a luminance (0 before any was kept, or
// not a number).
float scene_light() {
    return cells[LUMA_AT].y;
}

// How much looser a bound taken from the scene's mean light `m` is than in the
// dark (`day`: the mean where it is twice as loose). As in ambient.rs.
float day_share(float m, float day) {
    return day > 0.0 ? 1.0 + (m / day) * (m / day) : 1.0;
}

// A fixed level (`neutral`, `night`) bounded by the scene (`scene`): no more
// than `scene` times its slow mean light, more in bright scenes (`scene_day`).
// As `scene_bounded` in ambient.rs.
float scene_bounded(float fixed_level) {
    float m = scene_light();
    return scene > 0.0 ? min(fixed_level, scene * m * day_share(m, scene_day)) : fixed_level;
}

// How far the scene holds the neutral fill down: 0 where it does not
// (daylight), nearing 1 in the dark. What `shape` is weighted by.
float dark_share() {
    return constant > 0.0 ? saturate(1.0 - scene_bounded(constant) / constant) : 0.0;
}

// The point seen at a texel, in metres from the eye (x right, y up, z away).
float3 seen(int2 p, float2 size) {
    float d = depth.Load(int3(clamp(p, int2(0, 0), int2(size) - 1), 0));
    float z = min(near / max(d, 1e-7), 1000.0);
    float2 ndc = (float2(p) + 0.5) / size * 2.0 - 1.0;
    return float3(ndc.x * tan_y * size.x / size.y * z, -ndc.y * tan_y * z, z);
}

#ifdef KEEP
RWTexture2D<float3> radiance : register(u0);
// Every texel of a cell counted, 5 x 5 threads a cell (adapted from
// recompdev/tequila 2dc2158 `estimate.hlsl` via deVIant-2 d12383c,
// GPL-3.0-or-later): one sample a place jittered lamps 10x with the title's
// TAA; `LAMP_MOST` and a 2.5x upward step cap stop distant lights popping in.
groupshared float3 part_light[25];
groupshared float3 part_whole[25];
[RootSignature(RS)]
[numthreads(5, 5, 1)]
void keep(uint3 at : SV_GroupID, uint3 part : SV_GroupThreadID, uint one : SV_GroupIndex) {
    uint w, h;
    radiance.GetDimensions(w, h);
    uint cell = at.y * CX + at.x;
    uint x = part.x, y = part.y;
    uint2 a = (uint2(at.x * 5 + x, at.y * 5 + y) * uint2(w, h)) / uint2(CX * 5, CY * 5);
    uint2 b = min(max((uint2(at.x * 5 + x + 1, at.y * 5 + y + 1) * uint2(w, h)) / uint2(CX * 5, CY * 5), a + 1), uint2(w, h));
    float4 share = cells[SHARES + cell * 25 + y * 5 + x];
    float3 own = max(share.yzw, 0.0);
    own = any(isnan(own)) || any(isinf(own)) ? 0.0 : own;
    // Not the stand-in's own light, reflected (`once`).
    bool has_own = once > 0.0 && dot(own, float3(1.0, 1.0, 1.0)) > 0.0;
    float share_x = saturate(share.x);
    float fast_luma = dot(max(cells[CELLS].rgb, 0.0), LUMA);
    float last_luma = cells[WHOLE].w;
    float room = max(isnan(fast_luma) || isinf(fast_luma) ? 0.0 : fast_luma,
                     isnan(last_luma) || isinf(last_luma) ? 0.0 : max(last_luma, 0.0));
    float held = cells[CELLS].a > 0.0 ? clamp(LAMP_MOST * room, 1e-3, 20.0) : 20.0;
    float3 place_acc = 0, whole_acc = 0;
    for (uint ty = a.y; ty < b.y; ty++) {
        for (uint tx = a.x; tx < b.x; tx++) {
            float3 c = max(radiance[uint2(tx, ty)], 0.0);
            c = any(isnan(c)) || any(isinf(c)) ? 0.0 : c;
            // The stand-in's own light sent back (`self_k`).
            c -= self_k * min(c, own);
            // Lamps and glints count, but not for everything.
            c /= max(1.0, dot(c, LUMA) / 20.0);
            if (has_own) c *= share_x;
            whole_acc += c;
            c /= max(1.0, dot(c, LUMA) / held);
            place_acc += c;
        }
    }
    float inv_n = 1.0 / max(float((b.x - a.x) * (b.y - a.y)), 1.0);
    part_light[one] = place_acc * inv_n;
    part_whole[one] = whole_acc * inv_n;
    GroupMemoryBarrierWithGroupSync();
    if (one != 0) return;
    float3 sum = 0, whole_sum = 0;
    for (uint i = 0; i < 25; i++) {
        sum += part_light[i];
        whole_sum += part_whole[i];
    }
    cells[WHOLE + 1 + cell] = float4(whole_sum / 25.0, 1.0);
    // Part of it kept from the frames before (`calm`), rising at most 2.5x a
    // step so a light newly in view ramps in.
    float3 now = sum / 25.0;
    float4 was = cells[cell];
    bool prev_ok = was.a > 0.0 && !any(isnan(was.rgb)) && !any(isinf(was.rgb));
    float3 prev = prev_ok ? max(was.rgb, 0.0) : now;
    if (prev_ok) {
        float prev_l = dot(prev, LUMA);
        float now_l = dot(now, LUMA);
        float rise_cap = max(max(prev_l * 2.5, room * 2.5), 0.05);
        if (now_l > rise_cap) now *= rise_cap / max(now_l, 1e-6);
    }
    cells[cell] = float4(prev_ok ? lerp(now, prev, saturate(calm)) : now, 1.0);
}
float luminance(float3 c) {
    float m = dot(max(c, 0.0), LUMA);
    return isnan(m) || isinf(m) ? 0.0 : m;
}
groupshared float3 col_light[CX];
groupshared float3 col_whole[CX];
[RootSignature(RS)]
[numthreads(CX, 1, 1)]
void mean(uint one : SV_GroupIndex) {
    float3 sum = 0, whole = 0;
    for (uint i = one; i < CELLS; i += CX) {
        sum += cells[i].rgb;
        whole += cells[WHOLE + 1 + i].rgb;
    }
    col_light[one] = sum;
    col_whole[one] = whole;
    GroupMemoryBarrierWithGroupSync();
    if (one != 0) return;
    for (uint c = 1; c < CX; c++) {
        sum += col_light[c];
        whole += col_whole[c];
    }
    float4 was = cells[CELLS];
    float3 now = sum / CELLS;
    float3 whole_now = whole / CELLS;
    // The mean falls 4x slower than it rises, so turning away from a lamp does
    // not darken the scene at once (deVIant-2 d12383c).
    float rate = dot(now, LUMA) < dot(max(was.rgb, 0.0), LUMA) ? follow * 0.25 : follow;
    bool was_ok = was.a > 0.0 && !any(isnan(was.rgb)) && !any(isinf(was.rgb));
    float3 kept = was_ok ? lerp(max(was.rgb, 0.0), now, rate) : now;
    cells[CELLS] = float4(kept, 1.0);
    float4 was_w = cells[WHOLE];
    bool w_ok = was_ok && !any(isnan(was_w.rgb)) && !any(isinf(was_w.rgb));
    cells[WHOLE] = float4(w_ok ? lerp(max(was_w.rgb, 0.0), whole_now, rate) : whole_now, dot(now, LUMA));
    float4 slow = cells[SCENE_AT];
    bool held = slow.a > 0.0 && !any(isnan(slow.rgb)) && !any(isinf(slow.rgb));
    float3 slower = held ? lerp(max(slow.rgb, 0.0), now, SCENE_FOLLOW) : now;
    cells[SCENE_AT] = float4(slower, 1.0);
    cells[LUMA_AT] = float4(luminance(kept), luminance(slower), 0.0, 0.0);
}
#endif

#ifdef PLACE
[RootSignature(RS)]
[numthreads(8, 4, 1)]
void place(uint3 at : SV_DispatchThreadID) {
    float2 size = float2(width, height);
    // Harmonic 1/z mean of 5 spots in the cell: a sky pixel behind a lamp or a
    // tree no longer pushes the cell to 1000 m; the weight is capped at 150 m
    // squared so far horizon lights cannot outweigh the foreground
    // (deVIant-2 d12383c).
    static const float2 OFFS[5] = {
        float2(0.5, 0.5), float2(0.25, 0.25), float2(0.75, 0.25),
        float2(0.25, 0.75), float2(0.75, 0.75)
    };
    float inv_z = 0.0;
    for (uint i = 0; i < 5; i++) {
        int2 q = int2((float2(at.xy) + OFFS[i]) * size / float2(CX, CY));
        float d = depth.Load(int3(clamp(q, int2(0, 0), int2(size) - 1), 0));
        float z = min(near / max(d, 1e-7), 1000.0);
        inv_z += 1.0 / max(z, near);
    }
    float z = clamp(5.0 / max(inv_z, 1e-6), near, 1000.0);
    float2 ndc = (float2(at.xy) + 0.5) / float2(CX, CY) * 2.0 - 1.0;
    float3 p = float3(ndc.x * tan_y * size.x / size.y * z, -ndc.y * tan_y * z, z);
    cells[CELLS + 1 + at.y * CX + at.x] = float4(p, min(z * z, 150.0 * 150.0));
}
#endif

#ifdef GATHER
// 8 x 8 points a group (PY = 90: the last row of groups is partly past the
// points, those threads only help load). The cells come through the group's
// memory TILE at a time and each point sums them in the same order as one
// thread reading the buffer would: 16-thread groups that each read all 2304
// cells from the buffer took ~1.4 ms a call on a GTX 1080 (3 a frame).
// CELLS (2304) is 9 tiles.
// In the group's memory a cell is where it is and its light times its weight
// (its depth squared): the red one beside the place, green and blue apart, so
// that both parts lie on their own size: two reads a cell, 24 bytes in all.
#define TILE 256
groupshared float4 tile_at[TILE];
groupshared float2 tile_light[TILE];
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void gather(uint3 at : SV_DispatchThreadID, uint li : SV_GroupIndex) {
    bool inside = at.x < PX && at.y < PY;
    float2 size = float2(width, height);
    uint2 q = min(at.xy, uint2(PX - 1, PY - 1));
    float3 p = seen(int2((float2(q) + 0.5) * size / float2(PX, PY)), size);
    float r2 = 0.25 + 0.0025 * p.z * p.z;
    // For the neutral fill's form, by day: nobody reads the points, so the
    // sums (nearly all the cost) are left out, as they are for the threads
    // past the last row, which keep nothing. The barriers stay.
    bool wanted = inside && (shape <= 0.0 || dark_share() > 0.0);
    // From the softening of a cell's distance (`r2`) to that of the way to it
    // (a quarter of it).
    float nearer = -0.75 * r2;
    float whole = 0;
    float3 toward = 0, light = 0, red = 0, green = 0, blue = 0;
    [loop]
    for (uint base = 0; base < CELLS; base += TILE) {
        GroupMemoryBarrierWithGroupSync();
        for (uint k = li; k < TILE; k += 64) {
            float4 c = cells[CELLS + 1 + base + k];
            float3 L = cells[base + k].rgb * c.w;
            tile_at[k] = float4(c.xyz, L.r);
            tile_light[k] = L.gb;
        }
        GroupMemoryBarrierWithGroupSync();
        [loop]
        for (uint j = 0; j < (wanted ? TILE : 0u); j += 4) {
            [unroll]
            for (uint i = 0; i < 4; i++) {
                float4 c = tile_at[j + i];
                float3 L = float3(c.w, tile_light[j + i]);
                float3 d = c.xyz - p;
                // How far it is, squared and softened by `r2`.
                float soft = mad(d.x, d.x, mad(d.y, d.y, mad(d.z, d.z, r2)));
                float f = rcp(soft);
                // The way to it, softened by a quarter of that, times `f`.
                float3 dir = d * (f * rsqrt(soft + nearer));
                // Its weight; `L` has it already.
                float w = c.z * c.z;
                whole += w * f;
                toward += w * dir;
                light += f * L;
                red += L.r * dir;
                green += L.g * dir;
                blue += L.b * dir;
            }
        }
    }
    if (!wanted) return;
    whole = max(whole, 1e-6);
    light /= whole;
    toward /= whole;
    uint at0 = (at.y * PX + at.x) * 3;
    points[at0] = float4(red / whole - light.r * toward, light.r);
    points[at0 + 1] = float4(green / whole - light.g * toward, light.g);
    points[at0 + 2] = float4(blue / whole - light.b * toward, light.b);
}
#endif

#ifdef AIR
RWTexture3D<float3> scattered : register(u0);
// No more than a multiple of the light around: of the room as the last
// seconds showed it, and of the surface seen in this direction (towards a
// window the air outside may be as bright as the sky is).
[RootSignature(RS)]
[numthreads(8, 8, 2)]
void clear_air(uint3 at : SV_DispatchThreadID) {
    uint w, h, d;
    scattered.GetDimensions(w, h, d);
    if (at.x >= w || at.y >= h || at.z >= d) return;
    uint2 q = min(uint2((float2(at.xy) + 0.5) / float2(w, h) * float2(PX, PY)), uint2(PX - 1, PY - 1));
    uint at0 = (q.y * PX + q.x) * 3;
    float3 seen_there = float3(points[at0].w, points[at0 + 1].w, points[at0 + 2].w);
    float far = float(at.z) / float(d);
    float cap = air * lerp(dot(cells[CELLS].rgb, LUMA), dot(seen_there, LUMA), far);
    float3 c = scattered[at];
    float has = dot(c, LUMA);
    if (has > cap) scattered[at] = c * (cap / has);
}
#endif

#ifdef REFLECT
RWTexture2D<float3> reflected : register(u0);
// Each texel of the reflections' image (half the picture's size): the light
// the points around send along the reflected direction, as `raise` takes it
// along the normal; `level` is the share, `constant` the share of the
// title's sky kept, made no brighter than that.
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void reflect_light(uint3 at : SV_DispatchThreadID) {
    uint w, h;
    reflected.GetDimensions(w, h);
    if (at.x >= w || at.y >= h) return;
    float2 size = float2(width, height);
    int2 p = int2((float2(at.xy) + 0.5) * size / float2(w, h));
    float3 c = seen(p, size);
    // Nothing is reflected by the sky.
    if (c.z >= 999.0) return;
    float3 l = seen(p + int2(-1, 0), size), r = seen(p + int2(1, 0), size);
    float3 u = seen(p + int2(0, -1), size), d = seen(p + int2(0, 1), size);
    float3 dx = abs(l.z - c.z) < abs(r.z - c.z) ? c - l : r - c;
    float3 dy = abs(u.z - c.z) < abs(d.z - c.z) ? c - u : d - c;
    float3 n = normalize(cross(dy, dx) + float3(0, 0, -1e-9));
    if (dot(n, c) > 0.0) n = -n;
    float3 v = normalize(c);
    float3 ray = v - 2.0 * dot(v, n) * n;
    float2 g = (float2(p) + 0.5) / size * float2(PX, PY) - 0.5;
    int2 g0 = int2(floor(g));
    float2 f = g - float2(g0);
    float4 sr = 0, sg = 0, sb = 0;
    float sum = 0;
    for (int k = 0; k < 4; k++) {
        int2 q = clamp(g0 + int2(k & 1, k >> 1), int2(0, 0), int2(PX, PY) - 1);
        float z = seen(int2((float2(q) + 0.5) * size / float2(PX, PY)), size).z;
        float2 b = float2(k & 1 ? f.x : 1 - f.x, k >> 1 ? f.y : 1 - f.y);
        float wgt = (b.x * b.y + 1e-3) * at_depth(z, c.z);
        uint at0 = (q.y * PX + q.x) * 3;
        sr += wgt * points[at0];
        sg += wgt * points[at0 + 1];
        sb += wgt * points[at0 + 2];
        sum += wgt;
    }
    float3 all = float3(sr.w, sg.w, sb.w) / sum;
    // Radiance from the first moments: three times the direction's share
    // for an even spread of directions, a little less for a smooth image.
    float3 found = all + 2.0 * float3(dot(sr.xyz, ray), dot(sg.xyz, ray), dot(sb.xyz, ray)) / sum;
    found = clamp(found, 0.1 * all, 3.0 * all);
    found = lerp(found, cells[CELLS].rgb, 0.2) * level * lit_share();
    found = any(isnan(found)) || any(isinf(found)) ? 0.0 : max(found, 0.0);
    found = clamp_hue(found);
    float3 was = reflected[at.xy];
    was = any(isnan(was)) || any(isinf(was)) ? 0.0 : max(was, 0.0);
    float has = dot(was, LUMA);
    was *= min(1.0, dot(found, LUMA) / max(has, 1e-6));
    reflected[at.xy] = lerp(found, was, constant);
}
#endif

#ifdef BOUND
RWTexture2D<float3> reflected : register(u0);
// The same image where the scene's depth was not among the program's tables
// (no point, no normal, so no reflected direction): each texel takes the
// light the points around the surface seen there hold, whatever its
// direction, and the room's slow mean before any point was gathered
// (`strength`: 1 once they were). `level` and `constant` as above.
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void bound_light(uint3 at : SV_DispatchThreadID) {
    uint w, h;
    reflected.GetDimensions(w, h);
    if (at.x >= w || at.y >= h) return;
    float3 found = cells[CELLS].rgb;
    if (strength > 0.0) {
#ifdef STABLE
        // LARP_AMBIENT_STABLE=1: between the four cells around, not the
        // nearest one, so rough floors do not take blocks of light.
        float2 g = (float2(at.xy) + 0.5) / float2(w, h) * float2(PX, PY) - 0.5;
        int2 g0 = int2(floor(g));
        float2 f = g - float2(g0);
        float3 seen_there = 0.0;
        for (int k = 0; k < 4; k++) {
            int2 q = clamp(g0 + int2(k & 1, k >> 1), int2(0, 0), int2(PX, PY) - 1);
            float b = (k & 1 ? f.x : 1.0 - f.x) * (k >> 1 ? f.y : 1.0 - f.y);
            uint at0 = (uint(q.y) * PX + uint(q.x)) * 3;
            seen_there += b * float3(points[at0].w, points[at0 + 1].w, points[at0 + 2].w);
        }
#else
        uint2 q = min(uint2((float2(at.xy) + 0.5) / float2(w, h) * float2(PX, PY)), uint2(PX - 1, PY - 1));
        uint at0 = (q.y * PX + q.x) * 3;
        float3 seen_there = float3(points[at0].w, points[at0 + 1].w, points[at0 + 2].w);
#endif
        found = lerp(seen_there, found, 0.2);
    }
    found *= level * lit_share();
#ifdef STABLE
    // No reflected direction on this path: half the directional one's share,
    // so floors seen without depth do not read as wet.
    found *= 0.5;
#endif
    found = any(isnan(found)) || any(isinf(found)) ? 0.0 : max(found, 0.0);
    found = clamp_hue(found);
    float3 was = reflected[at.xy];
    was = any(isnan(was)) || any(isinf(was)) ? 0.0 : max(was, 0.0);
    float has = dot(was, LUMA);
    was *= min(1.0, dot(found, LUMA) / max(has, 1e-6));
    reflected[at.xy] = lerp(found, was, constant);
}
#endif

#if defined(RAISE) || defined(NEUTRAL) || defined(SHAPED) || defined(PROBE) || defined(GLOSS_PACKED)
RWTexture2D<uint> light : register(u0);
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

// At the places the next keep reads, the share of the light that is the
// title's own (`once`) and the light left there (`self_k`).
void note_own(int2 p, float2 size, float3 was, float3 now) {
    float2 gc = (float2(p) + 0.5) / size * float2(CX, CY);
    uint2 cell = min(uint2(gc), uint2(CX - 1, CY - 1));
    uint2 k = min(uint2((gc - float2(cell)) * 5.0), uint2(4, 4));
    uint2 q = uint2((float2(cell) + (float2(k) + 0.5) / 5.0) * size / float2(CX, CY));
    if (q.x == uint(p.x) && q.y == uint(p.y)) {
        float share = dot(was, LUMA) / max(dot(now, LUMA), 1e-6);
        cells[SHARES + (cell.y * CX + cell.x) * 25 + k.y * 5 + k.x] = float4(share, now);
    }
}
#endif

#if defined(RAISE) || defined(SHAPED)
// The way the surface seen at `p` (the point `c`) faces. `edge`: how far the
// depth jumps to its nearer neighbours, against its own.
float3 facing(int2 p, float2 size, float3 c, out float edge) {
    float3 l = seen(p + int2(-1, 0), size), r = seen(p + int2(1, 0), size);
    float3 u = seen(p + int2(0, -1), size), d = seen(p + int2(0, 1), size);
    float3 dx = abs(l.z - c.z) < abs(r.z - c.z) ? c - l : r - c;
    float3 dy = abs(u.z - c.z) < abs(d.z - c.z) ? c - u : d - c;
    edge = (min(abs(l.z - c.z), abs(r.z - c.z)) + min(abs(u.z - c.z), abs(d.z - c.z))) / max(c.z, 1e-4);
    float3 n = normalize(cross(dy, dx) + float3(0, 0, -1e-9));
    return dot(n, c) > 0.0 ? -n : n;
}

float dither(int2 p) {
#ifdef STABLE
    // LARP_AMBIENT_STABLE=1: no screen-fixed dither. These passes run after the
    // title's temporal resolve, so a per-pixel pattern stays put on screen and
    // crawls over the moving scene; a constant leaves the AO taps unrotated
    // (pair with LARP_AMBIENT_SHADE=0) and the four-point blend plain.
    return 0.5;
#else
    return frac(52.9829189 * frac(dot(float2(p), float2(0.06711056, 0.00583715))));
#endif
}

// How open it is (as in beloooo's cd9f78ce).
float openness(int2 p, float2 size, float3 c, float3 n, float noise) {
    float px = min(radius * size.y / (2.0 * tan_y * c.z), 128.0);
    if (!(strength > 0.0 && px >= 1.5 && c.z < 400.0)) return 1.0;
    float sum = 0.0;
    const int N = 12;
    for (int i = 0; i < N; i++) {
        float a = i * 2.399963 + noise * 6.2831853;
        float2 o = float2(cos(a), sin(a)) * (sqrt((i + 0.5) / N) * px);
        float3 v = seen(p + int2(round(o)), size) - c;
        float vv = dot(v, v);
        float over = dot(v, n) - 0.004 * c.z - 0.005;
        sum += max(over, 0.0) / sqrt(vv + 1e-6) * saturate(1.0 - vv / (radius * radius));
    }
    return saturate(1.0 - strength * 2.0 * sum / N);
}

// The light around a point, along its normal: between the four points
// around, those at its own depth first; which four is dithered a little.
float3 light_around(int2 p, float2 size, float3 c, float3 n, float noise, float edge) {
    float2 g = (float2(p) + 0.5) / size * float2(PX, PY) - 0.5 + (noise - 0.5) * 0.5;
    int2 g0 = int2(floor(g));
    float2 f = g - float2(g0);
    float4 sr = 0, sg = 0, sb = 0;
    float sum = 0;
    [unroll]
    for (int k = 0; k < 4; k++) {
        int2 q = clamp(g0 + int2(k & 1, k >> 1), int2(0, 0), int2(PX, PY) - 1);
        float z = seen(int2((float2(q) + 0.5) * size / float2(PX, PY)), size).z;
        float2 b = float2(k & 1 ? f.x : 1 - f.x, k >> 1 ? f.y : 1 - f.y);
        float w = (b.x * b.y + 1e-3) * at_depth(z, c.z);
        uint at0 = (q.y * PX + q.x) * 3;
        sr += w * points[at0];
        sg += w * points[at0 + 1];
        sb += w * points[at0 + 2];
        sum += w;
    }
    float3 all = float3(sr.w, sg.w, sb.w) / sum;
#ifdef STABLE
    // At depth edges (hair, beard, silhouettes) the normal rebuilt from the
    // four neighbours is noise: those pixels take the smooth mean instead.
    float nk = edge > 0.02 ? 0.0 : 1.2;
#else
    float nk = 1.2;
#endif
    float3 found = all + nk * float3(dot(sr.xyz, n), dot(sg.xyz, n), dot(sb.xyz, n)) / sum;
    found = clamp(found, 0.2 * all, 2.5 * all);
    return lerp(found, cells[CELLS].rgb, 0.25) + 0.25 * evenly();
}
#endif

#ifdef RAISE
groupshared float4 sh_probe[64];
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void raise(uint3 at : SV_DispatchThreadID, uint lane : SV_GroupIndex) {
    float2 size = float2(width, height);
    bool valid = at.x < width && at.y < height;
    int2 p = int2(at.xy);
    float3 c = 0.0;
    float3 was = 0.0;
    if (valid) {
        c = seen(p, size);
        was = unpack(light[p]);
        was = (isnan(was) || isinf(was)) ? 0.0 : max(was, 0.0);
        // Magenta/violet garbage the probes' memory held (green far under red and
        // blue): dropped, as VIctory-Belobug-AMD does (ambient.rs, "Filter magenta
        // garbage probes"). Seen on an RTX 5080 as a purple-blue glow on a lit
        // sheet of paper in the prison cell; not an AMD-only fault.
        if (was.g < 0.5 * min(was.r, was.b) && max(was.r, was.b) > 0.02) was = 0.0;
        // And the bluer kind of it (blue over 2.5x green and over red): left as
        // a faint violet by the line above. The sky's light keeps green above
        // 0.4x blue, sunsets keep blue low, so neither is touched.
        if (was.b > 2.5 * was.g && was.b > was.r && was.b > 0.02) was = 0.0;
        if ((flags & 1) != 0) {
            // Opt-in chromatic probe-garbage scrub (`LARP_AMBIENT_CHROMA_SCRUB=1`):
            // acid-green (> 2.5x max(r, b)) and electric-cyan (r < 0.35 * min(g, b))
            // spikes left by unbuilt/stale screen probes on thin foliage edges.
            // Daylight, blue sky, coastal/deep water tones, warm sunset/lamp light,
            // and natural foliage bounce stay within these channel ratios.
            if (was.g > 2.5 * max(was.r, was.b) && was.g > 0.02) was = 0.0;
            if (was.r < 0.35 * min(was.g, was.b) && max(was.g, was.b) > 0.02) was = 0.0;
        }
    }
    sh_probe[lane] = valid ? float4(was, c.z) : 0.0;
    GroupMemoryBarrierWithGroupSync();
    if (!valid) return;

    // Depth-aware 3x3 white/neutral firefly despiker for interior screen probes:
    // removes isolated 1-pixel (and twin) bright probe dots on continuous matte
    // surfaces under high indoor auto-exposure, while leaving real lamps, bright
    // surfaces, and thin foreground geometry silhouettes untouched.
    float peak = max(was.r, max(was.g, was.b));
    if (constant == 0.0 && peak > 0.002) {
        uint2 local = at.xy & 7u;
        uint2 extent = min(uint2(width, height) - (at.xy - local), 8u);
        if (min(extent.x, 3u) * min(extent.y, 3u) >= 6u) {
            uint2 origin = min(max(local, 1u) - 1u, max(extent, 3u) - 3u);
            float n_first = 0.0;
            float n_second = 0.0;
            float z_tol = max(c.z * 0.08, 0.06);
            uint same_depth = 0u;
            [unroll] for (uint y = 0u; y < 3u; ++y) {
                [unroll] for (uint x = 0u; x < 3u; ++x) {
                    uint2 q = origin + uint2(x, y);
                    if (all(q == local)) continue;
                    float4 nb = sh_probe[q.y * 8u + q.x];
                    if (nb.w <= 0.0 || abs(nb.w - c.z) > z_tol) continue;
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
                }
            }
        }
    }

    float edge;
    float3 n = facing(p, size, c, edge);
    float noise = dither(p);
    float open = openness(p, size, c, n, noise);
    float3 found;
    if (constant > 0.0) {
        found = float3(1.0, 0.98, 0.94) * constant * open;
        light[p] = pack(found);
        return;
    }
    found = light_around(p, size, c, n, noise, edge) * level * open;
    found = (isnan(found) || isinf(found)) ? 0.0 : max(found, 0.0);
    // No colour runs away on its own (`hue`).
    found = clamp_hue(found);
    // What the program left counts as far as it can be true: the sky's light
    // outdoors, not the blocks of other memory.
    float top = max(dot(found, LUMA) * most, 1e-6);
    float has = dot(was, LUMA);
    was *= min(1.0, top / max(has, 1e-6));
    // Never under `least` times the estimate (1 without rays; the band's with
    // them), a floor that eases in bright scenes (`knee`): outdoors by day the
    // title's own light, steady, is kept instead of an estimate that follows
    // what the screen shows (driving, 7/12); the top above stays whole, for
    // rooms by day lit by the sky the rays find through walls.
    float3 least_light = found * least * lit_share();
    float3 now = (flags & 2) != 0
        ? was + least_light * saturate(1.0 - dot(was, LUMA) / max(dot(least_light, LUMA), 1e-6))
        : max(was, least_light);
    // A floor of its own, not from the screen (`night`): a place outdoors at
    // night that nothing on the screen lights was left black (7/12, by the
    // canal behind the first house). Faintly cool, as moonlight; shaded in the
    // creases. By day the title's light is far above it. In the probes'
    // units, which the title shows ~40x brighter after dark than at noon: kept
    // under the scene's own light (`scene`) when that is asked for.
    float night_floor = scene_bounded(night);
    // Neutral moonlight, not the green-cyan it was (deVIant-2 d12383c), and
    // lifted by luminance under whole colours (`LARP_AMBIENT_WHOLE`).
    float3 moon = float3(0.98, 0.99, 1.02) * night_floor * open;
    if (night_floor > 0.0) now = (flags & 2) != 0
        ? now + moon * saturate(1.0 - dot(now, LUMA) / max(dot(moon, LUMA), 1e-6))
        : max(now, moon);
    light[p] = pack(now);
    note_own(p, size, was, now);
}
#endif

#ifdef NEUTRAL
// The neutral fill (`LARP_PROBE_NEUTRAL`, `constant` here) bounded by the
// scene (`scene`): the same flat, faintly warm light everywhere, no brighter
// than `scene` times the scene's slow mean. Its light is noted as the
// stand-in's own (share 0), so the keep takes it back off (`self_k`) and a
// room lit by the fill alone does not feed itself.
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void neutral_scene(uint3 at : SV_DispatchThreadID) {
    if (at.x >= width || at.y >= height) return;
    float3 now = float3(1.0, 0.98, 0.94) * scene_bounded(constant);
    now = any(isnan(now)) || any(isinf(now)) ? 0.0 : max(now, 0.0);
    light[at.xy] = pack(now);
    note_own(int2(at.xy), float2(width, height), float3(0.0, 0.0, 0.0), now);
}
#endif

#ifdef SHAPED
// The same fill with form where the scene holds it down (`shape`, weighted by
// `dark_share`): full where the light around is above the scene's mean,
// FILL_LEAST of it where nothing lit is near, CREASE_LEAST of that deep in a
// crease, and half of the colour of the light around; the *_VIVID ones as
// `shape` goes from 1 to 2. `min`: no channel above
// the flat fill's, so it feeds back no more than that does.
#define FILL_LEAST 0.35
#define FILL_LEAST_VIVID 0.06
#define CREASE_LEAST 0.3
#define CREASE_LEAST_VIVID 0.12
#define TINT 0.5
#define TINT_VIVID 0.85
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void shaped_fill(uint3 at : SV_DispatchThreadID) {
    if (at.x >= width || at.y >= height) return;
    float2 size = float2(width, height);
    int2 p = int2(at.xy);
    float3 now = float3(1.0, 0.98, 0.94) * scene_bounded(constant);
    now = any(isnan(now)) || any(isinf(now)) ? 0.0 : max(now, 0.0);
    float form = saturate(shape) * dark_share();
    float vivid = saturate(shape - 1.0);
    float3 c = seen(p, size);
    // Nothing of the sky is lit by it.
    if (form > 0.0 && c.z < 999.0) {
        float edge;
        float3 n = facing(p, size, c, edge);
        float noise = dither(p);
        float open = openness(p, size, c, n, noise);
        float3 found = light_around(p, size, c, n, noise, edge);
        found = any(isnan(found)) || any(isinf(found)) ? 0.0 : max(found, 0.0);
        float room = dot(max(cells[CELLS].rgb, 0.0), LUMA);
        room = isnan(room) || isinf(room) ? 0.0 : room;
        float near_lit = 1.0 - exp(-dot(found, LUMA) / max(room, 1e-6));
        near_lit *= lerp(1.0, near_lit, vivid);
        float top = max(found.r, max(found.g, found.b));
        float3 tint = top > 1e-6 ? lerp(float3(1.0, 1.0, 1.0), found / top, lerp(TINT, TINT_VIVID, vivid)) : 1.0;
        float3 shaped = now * tint * lerp(lerp(FILL_LEAST, FILL_LEAST_VIVID, vivid), 1.0, near_lit)
            * lerp(lerp(CREASE_LEAST, CREASE_LEAST_VIVID, vivid), 1.0, open);
        now = min(lerp(now, shaped, form), now);
    }
    light[p] = pack(now);
    note_own(p, size, float3(0.0, 0.0, 0.0), now);
}
#endif

#ifdef GLOSS
#ifdef GLOSS_THIN
RWTexture2D<float3> glossy : register(u0);
#endif
#ifdef GLOSS_WIDE
RWTexture2D<float4> glossy : register(u0);
#endif
// The light around at which the bound is twice as loose as in the dark.
#define GLOSS_DAY 1.0
// Light reflected by opaque surfaces kept at or under `level` times the
// scene's mean light: one level for the whole picture, from means over a
// second or two, so that it neither opens up by a bright window nor moves from
// frame to frame. A bound and nothing else: done again on the same image it
// changes nothing (the resolve reads one of them back as its history).
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void cap_gloss(uint3 at : SV_DispatchThreadID) {
    uint w, h;
#ifdef GLOSS_PACKED
    light.GetDimensions(w, h);
#else
    glossy.GetDimensions(w, h);
#endif
    if (at.x >= w || at.y >= h) return;
#ifdef GLOSS_PACKED
    float3 was = unpack(light[at.xy]);
#else
    float3 was = glossy[at.xy].rgb;
#endif
    bool bad = any(isnan(was)) || any(isinf(was));
    float has = bad ? 0.0 : dot(max(was, 0.0), LUMA);
    if (!bad && has <= 0.0) return;
    float2 means = cells[LUMA_AT].xy;
    float room = min(means.x, means.y);
    float bound = level * room * (gloss_day > 0.0 ? day_share(room, gloss_day) : 1.0 + room / GLOSS_DAY);
    if (!bad && has <= bound) return;
    float safe_room = (isnan(room) || isinf(room)) ? 0.0 : max(room, 0.0);
    float3 now = bad ? float3(safe_room, safe_room, safe_room) : max(was, 0.0) * (bound / has);
#ifdef GLOSS_PACKED
    light[at.xy] = pack(now);
#endif
#ifdef GLOSS_THIN
    glossy[at.xy] = now;
#endif
#ifdef GLOSS_WIDE
    glossy[at.xy] = float4(now, glossy[at.xy].a);
#endif
}
#endif

#ifdef PROBE
// Diagnostics (`LARP_AMBIENT_DIAG=1`): 64 texels of the light image on an
// 8x8 grid, their mean and top luminance and how many were not a number or
// infinite, into slot `probe_slot` of a buffer the CPU maps (bound in the
// points' place); slot 2 the scene's slow mean (rgb, luminance), slot 3 the
// fast one (rgb) and a count of probes.
groupshared float probe_sum[64];
groupshared float probe_top[64];
groupshared float probe_bad[64];
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void probe(uint3 at : SV_GroupThreadID, uint li : SV_GroupIndex) {
    uint2 q = uint2((float2(at.xy) + 0.5) / 8.0 * float2(width, height));
    float3 c = unpack(light[min(q, uint2(width, height) - 1)]);
    bool bad = any(isnan(c)) || any(isinf(c));
    float l = bad ? 0.0 : dot(max(c, 0.0), LUMA);
    probe_sum[li] = l;
    probe_top[li] = l;
    probe_bad[li] = bad ? 1.0 : 0.0;
    GroupMemoryBarrierWithGroupSync();
    for (uint span = 32; span > 0; span >>= 1) {
        if (li < span) {
            probe_sum[li] += probe_sum[li + span];
            probe_top[li] = max(probe_top[li], probe_top[li + span]);
            probe_bad[li] += probe_bad[li + span];
        }
        GroupMemoryBarrierWithGroupSync();
    }
    if (li == 0) {
        points[min(probe_slot, 1u)] = float4(probe_sum[0] / 64.0, probe_top[0], probe_bad[0], 64.0);
        float4 slow = cells[SCENE_AT];
        points[2] = float4(slow.rgb, scene_light());
        float4 fast = cells[CELLS];
        points[3] = float4(fast.rgb, points[3].w + 1.0);
    }
}
#endif
"#;

/// The passes' root constants (the `Set` cbuffer of [`SOURCE`]), and the
/// places in them of the band's top and floor (`most`, `least`), of the
/// scene's bound (`scene`), of the diagnostic probe's slot, of the neutral
/// fill's form (`shape`) and of where the bounds let go (`scene_day`,
/// `gloss_day`).
const WORDS: usize = 24;
const MOST: usize = 9;
const LEAST: usize = 13;
const SCENE: usize = 19;
const PROBE_SLOT: usize = 20;
const SHAPE: usize = 21;
const SCENE_DAY: usize = 22;
const GLOSS_DAY: usize = 23;

/// Bytes of the cells' buffer and of the points'.
const CELLS: u64 = 64 * 36;
/// The cells, their mean, the places they are, the shares, the scene's slow
/// mean (`SCENE_AT`), both means' luminance (`LUMA_AT`).
const CELL_BYTES: u64 = (2 * CELLS + 1 + 25 * CELLS + 2 + 1 + CELLS) * 16;
const POINT_BYTES: u64 = 160 * 90 * 48;

struct Pass {
    root: ID3D12RootSignature,
    keep: ID3D12PipelineState,
    mean: ID3D12PipelineState,
    place: ID3D12PipelineState,
    gather: ID3D12PipelineState,
    raise: ID3D12PipelineState,
    air: ID3D12PipelineState,
    reflect: ID3D12PipelineState,
    /// `None`: it did not compile (the others stand all the same).
    bound: Option<ID3D12PipelineState>,
    /// The neutral fill bounded by the scene (`scene`); `None` as `bound`.
    neutral: Option<ID3D12PipelineState>,
    /// The same with form in dark scenes (`shape`); `None` as `bound`.
    shaped: Option<ID3D12PipelineState>,
    /// The bound of what glossy surfaces reflect (`gloss`), by [`Held`];
    /// `None` as `bound`.
    gloss: [Option<ID3D12PipelineState>; 3],
    /// The diagnostic probe (`LARP_AMBIENT_DIAG`); `None` as `bound`.
    probe: Option<ID3D12PipelineState>,
    cells: ID3D12Resource,
    points: ID3D12Resource,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

fn make(device: &ID3D12Device, buffer: impl Fn(u64) -> Option<ID3D12Resource>) -> windows::core::Result<Pass> {
    let mut root: Option<ID3D12RootSignature> = None;
    // LARP_AMBIENT_STABLE=1 (opt-in): the raise without its screen-fixed
    // dither and without depth-rebuilt normals at depth edges (`STABLE` in
    // [`SOURCE`]). Read once; the stand-in's passes are made once.
    let stable = std::env::var("LARP_AMBIENT_STABLE").is_ok_and(|v| matches!(v.trim(), "1" | "on" | "true"));
    if stable {
        tracing::info!("ambient stand-in: stable raise, no screen-fixed dither, smooth light at depth edges (LARP_AMBIENT_STABLE=1)");
    }
    let defines = if stable { "#define STABLE 1\n" } else { "" };
    let mut pipeline = |part: &str, entry| -> windows::core::Result<ID3D12PipelineState> {
        let code = crate::host::compile(&format!("#define {part}\n{defines}{SOURCE}"), entry, s!("cs_5_1"))?;
        // SAFETY: the root signature is inside the shader; plain creations.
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
    let keep = pipeline("KEEP", s!("keep"))?;
    let mean = pipeline("KEEP", s!("mean"))?;
    let place = pipeline("PLACE", s!("place"))?;
    let gather = pipeline("GATHER", s!("gather"))?;
    let raise = pipeline("RAISE", s!("raise"))?;
    let air = pipeline("AIR", s!("clear_air"))?;
    let reflect = pipeline("REFLECT", s!("reflect_light"))?;
    let bound = pipeline("BOUND", s!("bound_light"))
        .inspect_err(|e| tracing::warn!(error = %e, "no stand-in for reflections without the scene's depth"))
        .ok();
    let neutral = pipeline("NEUTRAL", s!("neutral_scene"))
        .inspect_err(|e| tracing::warn!(error = %e, "no neutral fill bounded by the scene (LARP_AMBIENT_SCENE)"))
        .ok();
    let shaped = pipeline("SHAPED", s!("shaped_fill"))
        .inspect_err(|e| tracing::warn!(error = %e, "no form for the neutral fill (LARP_AMBIENT_SHAPE)"))
        .ok();
    let gloss = ["GLOSS_PACKED", "GLOSS_THIN", "GLOSS_WIDE"].map(|part| {
        pipeline(part, s!("cap_gloss"))
            .inspect_err(|e| tracing::warn!(error = %e, part, "no bound for the sky in glossy surfaces (LARP_AMBIENT_GLOSS)"))
            .ok()
    });
    let probe = pipeline("PROBE", s!("probe"))
        .inspect_err(|e| tracing::warn!(error = %e, "no diagnostic probe of the stand-in (LARP_AMBIENT_DIAG)"))
        .ok();
    let made = |bytes| buffer(bytes).ok_or_else(windows::core::Error::empty);
    Ok(Pass {
        root: root.ok_or_else(windows::core::Error::empty)?,
        keep,
        mean,
        place,
        gather,
        raise,
        air,
        reflect,
        bound,
        neutral,
        shaped,
        gloss,
        probe,
        cells: made(CELL_BYTES)?,
        points: made(POINT_BYTES)?,
    })
}

static PASS: OnceLock<Option<Pass>> = OnceLock::new();

fn build() -> Option<Pass> {
    let host = host()?;
    make(&host.device, |bytes| host.uav_buffer(crate::hostmem::Pool::Bind, bytes))
        .inspect_err(|e| tracing::warn!(error = %e, "no stand-in for the indirect light"))
        .ok()
}

/// Whether the passes are made by a thread of ours and left out until they
/// are (`LARP_AMBIENT_ASIDE=1`). Made by the list thread that first wants
/// them, the seven creations took the driver as long as the title's own
/// pipelines in a run with an empty cache, tens of seconds; the list threads
/// behind it waited too, the submission they were translating stood at the
/// head of the line, and the present behind it with the title's thread in it
/// past the title's 30 s watchdog.
fn aside() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LARP_AMBIENT_ASIDE").is_some_and(|v| v == "1"))
}

fn pass() -> Option<&'static Pass> {
    if !aside() {
        return PASS.get_or_init(build).as_ref();
    }
    static ASKED: std::sync::Once = std::sync::Once::new();
    ASKED.call_once(|| {
        let made = std::thread::Builder::new()
            .name("victory-ambient".into())
            .spawn(|| {
                let began = std::time::Instant::now();
                PASS.get_or_init(build);
                tracing::info!(
                    ms = began.elapsed().as_millis() as u64,
                    "the passes of the stand-in for the indirect light are made"
                );
            });
        if let Err(e) = made {
            tracing::warn!(error = %e, "no thread to make the stand-in for the indirect light");
            let _ = PASS.set(None);
        }
    });
    PASS.get()?.as_ref()
}

/// Starts making the passes on the `victory-ambient` thread at startup
/// (with `LARP_AMBIENT_ASIDE=1`), so they are ready by the first frame of
/// the world instead of being asked for by it (deVIant-2 measured a
/// 300-520 ms first-frame stall without this).
pub(crate) fn prewarm() {
    if aside() && (set() != Set::Off || specular().is_some()) {
        let _ = pass();
    }
}

/// For the light of a mirror's view ([`crate::mirror`]): what the resolve's
/// stand-in gives a room, to be given to the mirror's view too. The cells
/// (their last one the slow mean of the light the picture sends out) and the
/// points (each colour's light at a place of the picture, in `w`), both
/// buffers in the unordered access state; the share of the estimate and the
/// constant. `None` while the stand-in is off or has kept no frame yet.
pub(crate) fn around() -> Option<(&'static ID3D12Resource, &'static ID3D12Resource, f32, f32)> {
    let (level, constant) = match set() {
        Set::Off => return None,
        Set::Estimate(level) => (level, 0.0),
        Set::Constant(level) => (0.0, level),
    };
    if constant == 0.0 && !KEPT.load(std::sync::atomic::Ordering::Relaxed) {
        return None;
    }
    let pass = pass()?;
    Some((&pass.cells, &pass.points, level, constant))
}

fn uav_barrier(list: &ID3D12GraphicsCommandList) {
    let barrier = D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE_UAV, ..Default::default() };
    // SAFETY: an open list; the barrier names no resource.
    unsafe { list.ResourceBarrier(&[barrier]) };
}

fn parse_neutral(value: &str) -> Option<f32> {
    value.trim().parse::<f32>().ok().filter(|v| v.is_finite() && *v > 0.0).map(|v| v.min(2.0))
}

fn neutral_cell() -> &'static AtomicU32 {
    static LEVEL: OnceLock<AtomicU32> = OnceLock::new();
    LEVEL.get_or_init(|| {
        let level = parse_neutral(&std::env::var("LARP_PROBE_NEUTRAL").unwrap_or_default());
        AtomicU32::new(level.unwrap_or(0.0).to_bits())
    })
}

fn neutral_for_preset(preset: u8, level: Option<f32>) -> Option<f32> {
    // An explicit F10 preset (1 Day / indoor, 2 Night / contrast) must change
    // the lighting through its ambient/night pair. The neutral fill replaces
    // the diffuse resolve early and ignores that pair, so it would hide the
    // preset; only the file preset (0, ambient-live.txt) uses the neutral
    // fill. The file's values stay underneath for when preset 0 is selected.
    if preset == 0 { level } else { None }
}

pub(crate) fn neutral_level() -> Option<f32> {
    let level = Some(f32::from_bits(neutral_cell().load(AtomicOrdering::Relaxed))).filter(|v| *v > 0.0);
    neutral_for_preset(PRESET.load(AtomicOrdering::Relaxed), level)
}

/// `neutral=<level>` of `LARP_AMBIENT_LIVE` (0: off).
fn set_neutral_live(spec: &str) {
    let level = parse_neutral(spec).unwrap_or(0.0);
    neutral_cell().store(level.to_bits(), AtomicOrdering::Relaxed);
    tracing::info!(level, "probe neutral: updated live");
}

fn neutral_image(role: Role, desc: &D3D12_RESOURCE_DESC) -> bool {
    role == Role::Resolve
        && desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && desc.Format == windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32_UINT
        && desc.SampleDesc.Count == 1
        && desc.DepthOrArraySize == 1
        && desc.Width > 0 && desc.Width <= u64::from(u32::MAX) && desc.Height > 0
}

/// A default UAV uses mip zero; explicit views must name a 2D R32_UINT
/// mip-zero colour plane so full-resource dispatch bounds are valid.
/// The host's view words are `D3D12_UNORDERED_ACCESS_VIEW_DESC`: word 0 the
/// format (0: the resource's own), word 1 the dimension (4: Texture2D), word
/// 2 the mip slice, word 3 the plane slice. Words 4 and 5 are unused tail /
/// padding and can hold stack garbage from the title, so they must not be
/// tested; the 1-mip light texture has mip 0 and plane 0. `neutral_image`
/// checks the resource itself.
pub(crate) fn neutral_uav(words: Option<&[u32; 10]>) -> bool {
    words.is_none_or(|d| {
        matches!(crate::resource::pc_format(d[0]), 0 | 42) && d[1] == 4 && d[2] == 0 && d[3] == 0
    })
}

/// Whether the diffuse resolve's light-image view can be replaced by the
/// neutral fill. The title creates texture UAVs both as ordinary descriptors
/// (`View::Unordered`) and as placed UAVs (`View::Placed(true, ..)`); both
/// carry the same first ten view-description words. Accepting only the first
/// kind silently skipped `LARP_PROBE_NEUTRAL`/`neutral=2` on the title's
/// resolve and left it on the estimate raise (colored probe residue at night,
/// #120).
pub(crate) fn neutral_view(view: &crate::descriptor::View) -> bool {
    match view {
        crate::descriptor::View::Unordered(_, _, words) => neutral_uav(words.as_ref()),
        crate::descriptor::View::Placed(true, _, desc) => {
            let mut words = [0u32; 10];
            words.copy_from_slice(&desc[..10]);
            neutral_uav(Some(&words))
        }
        _ => false,
    }
}

const NEUTRAL_SOURCE: &str = r#"
#define RS "RootConstants(num32BitConstants=3, b0), DescriptorTable(UAV(u0))"
cbuffer Params : register(b0) { float level; uint width; uint height; };
RWTexture2D<uint> light : register(u0);
uint pack(float3 c) {
    float peak = max(c.r, max(c.g, c.b));
    int exponent = max(-16, int(floor(log2(max(peak, 1e-9))))) + 1;
    float scale = exp2(float(exponent - 9));
    uint3 m = uint3(floor(c / scale + 0.5));
    if (max(m.r, max(m.g, m.b)) > 511) {
        exponent++; scale *= 2; m = uint3(floor(c / scale + 0.5));
    }
    return (uint(exponent + 15) << 27) | m.r | (m.g << 9) | (m.b << 18);
}
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void neutral(uint3 at : SV_DispatchThreadID) {
    if (at.x >= width || at.y >= height) return;
    light[at.xy] = pack(float3(1.0, 0.98, 0.94) * level);
}
"#;

struct NeutralPass {
    root: ID3D12RootSignature,
    pipeline: ID3D12PipelineState,
}

fn make_neutral(device: &ID3D12Device) -> windows::core::Result<NeutralPass> {
    let code = crate::host::compile(NEUTRAL_SOURCE, s!("neutral"), s!("cs_5_1"))?;
    // SAFETY: the shader contains its root signature; the code lives through creation.
    unsafe {
        let root: ID3D12RootSignature = device.CreateRootSignature(0, &code)?;
        let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(&root),
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
            ..Default::default()
        };
        Ok(NeutralPass { root, pipeline: device.CreateComputePipelineState(&desc)? })
    }
}

/// Replaces only the diffuse probe UAV, before materials and the UI are composed.
/// Called after a direct nonempty dispatch, even when no matching depth exists:
/// `depth` is the scene's, of the image's own size, for the fill's form
/// ([`shape`]); without it the fill is flat.
pub(crate) fn neutral_after(
    list: &HostList,
    role: Role,
    desc: &D3D12_RESOURCE_DESC,
    image: D3D12_GPU_DESCRIPTOR_HANDLE,
    depth: Option<D3D12_GPU_DESCRIPTOR_HANDLE>,
) -> bool {
    let Some(level) = neutral_level().filter(|_| neutral_image(role, desc)) else { return false };
    // With rays (here only with `LARP_AMBIENT_RT`'s band, [`on`]) the
    // band's keep and raise run instead: the traced light is kept, not replaced.
    if builder_runs() {
        return false;
    }
    let size = [desc.Width as u32, desc.Height];
    let scene = scene();
    if scene > 0.0 {
        return neutral_scene(list, level, scene, size, image, depth);
    }
    // The fill as it was: an absolute level, whatever the hour (`scene` off).
    let probed = if diag_on() { pass() } else { None };
    if let Some(main) = probed {
        probe(list, main, image, size, 0);
    }
    static PASS: OnceLock<Option<NeutralPass>> = OnceLock::new();
    let Some(pass) = PASS.get_or_init(|| {
        make_neutral(&host()?.device)
            .inspect_err(|error| tracing::warn!(%error, "neutral probe replacement unavailable"))
            .ok()
    }) else { return false };
    let words = [level.to_bits(), desc.Width as u32, desc.Height];
    let l = &list.list;
    // SAFETY: the title just wrote this UAV; its heap remains set and its
    // lifetime is held by the title's dispatch. No depth descriptor is bound.
    unsafe {
        uav_barrier(l);
        l.SetComputeRootSignature(&pass.root);
        l.SetComputeRoot32BitConstants(0, 3, words.as_ptr().cast(), 0);
        l.SetComputeRootDescriptorTable(1, image);
        l.SetPipelineState(&pass.pipeline);
        l.Dispatch((desc.Width as u32).div_ceil(8), desc.Height.div_ceil(8), 1);
        uav_barrier(l);
    }
    if let Some(main) = probed {
        probe(list, main, image, size, 1);
    }
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| tracing::info!(level, "neutral probe replacement recorded (LARP_PROBE_NEUTRAL)"));
    diag_note(Path::NeutralFixed);
    true
}

/// The neutral fill bounded by the scene (`scene` > 0): in the stand-in's
/// own passes, which hold the scene's mean. False (the title's light stays,
/// and the raise is asked next, which waits as well) until a frame's light
/// was kept or while the passes are being made. With `shape` and a `depth`
/// the fill has form in dark scenes; else it is flat.
fn neutral_scene(
    list: &HostList,
    level: f32,
    scene: f32,
    size: [u32; 2],
    image: D3D12_GPU_DESCRIPTOR_HANDLE,
    depth: Option<D3D12_GPU_DESCRIPTOR_HANDLE>,
) -> bool {
    use std::sync::atomic::Ordering;
    // (Counted as waiting by `after`, which is asked next.)
    if !KEPT.load(Ordering::Relaxed) {
        return false;
    }
    let Some(pass) = pass() else {
        return false;
    };
    let Some(neutral) = &pass.neutral else {
        return false;
    };
    probe(list, pass, image, size, 0);
    list.keep(&pass.cells);
    list.keep(&pass.points);
    let mut words = [0u32; WORDS];
    words[1] = level.to_bits();
    words[6] = size[0];
    words[7] = size[1];
    words[SCENE] = scene.to_bits();
    words[SCENE_DAY] = scene_day().to_bits();
    let form = shape();
    let shaped = pass.shaped.as_ref().zip(depth).filter(|_| form > 0.0);
    if shaped.is_some() {
        let [strength, radius] = shade();
        for (to, v) in words[2..6].iter_mut().zip([strength, radius, NEAR, TAN_Y]) {
            *to = v.to_bits();
        }
        words[SHAPE] = form.to_bits();
    }
    let l = &list.list;
    // SAFETY: an open list with the heap of the view set; the title's program
    // has just written the image through this view, so its texture is in the
    // state the view needs; the depth is one the program has just read. The
    // flat fill reads no depth (the table is given the image's view, as
    // `without_depth` does); buffers the list keeps.
    unsafe {
        uav_barrier(l);
        l.SetComputeRootSignature(&pass.root);
        l.SetComputeRoot32BitConstants(0, WORDS as u32, words.as_ptr().cast(), 0);
        l.SetComputeRootDescriptorTable(1, shaped.map_or(image, |(_, depth)| depth));
        l.SetComputeRootDescriptorTable(2, image);
        l.SetComputeRootUnorderedAccessView(3, pass.cells.GetGPUVirtualAddress());
        l.SetComputeRootUnorderedAccessView(4, pass.points.GetGPUVirtualAddress());
        let run = |pso: &ID3D12PipelineState, x, y| {
            l.SetPipelineState(pso);
            l.Dispatch(x, y, 1);
            uav_barrier(l);
        };
        if shaped.is_some() {
            // Not told to `gathered_for`: by day this gather leaves the
            // points as they were.
            run(&pass.place, 8, 9);
            run(&pass.gather, 20, 12);
        }
        run(shaped.map_or(neutral, |(pso, _)| pso), size[0].div_ceil(8), size[1].div_ceil(8));
    }
    probe(list, pass, image, size, 1);
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| tracing::info!(level, scene, "neutral fill bounded by the scene's light recorded (LARP_AMBIENT_SCENE)"));
    if shaped.is_some() {
        static SHAPED: std::sync::Once = std::sync::Once::new();
        SHAPED.call_once(|| tracing::info!(form, "neutral fill given form in dark scenes (LARP_AMBIENT_SHAPE)"));
    }
    diag_note(if shaped.is_some() { Path::NeutralShaped } else { Path::NeutralScene });
    true
}

/// `LARP_AMBIENT_DIAG=1` (off by default): every 5 s an info line says
/// which path the resolve's stand-in took (fixed fill, bounded fill, raise,
/// waiting) and what 64 texels of the light image held right before and
/// right after it (mean and top luminance, texels not a number), with the
/// scene's means and the levels the shader worked out. Two one-group
/// dispatches per resolve write 64 bytes to a buffer in system memory the
/// CPU maps: no copy, no wait; the line reads what the card last wrote.
fn diag_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("LARP_AMBIENT_DIAG").is_some_and(|v| v == "1");
        if on {
            tracing::info!(
                variable = %std::env::var("LARP_AMBIENT").unwrap_or_default(),
                parsed = ?set(),
                "ambient diagnostics on (LARP_AMBIENT_DIAG=1)"
            );
        }
        on
    })
}

struct Diag {
    buffer: ID3D12Resource,
    data: *const f32,
}
// SAFETY: the buffer is free-threaded; the mapping lives as long as it and is
// only read, a float at a time.
unsafe impl Send for Diag {}
// SAFETY: as above.
unsafe impl Sync for Diag {}

fn diag() -> Option<&'static Diag> {
    static DIAG: OnceLock<Option<Diag>> = OnceLock::new();
    DIAG.get_or_init(|| {
        if !diag_on() {
            return None;
        }
        let made = host().and_then(|h| h.shared_buffer(crate::hostmem::Pool::Bind, 64));
        if made.is_none() {
            tracing::warn!("ambient diagnostics: no buffer the CPU maps; probes left out");
        }
        made.map(|(buffer, data)| Diag { buffer, data: data.cast_const().cast() })
    })
    .as_ref()
}

/// The 8x8 probe of the light image into slot `slot` (0 before, 1 after) of
/// the diagnostic buffer ([`diag_on`]). Replaces the list's compute root
/// signature and pipeline when it records.
fn probe(list: &HostList, pass: &Pass, image: D3D12_GPU_DESCRIPTOR_HANDLE, size: [u32; 2], slot: u32) {
    let (Some(diag), Some(pso)) = (diag(), pass.probe.as_ref()) else {
        return;
    };
    list.keep(&pass.cells);
    list.keep(&diag.buffer);
    let mut words = [0u32; WORDS];
    words[6] = size[0];
    words[7] = size[1];
    words[PROBE_SLOT] = slot;
    let l = &list.list;
    // SAFETY: as `neutral_scene`: the image's view in the heap set, no depth
    // read, buffers the list keeps (the diagnostic one in the points' place).
    unsafe {
        uav_barrier(l);
        l.SetComputeRootSignature(&pass.root);
        l.SetComputeRoot32BitConstants(0, WORDS as u32, words.as_ptr().cast(), 0);
        l.SetComputeRootDescriptorTable(1, image);
        l.SetComputeRootDescriptorTable(2, image);
        l.SetComputeRootUnorderedAccessView(3, pass.cells.GetGPUVirtualAddress());
        l.SetComputeRootUnorderedAccessView(4, diag.buffer.GetGPUVirtualAddress());
        l.SetPipelineState(pso);
        l.Dispatch(1, 1, 1);
        uav_barrier(l);
    }
}

/// Which path the resolve's stand-in took, counted for [`diag_note`]'s line.
#[derive(Clone, Copy)]
enum Path {
    /// `neutral=` as an absolute level (`scene` off).
    NeutralFixed,
    /// `neutral=` bounded by the scene.
    NeutralScene,
    /// The estimate's raise (`neutral` off).
    Raise,
    /// Nothing yet: no frame's light kept, or the passes not made.
    NotReady,
    /// `neutral=` bounded by the scene, with form (`shape`).
    NeutralShaped,
}

static DIAG_PATHS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

fn diag_note(path: Path) {
    if !diag_on() {
        return;
    }
    DIAG_PATHS[path as usize].fetch_add(1, AtomicOrdering::Relaxed);
    static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    let now = std::time::Instant::now();
    {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        match *last {
            Some(at) if now.duration_since(at).as_secs() < 5 => return,
            _ => *last = Some(now),
        }
    }
    let [fixed, bounded, raise, waiting, shaped] = [0, 1, 2, 3, 4].map(|i| DIAG_PATHS[i].swap(0, AtomicOrdering::Relaxed));
    let mut v = [0f32; 16];
    if let Some(diag) = diag() {
        for (i, to) in v.iter_mut().enumerate() {
            // SAFETY: 16 floats of the mapped buffer of 64 bytes; the card may
            // be writing them, so each is read on its own and may be a frame old.
            *to = unsafe { diag.data.add(i).read_volatile() };
        }
    }
    let scene_mean = v[11];
    let neutral = neutral_level().unwrap_or(0.0);
    let suspect = |x: f32| !x.is_finite() || x > 64.0;
    tracing::info!(
        set = ?set(),
        neutral,
        scene = scene(),
        night = night(),
        shape = shape(),
        fixed,
        bounded,
        shaped,
        raise,
        waiting,
        before_mean = v[0],
        before_top = v[1],
        before_bad = v[2],
        after_mean = v[4],
        after_top = v[5],
        after_bad = v[6],
        scene_mean,
        fast_mean = dot_luma([v[12], v[13], v[14]]),
        scene_day = scene_day(),
        neutral_used = scene_bounded(neutral, scene(), scene_day(), scene_mean),
        night_used = scene_bounded(night(), scene(), scene_day(), scene_mean),
        probes = v[15],
        "ambient diag over 5 s (luminance in the probes' units; *_bad: texels not a number)"
    );
    if suspect(v[5]) || v[2] + v[6] > 0.0 {
        tracing::warn!(after_top = v[5], before_bad = v[2], after_bad = v[6], "ambient diag: light image out of range after the stand-in");
    }
}

fn dot_luma(c: [f32; 3]) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

/// Whether the light of a frame has been kept: the estimate has something
/// to begin with.
static KEPT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether the points have been gathered once (by either stand-in): what
/// [`without_depth`] may read of them.
static GATHERED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// `LARP_AMBIENT_SPECULAR_BOUND=1` (off by default): a dispatch of the miss
/// program whose tables hold the rays' image and no depth of the picture is
/// followed all the same, by [`without_depth`].
///
/// Why: in the title's first minutes (the office of the opening, sessions
/// 2026-11-28 00:37 and 00:45) the place of the depth held a 1x1 texture and
/// no table entry was a depth of twice the image's size, so the stand-in ran
/// in no frame for about three minutes: 241 to 570 dispatches every ten
/// seconds left with the sky's light, in a room a hundred times darker. Skin,
/// glasses and eyes mirrored the sky.
fn bound_asked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LARP_AMBIENT_SPECULAR_BOUND").is_some_and(|v| v == "1"))
}

/// What the passes read and write, as views in the heap the list has set.
pub(crate) struct Views {
    /// The image the title's program just wrote.
    pub(crate) image: D3D12_GPU_DESCRIPTOR_HANDLE,
    /// The scene's depth, for [`Role::Resolve`].
    pub(crate) depth: D3D12_GPU_DESCRIPTOR_HANDLE,
    /// The size of the image, and how many slices it has.
    pub(crate) size: [u32; 2],
    pub(crate) slices: u32,
    /// The size of the depth (the image's but for [`Role::Miss`]).
    pub(crate) depth_size: [u32; 2],
}

/// For the line every ten seconds: what the stand-in for reflections did.
struct Said {
    /// Dispatches of the miss program it followed, frames they were in,
    /// and those it left as they were: of water, and before a frame's
    /// light was kept (or no tables).
    ran: AtomicU64,
    frames: AtomicU64,
    water: AtomicU64,
    not_ready: AtomicU64,
    /// Those followed without a depth ([`without_depth`]).
    bound: AtomicU64,
    last_frame: AtomicU64,
    /// Bit 0 opaque surfaces, 1 alpha, 2 water, 3 others.
    layers: AtomicU64,
}

static SAID_MISS: Said = Said {
    ran: AtomicU64::new(0),
    frames: AtomicU64::new(0),
    water: AtomicU64::new(0),
    not_ready: AtomicU64::new(0),
    bound: AtomicU64::new(0),
    last_frame: AtomicU64::new(u64::MAX),
    layers: AtomicU64::new(0),
};

/// What came of a dispatch of the miss program, counted for the line.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum MissNote {
    Ran(u32),
    Water,
    NotReady,
    /// Followed without a depth ([`without_depth`]).
    Bound,
}

/// Counts what came of a dispatch of the miss program; every ten seconds an
/// info line says it, so a run shows that the stand-in ran and where.
pub(crate) fn note_miss(note: MissNote) {
    use AtomicOrdering::Relaxed;
    if specular().is_none() {
        return;
    }
    let s = &SAID_MISS;
    match note {
        MissNote::Ran(layer) => {
            s.ran.fetch_add(1, Relaxed);
            s.layers.fetch_or(1 << layer.min(3), Relaxed);
            let frame = crate::frame::current();
            if s.last_frame.swap(frame, Relaxed) != frame {
                s.frames.fetch_add(1, Relaxed);
            }
        }
        MissNote::Water => {
            s.water.fetch_add(1, Relaxed);
        }
        MissNote::NotReady => {
            s.not_ready.fetch_add(1, Relaxed);
        }
        MissNote::Bound => {
            s.bound.fetch_add(1, Relaxed);
        }
    }
    static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let now = std::time::Instant::now();
    let Some(since) = *last else {
        *last = Some(now);
        return;
    };
    if now.duration_since(since).as_secs_f32() < 10.0 {
        return;
    }
    *last = Some(now);
    let layers = s.layers.swap(0, Relaxed);
    let named: Vec<&str> = [(1, "opaque"), (2, "alpha"), (4, "water"), (8, "other")]
        .iter()
        .filter(|(bit, _)| layers & bit != 0)
        .map(|(_, name)| *name)
        .collect();
    let Specular { share, sky } = specular().unwrap_or(Specular { share: 0.0, sky: 0.0 });
    tracing::info!(
        "a stand-in for reflections (LARP_AMBIENT_SPECULAR={share},{sky}) in the last {:.0} s: \
         {} frames, {} dispatches of CS_RayMiss followed (surfaces: {}), each by an estimate along \
         the reflected direction put in right after it (before CS_ResolveScreenSpace); {} of water or the alpha layer \
         and {} before a frame's light was kept left as the title had them; {} without a depth among their tables \
         given the light around instead, whatever its direction (LARP_AMBIENT_SPECULAR_BOUND=1: now {})",
        now.duration_since(since).as_secs_f32(),
        s.frames.swap(0, Relaxed),
        s.ran.swap(0, Relaxed),
        if named.is_empty() { "none".to_owned() } else { named.join(", ") },
        s.water.swap(0, Relaxed),
        s.not_ready.swap(0, Relaxed),
        s.bound.swap(0, Relaxed),
        if bound_asked() { "on" } else { "off" },
    );
}

/// After a dispatch of the miss program whose tables hold the rays' image
/// (`views.image`) and no depth of the picture, in `list` with the program's
/// view heap set ([`bound_asked`]). No point and no normal can be had, so no
/// reflected direction: every texel takes the light the points gathered
/// around the surface seen there (last frame's, by its place on screen), and
/// the room's slow mean before any were gathered. The screen-space resolve
/// that comes next still writes what it found over it, as after [`after`].
/// Replaces the list's compute root signature and pipeline; false if it
/// recorded nothing (the switch is off, or no frame's light was kept yet).
pub(crate) fn without_depth(list: &HostList, views: &Views) -> bool {
    use std::sync::atomic::Ordering;
    let Some(Specular { share, sky }) = specular() else {
        return false;
    };
    if !bound_asked() || !KEPT.load(Ordering::Relaxed) {
        return false;
    }
    let Some(pass) = pass() else {
        return false;
    };
    let Some(bound) = &pass.bound else {
        return false;
    };
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| {
        tracing::info!(
            size = ?views.size,
            share,
            sky,
            "a stand-in for reflections without the scene's depth (LARP_AMBIENT_SPECULAR_BOUND=1)"
        );
    });
    list.keep(&pass.cells);
    list.keep(&pass.points);
    let gathered = if GATHERED.load(Ordering::Relaxed) { 1.0f32 } else { 0.0 };
    let mut words = [0u32; WORDS];
    for (to, v) in words.iter_mut().zip([share, sky, gathered]) {
        *to = v.to_bits();
    }
    // bound_light reads `hue` and `knee` too.
    words[14] = hue().to_bits();
    words[17] = knee().to_bits();
    let l = &list.list;
    // SAFETY: an open list with the heap of the view set; the title's program
    // has just written the image through this view, so its texture is in the
    // state the view needs; the pass reads no depth (the table is given the
    // image's view, as the keep is: `draw.rs`); buffers the list keeps.
    unsafe {
        uav_barrier(l);
        l.SetComputeRootSignature(&pass.root);
        l.SetComputeRoot32BitConstants(0, WORDS as u32, words.as_ptr().cast(), 0);
        l.SetComputeRootDescriptorTable(1, views.image);
        l.SetComputeRootDescriptorTable(2, views.image);
        l.SetComputeRootUnorderedAccessView(3, pass.cells.GetGPUVirtualAddress());
        l.SetComputeRootUnorderedAccessView(4, pass.points.GetGPUVirtualAddress());
        l.SetPipelineState(bound);
        l.Dispatch(views.size[0].div_ceil(8), views.size[1].div_ceil(8), 1);
        uav_barrier(l);
    }
    true
}

/// [EXP] Wave 5: `LARP_EXP_AMBIENT_CLEAN=1` skips small secondary/PIP viewports
/// so phone camera / probe passes never clobber the main camera's GI cell buffers.
fn exp_ambient_clean() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("LARP_EXP_AMBIENT_CLEAN").is_some_and(|v| v == "1");
        tracing::info!(active = on, "[EXP] LARP_EXP_AMBIENT_CLEAN={}", u8::from(on));
        on
    })
}

fn is_small_secondary_viewport(size: [u32; 2]) -> bool {
    static SKIPPED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    // Only skip genuine tiny secondary/PIP/probe viewports (e.g. 80x46).
    // Never skip half-res main GI/RT passes (e.g. 640x360 at 1080p DLSS Performance).
    if size[0] == 0 || size[1] == 0 {
        return false;
    }
    if size[0] < 320 || size[1] < 180 {
        let n = SKIPPED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        if n == 1 || n.is_power_of_two() {
            tracing::info!(
                width = size[0],
                height = size[1],
                skipped = n,
                "[EXP] ambient_clean: skipped tiny secondary viewport GI overwrite"
            );
        }
        return true;
    }
    false
}

/// The title's frame (its presents so far), the depth's view and size the
/// points were last gathered from, by either stand-in.
static LAST_GATHER: Mutex<Option<(u64, u64, [u32; 2])>> = Mutex::new(None);

/// Whether the points were gathered already in this frame from this depth
/// (`ask`), or (not `ask`) that they now are, whatever was asked. With `ask`,
/// a no is taken as the gather about to be recorded. Off with
/// `LARP_AMBIENT_GATHER_ONCE=0`.
fn gathered_for(views: &Views, ask: bool) -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    let on = *ON.get_or_init(|| !std::env::var_os("LARP_AMBIENT_GATHER_ONCE").is_some_and(|v| v == "0"));
    let key = (crate::queue::presented(), views.depth.ptr, views.depth_size);
    let mut last = LAST_GATHER.lock().unwrap_or_else(|e| e.into_inner());
    if on && ask && *last == Some(key) {
        return true;
    }
    *last = Some(key);
    false
}

/// The bound of what glossy surfaces reflect ([`gloss`]) on each of `images`
/// (its view, how it is held, its size), right after the program that writes
/// them or in its place. Replaces the list's compute root signature and
/// pipeline; false if it recorded nothing.
pub(crate) fn gloss_after(list: &HostList, images: &[(D3D12_GPU_DESCRIPTOR_HANDLE, Held, [u32; 2])]) -> bool {
    let level = gloss();
    if level <= 0.0 || images.is_empty() || !KEPT.load(AtomicOrdering::Relaxed) {
        return false;
    }
    let Some(pass) = pass() else {
        return false;
    };
    list.keep(&pass.cells);
    list.keep(&pass.points);
    let mut words = [0u32; WORDS];
    words[0] = level.to_bits();
    words[GLOSS_DAY] = gloss_day().to_bits();
    crate::cardzones::own(list, "layer: indirect light, the bound on glossy surfaces");
    let l = &list.list;
    // SAFETY: as `after`: an open list with the views' heap set and the
    // program that writes these views bound, so their textures are in the
    // state the views need; no depth is read (that table is given an image's
    // view, as `without_depth` does); buffers the list keeps.
    unsafe {
        uav_barrier(l);
        l.SetComputeRootSignature(&pass.root);
        l.SetComputeRoot32BitConstants(0, WORDS as u32, words.as_ptr().cast(), 0);
        l.SetComputeRootDescriptorTable(1, images[0].0);
        l.SetComputeRootUnorderedAccessView(3, pass.cells.GetGPUVirtualAddress());
        l.SetComputeRootUnorderedAccessView(4, pass.points.GetGPUVirtualAddress());
        for &(image, held, size) in images {
            let Some(pso) = &pass.gloss[held as usize] else {
                continue;
            };
            l.SetComputeRootDescriptorTable(2, image);
            l.SetPipelineState(pso);
            l.Dispatch(size[0].div_ceil(8), size[1].div_ceil(8), 1);
        }
        uav_barrier(l);
    }
    true
}

/// After the title's program of that role, in `list` with the program's view
/// heap set. Replaces the list's compute root signature and pipeline; false
/// if it recorded nothing.
pub(crate) fn after(list: &HostList, role: Role, views: &Views) -> bool {
    use std::sync::atomic::Ordering;
    if exp_ambient_clean() && is_small_secondary_viewport(views.size) {
        return false;
    }
    let Some(pass) = pass() else {
        return false;
    };
    // The share of the estimate, and the constant (for reflections: the
    // share of the title's sky kept); the keep runs for either stand-in.
    let (level, constant) = match (role, set(), specular()) {
        (Role::Miss, _, Some(s)) => (s.share, s.sky),
        (Role::Miss, _, None) => return false,
        (Role::Radiance, Set::Off, Some(_)) => (0.0, 0.0),
        (_, Set::Off, _) => return false,
        (_, Set::Estimate(level), _) => (level, 0.0f32),
        (_, Set::Constant(level), _) => (0.0, level),
    };
    let estimate = role == Role::Miss || constant == 0.0;
    if role != Role::Radiance && estimate && !KEPT.load(Ordering::Relaxed) {
        if role == Role::Miss {
            note_miss(MissNote::NotReady);
        }
        if role == Role::Resolve {
            diag_note(Path::NotReady);
        }
        return false;
    }
    if role == Role::Air && (constant > 0.0 || air() == 0.0) {
        return false;
    }
    static SAID: Mutex<u32> = Mutex::new(0);
    {
        let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
        if *said < 5 {
            *said += 1;
            tracing::info!(?role, size = ?views.size, level, constant, "a stand-in for the indirect light");
        }
    }
    list.keep(&pass.cells);
    list.keep(&pass.points);
    let [strength, radius] = shade();
    let floats = [level, constant, strength, radius, NEAR, TAN_Y];
    let mut words = [0u32; WORDS];
    for (to, v) in words.iter_mut().zip(floats) {
        *to = v.to_bits();
    }
    let (least, most) = bounds();
    words[6] = views.depth_size[0];
    words[7] = views.depth_size[1];
    words[8] = 0.04f32.to_bits();
    words[MOST] = most.to_bits();
    words[10] = air().to_bits();
    words[11] = if once() { 1.0f32 } else { 0.0 }.to_bits();
    words[12] = raise_flags(chroma_scrub(), whole_cell().load(AtomicOrdering::Relaxed));
    words[LEAST] = least.to_bits();
    words[14] = hue().to_bits();
    words[15] = self_share().to_bits();
    words[16] = calm().to_bits();
    words[17] = knee().to_bits();
    words[18] = night().to_bits();
    words[SCENE] = scene().to_bits();
    words[SCENE_DAY] = scene_day().to_bits();
    let part = match role {
        Role::Radiance => "layer: indirect light, what the picture sends out",
        Role::Air => "layer: indirect light, the air",
        Role::Miss => "layer: indirect light, reflections",
        Role::Resolve => "layer: indirect light, the gather",
    };
    crate::cardzones::own(list, part);
    let l = &list.list;
    // SAFETY: an open list with the heap of the views set; the title's
    // program has just used both views, so their textures are in the states
    // these views need; buffers the list keeps.
    unsafe {
        uav_barrier(l);
        l.SetComputeRootSignature(&pass.root);
        l.SetComputeRoot32BitConstants(0, WORDS as u32, words.as_ptr().cast(), 0);
        l.SetComputeRootDescriptorTable(1, views.depth);
        l.SetComputeRootDescriptorTable(2, views.image);
        l.SetComputeRootUnorderedAccessView(3, pass.cells.GetGPUVirtualAddress());
        l.SetComputeRootUnorderedAccessView(4, pass.points.GetGPUVirtualAddress());
        let run = |pso: &ID3D12PipelineState, x, y, z| {
            l.SetPipelineState(pso);
            l.Dispatch(x, y, z);
            uav_barrier(l);
        };
        match role {
            Role::Radiance => {
                run(&pass.keep, 64, 36, 1);
                run(&pass.mean, 1, 1, 1);
                KEPT.store(true, Ordering::Relaxed);
            }
            Role::Air => run(&pass.air, views.size[0].div_ceil(8), views.size[1].div_ceil(8), views.slices.div_ceil(2)),
            Role::Resolve => {
                if constant == 0.0 {
                    run(&pass.place, 8, 9, 1);
                    run(&pass.gather, 20, 12, 1);
                    GATHERED.store(true, Ordering::Relaxed);
                    gathered_for(views, false);
                }
                // What the title's resolve left, before the raise
                // (diagnostics only): the probe resets the root arguments, so
                // the raise's are set again.
                if diag_on() {
                    probe(list, pass, views.image, views.size, 0);
                    l.SetComputeRootSignature(&pass.root);
                    l.SetComputeRoot32BitConstants(0, WORDS as u32, words.as_ptr().cast(), 0);
                    l.SetComputeRootDescriptorTable(1, views.depth);
                    l.SetComputeRootDescriptorTable(2, views.image);
                    l.SetComputeRootUnorderedAccessView(3, pass.cells.GetGPUVirtualAddress());
                    l.SetComputeRootUnorderedAccessView(4, pass.points.GetGPUVirtualAddress());
                }
                crate::cardzones::own(list, "layer: indirect light, the raise");
                run(&pass.raise, views.size[0].div_ceil(8), views.size[1].div_ceil(8), 1);
                probe(list, pass, views.image, views.size, 1);
                diag_note(Path::Raise);
            }
            Role::Miss => {
                // The points afresh, from this frame's depth: the diffuse
                // stand-in makes them later in the frame. Once a frame and
                // depth: the miss program runs for opaque, then transparent
                // surfaces, of the same picture's depth, and a second place
                // and gather made the same points (~1 ms on a GTX 1080).
                if !gathered_for(views, true) {
                    run(&pass.place, 8, 9, 1);
                    run(&pass.gather, 20, 12, 1);
                    GATHERED.store(true, Ordering::Relaxed);
                }
                run(&pass.reflect, views.size[0].div_ceil(8), views.size[1].div_ceil(8), 1);
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every pass of [`SOURCE`] and the fixed neutral pass compile with the
    /// system's compiler, as `make` and `make_neutral` ask for them.
    #[test]
    fn every_pass_compiles() {
        let entries = [
            ("KEEP", s!("keep")),
            ("KEEP", s!("mean")),
            ("PLACE", s!("place")),
            ("GATHER", s!("gather")),
            ("RAISE", s!("raise")),
            ("AIR", s!("clear_air")),
            ("REFLECT", s!("reflect_light")),
            ("BOUND", s!("bound_light")),
            ("NEUTRAL", s!("neutral_scene")),
            ("SHAPED", s!("shaped_fill")),
            ("GLOSS_PACKED", s!("cap_gloss")),
            ("GLOSS_THIN", s!("cap_gloss")),
            ("GLOSS_WIDE", s!("cap_gloss")),
            ("PROBE", s!("probe")),
        ];
        for (part, entry) in entries {
            let code = crate::host::compile(&format!("#define {part}\n{SOURCE}"), entry, s!("cs_5_1"));
            // SAFETY: the names are static, NUL-terminated literals.
            assert!(code.is_ok(), "{part} {} did not compile", unsafe { entry.to_string() }.unwrap_or_default());
        }
        assert!(crate::host::compile(NEUTRAL_SOURCE, s!("neutral"), s!("cs_5_1")).is_ok());
    }

    /// The root constants the passes are given fill the cbuffer exactly.
    #[test]
    fn neutral_accepts_placed_and_ordinary_r32uint_texture2d_uavs() {
        use crate::descriptor::View;
        let mut words = [0u32; 16];
        words[0] = 42; // DXGI_FORMAT_R32_UINT
        words[1] = 4; // D3D12_UAV_DIMENSION_TEXTURE2D
        assert!(neutral_view(&View::Placed(true, [0; 14], words)));
        // Ordinary views may carry stack garbage in the unused tail words.
        assert!(neutral_view(&View::Unordered(7, 0, Some([42, 4, 0, 0, 0xdead_beef, 0x1234_5678, 0, 0, 0, 0]))));
        assert!(neutral_view(&View::Unordered(7, 0, Some([0, 4, 0, 0, 0, 0, 0, 0, 0, 0]))));
        assert!(neutral_view(&View::Unordered(7, 0, None)));
        // A non-zero mip/plane slice or the wrong format/dimension is refused.
        assert!(!neutral_view(&View::Unordered(7, 0, Some([42, 4, 1, 0, 0, 0, 0, 0, 0, 0]))));
        assert!(!neutral_view(&View::Unordered(7, 0, Some([42, 4, 0, 1, 0, 0, 0, 0, 0, 0]))));
        words[0] = 28;
        assert!(!neutral_view(&View::Placed(true, [0; 14], words)));
        words[0] = 42;
        words[1] = 5;
        assert!(!neutral_view(&View::Placed(true, [0; 14], words)));
        // Shader views and buffers are not UAV writes of the light image.
        assert!(!neutral_view(&View::Shader(7, Some([42, 4, 0, 0, 0, 0, 0, 0, 0, 0]))));
    }

    #[test]
    fn root_constants_match_the_shader() {
        assert!(SOURCE.contains(&format!("num32BitConstants={WORDS}")));
        assert_eq!((SCENE, PROBE_SLOT, SHAPE), (WORDS - 5, WORDS - 4, WORDS - 3));
        assert_eq!((SCENE_DAY, GLOSS_DAY), (WORDS - 2, WORDS - 1));
    }

    /// The last thing the passes keep beside the cells is the last of their
    /// buffer.
    #[test]
    fn the_cells_buffer_ends_with_the_means_luminance() {
        for line in ["SHARES (2 * CELLS + 1)", "SCENE_AT (SHARES + 25 * CELLS)", "LUMA_AT (SCENE_AT + 1)", "WHOLE (LUMA_AT + 1)"] {
            assert!(SOURCE.contains(&format!("#define {line}\n")), "{line}");
        }
        let whole = 2 * CELLS + 1 + 25 * CELLS + 2;
        assert_eq!(CELL_BYTES, (whole + 1 + CELLS) * 16);
    }

    #[test]
    fn live_skip_line_is_optional_and_explicit_when_present() {
        let file = "ambient=6\nneutral=2\nscene=6\n";
        assert_eq!(live_skip_line(file), None);
        let file = "ambient=6\nskip = f22a76fcb967ee59,b58eb3ca6ee46427\n";
        assert_eq!(
            live_skip_line(file),
            Some("f22a76fcb967ee59,b58eb3ca6ee46427")
        );
        // An empty explicit key clears the live override; an absent key does not.
        assert_eq!(live_skip_line("ambient=6\nskip=\n"), Some(""));
    }

    /// Off (`scene` 0) the level is as before; on, it is never above the
    /// scene's light times `scene`, and a mean that is not a number is none.
    #[test]
    fn scene_bounds_fixed_levels() {
        // Off: unchanged, whatever the mean.
        assert_eq!(scene_bounded(2.0, 0.0, 0.0, 0.0), 2.0);
        assert_eq!(scene_bounded(0.9, 0.0, 0.03, f32::NAN), 0.9);
        // Bright scene: the bound is above the level, nothing changes.
        assert_eq!(scene_bounded(2.0, 1.0, 0.0, 3.6), 2.0);
        // Dark scene: the level follows the scene.
        assert!((scene_bounded(2.0, 1.0, 0.0, 0.08) - 0.08).abs() < 1e-6);
        assert!((scene_bounded(0.9, 4.0, 0.0, 0.05) - 0.2).abs() < 1e-6);
        // Nothing kept, or garbage: no fill rather than a white one.
        for day in [0.0, 0.03] {
            assert_eq!(scene_bounded(2.0, 1.0, day, 0.0), 0.0);
            assert_eq!(scene_bounded(2.0, 1.0, day, f32::NAN), 0.0);
            assert_eq!(scene_bounded(2.0, 1.0, day, f32::INFINITY), 0.0);
            assert_eq!(scene_bounded(2.0, 1.0, day, -1.0), 0.0);
        }
    }

    /// With `scene_day` the bound lets go of the fill by day, and is at night
    /// what it was. It never falls as the scene gets brighter.
    #[test]
    fn the_scenes_bound_lets_go_by_day() {
        let (noon, night) = (0.15, 0.004);
        assert!(scene_bounded(2.0, 6.0, 0.0, noon) < 1.0);
        assert_eq!(scene_bounded(2.0, 6.0, 0.03, noon), 2.0);
        let (with, without) = (scene_bounded(2.0, 6.0, 0.03, night), scene_bounded(2.0, 6.0, 0.0, night));
        assert!(with >= without && with < 1.05 * without, "{with} {without}");
        assert_eq!(day_share(0.03, 0.03), 2.0);
        let mut last = 0.0;
        for i in 0..200 {
            let level = scene_bounded(2.0, 6.0, 0.03, i as f32 * 0.001);
            assert!(level >= last);
            last = level;
        }
    }

    #[test]
    fn neutral_fill_is_left_to_the_file_preset() {
        // File preset (0): the file's neutral level applies. Explicit F10
        // presets (Day / indoor, Night / contrast) bypass the neutral fill so
        // their ambient/night pair is visible instead of being overwritten.
        assert_eq!(neutral_for_preset(0, Some(2.0)), Some(2.0));
        assert_eq!(neutral_for_preset(1, Some(2.0)), None);
        assert_eq!(neutral_for_preset(2, Some(2.0)), None);
        assert_eq!(neutral_for_preset(0, None), None);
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

    /// Any share above 0, however small, switches the stand-in on; 0 and
    /// what is not a number switch it off. With `neutral=` set the share
    /// never reaches the fill: why 0.000001 is as white as 0.8.
    #[test]
    fn a_tiny_share_is_on() {
        assert_eq!(parse("0"), Set::Off);
        assert_eq!(parse(""), Set::Off);
        assert_eq!(parse("-1"), Set::Off);
        assert_eq!(parse("0.000001"), Set::Estimate(0.000001));
        assert_eq!(parse("0.1"), Set::Estimate(0.1));
    }

    /// `scene=` reads as the other live factors do.
    #[test]
    fn scene_parses() {
        assert_eq!(parse_factor("", 0.0, 1.0e3), 0.0);
        assert_eq!(parse_factor("1", 0.0, 1.0e3), 1.0);
        assert_eq!(parse_factor("nan", 0.0, 1.0e3), 0.0);
        assert_eq!(parse_factor("-2", 0.0, 1.0e3), 0.0);
    }

    /// The bound takes the three formats, through views of the whole image.
    #[test]
    fn glossy_images_are_told_by_format_and_view() {
        use crate::descriptor::View;
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};
        let desc = |format| D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 8,
            Height: 8,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT(format),
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        let view = |format, mip| View::Unordered(7, 0, Some([format, 4, mip, 0, 0, 0, 0, 0, 0, 0]));
        for (format, held_as) in [(42, Held::Packed), (26, Held::Thin), (10, Held::Wide)] {
            assert_eq!(held(&desc(format), &view(format as u32, 0)), Some(held_as));
            assert_eq!(held(&desc(format), &View::Unordered(7, 0, None)), Some(held_as));
            assert_eq!(held(&desc(format), &view(format as u32, 1)), None);
        }
        assert_eq!(held(&desc(26), &view(42, 0)), None);
        assert_eq!(held(&desc(28), &view(28, 0)), None);
        assert_eq!([Held::Packed as usize, Held::Thin as usize, Held::Wide as usize], [0, 1, 2]);
    }

    /// With `gloss=` and the stand-in off the miss program runs again; every
    /// other case is as `raymiss=` says.
    #[test]
    fn the_miss_program_runs_when_nothing_can_bound_it() {
        assert!(miss_left_out(false, 1.5, false));
        assert!(!miss_left_out(false, 1.5, true));
        assert!(miss_left_out(false, 0.0, true));
        for (gloss, off) in [(0.0, false), (0.0, true), (1.5, false), (1.5, true)] {
            assert!(!miss_left_out(true, gloss, off));
        }
    }

    /// `shape=`: off by default, 1 the form, up to 2 more contrast.
    #[test]
    fn shape_parses() {
        assert_eq!(parse_factor("", 0.0, 2.0), 0.0);
        assert_eq!(parse_factor("0.5", 0.0, 2.0), 0.5);
        assert_eq!(parse_factor("2", 0.0, 2.0), 2.0);
        assert_eq!(parse_factor("3", 0.0, 2.0), 0.0);
    }

    #[test]
    fn lighting_preset_pairs_parse() {
        assert_eq!(parse_preset_pair("6,0.9"), Some((6.0, 0.9)));
        assert_eq!(parse_preset_pair(" 1 , 0.01 "), Some((1.0, 0.01)));
        assert_eq!(parse_preset_pair("off,0"), Some((0.0, 0.0)));
        assert_eq!(parse_preset_pair("0,0.2"), Some((0.0, 0.2)));
        assert_eq!(parse_preset_pair("6"), None);
        assert_eq!(parse_preset_pair("-1,0"), None);
        assert_eq!(parse_preset_pair("6,-1"), None);
        assert_eq!(parse_preset_pair("x,1"), None);
    }
}

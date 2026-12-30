//! HDR10 presentation (`LARP_HDR=1` or `hdr = on` in `settings.ini`): queries
//! the host display's HDR luminance via `IDXGIOutput6::GetDesc1` for
//! `XDisplayTryEnableHdrMode` and configures the swap chain color space
//! (`DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020`).
//!
//! Ported from Darner / bandaid (`hdr.rs`, GPL-3.0-or-later).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, AtomicU32, Ordering};

use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
    DXGI_FORMAT, DXGI_FORMAT_R10G10B10A2_UNORM,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_HDR_METADATA_HDR10, DXGI_HDR_METADATA_TYPE_HDR10, DXGI_OUTPUT_DESC1,
    IDXGIFactory1, IDXGIOutput6, IDXGISwapChain3, IDXGISwapChain4,
};
use windows::core::Interface;

/// The presenter serializes creation and resize. Publish one result for
/// the title, F10 and compositors.
const PENDING: u8 = 0;
const NOT_TEN_BIT: u8 = 1;
const REFUSED: u8 = 2;
const ACTIVE: u8 = 3;
static SWAP_CHAIN: AtomicU8 = AtomicU8::new(PENDING);
/// Setting override from `settings.ini` (`0` = unset, `1` = off, `2` = on).
static HDR_ASKED: AtomicU8 = AtomicU8::new(0);

/// Sets the HDR10 preference from `settings.ini` (before the first HDR query).
pub fn ask_hdr(on: bool) {
    HDR_ASKED.store(if on { 2 } else { 1 }, Ordering::Release);
}

/// Whether HDR10 output was opted in via `LARP_HDR=1` or `settings.ini` (`hdr = on`).
pub fn hdr_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        if let Ok(v) = std::env::var("LARP_HDR") {
            return asked_on(&v);
        }
        if let Ok(v) = std::env::var("DARNER_HDR") {
            return asked_on(&v);
        }
        HDR_ASKED.load(Ordering::Acquire) == 2
    })
}

fn asked_on(value: &str) -> bool {
    matches!(value.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes")
}

/// Whether the swap chain is currently presenting in HDR10 (PQ / BT.2020).
pub fn hdr_active() -> bool {
    SWAP_CHAIN.load(Ordering::Relaxed) == ACTIVE
}

/// The title uses this answer to choose its picture format. Allow HDR before
/// the first 10-bit picture, including during an 8-bit startup screen.
pub fn title_display_info() -> Option<[f32; 3]> {
    let info = display_info()?;
    title_info(info, SWAP_CHAIN.load(Ordering::Relaxed))
}

fn title_info(info: [f32; 3], state: u8) -> Option<[f32; 3]> {
    (state != REFUSED).then_some(info)
}

/// Remember a refusal across the resulting SDR pictures. A new 10-bit
/// chain always negotiates against display_info, even after a refusal.
fn chain_after(before: u8, display: bool, ten_bit: bool, ok: bool) -> u8 {
    match (display, ten_bit, ok) {
        (false, ..) => PENDING,
        (true, true, true) => ACTIVE,
        (true, true, false) => REFUSED,
        (true, false, _) if before == REFUSED => REFUSED,
        (true, false, _) => NOT_TEN_BIT,
    }
}

/// Why HDR10 output is not active.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NoHdr10 {
    /// Not opted in.
    NotAsked,
    /// The display could not be queried through DXGI.
    NoDisplay,
    /// Windows HDR was off on the display at the game's start.
    WindowsHdrOff,
    /// The title's picture is not 10-bit.
    NotTenBit,
    /// The swap chain refused the HDR10 colour space.
    Refused,
}

/// Status string for the in-game F10 settings menu.
pub fn status() -> String {
    let state = SWAP_CHAIN.load(Ordering::Relaxed);
    let why = match state {
        NOT_TEN_BIT => Some(NoHdr10::NotTenBit),
        REFUSED => Some(NoHdr10::Refused),
        _ => display_query().err(),
    };
    status_text(state == ACTIVE, why, paper_white())
}

/// The status text for HDR10 being `active`, or not for `why` (`None`: no
/// swap chain yet).
fn status_text(active: bool, why: Option<NoHdr10>, paper_white: f32) -> String {
    if active {
        return format!("Active: HDR10 (paper white {paper_white:.0} nits).");
    }
    match why {
        None | Some(NoHdr10::NotAsked) => String::new(),
        Some(NoHdr10::NoDisplay) => "Requested, but the display could not be queried (running SDR).".into(),
        Some(NoHdr10::WindowsHdrOff) => {
            "Windows HDR was off at startup. Restart after turning it on.".into()
        }
        Some(NoHdr10::NotTenBit) => "The current picture is not 10-bit (running SDR).".into(),
        Some(NoHdr10::Refused) => "The swap chain refused HDR10 (running SDR). Restart to try again.".into(),
    }
}

/// SDR UI paper white brightness in nits on an HDR10 output, 80..=500:
/// `LARP_HDR_PAPER_WHITE`, else the `hdr_paper_white` setting, else
/// `DARNER_HDR_PAPER_WHITE`, else 150. Read at every use, so a change from
/// the F10 menu shows from the next frame.
pub fn paper_white() -> f32 {
    let (larp, darner) = paper_white_env();
    let asked = match PAPER_WHITE_ASKED.load(Ordering::Relaxed) {
        0 => None,
        bits => Some(f32::from_bits(bits)),
    };
    larp.or(asked).or(darner).unwrap_or(150.0)
}

fn paper_white_env() -> (Option<f32>, Option<f32>) {
    static ENV: OnceLock<(Option<f32>, Option<f32>)> = OnceLock::new();
    *ENV.get_or_init(|| {
        let var = |name| std::env::var(name).ok().as_deref().and_then(parse_paper_white);
        (var("LARP_HDR_PAPER_WHITE"), var("DARNER_HDR_PAPER_WHITE"))
    })
}

/// Preserve the model's pre-slider exposure for the whole run. A live HUD
/// adjustment must not change the neural renderer's input or its history.
pub(crate) fn scene_paper_white() -> f32 {
    let (larp, darner) = paper_white_env();
    larp.or(darner).unwrap_or(150.0)
}

/// The paper white asked for by `settings.ini` or the F10 menu, as `f32`
/// bits (`0`: none).
static PAPER_WHITE_ASKED: AtomicU32 = AtomicU32::new(0);

/// Sets the paper white from `settings.ini` or the F10 menu (`None`: the
/// default). `LARP_HDR_PAPER_WHITE` wins over it.
pub fn ask_paper_white(nits: Option<f32>) {
    let bits = nits.and_then(held_paper_white).map_or(0, f32::to_bits);
    PAPER_WHITE_ASKED.store(bits, Ordering::Relaxed);
}

/// A paper white given as text: a finite number of nits, held to 80..=500.
pub fn parse_paper_white(text: &str) -> Option<f32> {
    text.trim().parse::<f32>().ok().and_then(held_paper_white)
}

fn held_paper_white(nits: f32) -> Option<f32> {
    nits.is_finite().then(|| nits.clamp(80.0, 500.0))
}

/// SMPTE ST 2084 constants.
const PQ_M1: f64 = 2610.0 / 16384.0;
const PQ_M2: f64 = 2523.0 / 4096.0 * 128.0;
const PQ_C1: f64 = 3424.0 / 4096.0;
const PQ_C2: f64 = 2413.0 / 4096.0 * 32.0;
const PQ_C3: f64 = 2392.0 / 4096.0 * 32.0;

/// Linear BT.709 to linear BT.2020 (rows applied to a column r, g, b).
const P709_TO_P2020: [[f64; 3]; 3] = [
    [0.6274039, 0.3292830, 0.0433131],
    [0.0690973, 0.9195404, 0.0113623],
    [0.0163914, 0.0880133, 0.8955953],
];

/// SMPTE ST 2084 inverse EOTF: nits (0 to 10000) to the 0 to 1 PQ signal.
pub(crate) fn pq_encode(nits: f64) -> f64 {
    let y = if nits.is_finite() { nits.clamp(0.0, 10000.0) / 10000.0 } else { 0.0 };
    let p = y.powf(PQ_M1);
    ((PQ_C1 + PQ_C2 * p) / (1.0 + PQ_C3 * p)).powf(PQ_M2)
}

/// An SDR colour (8-bit, gamma 2.2, BT.709) as an R10G10B10A2 word on an
/// HDR10 output: BT.2020 in PQ, its white at `white` nits.
pub(crate) fn pq_word([r, g, b]: [u8; 3], white: f32) -> u32 {
    let lin = [r, g, b].map(|c| (f64::from(c) / 255.0).powf(2.2));
    let code = |row: &[f64; 3]| {
        let l = row[0] * lin[0] + row[1] * lin[1] + row[2] * lin[2];
        (pq_encode(l * f64::from(white)) * 1023.0).round() as u32
    };
    let [cr, cg, cb] = P709_TO_P2020.each_ref().map(code);
    cr | cg << 10 | cb << 20 | 3 << 30
}

/// The display to go by: the first output (of any card) in HDR, else the first.
fn output_desc() -> Option<DXGI_OUTPUT_DESC1> {
    let mut all = Vec::new();
    // SAFETY: DXGI calls on interfaces we own.
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        for a in 0.. {
            let Ok(adapter) = factory.EnumAdapters1(a) else { break };
            for o in 0.. {
                let Ok(output) = adapter.EnumOutputs(o) else { break };
                all.extend(output.cast::<IDXGIOutput6>().ok().and_then(|o6| o6.GetDesc1().ok()));
            }
        }
    }
    let picked = pick_output(&all, |d| d.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020)?;
    Some(all[picked])
}

fn pick_output<T>(all: &[T], hdr: impl Fn(&T) -> bool) -> Option<usize> {
    all.iter().position(hdr).or((!all.is_empty()).then_some(0))
}

fn metadata([min, max, max_full]: [f32; 3]) -> DXGI_HDR_METADATA_HDR10 {
    let xy = |x: f64, y: f64| [(x * 50000.0).round() as u16, (y * 50000.0).round() as u16];
    let nits = |n: f32| n.clamp(0.0, 10000.0).round() as u16;
    DXGI_HDR_METADATA_HDR10 {
        RedPrimary: xy(0.708, 0.292),
        GreenPrimary: xy(0.170, 0.797),
        BluePrimary: xy(0.131, 0.046),
        WhitePoint: xy(0.3127, 0.3290),
        MaxMasteringLuminance: max.clamp(0.0, 10000.0).round() as u32,
        MinMasteringLuminance: (min.clamp(0.0, 1.0) * 10000.0).round() as u32,
        MaxContentLightLevel: nits(max),
        MaxFrameAverageLightLevel: nits(max_full),
    }
}

/// Host display HDR luminance `[min, max, max_full_frame]` in nits when
/// HDR10 is opted in and the Windows display is in HDR mode.
pub fn display_info() -> Option<[f32; 3]> {
    display_query().ok()
}

/// [`display_info`], or why there is none.
fn display_query() -> Result<[f32; 3], NoHdr10> {
    static INFO: OnceLock<Result<[f32; 3], NoHdr10>> = OnceLock::new();
    *INFO.get_or_init(|| {
        if !hdr_enabled() {
            return Err(NoHdr10::NotAsked);
        }
        let Some(d) = output_desc() else {
            tracing::warn!("HDR: could not query DXGI output; falling back to SDR");
            return Err(NoHdr10::NoDisplay);
        };
        tracing::info!(
            color_space = d.ColorSpace.0,
            min_nits = d.MinLuminance,
            max_nits = d.MaxLuminance,
            max_full_nits = d.MaxFullFrameLuminance,
            "HDR display output queried via DXGI"
        );
        if d.ColorSpace != DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020 {
            tracing::warn!(
                color_space = d.ColorSpace.0,
                "HDR: Windows display is not in HDR mode; falling back to SDR"
            );
            return Err(NoHdr10::WindowsHdrOff);
        }
        let override_max = std::env::var("LARP_HDR_MAX_NITS")
            .or_else(|_| std::env::var("DARNER_HDR_MAX_NITS"))
            .ok()
            .and_then(|v| v.trim().parse::<f32>().ok())
            .map(|n| n.clamp(200.0, 10_000.0));
        let min = if d.MinLuminance > 0.0 && d.MinLuminance.is_finite() {
            d.MinLuminance
        } else {
            0.001
        };
        let mut max = if d.MaxLuminance > 100.0 && d.MaxLuminance.is_finite() {
            d.MaxLuminance
        } else {
            1000.0
        };
        let mut max_full = if d.MaxFullFrameLuminance > 100.0 && d.MaxFullFrameLuminance.is_finite() {
            d.MaxFullFrameLuminance
        } else {
            max
        };
        if let Some(m) = override_max {
            max = m;
            max_full = max_full.min(m);
        }
        Ok([min, max, max_full])
    })
}

/// Configures the swap chain color space for HDR10 when HDR10 is active
/// and the back buffer is 10-bit (`DXGI_FORMAT_R10G10B10A2_UNORM`).
pub(crate) fn apply_swap_chain(swap_chain: &IDXGISwapChain3, format: DXGI_FORMAT) {
    let display = display_info();
    let ten_bit = format == DXGI_FORMAT_R10G10B10A2_UNORM;
    let want_hdr = display.is_some() && ten_bit;
    let cs = if want_hdr {
        DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020
    } else {
        DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709
    };
    // The title draws SDR for the rest of the run after a refusal, so one
    // passing failure must not decide it.
    let set = || unsafe { swap_chain.SetColorSpace1(cs) }.is_ok();
    let ok = set() || (want_hdr && set());
    let before = SWAP_CHAIN.load(Ordering::Relaxed);
    SWAP_CHAIN.store(chain_after(before, display.is_some(), ten_bit, ok), Ordering::Relaxed);
    if want_hdr {
        if ok {
            if let (Some(info), Ok(sc4)) = (display, swap_chain.cast::<IDXGISwapChain4>()) {
                let m = metadata(info);
                // SAFETY: our live swap chain; the struct's own bytes (plain integers).
                let set = unsafe {
                    let bytes = std::slice::from_raw_parts(
                        std::ptr::from_ref(&m).cast::<u8>(),
                        std::mem::size_of_val(&m),
                    );
                    sc4.SetHDRMetaData(DXGI_HDR_METADATA_TYPE_HDR10, Some(bytes))
                };
                if let Err(e) = set {
                    tracing::debug!(error = %e, "swap chain: HDR10 metadata not set");
                }
            }
            tracing::info!(
                paper_white = paper_white(),
                "swap chain: HDR10 (DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020) active"
            );
        } else {
            tracing::warn!("swap chain: SetColorSpace1(HDR10) failed; presenting SDR");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pq_ends_and_order() {
        assert!(pq_encode(0.0) < 1e-5);
        assert!((pq_encode(10000.0) - 1.0).abs() < 1e-9);
        let mut last = -1.0;
        for n in [0.0, 0.1, 1.0, 80.0, 203.0, 1000.0, 4000.0, 10000.0] {
            let v = pq_encode(n);
            assert!(v > last);
            last = v;
        }
        assert_eq!(pq_encode(f64::NAN), pq_encode(0.0));
        assert_eq!(pq_encode(20000.0), pq_encode(10000.0));
    }

    #[test]
    fn pq_matches_st_2084() {
        for (nits, code) in [(80.0, 497), (100.0, 520), (203.0, 594), (400.0, 668), (1000.0, 769), (10000.0, 1023)] {
            assert_eq!((pq_encode(nits) * 1023.0).round() as u32, code, "{nits} nits");
        }
    }

    #[test]
    fn panel_white_is_paper_white_and_black_is_black() {
        let white = pq_word([255, 255, 255], 203.0);
        assert_eq!(white >> 30, 3);
        for channel in [white & 1023, (white >> 10) & 1023, (white >> 20) & 1023] {
            assert_eq!(channel, 594);
        }
        assert_eq!(pq_word([0, 0, 0], 203.0), 3 << 30);
    }

    #[test]
    fn a_refusal_holds_until_a_ten_bit_picture_asks_again() {
        let info = [0.001, 1000.0, 400.0];
        assert_eq!(title_info(info, PENDING), Some(info));
        let startup = chain_after(PENDING, true, false, true);
        assert_eq!(startup, NOT_TEN_BIT);
        assert_eq!(title_info(info, startup), Some(info));

        let refused = chain_after(startup, true, true, false);
        assert_eq!(title_info(info, refused), None);
        let fallback = chain_after(refused, true, false, true);
        assert_eq!(title_info(info, fallback), None);
        let recovered = chain_after(fallback, true, true, true);
        assert_eq!(recovered, ACTIVE);
        assert_eq!(title_info(info, recovered), Some(info));
        assert_eq!(chain_after(recovered, true, true, false), REFUSED);
        assert_eq!(chain_after(recovered, true, false, true), NOT_TEN_BIT);
        assert_eq!(chain_after(refused, false, true, true), PENDING);
    }

    #[test]
    fn hdr_status_says_why_hdr10_is_not_active() {
        assert_eq!(status_text(true, None, 203.0), "Active: HDR10 (paper white 203 nits).");
        assert_eq!(status_text(false, None, 203.0), "");
        assert_eq!(status_text(false, Some(NoHdr10::NotAsked), 203.0), "");
        for (why, says) in [
            (NoHdr10::NoDisplay, "could not be queried"),
            (NoHdr10::WindowsHdrOff, "was off at startup"),
            (NoHdr10::NotTenBit, "not 10-bit"),
            (NoHdr10::Refused, "refused HDR10"),
        ] {
            assert!(status_text(false, Some(why), 203.0).contains(says), "{why:?}");
        }
    }

    #[test]
    fn an_hdr_display_is_picked_before_the_first() {
        assert_eq!(pick_output(&[false, true, true], |&h| h), Some(1));
        assert_eq!(pick_output(&[false, false], |&h| h), Some(0));
        assert_eq!(pick_output::<bool>(&[], |&h| h), None);
    }

    #[test]
    fn hdr_is_asked_for_by_1_or_on() {
        for v in ["1", "1 ", " 1", "on", "ON", "true"] {
            assert!(asked_on(v), "{v:?} asks for HDR");
        }
        for v in ["", "0", " 0 ", "off", "false"] {
            assert!(!asked_on(v), "{v:?} does not");
        }
    }

    #[test]
    fn paper_white_follows_the_setting_and_is_held_in_range() {
        for (text, nits) in [("203", Some(203.0)), (" 40 ", Some(80.0)), ("1000", Some(500.0))] {
            assert_eq!(parse_paper_white(text), nits, "{text:?}");
        }
        for text in ["", "bright", "NaN", "inf"] {
            assert_eq!(parse_paper_white(text), None, "{text:?}");
        }
        if std::env::var_os("LARP_HDR_PAPER_WHITE").is_some() || std::env::var_os("DARNER_HDR_PAPER_WHITE").is_some() {
            return;
        }
        for (asked, nits) in [(Some(203.0), 203.0), (Some(1e9), 500.0), (Some(f32::NAN), 150.0), (None, 150.0)] {
            ask_paper_white(asked);
            assert_eq!(paper_white(), nits, "{asked:?}");
            assert_eq!(scene_paper_white(), 150.0);
        }
    }
}

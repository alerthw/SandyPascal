//! Optional car-detail distance scale, from Darner PR 1222 by way of RUM
//! (rumlauncher/Rum 70978ad, GPL-3.0-or-later).
//!
//! `LARP_CAR_DETAIL=0.5` keeps fine car parts for half their normal distance.
//! This trades detail for fewer draws; it is not a free picture upgrade.
//! Unset, `0`, `off`, or `1` leaves the title's function completely untouched.

use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering::Relaxed};

const AT: usize = 0x04E6_FB30;
// push rsi; sub rsp, 0x30; vmovaps [rsp + 0x20], xmm6
const ENTRY: [u8; 11] = [
    0x56, 0x48, 0x83, 0xEC, 0x30, 0xC5, 0xF8, 0x29, 0x74, 0x24, 0x20,
];
const LEAST: f32 = 0.1;
const MOST: f32 = 1.5;

static SHARE: AtomicU32 = AtomicU32::new(1.0_f32.to_bits());
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);

fn share(value: Option<&str>) -> Result<Option<f32>, &'static str> {
    let Some(value) = value.map(str::trim) else {
        return Ok(None);
    };
    if value.eq_ignore_ascii_case("off") {
        return Ok(None);
    }
    let value = value
        .parse::<f32>()
        .map_err(|_| "LARP_CAR_DETAIL needs a finite positive scale, or 0/off")?;
    if !value.is_finite() || value < 0.0 {
        return Err("LARP_CAR_DETAIL needs a finite positive scale, or 0/off");
    }
    if value == 0.0 || value == 1.0 {
        return Ok(None);
    }
    Ok(Some(value.clamp(LEAST, MOST)))
}

// Forward the title's argument registers unchanged, then scale only its float
// return. SSE multiplication also works in the older-CPU engine.
#[unsafe(naked)]
unsafe extern "system" fn distance() -> f32 {
    core::arch::naked_asm!(
        "pushfq",
        "sub rsp, 0x20",
        "call qword ptr [rip + {original}]",
        "mulss xmm0, dword ptr [rip + {share}]",
        "add rsp, 0x20",
        "popfq",
        "ret",
        original = sym ORIGINAL,
        share = sym SHARE,
    )
}

/// # Safety
/// See [`super::install`]; the title has not started.
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    let asked = std::env::var("LARP_CAR_DETAIL").ok();
    // SAFETY: the caller's mapped image, before any title code runs.
    unsafe { install_with(base, asked.as_deref()) }
}

/// # Safety
/// The same mapped-image contract as `install`; no image is read for defaults,
/// the off switch, or an invalid scale.
unsafe fn install_with(base: usize, asked: Option<&str>) -> Result<(), String> {
    let Some(share) = share(asked).map_err(str::to_owned)? else {
        tracing::info!("car detail: the title's own distance (LARP_CAR_DETAIL unset, 0/off, or 1)");
        return Ok(());
    };
    SHARE.store(share.to_bits(), Relaxed);
    // SAFETY: the exact build is mapped, the prologue is whole instructions
    // without relative operands, and the wrapper forwards its arguments.
    unsafe {
        larp_loader::detour(
            base + AT,
            &ENTRY,
            &[],
            distance as *const () as usize,
            &ORIGINAL,
        )
    }
    .map_err(|error| format!("car-detail distance at +{AT:#x}: {error}"))?;
    tracing::info!("car detail: distance scaled by {share}; changes when fine car parts disappear");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_and_off_do_not_install_a_hook_and_bad_scales_are_rejected() {
        for asked in [None, Some("0"), Some("off"), Some(" OFF "), Some("1.0")] {
            assert_eq!(share(asked), Ok(None));
            // SAFETY: the off/default path must not read the title's image.
            assert!(unsafe { install_with(0, asked) }.is_ok());
        }
        for asked in ["NaN", "inf", "-inf", "-0.5", "", "nope"] {
            assert!(share(Some(asked)).is_err(), "{asked}");
            // SAFETY: validation must refuse this before reading the image.
            assert!(unsafe { install_with(0, Some(asked)) }.is_err());
        }
        assert_eq!(share(Some("0.5")), Ok(Some(0.5)));
        assert_eq!(share(Some("0.01")), Ok(Some(LEAST)));
        assert_eq!(share(Some("20")), Ok(Some(MOST)));
    }

    #[test]
    fn the_wrapper_forwards_argument_registers_and_scales_the_float_return() {
        extern "system" fn engines(number: usize, value: f32) -> f32 {
            number as f32 + value
        }
        ORIGINAL.store(engines as *const () as usize, Relaxed);
        // SAFETY: the naked wrapper forwards rcx and xmm1 to `engines`, whose
        // signature is the one used here, then returns its scaled xmm0.
        let call = unsafe {
            std::mem::transmute::<
                unsafe extern "system" fn() -> f32,
                unsafe extern "system" fn(usize, f32) -> f32,
            >(distance)
        };
        for scale in [1.0_f32, 0.5, LEAST, MOST] {
            SHARE.store(scale.to_bits(), Relaxed);
            // SAFETY: ORIGINAL names `engines` for the whole test.
            let actual = unsafe { call(3, 0.25) };
            assert!((actual - 3.25 * scale).abs() < 1e-6);
        }
        SHARE.store(1.0_f32.to_bits(), Relaxed);
    }
}

//! Optional in-memory simulation-step cap patch (`LARP_SIM_STEP_CAP_MS`).
//!
//! Clean-room port of `luciadesanta/vodka-simulation-patch` logic:
//! The title's build `1.0.2.1` clamps its simulation step to `1/15 s`
//! (`66.67 ms`). Below 15 FPS the game world falls behind real time (slow motion).
//! Setting `LARP_SIM_STEP_CAP_MS=150` raises that clamp to `150 ms` (clamped to
//! `66.67..=250.0 ms`).
//!
//! VODKA pull request #5235 by VanderlanAlves (GPL-3.0-or-later).
//!
//! Safety:
//! - Disabled when `LARP_SIM_STEP_CAP_MS` is unset, `0`, or `off`.
//! - Requires exact image size `0x0B06D000`.
//! - Verifies all three timing code signatures and that the current cap `f32`
//!   at RVA `0x06159EC0` lies in `0.05..=0.30` before patching via
//!   `larp_loader::patch`.

const EXPECTED_IMAGE_SIZE: usize = 0x0B06_D000;
const CAP_RVA: usize = 0x0615_9EC0;
const RATE_SITE_1_RVA: usize = 0x01E0_FC62;
const RATE_SITE_2_RVA: usize = 0x0224_359A;
const RATE_SITE_3_RVA: usize = 0x0224_1FDB;

const MIN_CAP_MS: f32 = 66.666_67;
const MAX_CAP_MS: f32 = 250.0;
const MIN_EXISTING_CAP_SEC: f32 = 0.05;
const MAX_EXISTING_CAP_SEC: f32 = 0.30;

/// Parses `LARP_SIM_STEP_CAP_MS`. Returns `None` when unset, `0`, `off`, or invalid.
/// Numeric values are clamped to `66.67..=250.0` ms.
pub fn parse_cap_ms(raw: Option<&str>) -> Option<f32> {
    let text = raw?.trim();
    if text.is_empty() || matches!(text.to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no") {
        return None;
    }
    let val = text.parse::<f32>().ok()?;
    if !val.is_finite() || val <= 0.0 {
        return None;
    }
    Some(val.clamp(MIN_CAP_MS, MAX_CAP_MS))
}

fn site1_valid(bytes: &[u8]) -> bool {
    bytes.len() == 6
        && ((bytes == [0x8B, 0x87, 0x10, 0x02, 0x00, 0x00]) || (bytes[0] == 0xB8 && bytes[5] == 0x90))
}

fn site2_valid(bytes: &[u8]) -> bool {
    bytes.len() == 6
        && ((bytes == [0x8B, 0x86, 0x10, 0x02, 0x00, 0x00]) || (bytes[0] == 0xB8 && bytes[5] == 0x90))
}

fn site3_valid(bytes: &[u8]) -> bool {
    bytes.len() == 7
        && ((bytes[..6] == [0x83, 0xB8, 0x10, 0x02, 0x00, 0x00])
            || (bytes[0] == 0xB8 && bytes[5] == 0xEB && bytes[6] == 0x0D))
}

/// Checks image size and timing code signatures before reading or patching the cap.
///
/// # Safety
/// `[base, base + image_size)` must be the mapped title image before title code executes.
pub unsafe fn verify_signatures(base: usize, image_size: usize) -> Result<f32, &'static str> {
    if image_size != EXPECTED_IMAGE_SIZE {
        return Err("image size does not match the title's build 1.0.2.1 (0x0B06D000)");
    }
    let read = |rva: usize, len: usize| -> Result<&[u8], &'static str> {
        let end = rva.checked_add(len).ok_or("RVA overflow")?;
        if end > image_size {
            return Err("signature offset outside mapped image");
        }
        let ptr = base.checked_add(rva).ok_or("base address overflow")?;
        // SAFETY: range verified inside `[base, base + image_size)`.
        Ok(unsafe { std::slice::from_raw_parts(ptr as *const u8, len) })
    };
    // SAFETY: delegated to caller.
    let s1 = read(RATE_SITE_1_RVA, 6)?;
    let s2 = read(RATE_SITE_2_RVA, 6)?;
    let s3 = read(RATE_SITE_3_RVA, 7)?;
    if !site1_valid(s1) || !site2_valid(s2) || !site3_valid(s3) {
        return Err("timing code signatures do not match the title's build 1.0.2.1");
    }
    let cap_bytes = read(CAP_RVA, 4)?;
    let cap_sec = f32::from_le_bytes([cap_bytes[0], cap_bytes[1], cap_bytes[2], cap_bytes[3]]);
    if !cap_sec.is_finite() || !(MIN_EXISTING_CAP_SEC..=MAX_EXISTING_CAP_SEC).contains(&cap_sec) {
        return Err("current simulation cap f32 is outside expected range (0.05..=0.30 s)");
    }
    Ok(cap_sec)
}

/// Applies `LARP_SIM_STEP_CAP_MS` if set and all build checks pass.
///
/// # Safety
/// `[base, base + image_size)` must be the mapped, idle title image.
pub unsafe fn install_from_env(base: usize, image_size: usize) {
    let raw = std::env::var("LARP_SIM_STEP_CAP_MS").ok();
    let Some(target_ms) = parse_cap_ms(raw.as_deref()) else {
        return;
    };
    // SAFETY: delegated to caller.
    let old_sec = match unsafe { verify_signatures(base, image_size) } {
        Ok(v) => v,
        Err(why) => {
            tracing::warn!(reason = why, "sim-step patch skipped; memory left untouched");
            return;
        }
    };
    let old_bytes = old_sec.to_le_bytes();
    let new_sec = target_ms / 1000.0;
    let new_bytes = new_sec.to_le_bytes();
    if old_bytes == new_bytes {
        tracing::info!(
            cap_ms = format_args!("{:.2}", target_ms),
            "sim-step patch already matches requested cap; skipping write"
        );
        return;
    }
    let Some(cap_addr) = base.checked_add(CAP_RVA) else {
        tracing::warn!("sim-step patch skipped; base address overflow");
        return;
    };
    // SAFETY: image is mapped and idle; `larp_loader::patch` verifies `old_bytes`
    // and handles `VirtualProtect` + `FlushInstructionCache`.
    match unsafe { larp_loader::patch(cap_addr, &old_bytes, &new_bytes) } {
        Ok(()) => tracing::info!(
            old_ms = format_args!("{:.2}", old_sec * 1000.0),
            new_ms = format_args!("{:.2}", target_ms),
            "sim-step patch applied (LARP_SIM_STEP_CAP_MS)"
        ),
        Err(error) => tracing::warn!(%error, "sim-step patch failed; memory left untouched"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_parsing_and_clamping() {
        assert_eq!(parse_cap_ms(None), None);
        assert_eq!(parse_cap_ms(Some("")), None);
        assert_eq!(parse_cap_ms(Some("   ")), None);
        assert_eq!(parse_cap_ms(Some("0")), None);
        assert_eq!(parse_cap_ms(Some("0.0")), None);
        assert_eq!(parse_cap_ms(Some("-0.0")), None);
        assert_eq!(parse_cap_ms(Some("off")), None);
        assert_eq!(parse_cap_ms(Some("OFF")), None);
        assert_eq!(parse_cap_ms(Some("False")), None);
        assert_eq!(parse_cap_ms(Some("NO")), None);
        assert_eq!(parse_cap_ms(Some("invalid")), None);
        assert_eq!(parse_cap_ms(Some("NaN")), None);
        assert_eq!(parse_cap_ms(Some("inf")), None);
        assert_eq!(parse_cap_ms(Some("-inf")), None);
        assert_eq!(parse_cap_ms(Some("-5")), None);
        assert_eq!(parse_cap_ms(Some("1")), Some(MIN_CAP_MS));
        assert_eq!(parse_cap_ms(Some("30")), Some(MIN_CAP_MS));
        assert_eq!(parse_cap_ms(Some("66.66")), Some(MIN_CAP_MS));
        assert_eq!(parse_cap_ms(Some("100.5")), Some(100.5));
        assert_eq!(parse_cap_ms(Some("150")), Some(150.0));
        assert_eq!(parse_cap_ms(Some(" 150 ")), Some(150.0));
        assert_eq!(parse_cap_ms(Some("250")), Some(MAX_CAP_MS));
        assert_eq!(parse_cap_ms(Some("500")), Some(MAX_CAP_MS));
        assert_eq!(parse_cap_ms(Some("1e10")), Some(MAX_CAP_MS));
    }

    #[test]
    fn signature_helpers_accept_stock_and_patched_only() {
        assert!(site1_valid(&[0x8B, 0x87, 0x10, 0x02, 0x00, 0x00]));
        assert!(site1_valid(&[0xB8, 0x01, 0x00, 0x00, 0x00, 0x90]));
        assert!(!site1_valid(&[0x90, 0x90, 0x90, 0x90, 0x90, 0x90]));
        assert!(!site1_valid(&[0x8B, 0x87, 0x10, 0x02, 0x00]));

        assert!(site2_valid(&[0x8B, 0x86, 0x10, 0x02, 0x00, 0x00]));
        assert!(site2_valid(&[0xB8, 0x02, 0x00, 0x00, 0x00, 0x90]));
        assert!(!site2_valid(&[0x8B, 0x87, 0x10, 0x02, 0x00, 0x00]));

        assert!(site3_valid(&[0x83, 0xB8, 0x10, 0x02, 0x00, 0x00, 0x00]));
        assert!(site3_valid(&[0xB8, 0x01, 0x00, 0x00, 0x00, 0xEB, 0x0D]));
        assert!(!site3_valid(&[0x83, 0xB8, 0x10, 0x02, 0x00, 0x00]));
        assert!(!site3_valid(&[0x90; 7]));
    }

    #[test]
    fn verify_signatures_rejects_wrong_image_size_and_overflow() {
        let dummy = [0u8; 16];
        let err = unsafe { verify_signatures(dummy.as_ptr() as usize, dummy.len()) }.unwrap_err();
        assert!(err.contains("0x0B06D000"));

        let overflow = unsafe { verify_signatures(usize::MAX - 8, EXPECTED_IMAGE_SIZE) }.unwrap_err();
        assert!(overflow.contains("overflow"));
    }
}

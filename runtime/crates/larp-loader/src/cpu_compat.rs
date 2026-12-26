use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Result, ensure};

static EMULATE: AtomicBool = AtomicBool::new(false);

unsafe extern "C" {
    fn sandy_install() -> i32;
    fn sandy_prepare(base: *mut u8, size: u32) -> i32;
    fn sandy_register_range(base: *mut u8, size: u32);
    fn sandy_unmap(base: *mut u8);
    fn sandy_veh_hits() -> u64;
}

pub fn initialize() -> Result<()> {
    use std::arch::is_x86_feature_detected as has;

    let native = has!("avx2")
        && has!("fma")
        && has!("f16c")
        && has!("bmi1")
        && has!("bmi2")
        && has!("lzcnt")
        && has!("movbe");
    let mode = std::env::var("SP_CPU").unwrap_or_else(|_| "auto".into());
    ensure!(matches!(mode.as_str(), "auto" | "native" | "emulated"), "Invalid SP_CPU");
    ensure!(native || mode != "native", "Host or OS lacks required guest CPU features");
    if native && mode != "emulated" {
        return Ok(());
    }
    ensure!(
        has!("avx") && has!("sse4.2"),
        "Xbox Series CPU compatibility requires AVX and SSE4.2"
    );
    // SAFETY: the native code checks Windows' AVX XSTATE support and installs one process handler.
    ensure!(
        unsafe { sandy_install() } != 0,
        "could not install guest CPU compatibility handler with AVX XSTATE"
    );
    EMULATE.store(true, Ordering::Release);
    tracing::info!("guest CPU compatibility enabled (Sandy Bridge AVX2/FMA3/BMI/F16C AOT+VEH)");
    Ok(())
}

pub fn prepare_image(image: &crate::LoadedImage) -> Result<()> {
    // SAFETY: caller ensures no guest code in this image is currently executing.
    unsafe { prepare(image.base() as *mut u8, image.info().size_of_image) }
}

pub(crate) unsafe fn prepare(base: *mut u8, size: u32) -> Result<()> {
    if EMULATE.load(Ordering::Acquire) {
        // SAFETY: the caller owns this mapped PE and is preparing it before guest execution.
        ensure!(
            unsafe { sandy_prepare(base, size) } != 0,
            "could not prepare mapped guest instructions"
        );
    }
    Ok(())
}

pub(crate) unsafe fn register_range(base: *mut u8, size: u32) {
    if EMULATE.load(Ordering::Acquire) {
        // SAFETY: base..base+size is an executable trampoline page holding displaced guest code.
        unsafe { sandy_register_range(base, size) };
    }
}

pub fn veh_hits() -> u64 {
    if EMULATE.load(Ordering::Acquire) {
        // SAFETY: reads a process-global relaxed atomic counter.
        unsafe { sandy_veh_hits() }
    } else {
        0
    }
}

pub(crate) unsafe fn unmap(base: *mut u8) {
    if EMULATE.load(Ordering::Acquire) {
        // SAFETY: the caller guarantees the guest image can no longer run.
        unsafe { sandy_unmap(base) };
    }
}

//! Console audio DLL import bindings (`AcpHal.dll`, `chad.dll`, `xapu.dll`)
//! backed by `tequila-sound` (recompdev/tequila, GPL-3.0-or-later).
//!
//! All engine-side XMA2, Opus, and convolution reverb calls are replaced
//! directly by `tequila_sound::install()` before title threads begin, so these
//! 19 console audio exports exist solely to satisfy the title's IAT binding.

use crate::{HleExport, HleModule};

/// With this module's trace log (diagnostics builds): logs once a second
/// what a `Sleep(1)` takes in this process (the title's millisecond waits
/// get the same).
#[cfg(feature = "diagnostics")]
pub fn timing_probe() {
    if !tracing::enabled!(tracing::Level::TRACE) {
        return;
    }
    let _ = std::thread::Builder::new().name("larp timing probe".into()).spawn(|| {
        loop {
            std::thread::sleep(std::time::Duration::from_secs(1));
            let at = std::time::Instant::now();
            // SAFETY: plain wait.
            unsafe { windows_sys::Win32::System::Threading::Sleep(1) };
            let ms = at.elapsed().as_secs_f32() * 1000.0;
            tracing::trace!(ms, "Sleep(1): took");
        }
    });
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "sound",
        dlls: &["acphal.dll", "chad.dll", "xapu.dll"],
        exports: tequila_sound::imports()
            .into_iter()
            .map(|(_dll, name, address)| HleExport { name, address })
            .collect(),
    }
}

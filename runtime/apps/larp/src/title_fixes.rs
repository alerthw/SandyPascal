//! Three faults of the title's own that a PC runs into sooner than a console, plus a car-detail scale, installed before it runs. All are off unless asked for:
//! two of our own short runs with the three on ended in a GTX 10 GPU hang, too few to say whether they had a part in it. What does not fit the code it
//! finds is left out, and the log says so. The offsets are for one build ([`BUILD`]); they are the same in its translation for older processors
//! (`tools/ivb`), which keeps every function where it was.

mod car_detail;
mod object_room;
mod spare_jobs;
mod steady_areas;

use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Title version 1.0.2.1.
const BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
/// Between two lines of the log.
const EVERY: Duration = Duration::from_secs(60);

/// Changes some bytes of the title's code.
///
/// # Safety
/// `rva` is in the image mapped at `base`, and nobody runs that code now.
unsafe fn change(base: usize, rva: usize, old: &[u8], new: &[u8], what: &str) -> Result<(), String> {
    // SAFETY: by contract; the bytes are compared.
    unsafe { larp_loader::patch(base + rva, old, new) }.map_err(|e| format!("the engine: {what} at +{rva:#x}: {e}"))
}

/// Once a frame, on the title's thread that takes over the viewpoints.
fn frame() {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    object_room::look();
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if last.is_some_and(|at| at.elapsed() < EVERY) {
        return;
    }
    let first = last.replace(Instant::now()).is_none();
    drop(last);
    if first {
        return;
    }
    for line in [steady_areas::line(), spare_jobs::line(), object_room::line()].into_iter().flatten() {
        tracing::info!("title fixes: {line}");
    }
}

/// Whether the player asked for the fix this variable names: `1` or `on`, nothing else.
fn asked(value: Option<&str>) -> bool {
    value.is_some_and(|v| matches!(v.trim(), "1" | "on"))
}

/// Call before the title runs, with its image mapped at `base`.
pub fn install(blake3_hex: &str, base: usize) {
    if blake3_hex != BUILD {
        tracing::warn!("title fixes: none for this build");
        return;
    }
    type Install = unsafe fn(usize) -> Result<(), String>;
    let fixes: [(&str, Option<&str>, Install); 4] = [
        ("steady areas", Some("LARP_STEADY_AREAS"), steady_areas::install),
        ("spare jobs", Some("LARP_SPARE_JOBS"), spare_jobs::install),
        ("object room", Some("LARP_OBJECT_ROOM"), object_room::install),
        // (Looks at its own variable, a scale.)
        ("car detail (optional)", None, car_detail::install),
    ];
    for (name, variable, install) in fixes {
        if let Some(variable) = variable
            && !asked(std::env::var(variable).ok().as_deref())
        {
            tracing::info!("title fixes: {name}: off ({variable}=1 turns it on)");
            continue;
        }
        // SAFETY: the offsets are for this exact image (its hash), mapped at `base`; each compares the bytes it replaces, and no title code runs yet.
        match unsafe { install(base) } {
            Ok(()) => tracing::info!("title fixes: {name}: done"),
            Err(why) => tracing::warn!("title fixes: {name} left out: {why}"),
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_fix_is_off_unless_asked_for() {
        for off in [None, Some(""), Some("0"), Some("off"), Some("yes?")] {
            assert!(!super::asked(off), "{off:?}");
        }
        assert!(super::asked(Some("1")) && super::asked(Some(" on ")));
    }
}

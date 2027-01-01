//! Native Leonida snow toggle (`F10 -> Mods -> Snow (Leonida)`), ported from
//! `IkBrian/VI-Snow` (MIT License) for build `1.0.2.1` (`game_scarlett_master.exe`).
//!
//! Flips the engine's own unused snow renderer and rain-to-snow weather switches,
//! points ground snow at the built-in plain white texture, and shifts the city
//! cover-tile origin so Vice City turns white too. Restores every original value
//! when turned off; nothing is saved to disk or game saves.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows_sys::Win32::System::Diagnostics::Debug::{ReadProcessMemory, WriteProcessMemory};
use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

const GAME_IMAGE_SIZE: u32 = 184_995_840; // game_scarlett_master.exe 1.0.2.1
const GAME_TIMESTAMP: u32 = 0x6AF7_83D4;

const RVA_SNOW_RENDERER: usize = 0x92E_32C8; // pointer to snow renderer
const RVA_GROUND_TEX: usize = 0x916_5038; // ground snow texture pointer
const RVA_WHITE_TEX: usize = 0x9F3_61D0; // built-in plain white texture pointer
const RVA_SNOW_FRACTION: usize = 0x9E6_FFD0 + 8; // weather override: fraction falling as snow (f32)
const RVA_DRAW_PASS: usize = 0x9E6_FEC1; // forces lit weather-particle pass (u8)
const RVA_CITY_AREA: usize = 0x617_6240; // SW corner of Vice City cover-tile area (read-only)

const R_BUILT: usize = 0x218;
const R_MODE: usize = 0x220;
const R_SPOT: usize = 0x3F0;
const R_ON: usize = 0x810;

const CITY_CORNER: [f32; 2] = [-3584.0, -4096.0];
const NOWHERE: [f32; 2] = [1.0e9, 1.0e9];

static BASE: AtomicUsize = AtomicUsize::new(0);
static READY: AtomicBool = AtomicBool::new(false);
static STATE: Mutex<SnowState> = Mutex::new(SnowState::new());

#[derive(Clone, Copy, Default)]
struct Saved {
    renderer: usize,
    mode: u32,
    on: u8,
    tex: u64,
    frac: f32,
    pass: u8,
}

struct SnowState {
    saved: Saved,
    rechecks: u32,
    next_recheck: Option<Instant>,
    last_tick: Option<Instant>,
}

impl SnowState {
    const fn new() -> Self {
        Self {
            saved: Saved {
                renderer: 0,
                mode: 0,
                on: 0,
                tex: 0,
                frac: 0.0,
                pass: 0,
            },
            rechecks: 0,
            next_recheck: None,
            last_tick: None,
        }
    }

    fn recheck(&self, renderer: usize) {
        if let Some(x) = read_val::<f32>(renderer + R_SPOT)
            && x.is_finite()
        {
            let _ = write_val(renderer + R_SPOT, x + 100.0);
        }
    }

    fn city(&self, base: usize, on: bool) {
        let Some(cur) = read_val::<[f32; 2]>(base + RVA_CITY_AREA) else {
            return;
        };
        let (from, to) = if on {
            (CITY_CORNER, NOWHERE)
        } else {
            (NOWHERE, CITY_CORNER)
        };
        if cur == from {
            let _ = write_val(base + RVA_CITY_AREA, to);
        }
    }

    fn restore(&mut self, base: usize) {
        if self.saved.renderer == 0 {
            return;
        }
        let s = self.saved;
        if let Some(r) = read_val::<usize>(base + RVA_SNOW_RENDERER)
            && r == s.renderer
        {
            let _ = write_val(r + R_MODE, s.mode);
            let _ = write_val(r + R_ON, s.on);
            self.recheck(r);
        }
        let _ = write_val(base + RVA_GROUND_TEX, s.tex);
        let _ = write_val(base + RVA_SNOW_FRACTION, s.frac);
        let _ = write_val(base + RVA_DRAW_PASS, s.pass);
        self.city(base, false);
        self.saved.renderer = 0;
        self.rechecks = 0;
        self.next_recheck = None;
        tracing::info!("snow: off (original 1.0.2.1 values restored)");
    }

    fn step(&mut self, base: usize, want: bool, now: Instant) {
        let Some(r) = read_val::<usize>(base + RVA_SNOW_RENDERER) else {
            return;
        };
        let Some(white) = read_val::<u64>(base + RVA_WHITE_TEX) else {
            return;
        };
        if r == 0 || white == 0 {
            return; // world not ready yet
        }
        if !want {
            self.restore(base);
            return;
        }
        if self.saved.renderer != r {
            let (Some(mode), Some(on), Some(tex), Some(frac), Some(pass)) = (
                read_val::<u32>(r + R_MODE),
                read_val::<u8>(r + R_ON),
                read_val::<u64>(base + RVA_GROUND_TEX),
                read_val::<f32>(base + RVA_SNOW_FRACTION),
                read_val::<u8>(base + RVA_DRAW_PASS),
            ) else {
                return;
            };
            let prev = self.saved;
            self.saved = Saved {
                renderer: r,
                mode,
                on,
                // Keep original globals across world reloads while snow stayed active.
                tex: if prev.renderer != 0 { prev.tex } else { tex },
                frac: if prev.renderer != 0 { prev.frac } else { frac },
                pass: if prev.renderer != 0 { prev.pass } else { pass },
            };
            self.rechecks = 0;
            self.next_recheck = None;
            tracing::info!("snow: on (VI-Snow native port for 1.0.2.1)");
        }
        let _ = write_val(r + R_MODE, 2u32);
        let _ = write_val(r + R_ON, 1u8);
        let _ = write_val(base + RVA_GROUND_TEX, white);
        let _ = write_val(base + RVA_SNOW_FRACTION, 1.0f32);
        let _ = write_val(base + RVA_DRAW_PASS, 1u8);
        self.city(base, true);
        let built = read_val::<u32>(r + R_BUILT).unwrap_or(1);
        let due = self.next_recheck.is_none_or(|t| now >= t);
        if built == 0 && self.rechecks < 120 && due {
            self.recheck(r);
            self.rechecks += 1;
            self.next_recheck = Some(now + Duration::from_secs(1));
        }
    }
}

fn read_bytes(addr: usize, out: &mut [u8]) -> bool {
    if addr == 0 {
        return false;
    }
    let mut got = 0usize;
    // SAFETY: `ReadProcessMemory` validates readability without faulting.
    let ok = unsafe {
        ReadProcessMemory(
            GetCurrentProcess(),
            addr as *const core::ffi::c_void,
            out.as_mut_ptr().cast(),
            out.len(),
            &mut got,
        )
    };
    ok != 0 && got == out.len()
}

fn read_val<T: Copy>(addr: usize) -> Option<T> {
    let mut val = std::mem::MaybeUninit::<T>::uninit();
    // SAFETY: `val` is properly aligned and sized for `T`.
    let slice = unsafe {
        std::slice::from_raw_parts_mut(val.as_mut_ptr().cast::<u8>(), std::mem::size_of::<T>())
    };
    read_bytes(addr, slice).then(|| unsafe { val.assume_init() })
}

fn write_val<T: Copy>(addr: usize, val: T) -> bool {
    if addr == 0 {
        return false;
    }
    let mut cur = vec![0u8; std::mem::size_of::<T>()];
    // SAFETY: `val` is a live initialized `Copy` value.
    let src = unsafe {
        std::slice::from_raw_parts((&val as *const T).cast::<u8>(), std::mem::size_of::<T>())
    };
    if !read_bytes(addr, &mut cur) {
        return false;
    }
    if cur == src {
        return true;
    }
    let mut written = 0usize;
    // SAFETY: `WriteProcessMemory` safely avoids faults on bad addresses.
    let ok = unsafe {
        WriteProcessMemory(
            GetCurrentProcess(),
            addr as *const core::ffi::c_void,
            src.as_ptr().cast(),
            src.len(),
            &mut written,
        )
    };
    if ok != 0 && written == src.len() {
        return true;
    }
    // Read-only constant page (RvaCityArea): temporarily unprotect, write, restore.
    let mut old = 0u32;
    // SAFETY: restoring the exact previous protection immediately after write.
    let prot_ok = unsafe { VirtualProtect(addr as *const _, src.len(), PAGE_READWRITE, &mut old) };
    if prot_ok == 0 {
        return false;
    }
    let ok2 = unsafe {
        WriteProcessMemory(
            GetCurrentProcess(),
            addr as *const core::ffi::c_void,
            src.as_ptr().cast(),
            src.len(),
            &mut written,
        )
    };
    let mut _ignored = 0u32;
    unsafe { VirtualProtect(addr as *const _, src.len(), old, &mut _ignored) };
    ok2 != 0 && written == src.len()
}

fn matches_1021(base: usize) -> bool {
    let Some(magic) = read_val::<u16>(base) else {
        return false;
    };
    if magic != 0x5A4D {
        return false;
    }
    let Some(lfanew) = read_val::<i32>(base + 0x3C) else {
        return false;
    };
    if !(0..=0x800).contains(&lfanew) {
        return false;
    }
    let nt = base + lfanew as usize;
    let sig = read_val::<u32>(nt);
    let ts = read_val::<u32>(nt + 8);
    let size_of_image = read_val::<u32>(nt + 24 + 56);
    sig == Some(0x0000_4550) && ts == Some(GAME_TIMESTAMP) && size_of_image == Some(GAME_IMAGE_SIZE)
}

/// Checks whether the mapped title image is `1.0.2.1` and enables F10 -> Mods snow control.
pub fn init(base: usize) {
    if matches_1021(base) {
        BASE.store(base, Ordering::Release);
        READY.store(true, Ordering::Release);
        larp_hle::settings::set_snow_hook_available();
        tracing::info!("snow: ready (F10 -> Mods -> Snow (Leonida), VI-Snow MIT port)");
    } else {
        tracing::debug!("snow: image does not match 1.0.2.1; snow toggle unavailable");
    }
}

/// Called from the weather update tick; rate-limited to 500 ms.
pub fn tick(want: bool) {
    if !READY.load(Ordering::Acquire) {
        return;
    }
    let base = BASE.load(Ordering::Acquire);
    if base == 0 {
        return;
    }
    let now = Instant::now();
    let Ok(mut st) = STATE.try_lock() else {
        return;
    };
    // React immediately when toggling off, otherwise poll every 500 ms.
    let should_run = (!want && st.saved.renderer != 0)
        || st.last_tick.is_none_or(|prev| now.duration_since(prev) >= Duration::from_millis(500));
    if !should_run {
        return;
    }
    st.last_tick = Some(now);
    st.step(base, want, now);
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READONLY, VirtualAlloc, VirtualFree};

    #[test]
    fn snow_turns_on_rechecks_once_per_second_and_restores_every_value() {
        unsafe {
            let img = VirtualAlloc(std::ptr::null(), 0xA00_0000, MEM_RESERVE, PAGE_READWRITE) as usize;
            let rend = VirtualAlloc(std::ptr::null(), 0x1000, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) as usize;
            assert!(img != 0 && rend != 0);
            for rva in [RVA_SNOW_RENDERER, RVA_GROUND_TEX, RVA_WHITE_TEX, RVA_SNOW_FRACTION, RVA_DRAW_PASS, RVA_CITY_AREA] {
                assert!(!VirtualAlloc((img + rva) as *const _, 0x1000, MEM_COMMIT, PAGE_READWRITE).is_null());
            }
            *((img + RVA_SNOW_RENDERER) as *mut usize) = rend;
            *((img + RVA_WHITE_TEX) as *mut u64) = 0x1111;
            *((img + RVA_GROUND_TEX) as *mut u64) = 0x2222;
            *((img + RVA_SNOW_FRACTION) as *mut f32) = -1.0;
            *((img + RVA_CITY_AREA) as *mut [f32; 2]) = CITY_CORNER;
            *((rend + R_SPOT) as *mut f32) = 5.0;
            let mut old = 0u32;
            assert_ne!(VirtualProtect((img + RVA_CITY_AREA) as *const _, 8, PAGE_READONLY, &mut old), 0);

            let mut st = SnowState::new();
            let t0 = Instant::now();
            st.step(img, true, t0);
            assert_eq!(*((rend + R_MODE) as *const u32), 2);
            assert_eq!(*((rend + R_ON) as *const u8), 1);
            assert_eq!(*((img + RVA_GROUND_TEX) as *const u64), 0x1111);
            assert_eq!(*((img + RVA_SNOW_FRACTION) as *const f32), 1.0);
            assert_eq!(*((img + RVA_DRAW_PASS) as *const u8), 1);
            assert_eq!(*((img + RVA_CITY_AREA) as *const [f32; 2]), NOWHERE);
            assert_eq!(*((rend + R_SPOT) as *const f32), 105.0);

            st.step(img, true, t0 + Duration::from_millis(500));
            assert_eq!(*((rend + R_SPOT) as *const f32), 105.0);

            st.step(img, false, t0 + Duration::from_millis(1000));
            assert_eq!(*((rend + R_MODE) as *const u32), 0);
            assert_eq!(*((rend + R_ON) as *const u8), 0);
            assert_eq!(*((img + RVA_GROUND_TEX) as *const u64), 0x2222);
            assert_eq!(*((img + RVA_SNOW_FRACTION) as *const f32), -1.0);
            assert_eq!(*((img + RVA_DRAW_PASS) as *const u8), 0);
            assert_eq!(*((img + RVA_CITY_AREA) as *const [f32; 2]), CITY_CORNER);

            *((img + RVA_SNOW_RENDERER) as *mut usize) = 0;
            st.step(img, true, t0 + Duration::from_millis(2000));
            assert_eq!(*((img + RVA_GROUND_TEX) as *const u64), 0x2222);

            VirtualFree(rend as *mut _, 0, MEM_RELEASE);
            VirtualFree(img as *mut _, 0, MEM_RELEASE);
        }
    }
}

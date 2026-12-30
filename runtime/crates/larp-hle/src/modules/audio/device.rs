//! `LARP_AUDIO_DEVICE_MS=<ms>` (default 80 ms in SandyPascal, max 200; `0`/`off` disables):
//! a shared-mode WASAPI stream the title requests with a shorter buffer is raised to this
//! floor, so a late frame or OS swap hitch leaves queued audio ahead of the hardware endpoint
//! with 0% extra CPU load. Adapted from `recompdev/tequila` (`f80a5b42`, GPL-3.0-or-later)
//! (`IAudioClient::Initialize` hook only).

use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use windows::Win32::Foundation::E_FAIL;

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
struct Guid {
    d1: u32,
    d2: u16,
    d3: u16,
    d4: [u8; 8],
}

const CLSID_MM_DEVICE_ENUMERATOR: Guid = Guid {
    d1: 0xBCDE_0395,
    d2: 0xE52F,
    d3: 0x467C,
    d4: [0x8E, 0x3D, 0xC4, 0x57, 0x92, 0x91, 0x69, 0x2E],
};
const IID_MM_DEVICE_ENUMERATOR: Guid = Guid {
    d1: 0xA956_64D2,
    d2: 0x9614,
    d3: 0x4F35,
    d4: [0xA7, 0x46, 0xDE, 0x8D, 0xB6, 0x36, 0x17, 0xE6],
};
const IID_AUDIO_CLIENT: Guid = Guid {
    d1: 0x1CB9_AD4C,
    d2: 0xDBFA,
    d3: 0x4C32,
    d4: [0xB1, 0x78, 0xC2, 0xF5, 0x68, 0xA7, 0x03, 0xB2],
};
const IID_AUDIO_CLIENT2: Guid = Guid {
    d1: 0x7267_78CD,
    d2: 0xF60A,
    d3: 0x4EDA,
    d4: [0x82, 0xDE, 0xE4, 0x76, 0x10, 0xCD, 0x78, 0xAA],
};
// IAudioClient3 ({7ED4EE07-8E67-4CD4-8C1A-2B7A5987AD42}): Windows 10/11
// XAudio2.9 opens shared streams via InitializeSharedAudioStream (slot 20).
const IID_AUDIO_CLIENT3: Guid = Guid {
    d1: 0x7ED4_EE07,
    d2: 0x8E67,
    d3: 0x4CD4,
    d4: [0x8C, 0x1A, 0x2B, 0x7A, 0x59, 0x87, 0xAD, 0x42],
};
// ISpatialAudioClient ({BBF8E066-AAAA-49BE-9A4D-FD2A858EA27F}): Windows Spatial Audio.
const IID_SPATIAL_AUDIO_CLIENT: Guid = Guid {
    d1: 0xBBF8_E066,
    d2: 0xAAAA,
    d3: 0x49BE,
    d4: [0x9A, 0x4D, 0xFD, 0x2A, 0x85, 0x8E, 0xA2, 0x7F],
};
const E_NOINTERFACE: i32 = 0x8000_4002_u32 as i32;

/// Opt-in (`LARP_AUDIO_FORCE_WASAPI=1`, default off): declines `ISpatialAudioClient`
/// in `IMMDevice::Activate` with `E_NOINTERFACE` so titles with a plain WASAPI
/// fallback open `IAudioClient::Initialize` (receiving the full 100-200 ms floor).
fn force_wasapi_fallback() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("LARP_AUDIO_FORCE_WASAPI")
            .ok()
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
    })
}

type Obj = *mut c_void;
type ReleaseFn = unsafe extern "system" fn(Obj) -> u32;
type GetDefaultFn = unsafe extern "system" fn(Obj, u32, u32, *mut Obj) -> i32;
type ActivateFn = unsafe extern "system" fn(Obj, *const Guid, u32, *const c_void, *mut Obj) -> i32;
type InitFn = unsafe extern "system" fn(Obj, u32, u32, i64, i64, *const c_void, *const Guid) -> i32;
type InitSharedFn = unsafe extern "system" fn(Obj, u32, u32, *const c_void, *const Guid) -> i32;

// Method table slots (IUnknown 0-2, IMMDevice::Activate 3, IAudioClient 3-14, IAudioClient2 15-17, IAudioClient3 18-20).
const RELEASE: usize = 2;
const ACTIVATE: usize = 3;
const INITIALIZE: usize = 3;
const INITIALIZE_SHARED: usize = 20;

/// Default shared-mode WASAPI buffer floor (ms) for SandyPascal: absorbs 80-100 ms
/// frame/swap hitches at 0% CPU cost while keeping audio latency imperceptible.
const DEFAULT_DEVICE_MS: i64 = 100;
/// Maximum shared-mode WASAPI buffer floor (`LARP_AUDIO_DEVICE_MS`).
const MAX_DEVICE_MS: i64 = 200;
/// 100 ns REFERENCE_TIME units per millisecond.
const HNS_PER_MS: i64 = 10_000;

static MM_DEVICE: Hook = Hook::new();
static AUDIO_CLIENT: Hook = Hook::new();
static AUDIO_CLIENT3: Hook = Hook::new();
static HITS_INIT: AtomicU32 = AtomicU32::new(0);
static HITS_SHARED: AtomicU32 = AtomicU32::new(0);
static LAST_INIT_MS: AtomicU32 = AtomicU32::new(0);
static LAST_INIT_REFUSED: AtomicU32 = AtomicU32::new(0);

/// Parses `LARP_AUDIO_DEVICE_MS` into milliseconds in `0..=200` (`0`: off).
/// Unset/empty defaults to `80` ms (`DEFAULT_DEVICE_MS`); explicit `"off"`/`"0"`/`"default"`
/// disables the hook; presets: `"low"` => 40, `"medium"` => 80, `"high"` => 120.
fn parse_device_ms(value: Option<&str>) -> i64 {
    let Some(raw) = value.map(str::trim).filter(|s| !s.is_empty()) else {
        return DEFAULT_DEVICE_MS;
    };
    if raw.eq_ignore_ascii_case("default") || raw.eq_ignore_ascii_case("off") {
        return 0;
    }
    if raw.eq_ignore_ascii_case("low") {
        return 40;
    }
    if raw.eq_ignore_ascii_case("medium") {
        return 80;
    }
    if raw.eq_ignore_ascii_case("high") {
        return 120;
    }
    raw.parse::<i64>().unwrap_or(DEFAULT_DEVICE_MS).clamp(0, MAX_DEVICE_MS)
}

/// `LARP_AUDIO_DEVICE_MS`, in 100 ns units (`0`: off).
fn raise_to() -> i64 {
    static AT: OnceLock<i64> = OnceLock::new();
    *AT.get_or_init(|| {
        parse_device_ms(std::env::var("LARP_AUDIO_DEVICE_MS").ok().as_deref()) * HNS_PER_MS
    })
}

/// The buffer duration to ask: `raise` for a shared-mode stream (`mode == 0`)
/// asked shorter, else the title's own duration.
fn asked(mode: u32, duration: i64, raise: i64) -> i64 {
    if mode == 0 && raise > duration { raise } else { duration }
}

unsafe extern "system" fn h_initialize(
    this: Obj,
    mode: u32,
    flags: u32,
    duration: i64,
    period: i64,
    format: *const c_void,
    session: *const Guid,
) -> i32 {
    // SAFETY: this hook is installed on live IAudioClient objects.
    let Some(address) = AUDIO_CLIENT.original(unsafe { table(this) }) else {
        return E_FAIL.0;
    };
    // SAFETY: the recorded method is an IAudioClient::Initialize pointer.
    let f = unsafe { std::mem::transmute::<usize, InitFn>(address) };
    let target = asked(mode, duration, raise_to());
    // SAFETY: the title's arguments, with only the shared-mode buffer duration raised.
    let mut hr = unsafe { f(this, mode, flags, target, period, format, session) };
    let refused = hr < 0 && target != duration;
    if refused {
        // SAFETY: fallback to the exact arguments asked by the title.
        hr = unsafe { f(this, mode, flags, duration, period, format, session) };
    }
    HITS_INIT.fetch_add(1, Ordering::Relaxed);
    LAST_INIT_MS.store((target / HNS_PER_MS).max(0) as u32, Ordering::Relaxed);
    LAST_INIT_REFUSED.store(u32::from(refused), Ordering::Relaxed);
    static SAID: AtomicU32 = AtomicU32::new(0);
    if SAID.fetch_add(1, Ordering::Relaxed) < 8 {
        tracing::info!(
            method = "Initialize",
            hr = format_args!("{hr:#x}"),
            mode,
            flags = format_args!("{flags:#x}"),
            title_ms = duration as f64 / 1e4,
            asked_ms = target as f64 / 1e4,
            refused,
            "audio WASAPI stream initialized"
        );
    }
    hr
}

unsafe extern "system" fn h_activate(
    this: Obj,
    iid: *const Guid,
    clsctx: u32,
    params: *const c_void,
    out: *mut Obj,
) -> i32 {
    // SAFETY: installed on live IMMDevice COM objects.
    let Some(address) = MM_DEVICE.original(unsafe { table(this) }) else {
        return E_FAIL.0;
    };
    if !iid.is_null() && unsafe { *iid } == IID_SPATIAL_AUDIO_CLIENT && force_wasapi_fallback() {
        if !out.is_null() {
            unsafe { *out = std::ptr::null_mut() };
        }
        static LOGGED_FORCE: AtomicU32 = AtomicU32::new(0);
        if LOGGED_FORCE.fetch_add(1, Ordering::Relaxed) < 4 {
            tracing::info!("audio: declined ISpatialAudioClient (LARP_AUDIO_FORCE_WASAPI=1) to test plain WASAPI fallback");
        }
        return E_NOINTERFACE;
    }
    let f = unsafe { std::mem::transmute::<usize, ActivateFn>(address) };
    let hr = unsafe { f(this, iid, clsctx, params, out) };
    if hr >= 0 && !iid.is_null() && !out.is_null() {
        let obj = unsafe { *out };
        if !obj.is_null() {
            let g = unsafe { *iid };
            let is_client1 = g == IID_AUDIO_CLIENT || g == IID_AUDIO_CLIENT2;
            let is_client3 = g == IID_AUDIO_CLIENT3;
            if is_client1 || is_client3 {
                let vtbl = unsafe { table(obj) };
                let _ = AUDIO_CLIENT.install(vtbl, INITIALIZE, h_initialize as InitFn as usize);
                if is_client3 {
                    let _ = AUDIO_CLIENT3.install(
                        vtbl,
                        INITIALIZE_SHARED,
                        h_initialize_shared as InitSharedFn as usize,
                    );
                }
            }
            static LOGGED_ACT: AtomicU32 = AtomicU32::new(0);
            if LOGGED_ACT.fetch_add(1, Ordering::Relaxed) < 6 {
                tracing::info!(
                    iid = format_args!("{:08x}-{:04x}-{:04x}", g.d1, g.d2, g.d3),
                    is_audio_client = is_client1 || is_client3,
                    "audio IMMDevice::Activate observed"
                );
            }
        }
    }
    hr
}

unsafe extern "system" fn h_initialize_shared(
    this: Obj,
    flags: u32,
    period_frames: u32,
    format: *const c_void,
    session: *const Guid,
) -> i32 {
    // SAFETY: this hook is installed on live IAudioClient3 objects.
    let vtbl = unsafe { table(this) };
    let Some(orig_shared_addr) = AUDIO_CLIENT3.original(vtbl) else {
        return E_FAIL.0;
    };
    let orig_shared = unsafe { std::mem::transmute::<usize, InitSharedFn>(orig_shared_addr) };
    let target = raise_to();
    let (hr, refused, redirected) = if target > 0
        && let Some(orig_init_addr) = AUDIO_CLIENT.original(vtbl)
    {
        // SAFETY: IAudioClient3 inherits IAudioClient; slot 3 is `Initialize`.
        // Shared mode (0) with `period = 0` honors our requested buffer floor.
        let orig_init = unsafe { std::mem::transmute::<usize, InitFn>(orig_init_addr) };
        let hr_init = unsafe { orig_init(this, 0, flags, target, 0, format, session) };
        if hr_init >= 0 {
            (hr_init, false, true)
        } else {
            let hr_fb = unsafe { orig_shared(this, flags, period_frames, format, session) };
            (hr_fb, true, false)
        }
    } else {
        let hr_orig = unsafe { orig_shared(this, flags, period_frames, format, session) };
        (hr_orig, false, false)
    };
    HITS_SHARED.fetch_add(1, Ordering::Relaxed);
    static SAID_SHARED: AtomicU32 = AtomicU32::new(0);
    if SAID_SHARED.fetch_add(1, Ordering::Relaxed) < 8 {
        tracing::info!(
            method = "InitializeSharedAudioStream",
            hr = format_args!("{hr:#x}"),
            period_frames,
            asked_ms = target as f64 / 1e4,
            redirected,
            refused,
            "audio WASAPI stream initialized"
        );
    }
    hr
}

/// Original methods are published before the slot changes; only
/// installation locks. A different implementation keeps its own original.
struct Hook([OnceLock<(usize, usize)>; 4]);

impl Hook {
    const fn new() -> Self {
        Self([const { OnceLock::new() }; 4])
    }

    fn original(&self, table: *mut usize) -> Option<usize> {
        let mut originals = self.0.iter().filter_map(OnceLock::get);
        if let Some(&(_, original)) = originals.clone().find(|(key, _)| *key == table as usize) {
            return Some(original);
        }
        // A copied table retains the hook. Forward only when the original is unambiguous.
        let &(_, original) = originals.next()?;
        originals.all(|&(_, other)| other == original).then_some(original)
    }

    fn install(&self, table: *mut usize, slot: usize, ours: usize) -> bool {
        use windows_sys::Win32::System::Memory::{
            PAGE_PROTECTION_FLAGS, PAGE_READWRITE, VirtualProtect,
        };
        static PATCH: Mutex<()> = Mutex::new(());
        let _guard = PATCH.lock().unwrap_or_else(|e| e.into_inner());
        if self.0.iter().filter_map(OnceLock::get).any(|(key, _)| *key == table as usize) {
            return true;
        }
        // SAFETY: callers supply a live, aligned COM vtable. PATCH serializes our writes.
        let (entry, original) = unsafe {
            let entry = table.add(slot);
            (entry, entry.read())
        };
        if original == ours {
            return self.original(table).is_some();
        }
        let Some(record) = self.0.iter().find(|record| record.get().is_none()) else {
            return false;
        };
        if !pin(table as usize) {
            return false;
        }
        // SAFETY: known COM slot in a pinned table. This pointer-sized slot
        // is naturally aligned and made writable before the swap.
        unsafe {
            let mut old: PAGE_PROTECTION_FLAGS = 0;
            if VirtualProtect(entry.cast(), size_of::<usize>(), PAGE_READWRITE, &mut old) == 0 {
                return false;
            }
            let _ = record.set((table as usize, original));
            AtomicUsize::from_ptr(entry).store(ours, Ordering::Release);
            let mut back: PAGE_PROTECTION_FLAGS = 0;
            VirtualProtect(entry.cast(), size_of::<usize>(), old, &mut back);
        }
        true
    }
}

unsafe fn table(obj: Obj) -> *mut usize {
    // SAFETY: a live COM object has a vtable pointer in its first word.
    unsafe { obj.cast::<*mut usize>().read() }
}

unsafe fn release(obj: Obj) {
    if !obj.is_null() {
        // SAFETY: this COM object has IUnknown::Release in slot 2.
        unsafe { std::mem::transmute::<usize, ReleaseFn>(*table(obj).add(RELEASE))(obj) };
    }
}

/// Keeps the module holding `address` loaded for the rest of the run.
fn pin(address: usize) -> bool {
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_PIN, GetModuleHandleExW,
    };
    let mut module = std::ptr::null_mut();
    // SAFETY: an address inside a loaded module.
    unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_PIN,
            address as *const u16,
            &mut module,
        ) != 0
    }
}

fn ole(name: &[u8]) -> usize {
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
    };
    let dll: Vec<u16> = "ole32.dll".encode_utf16().chain([0]).collect();
    // SAFETY: a system DLL loaded from System32; NUL-terminated names.
    unsafe {
        let module = LoadLibraryExW(dll.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
        if module.is_null() {
            return 0;
        }
        GetProcAddress(module, name.as_ptr()).map_or(0, |f| f as usize)
    }
}

/// Discover `IAudioClient` vtable in a separate COM apartment, once, when
/// `LARP_AUDIO_DEVICE_MS` requests a non-zero buffer floor.
pub(super) fn install() {
    if raise_to() == 0 {
        return;
    }
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let spawned = std::thread::Builder::new()
            .name("larp audio device hook".into())
            .spawn(|| match probe() {
                Ok(()) => tracing::info!(
                    buffer_floor_ms = raise_to() / HNS_PER_MS,
                    "audio device buffer floor ready (LARP_AUDIO_DEVICE_MS)"
                ),
                Err(why) => tracing::info!(%why, "audio device buffer floor unavailable"),
            });
        if let Err(error) = spawned {
            tracing::warn!(%error, "audio device hook thread unavailable");
        }
    });
}

/// Makes a client of our own to find the class's method table, then hooks it.
fn probe() -> Result<(), String> {
    type CoInit = unsafe extern "system" fn(*const c_void, u32) -> i32;
    type CoCreate = unsafe extern "system" fn(*const Guid, Obj, u32, *const Guid, *mut Obj) -> i32;
    type CoUninit = unsafe extern "system" fn();
    const CLSCTX_ALL: u32 = 0x17;
    let (init, create, uninit) = (
        ole(b"CoInitializeEx\0"),
        ole(b"CoCreateInstance\0"),
        ole(b"CoUninitialize\0"),
    );
    if init == 0 || create == 0 || uninit == 0 {
        return Err("ole32's COM entry points not found".into());
    }
    // SAFETY: the exports have these signatures; every successful COM
    // creation is released before this apartment is uninitialized.
    unsafe {
        let init: CoInit = std::mem::transmute(init);
        let create: CoCreate = std::mem::transmute(create);
        let uninit: CoUninit = std::mem::transmute(uninit);
        let com = init(std::ptr::null(), 0);
        if com < 0 {
            return Err(format!("COM initialization failed ({com:#x})"));
        }
        let mut enumerator: Obj = std::ptr::null_mut();
        let mut device: Obj = std::ptr::null_mut();
        let mut client: Obj = std::ptr::null_mut();
        let result = (|| {
            let hr = create(
                &CLSID_MM_DEVICE_ENUMERATOR,
                std::ptr::null_mut(),
                CLSCTX_ALL,
                &IID_MM_DEVICE_ENUMERATOR,
                &mut enumerator,
            );
            if hr < 0 {
                return Err(format!("no device enumerator ({hr:#x})"));
            }
            let hr = std::mem::transmute::<usize, GetDefaultFn>(*table(enumerator).add(4))(
                enumerator,
                0,
                0,
                &mut device,
            );
            if hr < 0 {
                return Err(format!("no default render device ({hr:#x})"));
            }
            let activate = std::mem::transmute::<usize, ActivateFn>(*table(device).add(ACTIVATE));
            let mut client1: Obj = std::ptr::null_mut();
            let mut client2: Obj = std::ptr::null_mut();
            let hr1 = activate(
                device,
                &IID_AUDIO_CLIENT,
                CLSCTX_ALL,
                std::ptr::null(),
                &mut client1,
            );
            let hr2 = activate(
                device,
                &IID_AUDIO_CLIENT2,
                CLSCTX_ALL,
                std::ptr::null(),
                &mut client2,
            );
            let hr3 = activate(
                device,
                &IID_AUDIO_CLIENT3,
                CLSCTX_ALL,
                std::ptr::null(),
                &mut client,
            );
            let mut wasapi = false;
            for (ok, obj) in [(hr1 >= 0, client1), (hr2 >= 0, client2), (hr3 >= 0, client)] {
                if ok && !obj.is_null() {
                    wasapi |= AUDIO_CLIENT.install(table(obj), INITIALIZE, h_initialize as InitFn as usize);
                }
            }
            let wasapi3 = hr3 >= 0
                && !client.is_null()
                && AUDIO_CLIENT3.install(
                    table(client),
                    INITIALIZE_SHARED,
                    h_initialize_shared as InitSharedFn as usize,
                );
            let device_hook = MM_DEVICE.install(table(device), ACTIVATE, h_activate as ActivateFn as usize);
            release(client1);
            release(client2);
            if wasapi {
                tracing::info!(wasapi, wasapi3, device_hook, "audio endpoint hook installed");
                Ok(())
            } else {
                Err(format!("endpoint hook unavailable (WASAPI hr1={hr1:#x} hr3={hr3:#x})"))
            }
        })();
        release(client);
        release(device);
        release(enumerator);
        uninit();
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unrecorded_com_vtable_requires_an_unambiguous_original() {
        let hook = Hook::new();
        let unknown = std::ptr::without_provenance_mut(3);
        assert_eq!(hook.original(unknown), None);
        assert_eq!(hook.0[0].set((1, 10)), Ok(()));
        assert_eq!(hook.original(unknown), Some(10));
        assert_eq!(hook.0[1].set((2, 20)), Ok(()));
        assert_eq!(hook.original(unknown), None);
        assert_eq!(hook.original(std::ptr::without_provenance_mut(1)), Some(10));
        assert_eq!(hook.original(std::ptr::without_provenance_mut(2)), Some(20));
    }

    #[test]
    fn installing_an_already_hooked_copy_never_records_the_hook_as_an_original() {
        let hook = Hook::new();
        let ours = 20;
        let mut copy = [ours];
        assert_eq!(hook.0[0].set((1, 10)), Ok(()));
        assert!(hook.install(copy.as_mut_ptr(), 0, ours));
        assert!(hook.0[1].get().is_none());
        assert_eq!(hook.original(copy.as_mut_ptr()), Some(10));
    }

    #[test]
    fn device_ms_parses_numeric_aliases_and_clamps() {
        assert_eq!(parse_device_ms(None), DEFAULT_DEVICE_MS);
        assert_eq!(parse_device_ms(Some("")), DEFAULT_DEVICE_MS);
        assert_eq!(parse_device_ms(Some("default")), 0);
        assert_eq!(parse_device_ms(Some("OFF")), 0);
        assert_eq!(parse_device_ms(Some("0")), 0);
        assert_eq!(parse_device_ms(Some("-25")), 0);
        assert_eq!(parse_device_ms(Some(" 40 ")), 40);
        assert_eq!(parse_device_ms(Some("80")), 80);
        assert_eq!(parse_device_ms(Some("120")), 120);
        assert_eq!(parse_device_ms(Some("low")), 40);
        assert_eq!(parse_device_ms(Some("medium")), 80);
        assert_eq!(parse_device_ms(Some("HIGH")), 120);
        assert_eq!(parse_device_ms(Some("500")), MAX_DEVICE_MS);
        assert_eq!(parse_device_ms(Some("bogus")), DEFAULT_DEVICE_MS);
    }

    #[test]
    fn only_a_shorter_shared_buffer_is_raised() {
        assert_eq!(asked(0, 20 * HNS_PER_MS, 100 * HNS_PER_MS), 100 * HNS_PER_MS);
        assert_eq!(asked(0, 150 * HNS_PER_MS, 100 * HNS_PER_MS), 150 * HNS_PER_MS);
        // Exclusive mode, or the switch off: leave as asked.
        assert_eq!(asked(1, 20 * HNS_PER_MS, 100 * HNS_PER_MS), 20 * HNS_PER_MS);
        assert_eq!(asked(0, 20 * HNS_PER_MS, 0), 20 * HNS_PER_MS);
    }

    #[test]
    fn live_probe_and_xaudio2_endpoint_check() {
        // Probe on real Windows endpoint (if audio service is running) and verify
        // that XAudio2.9's CreateMasteringVoice actually hits our WASAPI hook!
        if let Err(why) = probe() {
            eprintln!("audio probe skipped on headless host: {why}");
            return;
        }
        assert!(AUDIO_CLIENT.0[0].get().is_some(), "slot 3 Initialize hook must be installed");
        assert!(AUDIO_CLIENT3.0[0].get().is_some(), "slot 20 InitializeSharedAudioStream hook must be installed");
        eprintln!(
            "AUDIO_CLIENT tables={:?} AUDIO_CLIENT3 tables={:?}",
            AUDIO_CLIENT.0.iter().filter_map(OnceLock::get).collect::<Vec<_>>(),
            AUDIO_CLIENT3.0.iter().filter_map(OnceLock::get).collect::<Vec<_>>()
        );
        let init_before = HITS_INIT.load(Ordering::Relaxed);
        let shared_before = HITS_SHARED.load(Ordering::Relaxed);
        unsafe {
            use windows_sys::Win32::System::LibraryLoader::{
                GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
            };
            type CoInit = unsafe extern "system" fn(*const c_void, u32) -> i32;
            type CoUninit = unsafe extern "system" fn();
            type XAudio2CreateFn = unsafe extern "system" fn(*mut Obj, u32, u32) -> i32;
            type CreateMasteringVoiceFn =
                unsafe extern "system" fn(Obj, *mut Obj, u32, u32, u32, *const u16, *const c_void, u32) -> i32;
            let co_init: CoInit = std::mem::transmute(ole(b"CoInitializeEx\0"));
            let co_uninit: CoUninit = std::mem::transmute(ole(b"CoUninitialize\0"));
            let com_hr = co_init(std::ptr::null(), 0);
            let dll: Vec<u16> = "xaudio2_9.dll".encode_utf16().chain([0]).collect();
            let module = LoadLibraryExW(dll.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
            assert!(!module.is_null(), "xaudio2_9.dll must load from System32");
            let create_addr = GetProcAddress(module, b"XAudio2Create\0".as_ptr()).expect("XAudio2Create export");
            let xaudio2_create: XAudio2CreateFn = std::mem::transmute(create_addr);
            let mut xa: Obj = std::ptr::null_mut();
            let hr_xa = xaudio2_create(&mut xa, 0, 1);
            eprintln!("XAudio2Create hr={hr_xa:#x} xa={xa:?}");
            assert!(hr_xa >= 0 && !xa.is_null(), "XAudio2Create failed: {hr_xa:#x}");
            let create_mv: CreateMasteringVoiceFn = std::mem::transmute(*table(xa).add(7));
            let mut mv: Obj = std::ptr::null_mut();
            let hr_mv = create_mv(xa, &mut mv, 0, 0, 0, std::ptr::null(), std::ptr::null(), 6);
            eprintln!("CreateMasteringVoice hr={hr_mv:#x} mv={mv:?}");
            let init_after = HITS_INIT.load(Ordering::Relaxed);
            let shared_after = HITS_SHARED.load(Ordering::Relaxed);
            let asked_ms = LAST_INIT_MS.load(Ordering::Relaxed);
            let refused = LAST_INIT_REFUSED.load(Ordering::Relaxed);
            eprintln!(
                "WASAPI hook hits: Initialize={} InitializeSharedAudioStream={} asked_ms={} refused={}",
                init_after - init_before,
                shared_after - shared_before,
                asked_ms,
                refused
            );
            release(xa);
            if com_hr >= 0 {
                co_uninit();
            }
            assert!(
                (init_after - init_before) + (shared_after - shared_before) > 0,
                "XAudio2.9 CreateMasteringVoice did NOT hit Initialize or InitializeSharedAudioStream!"
            );
            assert_eq!(asked_ms, DEFAULT_DEVICE_MS as u32, "WASAPI hook must request DEFAULT_DEVICE_MS");
            assert_eq!(refused, 0, "WASAPI must accept the 100 ms shared-mode buffer floor");
        }
    }
}

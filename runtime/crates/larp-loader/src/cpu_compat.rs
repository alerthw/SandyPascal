use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Result, ensure};

static EMULATE: AtomicBool = AtomicBool::new(false);

unsafe extern "C" {
    fn sandy_install() -> i32;
    fn sandy_prepare(base: *mut u8, size: u32) -> i32;
    fn sandy_register_range(base: *mut u8, size: u32);
    fn sandy_unmap(base: *mut u8);
    fn sandy_veh_hits() -> u64;
    fn sandy_isa_summary(out: *mut u8, cap: usize) -> usize;
}

/// Hybrid 37: when `LARP_CARD_TIMES=1` is set, runs a low-overhead 5-second
/// per-thread CPU + `sandy_veh_hits()` reporter so profile runs reveal exact
/// thread-level CPU usage (including pause-menu CPU burn) and any #UD VEH traps.
fn start_profile_reporter_if_requested() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    let on = std::env::var("LARP_CARD_TIMES")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"));
    if !on {
        return;
    }
    STARTED.call_once(|| {
        let _ = std::thread::Builder::new()
            .name("larp-cpu-prof".into())
            .spawn(cpu_profile_loop);
    });
}

#[cfg(windows)]
fn cpu_profile_loop() {
    use std::collections::HashMap;
    use std::ffi::c_void;
    use std::time::{Duration, Instant};

    #[repr(C)]
    struct ThreadEntry32 {
        dw_size: u32,
        cnt_usage: u32,
        th32_thread_id: u32,
        th32_owner_process_id: u32,
        tp_base_pri: i32,
        tp_delta_pri: i32,
        dw_flags: u32,
    }
    type GetThreadDescFn = unsafe extern "system" fn(*mut c_void, *mut *mut u16) -> i32;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcessId() -> u32;
        fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> *mut c_void;
        fn Thread32First(snap: *mut c_void, entry: *mut ThreadEntry32) -> i32;
        fn Thread32Next(snap: *mut c_void, entry: *mut ThreadEntry32) -> i32;
        fn OpenThread(access: u32, inherit: i32, tid: u32) -> *mut c_void;
        fn GetThreadTimes(h: *mut c_void, c: *mut u64, e: *mut u64, k: *mut u64, u: *mut u64) -> i32;
        fn CloseHandle(h: *mut c_void) -> i32;
        fn GetModuleHandleA(name: *const u8) -> *mut c_void;
        fn GetProcAddress(m: *mut c_void, name: *const u8) -> *mut c_void;
        fn LocalFree(ptr: *mut c_void) -> *mut c_void;
    }
    const TH32CS_SNAPTHREAD: u32 = 0x0000_0004;
    const THREAD_QUERY_LIMITED_INFORMATION: u32 = 0x0800;
    const INVALID_HANDLE: *mut c_void = (-1isize) as *mut c_void;

    let get_desc: Option<GetThreadDescFn> = unsafe {
        let k32 = GetModuleHandleA(c"kernel32.dll".as_ptr().cast());
        if k32.is_null() {
            None
        } else {
            let p = GetProcAddress(k32, c"GetThreadDescription".as_ptr().cast());
            (!p.is_null()).then(|| std::mem::transmute::<*mut c_void, GetThreadDescFn>(p))
        }
    };
    let pid = unsafe { GetCurrentProcessId() };
    let n_cpus = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1) as f64;
    let mut prev: HashMap<u32, (u64, u64)> = HashMap::new();
    let mut last_veh = veh_hits();
    let mut last_at = Instant::now();

    loop {
        std::thread::sleep(Duration::from_secs(5));
        let now = Instant::now();
        let dt_us = now.duration_since(last_at).as_micros().max(1) as f64;
        last_at = now;
        let cur_veh = veh_hits();
        let d_veh = cur_veh.saturating_sub(last_veh);
        last_veh = cur_veh;

        let mut next: HashMap<u32, (u64, u64)> = HashMap::new();
        let mut rows: Vec<(f64, f64, u32, String)> = Vec::new();
        let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
        if snap.is_null() || snap == INVALID_HANDLE {
            continue;
        }
        let mut te = ThreadEntry32 {
            dw_size: std::mem::size_of::<ThreadEntry32>() as u32,
            cnt_usage: 0,
            th32_thread_id: 0,
            th32_owner_process_id: 0,
            tp_base_pri: 0,
            tp_delta_pri: 0,
            dw_flags: 0,
        };
        let mut ok = unsafe { Thread32First(snap, &mut te) } != 0;
        while ok {
            if te.th32_owner_process_id == pid {
                let h = unsafe { OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, te.th32_thread_id) };
                if !h.is_null() {
                    let (mut c, mut e, mut k, mut u) = (0u64, 0u64, 0u64, 0u64);
                    if unsafe { GetThreadTimes(h, &mut c, &mut e, &mut k, &mut u) } != 0 {
                        let k_us = k / 10;
                        let u_us = u / 10;
                        next.insert(te.th32_thread_id, (k_us, u_us));
                        if let Some(&(pk, pu)) = prev.get(&te.th32_thread_id) {
                            let dk = k_us.saturating_sub(pk) as f64;
                            let du = u_us.saturating_sub(pu) as f64;
                            let tot = dk + du;
                            if tot > 5_000.0 {
                                let name = get_desc
                                    .and_then(|f| {
                                        let mut wide: *mut u16 = std::ptr::null_mut();
                                        let hr = unsafe { f(h, &mut wide) };
                                        if hr >= 0 && !wide.is_null() {
                                            let mut len = 0usize;
                                            while unsafe { *wide.add(len) } != 0 && len < 64 {
                                                len += 1;
                                            }
                                            let s = String::from_utf16_lossy(unsafe {
                                                std::slice::from_raw_parts(wide, len)
                                            });
                                            unsafe { LocalFree(wide.cast()) };
                                            (!s.is_empty()).then_some(s)
                                        } else {
                                            None
                                        }
                                    })
                                    .unwrap_or_else(|| format!("tid:{}", te.th32_thread_id));
                                rows.push((
                                    tot * 100.0 / dt_us,
                                    dk * 100.0 / tot.max(1.0),
                                    te.th32_thread_id,
                                    name,
                                ));
                            }
                        }
                    }
                    unsafe { CloseHandle(h) };
                }
            }
            te.dw_size = std::mem::size_of::<ThreadEntry32>() as u32;
            ok = unsafe { Thread32Next(snap, &mut te) } != 0;
        }
        unsafe { CloseHandle(snap) };
        prev = next;
        rows.sort_by(|a, b| b.0.total_cmp(&a.0));
        let total_pct: f64 = rows.iter().map(|r| r.0).sum::<f64>() / n_cpus;
        let top: String = rows
            .iter()
            .take(12)
            .map(|(core_pct, k_pct, tid, name)| format!("{name}#{tid}={core_pct:.1}%(k:{k_pct:.0}%)"))
            .collect::<Vec<_>>()
            .join(", ");
        tracing::info!(
            total_cpu_pct = format_args!("{total_pct:.1}"),
            threads_active = rows.len(),
            veh_hits_5s = d_veh,
            veh_hits_total = cur_veh,
            top_threads = %top,
            "Hybrid37 per-thread CPU profile"
        );
    }
}

#[cfg(not(windows))]
fn cpu_profile_loop() {}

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
        start_profile_reporter_if_requested();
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
    start_profile_reporter_if_requested();
    Ok(())
}

pub fn prepare_image(image: &crate::LoadedImage) -> Result<()> {
    // SAFETY: caller ensures no guest code in this image is currently executing.
    let res = unsafe { prepare(image.base() as *mut u8, image.info().size_of_image) };
    if res.is_ok() && EMULATE.load(Ordering::Acquire) {
        let mut buf = [0u8; 512];
        // SAFETY: writes NUL-terminated ASCII into `buf` bounded by `buf.len()`.
        let n = unsafe { sandy_isa_summary(buf.as_mut_ptr(), buf.len()) };
        if n > 0
            && let Ok(summary) = std::str::from_utf8(&buf[..n])
        {
            tracing::info!(summary, "Sandy Bridge AOT image prepared");
        }
    }
    res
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

#[cfg(all(test, windows))]
mod tests {
    unsafe extern "C" {
        fn sandy_aot_selftest() -> i32;
    }

    #[test]
    fn sandy_bridge_aot_dead_reg_and_dead_flags_live_execution_parity() {
        let code = unsafe { sandy_aot_selftest() };
        assert_eq!(code, 0, "sandy_aot_selftest failed with code {code}");
    }
}

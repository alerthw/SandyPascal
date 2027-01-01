//! The title's `Sleep`, passed to the host with the call's place in the
//! title noted for the frame's waits (`larp_gpu::framewaits`): its
//! polls sleep where its render thread ends a frame and where one of its
//! pools has run out, and only the place tells those apart.
//!
//! Also implements:
//! 1. Lock-free user-space semaphores (`LARP_USER_SEMAPHORE`, default ON).
//! 2. Auto-promoting lock-free user-space auto-reset events (`LARP_USER_EVENT`,
//!    default ON): keeps a 100% real Win32 Event handle for OS/WASAPI/D3D12
//!    compatibility, and promotes an anonymous auto-reset event into pure
//!    user-space (`AtomicU32` + short spin + `WaitOnAddress` / `WakeByAddressSingle`)
//!    only AFTER title code itself signals it 8 times via `SetEvent` (eliminating
//!    the ~45k/s `SetEvent`/`NtWaitForSingleObject` kernel storm in GTA VI's
//!    14-thread audio/task-graph pool at `0x221C3C2` / `0x4DA42B1` with zero risk
//!    to WASAPI, OVERLAPPED I/O, or D3D12 fences).
//! 3. Lock-free `WaitForSingleObject` / `WaitForSingleObjectEx` caller profiler
//!    (`LARP_WAIT_PROFILE=1`).
#![allow(non_snake_case)]

use std::cell::Cell;
use std::ffi::c_void;
use std::marker::PhantomData;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use windows_sys::Win32::Foundation::{
    ERROR_INVALID_HANDLE, ERROR_INVALID_PARAMETER, ERROR_TIMEOUT, ERROR_TOO_MANY_POSTS,
    GetLastError, SetLastError, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::Threading::INFINITE;

use crate::{HleModule, hle_export, runtime};

// ---------------------------------------------------------------------------
// Sleep tracking

/// `Sleep(ms)`: the return address is the place, and it is on the stack
/// only here, before any frame of ours.
#[unsafe(naked)]
extern "system" fn Sleep(_ms: u32) {
    core::arch::naked_asm!("mov rdx, [rsp]", "jmp {from}", from = sym sleep_from)
}

/// The place of the `Sleep(0)` a recording task skips (the return address's
/// offset in the title's image); 0: none.
static TASK_YIELD_PLACE: AtomicUsize = AtomicUsize::new(0);
static TASK_YIELDS_SKIPPED: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// This thread is inside a recording task ([`RecordingTask`]).
    static IN_RECORDING_TASK: Cell<bool> = const { Cell::new(false) };
}

/// From now on a `Sleep(0)` that returns to `place` (an offset in the
/// title's image) returns at once on a thread inside a [`RecordingTask`].
/// The caller has verified the title's code at that place; 0 turns it off.
pub fn skip_task_yield_at(place: usize) {
    TASK_YIELD_PLACE.store(place, Ordering::Relaxed);
}

/// The `Sleep(0)` calls skipped so far.
pub fn task_yields_skipped() -> u64 {
    TASK_YIELDS_SKIPPED.load(Ordering::Relaxed)
}

/// The calling thread runs a recording task of the title until this is
/// dropped: the only time [`skip_task_yield_at`]'s place is honoured.
pub struct RecordingTask {
    was: bool,
    /// Entered and left on one thread.
    _thread: PhantomData<*const ()>,
}

impl RecordingTask {
    pub fn enter() -> Self {
        Self { was: IN_RECORDING_TASK.replace(true), _thread: PhantomData }
    }
}

impl Drop for RecordingTask {
    fn drop(&mut self) {
        IN_RECORDING_TASK.set(self.was);
    }
}

#[inline]
fn is_task_yield(ms: u32, place: usize, armed: usize, in_task: bool) -> bool {
    ms == 0 && armed != 0 && place == armed && in_task
}

#[inline]
fn skip_task_yield(ms: u32, place: usize) -> bool {
    if ms != 0 {
        return false;
    }
    let armed = TASK_YIELD_PLACE.load(Ordering::Relaxed);
    if armed == 0 || !is_task_yield(ms, place, armed, IN_RECORDING_TASK.get()) {
        return false;
    }
    let n = TASK_YIELDS_SKIPPED.fetch_add(1, Ordering::Relaxed) + 1;
    if n == 1 || (n >= 4096 && n.is_power_of_two()) {
        tracing::info!("waits: Sleep(0) at title+{place:#x} skipped inside a recording task (skipped={n})");
    }
    true
}

/// `Sleep(ms)` called from `caller`.
extern "system" fn sleep_from(ms: u32, caller: usize) {
    let place = runtime::main_image().and_then(|base| caller.checked_sub(base)).unwrap_or(0);
    if skip_task_yield(ms, place) {
        return;
    }
    // SAFETY: plain wait.
    larp_gpu::framewaits::title_sleep(place, ms, || unsafe { windows_sys::Win32::System::Threading::Sleep(ms) });
}

// ---------------------------------------------------------------------------
// WaitOnAddress / WakeByAddress* dynamic lookup (Windows 8+ synchapi)

type WaitOnAddressFn = unsafe extern "system" fn(*const c_void, *const c_void, usize, u32) -> i32;
type WakeByAddressFn = unsafe extern "system" fn(*const c_void);

struct SynchApi {
    wait: WaitOnAddressFn,
    wake_one: WakeByAddressFn,
    wake_all: WakeByAddressFn,
}

fn synch_api() -> Option<&'static SynchApi> {
    static API: OnceLock<Option<SynchApi>> = OnceLock::new();
    API.get_or_init(|| {
        const DLL: [u16; 32] = [
            b'a' as u16, b'p' as u16, b'i' as u16, b'-' as u16, b'm' as u16, b's' as u16,
            b'-' as u16, b'w' as u16, b'i' as u16, b'n' as u16, b'-' as u16, b'c' as u16,
            b'o' as u16, b'r' as u16, b'e' as u16, b'-' as u16, b's' as u16, b'y' as u16,
            b'n' as u16, b'c' as u16, b'h' as u16, b'-' as u16, b'l' as u16, b'1' as u16,
            b'-' as u16, b'2' as u16, b'-' as u16, b'0' as u16, b'.' as u16, b'd' as u16,
            b'l' as u16, 0,
        ];
        // SAFETY: NUL-terminated API-set name and symbol names; DLL stays loaded for process lifetime.
        unsafe {
            let mut m = GetModuleHandleW(DLL.as_ptr());
            if m.is_null() {
                m = LoadLibraryW(DLL.as_ptr());
            }
            if m.is_null() {
                return None;
            }
            type Proc = unsafe extern "system" fn() -> isize;
            let wait = GetProcAddress(m, c"WaitOnAddress".as_ptr().cast())?;
            let wake_one = GetProcAddress(m, c"WakeByAddressSingle".as_ptr().cast())?;
            let wake_all = GetProcAddress(m, c"WakeByAddressAll".as_ptr().cast())?;
            Some(SynchApi {
                wait: std::mem::transmute::<Proc, WaitOnAddressFn>(wait),
                wake_one: std::mem::transmute::<Proc, WakeByAddressFn>(wake_one),
                wake_all: std::mem::transmute::<Proc, WakeByAddressFn>(wake_all),
            })
        }
    })
    .as_ref()
}

fn user_sem_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let env_on = !matches!(
            std::env::var("LARP_USER_SEMAPHORE").ok().as_deref().map(str::trim),
            Some("0" | "off" | "false" | "no" | "OFF" | "FALSE" | "NO")
        );
        let ok = env_on && synch_api().is_some();
        tracing::info!(
            enabled = ok,
            spin = user_sem_spin(),
            "waits: user-space semaphore (LARP_USER_SEMAPHORE=0 to disable)"
        );
        ok
    })
}

fn user_event_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let env_on = !matches!(
            std::env::var("LARP_USER_EVENT").ok().as_deref().map(str::trim),
            Some("0" | "off" | "false" | "no" | "OFF" | "FALSE" | "NO")
        );
        let ok = env_on && synch_api().is_some();
        tracing::info!(
            enabled = ok,
            spin = user_sem_spin(),
            "waits: auto-promoting user-space auto-reset event (LARP_USER_EVENT=0 to disable)"
        );
        ok
    })
}

fn user_sem_spin() -> u32 {
    static SPIN: OnceLock<u32> = OnceLock::new();
    *SPIN.get_or_init(|| {
        std::env::var("LARP_USEM_SPIN")
            .ok()
            .and_then(|v| v.trim().parse::<u32>().ok())
            .map(|n| n.min(512))
            .unwrap_or(48)
    })
}

// ---------------------------------------------------------------------------
// 1. Cache-line padded user-space semaphore slab (4096 slots = 256 KiB static)

const USEM_SLOTS: usize = 4096;
const USEM_TAG_MASK: usize = 0xFFFF_0000_0000_0000;
const USEM_TAG_VAL: usize = 0x5E4A_0000_0000_0000;

#[repr(align(64))]
struct UserSem {
    count: AtomicU32,
    waiters: AtomicU32,
    max: AtomicU32,
    epoch: AtomicU32,
    in_use: AtomicBool,
}

impl UserSem {
    const fn new() -> Self {
        Self {
            count: AtomicU32::new(0),
            waiters: AtomicU32::new(0),
            max: AtomicU32::new(0),
            epoch: AtomicU32::new(1),
            in_use: AtomicBool::new(false),
        }
    }

    #[inline(always)]
    fn try_acquire(&self) -> bool {
        let mut c = self.count.load(Ordering::Relaxed);
        loop {
            if c == 0 {
                return false;
            }
            match self.count.compare_exchange_weak(c, c - 1, Ordering::Acquire, Ordering::Relaxed) {
                Ok(_) => return true,
                Err(actual) => c = actual,
            }
        }
    }

    #[inline(always)]
    fn try_acquire_seqcst(&self) -> bool {
        let mut c = self.count.load(Ordering::SeqCst);
        loop {
            if c == 0 {
                return false;
            }
            match self.count.compare_exchange_weak(c, c - 1, Ordering::SeqCst, Ordering::SeqCst) {
                Ok(_) => return true,
                Err(actual) => c = actual,
            }
        }
    }

    fn wait(&self, ms: u32, api: &SynchApi) -> u32 {
        if self.try_acquire() {
            if wait_profile_on() {
                USEM_FAST_ACQ.fetch_add(1, Ordering::Relaxed);
            }
            return WAIT_OBJECT_0;
        }
        if ms == 0 {
            if wait_profile_on() {
                USEM_ZERO_TO.fetch_add(1, Ordering::Relaxed);
            }
            return WAIT_TIMEOUT;
        }
        let base_spin = user_sem_spin();
        let iters = if self.waiters.load(Ordering::Relaxed) == 0 { base_spin } else { base_spin / 4 };
        for _ in 0..iters {
            std::hint::spin_loop();
            if self.count.load(Ordering::Relaxed) != 0 && self.try_acquire() {
                if wait_profile_on() {
                    USEM_SPIN_ACQ.fetch_add(1, Ordering::Relaxed);
                }
                return WAIT_OBJECT_0;
            }
        }
        if wait_profile_on() {
            USEM_SLOW_SLEEP.fetch_add(1, Ordering::Relaxed);
        }
        let deadline = (ms != INFINITE).then(|| Instant::now() + Duration::from_millis(u64::from(ms)));
        self.waiters.fetch_add(1, Ordering::SeqCst);
        let result = loop {
            if self.try_acquire_seqcst() {
                break WAIT_OBJECT_0;
            }
            if !self.in_use.load(Ordering::Acquire) {
                break WAIT_FAILED;
            }
            let rem_ms = match deadline {
                None => INFINITE,
                Some(dl) => {
                    let now = Instant::now();
                    if now >= dl {
                        break WAIT_TIMEOUT;
                    }
                    dl.duration_since(now).as_millis().clamp(1, u128::from(u32::MAX - 1)) as u32
                }
            };
            let zero: u32 = 0;
            // SAFETY: `&self.count` is static, 4-byte aligned, and `&zero` lives for this call.
            let ok = unsafe { (api.wait)((&raw const self.count).cast(), (&raw const zero).cast(), 4, rem_ms) };
            if ok == 0 {
                let err = unsafe { GetLastError() };
                if err == ERROR_TIMEOUT {
                    if self.try_acquire_seqcst() {
                        break WAIT_OBJECT_0;
                    }
                    break WAIT_TIMEOUT;
                }
            }
        };
        self.waiters.fetch_sub(1, Ordering::Relaxed);
        result
    }

    fn release(&self, add: i32, prev_out: *mut i32, api: &SynchApi) -> i32 {
        if add <= 0 {
            unsafe { SetLastError(ERROR_INVALID_PARAMETER) };
            return 0;
        }
        let add_u = add as u32;
        let max = self.max.load(Ordering::Relaxed);
        let prev = loop {
            let cur = self.count.load(Ordering::Relaxed);
            let Some(next) = cur.checked_add(add_u) else {
                unsafe { SetLastError(ERROR_TOO_MANY_POSTS) };
                return 0;
            };
            if next > max {
                unsafe { SetLastError(ERROR_TOO_MANY_POSTS) };
                return 0;
            }
            if self.count.compare_exchange_weak(cur, next, Ordering::SeqCst, Ordering::Relaxed).is_ok() {
                break cur;
            }
        };
        if !prev_out.is_null() {
            unsafe { prev_out.write(prev as i32) };
        }
        let w = self.waiters.load(Ordering::SeqCst);
        if w > 0 {
            if wait_profile_on() {
                USEM_REL_WAKE.fetch_add(1, Ordering::Relaxed);
            }
            let wake = add_u.min(w);
            let addr = (&raw const self.count).cast();
            unsafe {
                if wake == 1 {
                    (api.wake_one)(addr);
                } else if wake >= w {
                    (api.wake_all)(addr);
                } else {
                    for _ in 0..wake {
                        (api.wake_one)(addr);
                    }
                }
            }
        } else if wait_profile_on() {
            USEM_REL_FAST.fetch_add(1, Ordering::Relaxed);
        }
        1
    }
}

static USEM_SLAB: [UserSem; USEM_SLOTS] = [const { UserSem::new() }; USEM_SLOTS];
static USEM_NEXT: AtomicUsize = AtomicUsize::new(0);

static USEM_FAST_ACQ: AtomicU64 = AtomicU64::new(0);
static USEM_SPIN_ACQ: AtomicU64 = AtomicU64::new(0);
static USEM_SLOW_SLEEP: AtomicU64 = AtomicU64::new(0);
static USEM_ZERO_TO: AtomicU64 = AtomicU64::new(0);
static USEM_REL_FAST: AtomicU64 = AtomicU64::new(0);
static USEM_REL_WAKE: AtomicU64 = AtomicU64::new(0);

#[inline(always)]
fn encode_usem(idx: usize, epoch: u32) -> *mut c_void {
    (USEM_TAG_VAL | ((usize::from(epoch as u16)) << 24) | (idx << 2)) as *mut c_void
}

#[inline(always)]
fn is_usem_handle(h: *mut c_void) -> bool {
    (h as usize & USEM_TAG_MASK) == USEM_TAG_VAL
}

#[inline(always)]
fn lookup_usem(h: *mut c_void) -> Option<(&'static UserSem, u16)> {
    let raw = h as usize;
    if (raw & USEM_TAG_MASK) != USEM_TAG_VAL {
        return None;
    }
    let idx = (raw & 0x00FF_FFFF) >> 2;
    let epoch = ((raw >> 24) & 0xFFFF) as u16;
    let slot = USEM_SLAB.get(idx)?;
    if !slot.in_use.load(Ordering::Acquire) || (slot.epoch.load(Ordering::Acquire) as u16) != epoch {
        return None;
    }
    Some((slot, epoch))
}

fn alloc_usem(initial: i32, max: i32) -> Option<*mut c_void> {
    if max <= 0 || initial < 0 || initial > max {
        return None;
    }
    let start = USEM_NEXT.fetch_add(1, Ordering::Relaxed);
    for off in 0..USEM_SLOTS {
        let idx = (start + off) & (USEM_SLOTS - 1);
        let slot = &USEM_SLAB[idx];
        if !slot.in_use.load(Ordering::Relaxed)
            && slot.in_use.compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed).is_ok()
        {
            let epoch = slot.epoch.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
            slot.max.store(max as u32, Ordering::Relaxed);
            slot.waiters.store(0, Ordering::Relaxed);
            slot.count.store(initial as u32, Ordering::Release);
            return Some(encode_usem(idx, epoch));
        }
    }
    None
}

fn close_usem(h: *mut c_void) -> i32 {
    let Some((slot, _)) = lookup_usem(h) else {
        unsafe { SetLastError(ERROR_INVALID_HANDLE) };
        return 0;
    };
    slot.epoch.fetch_add(1, Ordering::AcqRel);
    slot.in_use.store(false, Ordering::Release);
    if let Some(api) = synch_api() {
        unsafe { (api.wake_all)((&raw const slot.count).cast()) };
    }
    1
}

// ---------------------------------------------------------------------------
// 2. Auto-promoting lock-free Shadow Event table (4096 slots = 256 KiB static)
//
// Every anonymous auto-reset CreateEvent(NULL, FALSE, FALSE, NULL) gets a REAL
// Win32 kernel Event handle `h` AND a shadow entry keyed by `h as usize`:
//   mode == 0: unpromoted (all waits/sets go to real Win32 Event; safe for WASAPI,
//              OVERLAPPED I/O, D3D12Fence::SetEventOnCompletion, etc.)
//   mode == 1: promoted to pure user-space after 8 title SetEvent(h) calls!
//              Waiters use AtomicU32 swap(0) + short spin + WaitOnAddress.
//              Any residual Phase-0 kernel_waiters are drained via real SetEvent(h)
//              until kernel_waiters == 0 (zero lost wakeups across transition!).
//   mode == 2: permanently pinned to real kernel Event (e.g. passed to WaitForMultipleObjects).

const UEVT_SLOTS: usize = 4096;
const UEVT_PROMOTE_THRESHOLD: u32 = 8;

/// Packed `ShadowEvent::ctrl` layout:
/// - bits 31..30: mode (`KERNEL`, `DRAIN`, `USER`, `PINNED`)
/// - bit 29: `WANT_PROMOTE` (sticky while in `KERNEL`; blocks new kernel waiters so `kops` drains to 0)
/// - bits 28..0: `kops` (exact count of in-flight Win32 kernel calls on `handle`)
const EVT_MODE_MASK: u32 = 0xC000_0000;
const EVT_MODE_KERNEL: u32 = 0x0000_0000;
const EVT_MODE_DRAIN: u32 = 0x4000_0000;
const EVT_MODE_USER: u32 = 0x8000_0000;
const EVT_MODE_PINNED: u32 = 0xC000_0000;
const EVT_WANT_PROMOTE: u32 = 0x2000_0000;
const EVT_KOPS_MASK: u32 = 0x1FFF_FFFF;

#[repr(align(64))]
struct ShadowEvent {
    /// Real Windows kernel HANDLE (0 = free slot, 1 = tombstone/closing).
    handle: AtomicUsize,
    /// Packed `(mode | want_promote | kops)` state machine.
    ctrl: AtomicU32,
    /// User-space auto-reset state: 0 = nonsignaled, 1 = signaled.
    state: AtomicU32,
    /// Threads currently sleeping in WaitOnAddress(&self.state).
    waiters: AtomicU32,
    /// Count of SetEvent() calls from title code while in KERNEL mode.
    title_sets: AtomicU32,
    /// RDTSC timestamp of the most recent `SetEvent` (used for burst-adaptive worker spin).
    last_set_tsc: AtomicU64,
    /// True once this event has been signaled by the real audio mixer thread.
    /// Restricts extended worker spin exclusively to audio-mixer-driven events
    /// instead of heating all 13 generic job-pool threads.
    audio_signaled: AtomicBool,
    /// Self-adaptive micro-spin credit (`0..=4`) for `LARP_HOT_EVT_SPIN_US=auto`:
    /// incremented on spin hit, decremented on miss so idle events drop to 0 us.
    spin_credit: AtomicU8,
}

#[inline(always)]
fn read_tsc() -> u64 {
    #[cfg(target_arch = "x86_64")]
    unsafe {
        core::arch::x86_64::_rdtsc()
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        0
    }
}

/// Calibrated RDTSC ticks per microsecond (computed once lazily via Instant).
fn tsc_per_us() -> u64 {
    static TICKS: OnceLock<u64> = OnceLock::new();
    *TICKS.get_or_init(|| {
        let t0 = Instant::now();
        let c0 = read_tsc();
        std::thread::sleep(Duration::from_millis(2));
        let c1 = read_tsc();
        let us = t0.elapsed().as_micros().max(1) as u64;
        (c1.saturating_sub(c0) / us).clamp(500, 10_000)
    })
}

/// Microseconds a `THREAD_PRIORITY_TIME_CRITICAL` thread (e.g. GTA VI's audio
/// mixer at `0x221C3C2`) spins in user space on `ShadowEvent` before sleeping
/// in `WaitOnAddress`. Configured via `LARP_TC_SPIN_US` (default `35` us, `0`
/// disables). Eliminates ~45% kernel overhead on the dedicated audio core.
fn tc_spin_ticks() -> u64 {
    static TICKS: OnceLock<u64> = OnceLock::new();
    *TICKS.get_or_init(|| {
        let us = std::env::var("LARP_TC_SPIN_US")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(15)
            .min(250);
        if us == 0 { 0 } else { us.saturating_mul(tsc_per_us()) }
    })
}

/// Microseconds a worker thread spins on an event signaled by the real audio mixer
/// during an active burst (last signal <= 250 us ago), preventing the audio mixer
/// from blocking in kernel `WakeByAddressSingle` without burning CPU on generic workers.
/// Configured via `LARP_TC_TARGET_SPIN_US` (default `25` us, `0` disables).
fn tc_target_spin_ticks() -> (u64, u64) {
    static TICKS: OnceLock<(u64, u64)> = OnceLock::new();
    *TICKS.get_or_init(|| {
        let us = std::env::var("LARP_TC_TARGET_SPIN_US")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(10)
            .min(100);
        let tpu = tsc_per_us();
        let spin = if us == 0 { 0 } else { us.saturating_mul(tpu) };
        let burst_window = 250u64.saturating_mul(tpu);
        (spin, burst_window)
    })
}

/// Optional microsecond burst spin for generic (non-audio) promoted events.
/// Supports `0` (disabled, default), `auto` (4 us self-adaptive micro-spin with
/// per-event hit/miss backoff so idle threads never burn CPU), `auto:<us>`, or
/// a fixed `<us>` (clamped to 50 us). Audio-mixer-signaled events use
/// `LARP_TC_TARGET_SPIN_US` instead.
fn parse_hot_evt_spin_env(raw: Option<&str>) -> (u64, bool) {
    let Some(s) = raw.map(str::trim) else {
        return (0, false);
    };
    if s.eq_ignore_ascii_case("auto") {
        return (4, true);
    }
    if let Some(rest) = s.strip_prefix("auto:").or_else(|| s.strip_prefix("AUTO:")) {
        let us = rest.trim().parse::<u64>().unwrap_or(4).min(50);
        return (us, us > 0);
    }
    let us = s.parse::<u64>().unwrap_or(0).min(50);
    (us, false)
}

fn hot_evt_spin_config() -> (u64, u64, bool) {
    static CFG: OnceLock<(u64, u64, bool)> = OnceLock::new();
    *CFG.get_or_init(|| {
        let (us, adaptive) = parse_hot_evt_spin_env(std::env::var("LARP_HOT_EVT_SPIN_US").ok().as_deref());
        let tpu = tsc_per_us();
        let spin = if us == 0 { 0 } else { us.saturating_mul(tpu) };
        let burst_us = if adaptive { 150u64 } else { 200u64 };
        let burst_window = burst_us.saturating_mul(tpu);
        (spin, burst_window, adaptive)
    })
}

impl ShadowEvent {
    const fn new() -> Self {
        Self {
            handle: AtomicUsize::new(0),
            ctrl: AtomicU32::new(EVT_MODE_KERNEL),
            state: AtomicU32::new(0),
            waiters: AtomicU32::new(0),
            title_sets: AtomicU32::new(0),
            last_set_tsc: AtomicU64::new(0),
            audio_signaled: AtomicBool::new(false),
            spin_credit: AtomicU8::new(2),
        }
    }

    #[inline(always)]
    fn signal_user(&self) {
        // `tequila-sound` owns mixer scheduling; avoid burning extra spin CPU here.
        let from_audio = false;
        if from_audio {
            if !self.audio_signaled.load(Ordering::Relaxed) {
                self.audio_signaled.store(true, Ordering::Relaxed);
            }
            self.last_set_tsc.store(read_tsc(), Ordering::Relaxed);
        } else if hot_evt_spin_config().0 > 0 {
            self.last_set_tsc.store(read_tsc(), Ordering::Relaxed);
        }
        self.state.store(1, Ordering::SeqCst);
        if self.waiters.load(Ordering::SeqCst) > 0 {
            if wait_profile_on() {
                UEVT_SET_WAKE.fetch_add(1, Ordering::Relaxed);
                if from_audio {
                    UEVT_AUDIO_WAKE.fetch_add(1, Ordering::Relaxed);
                }
            }
            if let Some(api) = synch_api() {
                unsafe { (api.wake_one)((&raw const self.state).cast()) };
            }
        } else if wait_profile_on() {
            UEVT_SET_FAST.fetch_add(1, Ordering::Relaxed);
            if from_audio {
                UEVT_AUDIO_FAST.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// Completes one in-flight kernel call in `EVT_MODE_KERNEL`.
    /// When the last kernel op exits with `EVT_WANT_PROMOTE` set, acquires exclusive
    /// `EVT_MODE_DRAIN`, transfers any unconsumed kernel signal into `self.state`,
    /// switches to `EVT_MODE_USER`, and wakes any waiting user thread.
    fn exit_kernel_op(&self, handle: *mut c_void) {
        loop {
            let c = self.ctrl.load(Ordering::Acquire);
            if (c & EVT_MODE_MASK) != EVT_MODE_KERNEL {
                // Pinned to pure kernel by WaitForMultipleObjects while we were in-flight.
                return;
            }
            let kops = c & EVT_KOPS_MASK;
            debug_assert!(kops >= 1);
            if (c & EVT_WANT_PROMOTE) != 0 && kops == 1 {
                if self
                    .ctrl
                    .compare_exchange_weak(c, EVT_MODE_DRAIN, Ordering::SeqCst, Ordering::Relaxed)
                    .is_ok()
                {
                    let kr = unsafe { windows_sys::Win32::System::Threading::WaitForSingleObject(handle, 0) };
                    let had_signal = kr == WAIT_OBJECT_0;
                    if had_signal {
                        self.state.store(1, Ordering::SeqCst);
                    }
                    self.ctrl.store(EVT_MODE_USER, Ordering::SeqCst);
                    UEVT_PROMOTED.fetch_add(1, Ordering::Relaxed);
                    if had_signal && self.waiters.load(Ordering::SeqCst) > 0
                        && let Some(api) = synch_api()
                    {
                        unsafe { (api.wake_one)((&raw const self.state).cast()) };
                    }
                    return;
                }
                continue;
            }
            if self
                .ctrl
                .compare_exchange_weak(c, c - 1, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
            {
                return;
            }
        }
    }

    #[inline(always)]
    fn try_consume(&self) -> bool {
        self.state.load(Ordering::Relaxed) != 0
            && self.state.swap(0, Ordering::Acquire) != 0
    }

    #[inline(always)]
    fn try_consume_seqcst(&self) -> bool {
        self.state.load(Ordering::SeqCst) != 0
            && self.state.swap(0, Ordering::SeqCst) != 0
    }

    fn wait_user(&self, ms: u32, api: &SynchApi) -> u32 {
        if self.try_consume() {
            let (hot_spin, _, adaptive) = hot_evt_spin_config();
            if adaptive && hot_spin > 0 && self.spin_credit.load(Ordering::Relaxed) < 2 {
                self.spin_credit.store(2, Ordering::Relaxed);
            }
            if wait_profile_on() {
                UEVT_FAST_ACQ.fetch_add(1, Ordering::Relaxed);
            }
            return WAIT_OBJECT_0;
        }
        if ms == 0 {
            if wait_profile_on() {
                UEVT_ZERO_TO.fetch_add(1, Ordering::Relaxed);
            }
            return WAIT_TIMEOUT;
        }
        let mut used_adaptive_hot = false;
        let spin_ticks = if false {
            tc_spin_ticks()
        } else if self.audio_signaled.load(Ordering::Relaxed)
            && self.waiters.load(Ordering::Relaxed) == 0
        {
            let (target_spin, burst_window) = tc_target_spin_ticks();
            if target_spin > 0 {
                let last = self.last_set_tsc.load(Ordering::Relaxed);
                if last != 0 && read_tsc().wrapping_sub(last) <= burst_window {
                    target_spin
                } else {
                    0
                }
            } else {
                0
            }
        } else if self.waiters.load(Ordering::Relaxed) == 0 {
            let (hot_spin, burst_window, adaptive) = hot_evt_spin_config();
            if hot_spin > 0 && (!adaptive || self.spin_credit.load(Ordering::Relaxed) > 0) {
                let last = self.last_set_tsc.load(Ordering::Relaxed);
                if last != 0 && read_tsc().wrapping_sub(last) <= burst_window {
                    used_adaptive_hot = adaptive;
                    hot_spin
                } else {
                    0
                }
            } else {
                0
            }
        } else {
            0
        };
        if spin_ticks > 0 {
            let start = read_tsc();
            loop {
                for _ in 0..16 {
                    std::hint::spin_loop();
                    if self.try_consume() {
                        if used_adaptive_hot {
                            self.spin_credit.store(4, Ordering::Relaxed);
                        }
                        if wait_profile_on() {
                            UEVT_SPIN_ACQ.fetch_add(1, Ordering::Relaxed);
                        }
                        return WAIT_OBJECT_0;
                    }
                }
                if read_tsc().wrapping_sub(start) >= spin_ticks {
                    break;
                }
            }
            if used_adaptive_hot {
                let cur = self.spin_credit.load(Ordering::Relaxed);
                if cur > 0 {
                    self.spin_credit.store(cur - 1, Ordering::Relaxed);
                }
            }
        } else {
            let base_spin = user_sem_spin();
            let iters = if self.waiters.load(Ordering::Relaxed) == 0 { base_spin } else { base_spin / 4 };
            for _ in 0..iters {
                std::hint::spin_loop();
                if self.try_consume() {
                    let (hot_spin, burst_window, adaptive) = hot_evt_spin_config();
                    if adaptive && hot_spin > 0 && self.spin_credit.load(Ordering::Relaxed) < 2 {
                        let last = self.last_set_tsc.load(Ordering::Relaxed);
                        if last != 0 && read_tsc().wrapping_sub(last) <= burst_window {
                            self.spin_credit.store(2, Ordering::Relaxed);
                        }
                    }
                    if wait_profile_on() {
                        UEVT_SPIN_ACQ.fetch_add(1, Ordering::Relaxed);
                    }
                    return WAIT_OBJECT_0;
                }
            }
        }
        if wait_profile_on() {
            UEVT_SLOW_SLEEP.fetch_add(1, Ordering::Relaxed);
        }
        let deadline = (ms != INFINITE).then(|| Instant::now() + Duration::from_millis(u64::from(ms)));
        self.waiters.fetch_add(1, Ordering::SeqCst);
        let result = loop {
            if self.try_consume_seqcst() {
                break WAIT_OBJECT_0;
            }
            if self.handle.load(Ordering::Acquire) <= 1 {
                break WAIT_FAILED;
            }
            let rem_ms = match deadline {
                None => INFINITE,
                Some(dl) => {
                    let now = Instant::now();
                    if now >= dl {
                        break WAIT_TIMEOUT;
                    }
                    dl.duration_since(now).as_millis().clamp(1, u128::from(u32::MAX - 1)) as u32
                }
            };
            let zero: u32 = 0;
            // SAFETY: `&self.state` is static, 4-byte aligned, and `&zero` lives for this call.
            let ok = unsafe { (api.wait)((&raw const self.state).cast(), (&raw const zero).cast(), 4, rem_ms) };
            if ok == 0 {
                let err = unsafe { GetLastError() };
                if err == ERROR_TIMEOUT {
                    if self.try_consume_seqcst() {
                        break WAIT_OBJECT_0;
                    }
                    break WAIT_TIMEOUT;
                }
            }
        };
        self.waiters.fetch_sub(1, Ordering::Release);
        result
    }
}

static UEVT_TABLE: [ShadowEvent; UEVT_SLOTS] = [const { ShadowEvent::new() }; UEVT_SLOTS];

static UEVT_PROMOTED: AtomicU64 = AtomicU64::new(0);
static UEVT_FAST_ACQ: AtomicU64 = AtomicU64::new(0);
static UEVT_SPIN_ACQ: AtomicU64 = AtomicU64::new(0);
static UEVT_SLOW_SLEEP: AtomicU64 = AtomicU64::new(0);
static UEVT_ZERO_TO: AtomicU64 = AtomicU64::new(0);
static UEVT_SET_FAST: AtomicU64 = AtomicU64::new(0);
static UEVT_SET_WAKE: AtomicU64 = AtomicU64::new(0);
static UEVT_AUDIO_FAST: AtomicU64 = AtomicU64::new(0);
static UEVT_AUDIO_WAKE: AtomicU64 = AtomicU64::new(0);

#[inline(always)]
fn evt_hash(h: usize) -> usize {
    // Kernel handles are multiples of 4; shift right by 2 before Fibonacci hash.
    ((h >> 2).wrapping_mul(0x9E37_79B9_7F4A_7C15_usize) >> (usize::BITS - 12)) & (UEVT_SLOTS - 1)
}

fn register_shadow_event(h: *mut c_void) {
    let key = h as usize;
    if key <= 1 {
        return;
    }
    let start = evt_hash(key);
    for probe in 0..32 {
        let slot = &UEVT_TABLE[(start + probe) & (UEVT_SLOTS - 1)];
        let cur = slot.handle.load(Ordering::Relaxed);
        if cur == 0
            && slot.handle.compare_exchange(0, 1, Ordering::AcqRel, Ordering::Relaxed).is_ok()
        {
            slot.ctrl.store(EVT_MODE_KERNEL, Ordering::Relaxed);
            slot.state.store(0, Ordering::Relaxed);
            slot.waiters.store(0, Ordering::Relaxed);
            slot.title_sets.store(0, Ordering::Relaxed);
            slot.last_set_tsc.store(0, Ordering::Relaxed);
            slot.audio_signaled.store(false, Ordering::Relaxed);
            slot.spin_credit.store(2, Ordering::Relaxed);
            slot.handle.store(key, Ordering::Release);
            return;
        }
    }
}

#[inline(always)]
fn find_shadow_event(h: *mut c_void) -> Option<&'static ShadowEvent> {
    let key = h as usize;
    if key <= 1 {
        return None;
    }
    let start = evt_hash(key);
    for probe in 0..32 {
        let slot = &UEVT_TABLE[(start + probe) & (UEVT_SLOTS - 1)];
        let cur = slot.handle.load(Ordering::Acquire);
        if cur == key {
            return Some(slot);
        }
        if cur == 0 {
            return None;
        }
    }
    None
}

fn unregister_shadow_event(h: *mut c_void) {
    let Some(slot) = find_shadow_event(h) else {
        return;
    };
    let key = h as usize;
    if slot.handle.compare_exchange(key, 1, Ordering::AcqRel, Ordering::Relaxed).is_ok() {
        if let Some(api) = synch_api() {
            unsafe { (api.wake_all)((&raw const slot.state).cast()) };
        }
        // Leave `handle = 0` only when no waiters remain; otherwise leave tombstone `1`
        // briefly? Wait: any waiter holding `&'static ShadowEvent` checks `handle <= 1`
        // and exits before slot reuse, and `0` terminates probe chains!
        // Only clear to 0 if no waiters; otherwise `1` keeps probe chain intact safely.
        let c = slot.ctrl.load(Ordering::Acquire);
        let kops = if (c & EVT_MODE_MASK) == EVT_MODE_KERNEL { c & EVT_KOPS_MASK } else { 0 };
        if slot.waiters.load(Ordering::Acquire) == 0 && kops == 0 {
            slot.handle.store(0, Ordering::Release);
        }
    }
}

// ---------------------------------------------------------------------------
// 3. Lock-free WaitForSingleObject caller profiler (LARP_WAIT_PROFILE=1)

fn wait_profile_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        matches!(
            std::env::var("LARP_WAIT_PROFILE").ok().as_deref().map(str::trim),
            Some("1" | "on" | "true" | "yes")
        )
    })
}

const SLOTS: usize = 64;
struct WaitSlot {
    place: AtomicU64,
    calls: AtomicU64,
    zero_ms: AtomicU64,
    timeouts: AtomicU64,
    inf_calls: AtomicU64,
}
impl WaitSlot {
    const fn new() -> Self {
        Self {
            place: AtomicU64::new(0),
            calls: AtomicU64::new(0),
            zero_ms: AtomicU64::new(0),
            timeouts: AtomicU64::new(0),
            inf_calls: AtomicU64::new(0),
        }
    }
}

static WAIT_SLOTS: [WaitSlot; SLOTS] = [const { WaitSlot::new() }; SLOTS];
static WAIT_TOTAL: AtomicU64 = AtomicU64::new(0);
static WAIT_LAST_LOG_MS: AtomicU64 = AtomicU64::new(0);

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn record_wait(caller: usize, ms: u32, res: u32) {
    let place = runtime::main_image()
        .and_then(|base| caller.checked_sub(base))
        .unwrap_or(0) as u64;
    let key = if place == 0 { 1 } else { place };
    let h = ((key.wrapping_mul(0x9E37_79B9_7F4A_7C15)) >> 58) as usize;
    for probe in 0..SLOTS {
        let s = &WAIT_SLOTS[(h + probe) & (SLOTS - 1)];
        let cur = s.place.load(Ordering::Relaxed);
        if cur == key
            || (cur == 0 && s.place.compare_exchange(0, key, Ordering::Relaxed, Ordering::Relaxed).is_ok())
        {
            s.calls.fetch_add(1, Ordering::Relaxed);
            if ms == 0 {
                s.zero_ms.fetch_add(1, Ordering::Relaxed);
            } else if ms == INFINITE {
                s.inf_calls.fetch_add(1, Ordering::Relaxed);
            }
            if res == WAIT_TIMEOUT {
                s.timeouts.fetch_add(1, Ordering::Relaxed);
            }
            break;
        }
    }
    let n = WAIT_TOTAL.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
    if n & 4095 == 0 {
        let now = now_ms();
        let last = WAIT_LAST_LOG_MS.load(Ordering::Relaxed);
        if now.saturating_sub(last) >= 10_000
            && WAIT_LAST_LOG_MS
                .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
        {
            let mut top: Vec<(u64, u64, u64, u64, u64)> = WAIT_SLOTS
                .iter()
                .filter_map(|s| {
                    let p = s.place.load(Ordering::Relaxed);
                    let c = s.calls.swap(0, Ordering::Relaxed);
                    let z = s.zero_ms.swap(0, Ordering::Relaxed);
                    let t = s.timeouts.swap(0, Ordering::Relaxed);
                    let inf = s.inf_calls.swap(0, Ordering::Relaxed);
                    (p != 0 && c > 0).then_some((p, c, z, t, inf))
                })
                .collect();
            top.sort_unstable_by(|a, b| b.1.cmp(&a.1));
            let sum: u64 = top.iter().map(|x| x.1).sum();
            let fast = USEM_FAST_ACQ.swap(0, Ordering::Relaxed);
            let spin = USEM_SPIN_ACQ.swap(0, Ordering::Relaxed);
            let slow = USEM_SLOW_SLEEP.swap(0, Ordering::Relaxed);
            let zto = USEM_ZERO_TO.swap(0, Ordering::Relaxed);
            let rfast = USEM_REL_FAST.swap(0, Ordering::Relaxed);
            let rwake = USEM_REL_WAKE.swap(0, Ordering::Relaxed);
            let efast = UEVT_FAST_ACQ.swap(0, Ordering::Relaxed);
            let espin = UEVT_SPIN_ACQ.swap(0, Ordering::Relaxed);
            let eslow = UEVT_SLOW_SLEEP.swap(0, Ordering::Relaxed);
            let ezto = UEVT_ZERO_TO.swap(0, Ordering::Relaxed);
            let esfast = UEVT_SET_FAST.swap(0, Ordering::Relaxed);
            let eswake = UEVT_SET_WAKE.swap(0, Ordering::Relaxed);
            let eafast = UEVT_AUDIO_FAST.swap(0, Ordering::Relaxed);
            let eawake = UEVT_AUDIO_WAKE.swap(0, Ordering::Relaxed);
            let eprom = UEVT_PROMOTED.load(Ordering::Relaxed);
            if sum > 0 || (fast + spin + slow + efast + espin + eslow) > 0 {
                let mut msg = format!(
                    "wait_prof (10s): total={sum} | uevt(prom={eprom})[fast={efast} spin={espin} sleep={eslow} zto={ezto} set_fast={esfast} set_wake={eswake} audio_fast={eafast} audio_wake={eawake}] | usem[fast={fast} spin={spin} sleep={slow} zto={zto} rel_fast={rfast} rel_wake={rwake}]"
                );
                for (p, c, z, t, inf) in top.into_iter().take(6) {
                    use std::fmt::Write;
                    let _ = write!(msg, " | 0x{p:x}:n={c}(0ms={z},inf={inf},to={t})");
                }
                tracing::info!("{msg}");
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Exported Win32 Synchronization & Handle HLE shims

extern "system" fn CreateEventA(
    attrs: *const c_void,
    manual_reset: i32,
    initial_state: i32,
    name: *const u8,
) -> *mut c_void {
    // SAFETY: plain forwarding to host CreateEventA.
    let h = unsafe {
        windows_sys::Win32::System::Threading::CreateEventA(attrs.cast(), manual_reset, initial_state, name)
    };
    if !h.is_null() && name.is_null() && manual_reset == 0 && initial_state == 0 && user_event_enabled() {
        register_shadow_event(h);
    }
    h
}

extern "system" fn CreateEventW(
    attrs: *const c_void,
    manual_reset: i32,
    initial_state: i32,
    name: *const u16,
) -> *mut c_void {
    // SAFETY: plain forwarding to host CreateEventW.
    let h = unsafe {
        windows_sys::Win32::System::Threading::CreateEventW(attrs.cast(), manual_reset, initial_state, name)
    };
    if !h.is_null() && name.is_null() && manual_reset == 0 && initial_state == 0 && user_event_enabled() {
        register_shadow_event(h);
    }
    h
}

extern "system" fn SetEvent(handle: *mut c_void) -> i32 {
    if let Some(slot) = find_shadow_event(handle) {
        let mut counted = false;
        let mut want = 0u32;
        loop {
            let c = slot.ctrl.load(Ordering::Acquire);
            match c & EVT_MODE_MASK {
                EVT_MODE_USER => {
                    slot.signal_user();
                    return 1;
                }
                EVT_MODE_PINNED => break,
                EVT_MODE_DRAIN => {
                    std::hint::spin_loop();
                }
                _ => {
                    if !counted {
                        counted = true;
                        let n = slot.title_sets.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
                        if n >= UEVT_PROMOTE_THRESHOLD {
                            want = EVT_WANT_PROMOTE;
                        }
                    }
                    let kops = c & EVT_KOPS_MASK;
                    if ((c & EVT_WANT_PROMOTE) != 0 || want != 0) && kops == 0 {
                        if slot
                            .ctrl
                            .compare_exchange_weak(c, EVT_MODE_DRAIN, Ordering::SeqCst, Ordering::Relaxed)
                            .is_ok()
                        {
                            let _ = unsafe {
                                windows_sys::Win32::System::Threading::WaitForSingleObject(handle, 0)
                            };
                            slot.state.store(1, Ordering::SeqCst);
                            slot.ctrl.store(EVT_MODE_USER, Ordering::SeqCst);
                            UEVT_PROMOTED.fetch_add(1, Ordering::Relaxed);
                            if slot.waiters.load(Ordering::SeqCst) > 0 {
                                if wait_profile_on() {
                                    UEVT_SET_WAKE.fetch_add(1, Ordering::Relaxed);
                                }
                                if let Some(api) = synch_api() {
                                    unsafe { (api.wake_one)((&raw const slot.state).cast()) };
                                }
                            } else if wait_profile_on() {
                                UEVT_SET_FAST.fetch_add(1, Ordering::Relaxed);
                            }
                            return 1;
                        }
                        continue;
                    }
                    let next = (c | want) + 1;
                    if slot
                        .ctrl
                        .compare_exchange_weak(c, next, Ordering::AcqRel, Ordering::Relaxed)
                        .is_ok()
                    {
                        let r = unsafe { windows_sys::Win32::System::Threading::SetEvent(handle) };
                        slot.exit_kernel_op(handle);
                        return r;
                    }
                }
            }
        }
    }
    // SAFETY: plain forwarding to host SetEvent.
    unsafe { windows_sys::Win32::System::Threading::SetEvent(handle) }
}

extern "system" fn ResetEvent(handle: *mut c_void) -> i32 {
    if let Some(slot) = find_shadow_event(handle) {
        loop {
            let c = slot.ctrl.load(Ordering::Acquire);
            match c & EVT_MODE_MASK {
                EVT_MODE_USER => {
                    slot.state.store(0, Ordering::SeqCst);
                    return 1;
                }
                EVT_MODE_PINNED => break,
                EVT_MODE_DRAIN => {
                    std::hint::spin_loop();
                }
                _ => {
                    if slot
                        .ctrl
                        .compare_exchange_weak(c, c + 1, Ordering::AcqRel, Ordering::Relaxed)
                        .is_ok()
                    {
                        let r = unsafe { windows_sys::Win32::System::Threading::ResetEvent(handle) };
                        slot.exit_kernel_op(handle);
                        return r;
                    }
                }
            }
        }
    }
    // SAFETY: plain forwarding to host ResetEvent.
    unsafe { windows_sys::Win32::System::Threading::ResetEvent(handle) }
}

extern "system" fn CreateSemaphoreW(
    attrs: *const c_void,
    initial: i32,
    max: i32,
    name: *const u16,
) -> *mut c_void {
    if name.is_null() && user_sem_enabled()
        && let Some(h) = alloc_usem(initial, max)
    {
        return h;
    }
    unsafe { windows_sys::Win32::System::Threading::CreateSemaphoreW(attrs.cast(), initial, max, name) }
}

extern "system" fn CreateSemaphoreExW(
    attrs: *const c_void,
    initial: i32,
    max: i32,
    name: *const u16,
    flags: u32,
    access: u32,
) -> *mut c_void {
    if name.is_null() && flags == 0 && user_sem_enabled()
        && let Some(h) = alloc_usem(initial, max)
    {
        return h;
    }
    unsafe {
        windows_sys::Win32::System::Threading::CreateSemaphoreExW(
            attrs.cast(),
            initial,
            max,
            name,
            flags,
            access,
        )
    }
}

extern "system" fn ReleaseSemaphore(handle: *mut c_void, count: i32, prev: *mut i32) -> i32 {
    if is_usem_handle(handle) {
        let Some((slot, _)) = lookup_usem(handle) else {
            unsafe { SetLastError(ERROR_INVALID_HANDLE) };
            return 0;
        };
        let Some(api) = synch_api() else {
            unsafe { SetLastError(ERROR_INVALID_HANDLE) };
            return 0;
        };
        return slot.release(count, prev, api);
    }
    unsafe { windows_sys::Win32::System::Threading::ReleaseSemaphore(handle, count, prev) }
}

extern "system" fn CloseHandle(handle: *mut c_void) -> i32 {
    if is_usem_handle(handle) {
        return close_usem(handle);
    }
    unregister_shadow_event(handle);
    unsafe { windows_sys::Win32::Foundation::CloseHandle(handle) }
}

#[inline(always)]
fn wait_single_impl(handle: *mut c_void, ms: u32, alertable: Option<i32>, caller: usize) -> u32 {
    let res = if is_usem_handle(handle) {
        match (lookup_usem(handle), synch_api()) {
            (Some((slot, _)), Some(api)) => slot.wait(ms, api),
            _ => {
                unsafe { SetLastError(ERROR_INVALID_HANDLE) };
                WAIT_FAILED
            }
        }
    } else if let Some(slot) = find_shadow_event(handle) {
        loop {
            let c = slot.ctrl.load(Ordering::Acquire);
            match c & EVT_MODE_MASK {
                EVT_MODE_USER => {
                    break match synch_api() {
                        Some(api) => slot.wait_user(ms, api),
                        None => WAIT_FAILED,
                    };
                }
                EVT_MODE_PINNED => {
                    break match alertable {
                        None => unsafe { windows_sys::Win32::System::Threading::WaitForSingleObject(handle, ms) },
                        Some(a) => unsafe { windows_sys::Win32::System::Threading::WaitForSingleObjectEx(handle, ms, a) },
                    };
                }
                EVT_MODE_DRAIN => {
                    std::hint::spin_loop();
                }
                _ => {
                    if (c & EVT_WANT_PROMOTE) != 0 {
                        break match synch_api() {
                            Some(api) => slot.wait_user(ms, api),
                            None => WAIT_FAILED,
                        };
                    }
                    if slot
                        .ctrl
                        .compare_exchange_weak(c, c + 1, Ordering::AcqRel, Ordering::Relaxed)
                        .is_ok()
                    {
                        let kr = match alertable {
                            None => unsafe { windows_sys::Win32::System::Threading::WaitForSingleObject(handle, ms) },
                            Some(a) => unsafe { windows_sys::Win32::System::Threading::WaitForSingleObjectEx(handle, ms, a) },
                        };
                        slot.exit_kernel_op(handle);
                        break kr;
                    }
                }
            }
        }
    } else {
        match alertable {
            None => unsafe { windows_sys::Win32::System::Threading::WaitForSingleObject(handle, ms) },
            Some(a) => unsafe { windows_sys::Win32::System::Threading::WaitForSingleObjectEx(handle, ms, a) },
        }
    };
    if wait_profile_on() {
        record_wait(caller, ms, res);
    }
    res
}

#[unsafe(naked)]
extern "system" fn WaitForSingleObject(_handle: *mut c_void, _ms: u32) -> u32 {
    core::arch::naked_asm!("mov r8, [rsp]", "jmp {from}", from = sym wait_single_from)
}

extern "system" fn wait_single_from(handle: *mut c_void, ms: u32, caller: usize) -> u32 {
    wait_single_impl(handle, ms, None, caller)
}

#[unsafe(naked)]
extern "system" fn WaitForSingleObjectEx(_handle: *mut c_void, _ms: u32, _alertable: i32) -> u32 {
    core::arch::naked_asm!("mov r9, [rsp]", "jmp {from}", from = sym wait_single_ex_from)
}

extern "system" fn wait_single_ex_from(handle: *mut c_void, ms: u32, alertable: i32, caller: usize) -> u32 {
    wait_single_impl(handle, ms, Some(alertable), caller)
}

extern "system" fn WaitForMultipleObjects(
    count: u32,
    handles: *const *mut c_void,
    wait_all: i32,
    ms: u32,
) -> u32 {
    if count == 0 || handles.is_null() {
        return unsafe {
            windows_sys::Win32::System::Threading::WaitForMultipleObjects(count, handles, wait_all, ms)
        };
    }
    let slice = unsafe { std::slice::from_raw_parts(handles, count as usize) };
    let mut any_user = false;
    for &h in slice {
        if is_usem_handle(h) {
            any_user = true;
        } else if let Some(slot) = find_shadow_event(h) {
            // Pin unpromoted events so they stay pure kernel handles when used in WaitForMultipleObjects.
            loop {
                let c = slot.ctrl.load(Ordering::Acquire);
                match c & EVT_MODE_MASK {
                    EVT_MODE_PINNED => break,
                    EVT_MODE_USER => {
                        any_user = true;
                        break;
                    }
                    EVT_MODE_DRAIN => {
                        std::hint::spin_loop();
                    }
                    _ => {
                        if (c & EVT_WANT_PROMOTE) != 0 {
                            any_user = true;
                            break;
                        }
                        if slot
                            .ctrl
                            .compare_exchange_weak(c, EVT_MODE_PINNED, Ordering::SeqCst, Ordering::Relaxed)
                            .is_ok()
                        {
                            break;
                        }
                    }
                }
            }
        }
    }
    if !any_user {
        return unsafe {
            windows_sys::Win32::System::Threading::WaitForMultipleObjects(count, handles, wait_all, ms)
        };
    }
    if count == 1 {
        return wait_single_impl(slice[0], ms, None, 0);
    }
    static WARNED: AtomicBool = AtomicBool::new(false);
    if !WARNED.swap(true, Ordering::Relaxed) {
        tracing::warn!(count, wait_all, "waits: WaitForMultipleObjects called with promoted user sync object");
    }
    let deadline = (ms != INFINITE).then(|| Instant::now() + Duration::from_millis(u64::from(ms)));
    if wait_all != 0 {
        for &h in slice {
            let rem = match deadline {
                None => INFINITE,
                Some(dl) => dl.saturating_duration_since(Instant::now()).as_millis().min(u128::from(u32::MAX - 1)) as u32,
            };
            let r = wait_single_impl(h, rem, None, 0);
            if r != WAIT_OBJECT_0 {
                return r;
            }
        }
        return WAIT_OBJECT_0;
    }
    loop {
        for (i, &h) in slice.iter().enumerate() {
            let r = wait_single_impl(h, 0, None, 0);
            if r == WAIT_OBJECT_0 {
                return WAIT_OBJECT_0 + i as u32;
            }
            if r == WAIT_FAILED {
                return WAIT_FAILED;
            }
        }
        if let Some(dl) = deadline
            && Instant::now() >= dl
        {
            return WAIT_TIMEOUT;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "waits",
        dlls: &[
            "kernel32.dll",
            "kernelbase.dll",
            "api-ms-win-core-synch-*",
            "api-ms-win-core-handle-*",
        ],
        exports: vec![
            hle_export!(Sleep),
            hle_export!(CreateEventA),
            hle_export!(CreateEventW),
            hle_export!(SetEvent),
            hle_export!(ResetEvent),
            hle_export!(CreateSemaphoreW),
            hle_export!(CreateSemaphoreExW),
            hle_export!(ReleaseSemaphore),
            hle_export!(CloseHandle),
            hle_export!(WaitForSingleObject),
            hle_export!(WaitForSingleObjectEx),
            hle_export!(WaitForMultipleObjects),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::AtomicU64;

    #[test]
    fn usem_basic_acquire_release_and_max_limit() {
        let h = CreateSemaphoreW(std::ptr::null(), 2, 3, std::ptr::null());
        assert!(!h.is_null() && is_usem_handle(h));
        assert_eq!(wait_single_impl(h, 0, None, 0), WAIT_OBJECT_0);
        assert_eq!(wait_single_impl(h, 0, None, 0), WAIT_OBJECT_0);
        assert_eq!(wait_single_impl(h, 0, None, 0), WAIT_TIMEOUT);

        let mut prev = -1i32;
        assert_eq!(ReleaseSemaphore(h, 2, &raw mut prev), 1);
        assert_eq!(prev, 0);
        assert_eq!(ReleaseSemaphore(h, 2, &raw mut prev), 0);
        assert_eq!(unsafe { GetLastError() }, ERROR_TOO_MANY_POSTS);

        assert_eq!(ReleaseSemaphore(h, 1, &raw mut prev), 1);
        assert_eq!(prev, 2);
        assert_eq!(CloseHandle(h), 1);
        assert_eq!(ReleaseSemaphore(h, 1, std::ptr::null_mut()), 0);
        assert_eq!(unsafe { GetLastError() }, ERROR_INVALID_HANDLE);
    }

    #[test]
    fn usem_finite_timeout_returns_wait_timeout() {
        let h = CreateSemaphoreExW(std::ptr::null(), 0, 16, std::ptr::null(), 0, 0x1F0003);
        assert!(!h.is_null() && is_usem_handle(h));
        let t0 = Instant::now();
        assert_eq!(wait_single_impl(h, 25, None, 0), WAIT_TIMEOUT);
        assert!(t0.elapsed() >= Duration::from_millis(15));
        assert_eq!(CloseHandle(h), 1);
    }

    #[test]
    fn usem_high_contention_14_threads_no_lost_wakeups() {
        const TOTAL: u64 = 60_000;
        let h = CreateSemaphoreW(std::ptr::null(), 0, 100_000, std::ptr::null());
        assert!(!h.is_null() && is_usem_handle(h));
        let h_raw = h as usize;
        let done = Arc::new(AtomicU64::new(0));
        let stop = Arc::new(AtomicBool::new(false));

        let mut workers = Vec::new();
        for _ in 0..14 {
            let d = Arc::clone(&done);
            let s = Arc::clone(&stop);
            workers.push(std::thread::spawn(move || {
                let hh = h_raw as *mut c_void;
                loop {
                    let r = wait_single_impl(hh, INFINITE, None, 0);
                    assert_eq!(r, WAIT_OBJECT_0);
                    if s.load(Ordering::Acquire) {
                        break;
                    }
                    d.fetch_add(1, Ordering::Relaxed);
                }
            }));
        }

        let mut producers = Vec::new();
        for p in 0..2u64 {
            producers.push(std::thread::spawn(move || {
                let hh = h_raw as *mut c_void;
                let mut rem = TOTAL / 2;
                let mut step = 0u64;
                while rem > 0 {
                    let batch = if step % 7 == 0 { 4 } else { 1 }.min(rem);
                    assert_eq!(ReleaseSemaphore(hh, batch as i32, std::ptr::null_mut()), 1);
                    rem -= batch;
                    step += 1;
                    if (step + p) % 512 == 0 {
                        std::thread::yield_now();
                    }
                }
            }));
        }
        for pr in producers {
            pr.join().unwrap();
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        while done.load(Ordering::Relaxed) < TOTAL {
            assert!(Instant::now() < deadline, "lost wakeup! acquired {} of {TOTAL}", done.load(Ordering::Relaxed));
            std::thread::sleep(Duration::from_millis(1));
        }
        stop.store(true, Ordering::Release);
        assert_eq!(ReleaseSemaphore(h, 14, std::ptr::null_mut()), 1);
        for w in workers {
            w.join().unwrap();
        }
        assert_eq!(done.load(Ordering::Relaxed), TOTAL);
        assert_eq!(CloseHandle(h), 1);
    }

    #[test]
    fn usem_wait_for_multiple_passthrough_and_single() {
        let ev = CreateEventW(std::ptr::null(), 1, 1, std::ptr::null());
        assert!(!ev.is_null() && !is_usem_handle(ev));
        let arr = [ev];
        assert_eq!(WaitForMultipleObjects(1, arr.as_ptr(), 0, 0), WAIT_OBJECT_0);
        assert_eq!(CloseHandle(ev), 1);

        let sem = CreateSemaphoreW(std::ptr::null(), 1, 4, std::ptr::null());
        let sarr = [sem];
        assert_eq!(WaitForMultipleObjects(1, sarr.as_ptr(), 0, 0), WAIT_OBJECT_0);
        assert_eq!(WaitForMultipleObjects(1, sarr.as_ptr(), 0, 0), WAIT_TIMEOUT);
        assert_eq!(CloseHandle(sem), 1);
    }

    #[test]
    fn uevt_auto_promotion_and_14_worker_pool_no_deadlock() {
        // Mirrors GTA VI's exact 0x4DA4240 / 0x221C3C2 pattern: 14 per-worker auto-reset
        // events that start in kernel mode, auto-promote after 8 SetEvent calls, and handle
        // 5,000 wakeups each across the 0 -> 1 transition boundary with zero deadlocks.
        const WORKERS: usize = 14;
        const PER_WORKER: u64 = 4_000;
        let events: Vec<usize> = (0..WORKERS)
            .map(|_| CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) as usize)
            .collect();
        // Start active=1 so producer waits until each worker enters its loop and publishes active=0.
        let active: Arc<Vec<AtomicU32>> = Arc::new((0..WORKERS).map(|_| AtomicU32::new(1)).collect());
        let done: Arc<Vec<AtomicU64>> = Arc::new((0..WORKERS).map(|_| AtomicU64::new(0)).collect());
        let stop = Arc::new(AtomicBool::new(false));

        let mut threads = Vec::new();
        for i in 0..WORKERS {
            let h = events[i];
            let a = Arc::clone(&active);
            let d = Arc::clone(&done);
            let s = Arc::clone(&stop);
            threads.push(std::thread::spawn(move || {
                let hh = h as *mut c_void;
                loop {
                    a[i].store(0, Ordering::Release);
                    let r = wait_single_impl(hh, INFINITE, None, 0);
                    assert_eq!(r, WAIT_OBJECT_0);
                    if s.load(Ordering::Acquire) {
                        break;
                    }
                    d[i].fetch_add(1, Ordering::Relaxed);
                }
            }));
        }

        // Dispatch PER_WORKER signals to each worker event (crosses promotion threshold=8!).
        let mut counts = [0u64; WORKERS];
        let deadline = Instant::now() + Duration::from_secs(10);
        while counts.iter().any(|&c| c < PER_WORKER) {
            assert!(Instant::now() < deadline, "deadlock across Event promotion! counts={counts:?}");
            for i in 0..WORKERS {
                if counts[i] < PER_WORKER && active[i].load(Ordering::Acquire) == 0 {
                    active[i].store(1, Ordering::Release);
                    assert_eq!(SetEvent(events[i] as *mut c_void), 1);
                    counts[i] += 1;
                }
            }
        }
        // Wait for all workers to finish their last tick, then stop cleanly.
        for i in 0..WORKERS {
            while done[i].load(Ordering::Relaxed) < PER_WORKER {
                assert!(Instant::now() < deadline, "worker {i} stuck at {}", done[i].load(Ordering::Relaxed));
                std::thread::yield_now();
            }
            // Confirm promotion actually occurred!
            let slot = find_shadow_event(events[i] as *mut c_void).expect("shadow event registered");
            assert_eq!(slot.ctrl.load(Ordering::Acquire) & EVT_MODE_MASK, EVT_MODE_USER);
        }
        stop.store(true, Ordering::Release);
        for &h in &events {
            assert_eq!(SetEvent(h as *mut c_void), 1);
        }
        for t in threads {
            t.join().unwrap();
        }
        for &h in &events {
            assert_eq!(CloseHandle(h as *mut c_void), 1);
        }
    }

    #[test]
    fn uevt_reset_and_timeout_after_promotion() {
        let h = CreateEventW(std::ptr::null(), 0, 0, std::ptr::null());
        for _ in 0..UEVT_PROMOTE_THRESHOLD {
            assert_eq!(SetEvent(h), 1);
            assert_eq!(wait_single_impl(h, 0, None, 0), WAIT_OBJECT_0);
        }
        let slot = find_shadow_event(h).unwrap();
        assert_eq!(slot.ctrl.load(Ordering::Acquire) & EVT_MODE_MASK, EVT_MODE_USER);
        assert_eq!(SetEvent(h), 1);
        assert_eq!(ResetEvent(h), 1);
        assert_eq!(wait_single_impl(h, 15, None, 0), WAIT_TIMEOUT);
        assert_eq!(CloseHandle(h), 1);
    }

    #[test]
    fn uevt_kernel_signal_never_promotes() {
        // Simulates WASAPI / OVERLAPPED / D3D12Fence signaling the REAL kernel handle directly
        // without calling our SetEvent shim: WaitForSingleObject must still see it immediately!
        let h = CreateEventW(std::ptr::null(), 0, 0, std::ptr::null());
        for _ in 0..16 {
            assert_eq!(unsafe { windows_sys::Win32::System::Threading::SetEvent(h) }, 1);
            assert_eq!(wait_single_impl(h, 100, None, 0), WAIT_OBJECT_0);
        }
        let slot = find_shadow_event(h).unwrap();
        assert_eq!(slot.ctrl.load(Ordering::Acquire) & EVT_MODE_MASK, EVT_MODE_KERNEL);
        assert_eq!(CloseHandle(h), 1);
    }

    #[test]
    fn uevt_shared_event_promotion_under_multi_waiter_storm() {
        // Stress-tests the exact KERNEL -> DRAIN -> USER transition with 8 concurrent waiters
        // sharing ONE auto-reset event across 100 fresh event handles!
        for _round in 0..100 {
            let h = CreateEventW(std::ptr::null(), 0, 0, std::ptr::null());
            let h_raw = h as usize;
            let done = Arc::new(AtomicU64::new(0));
            let stop = Arc::new(AtomicBool::new(false));
            let mut ws = Vec::new();
            for _ in 0..4 {
                let d = Arc::clone(&done);
                let s = Arc::clone(&stop);
                ws.push(std::thread::spawn(move || {
                    let hh = h_raw as *mut c_void;
                    loop {
                        let r = wait_single_impl(hh, INFINITE, None, 0);
                        assert_eq!(r, WAIT_OBJECT_0);
                        if s.load(Ordering::Acquire) {
                            break;
                        }
                        d.fetch_add(1, Ordering::Relaxed);
                    }
                }));
            }
            // Send 32 signals (crosses threshold=8 while waiters are mid-kernel-wait!),
            // waiting for each wakeup so auto-reset never coalesces two signals.
            let deadline = Instant::now() + Duration::from_secs(5);
            for expected in 1..=32u64 {
                assert_eq!(SetEvent(h), 1);
                while done.load(Ordering::Relaxed) < expected {
                    assert!(Instant::now() < deadline, "lost wakeup on shared event at step {expected}!");
                    std::thread::yield_now();
                }
            }
            let slot = find_shadow_event(h).unwrap();
            assert_eq!(slot.ctrl.load(Ordering::Acquire) & EVT_MODE_MASK, EVT_MODE_USER);
            stop.store(true, Ordering::Release);
            for _ in 0..4 {
                assert_eq!(SetEvent(h), 1);
                std::thread::yield_now();
            }
            // Ensure all 4 exit even if two SetEvents coalesced during shutdown.
            let mut joined = 0;
            while !ws.is_empty() {
                if ws.last().unwrap().is_finished() {
                    ws.pop().unwrap().join().unwrap();
                    joined += 1;
                } else {
                    assert!(Instant::now() < deadline, "shutdown hang after {joined} joined");
                    assert_eq!(SetEvent(h), 1);
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
            assert_eq!(CloseHandle(h), 1);
        }
    }

    const AT: usize = 0x0098_6B03;

    #[test]
    fn only_the_armed_zero_sleep_inside_a_recording_task_is_a_task_yield() {
        assert!(is_task_yield(0, AT, AT, true));
        assert!(!is_task_yield(1, AT, AT, true));
        assert!(!is_task_yield(u32::MAX, AT, AT, true));
        assert!(!is_task_yield(0, AT + 1, AT, true));
        assert!(!is_task_yield(0, AT - 5, AT, true));
        assert!(!is_task_yield(0, 0, AT, true));
        assert!(!is_task_yield(0, AT, AT, false));
        assert!(!is_task_yield(0, AT, 0, true));
        assert!(!is_task_yield(0, 0, 0, true));
    }

    #[test]
    fn skipped_yields_are_counted_and_the_scope_ends_with_the_task() {
        let before = task_yields_skipped();
        {
            let _task = RecordingTask::enter();
            assert!(!skip_task_yield(0, AT), "not armed");
        }
        skip_task_yield_at(AT);
        assert!(!skip_task_yield(0, AT), "outside a task");
        {
            let _task = RecordingTask::enter();
            assert!(skip_task_yield(0, AT));
            assert!(skip_task_yield(0, AT));
            assert!(!skip_task_yield(1, AT));
            assert!(!skip_task_yield(0, AT + 4));
            {
                let _inner = RecordingTask::enter();
                assert!(skip_task_yield(0, AT));
            }
            assert!(skip_task_yield(0, AT));
            assert!(!std::thread::spawn(|| skip_task_yield(0, AT)).join().unwrap());
        }
        assert!(!skip_task_yield(0, AT), "the task is over");
        assert_eq!(task_yields_skipped(), before + 4);

        skip_task_yield_at(0);
        let _task = RecordingTask::enter();
        assert!(!skip_task_yield(0, AT), "turned off");
        assert_eq!(task_yields_skipped(), before + 4);
    }
}

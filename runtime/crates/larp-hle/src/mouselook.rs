//! Native 1:1 mouse aiming for retail b99f876b, ported from Darner's
//! `mousehook.rs` (v2026.12.04.01; RVAs from the preferred base
//! `0x140000000`).
//!
//! `look_pull` (`0x140e4e3d0`) fills the `LookInputBlock` both cameras read
//! (`camOrbitAimRigNode::Update`, `camFirstPersonOrFreeCam::Update`) with
//! their heading and pitch deltas in radians. Its entry is hooked
//! (`larp_loader::callhook`) to take its return; when it returns, the raw
//! mouse counts gathered since (`WM_INPUT`) are scaled by the sensitivity
//! and the camera's own zoom scale (`+0x30`, `+0x34`) and added to its
//! heading (`+0x00`) and pitch (`+0x04`).
//!
//! The mouse is captured (hidden, held in the client area, its counts
//! taken) while the window has the focus, F10 is closed and the title is
//! in the world and not on a pause, frontend, shop or modal screen (its
//! globals, as Darner reads them). The weapon wheel gives the mouse back to
//! the right stick (`gameinput::mnk`).
//!
//! On the title's menus and map the cursor shows and points (Darner's map
//! and fwui hooks, below; the input side is `gameinput::menumouse`): the
//! menu item under it is selected, and the map's cursor follows it, a drag
//! pans the map and the wheel zooms about it. Not ported: the vehicle
//! camera's auto-centre.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use larp_loader::callhook::{self, Regs};

/// The build these offsets are of.
pub const BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

const PREFERRED: usize = 0x1_4000_0000;
const LOOK_PULL: usize = 0x00e4_e3d0;
const LOOK_PULL_PROLOGUE: [u8; 8] = [0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53];
/// The engine's millisecond clock (u32), as `look_pull` reads it.
const ENGINE_TIME_MS: usize = 0x0abb_ef40;
const UI_FRONTEND_ACTIVE: usize = 0x0984_8c01;
const USER_PAUSE: usize = 0x0abb_e2e0;
const MENU_PAUSE: usize = 0x0abb_e2e1;
const SYS_PAUSE: usize = 0x0744_6278;
const EXTRA_PAUSE: usize = 0x0745_3ed0;
const UI_MODAL_MGR: usize = 0x09e2_4df8;
const LOCAL_PLAYER: usize = 0x0ab5_6e38;
const UI_HUD_MGR: usize = 0x0999_abd8;
const HUD_STD_STATE_VFN: usize = 0x04df_8430;
/// `joaat` hashes of HUD components.
const HUD_QUICK_SELECT: u32 = 0x2c79_0e9c;
const HUD_PAUSE_MENU: u32 = 0x01c4_6ad2;
const HUD_SHOP_MENU: u32 = 0x4ce0_2008;

/// Radians per mouse count at a zoom scale of 1 (Darner's default).
const DEFAULT_SENS: f32 = 0.0015;
/// Discard an inactive burst of mouse motion after 100 ms. This is an
/// input freshness limit, not a minimum camera frame rate.
const STALE_US: u64 = 100_000;
/// If `look_pull` has not run for this long while captured in-world, the title
/// has locked the gameplay camera (e.g. hotwiring, lockpicking, fishing).
const MINIGAME_LOCK_US: u64 = 250_000;

/// Two `i32` mouse counters packed into one `AtomicU64` so `(dx, dy)` are
/// always accumulated and drained as an indivisible pair without diagonal tearing.
struct AtomicPair(AtomicU64);

impl AtomicPair {
    const fn new() -> Self {
        Self(AtomicU64::new(0))
    }

    #[inline]
    fn pack(dx: i32, dy: i32) -> u64 {
        u64::from(dx as u32) | (u64::from(dy as u32) << 32)
    }

    #[inline]
    fn unpack(bits: u64) -> (i32, i32) {
        (bits as u32 as i32, (bits >> 32) as u32 as i32)
    }

    fn add(&self, dx: i32, dy: i32) {
        if dx == 0 && dy == 0 {
            return;
        }
        let mut cur = self.0.load(Ordering::Relaxed);
        loop {
            let (cx, cy) = Self::unpack(cur);
            let next = Self::pack(cx.wrapping_add(dx), cy.wrapping_add(dy));
            match self.0.compare_exchange_weak(cur, next, Ordering::Release, Ordering::Relaxed) {
                Ok(_) => return,
                Err(actual) => cur = actual,
            }
        }
    }

    fn take(&self) -> (i32, i32) {
        Self::unpack(self.0.swap(0, Ordering::AcqRel))
    }

    fn clear(&self) {
        self.0.store(0, Ordering::Relaxed);
    }
}

/// A slow render frame can outlast STALE_US even with continuous raw input
/// (#824). Use the last motion packet to distinguish that from an idle mouse.
/// The camera's existing minigame timeout still bounds accumulated movement.
struct LookMotion {
    counts: AtomicPair,
    last_motion_us: AtomicU64,
}

impl LookMotion {
    const fn new() -> Self {
        Self { counts: AtomicPair::new(), last_motion_us: AtomicU64::new(0) }
    }

    fn add(&self, dx: i32, dy: i32, now: u64) {
        if dx != 0 || dy != 0 {
            // Publish before the release on the counts. A drain that takes
            // this packet sees a timestamp at least as recent as the packet.
            self.last_motion_us.store(now, Ordering::Relaxed);
            self.counts.add(dx, dy);
        }
    }

    fn take(&self, last_look: u64, now: u64) -> Option<(i32, i32)> {
        let counts = self.counts.take();
        let gap = now.saturating_sub(last_look);
        if gap >= MINIGAME_LOCK_US
            || (gap > STALE_US && now.saturating_sub(self.last_motion_us.load(Ordering::Relaxed)) > STALE_US)
        {
            return None;
        }
        Some(counts)
    }

    fn clear(&self) {
        // A timestamp without counts cannot move the camera. Avoid erasing
        // the timestamp of a new packet racing this clear.
        self.counts.clear();
    }
}

static BASE: AtomicUsize = AtomicUsize::new(0);
static AFTER: AtomicUsize = AtomicUsize::new(0);
static SENS_BITS: AtomicU32 = AtomicU32::new(0);
static INVERT_Y: AtomicBool = AtomicBool::new(false);
static CAPTURED: AtomicBool = AtomicBool::new(false);
static RIGHT_STICK_OVERRIDE: AtomicBool = AtomicBool::new(false);
static STICK_ROUTED: AtomicBool = AtomicBool::new(false);
/// Only a tick in which every camera block disabled look routes the mouse
/// to the stick. A live block unlocks it immediately (see TickLock).
static LOOK_LOCKED_BY_BLOCK: AtomicBool = AtomicBool::new(false);
static RAW_DELTA: LookMotion = LookMotion::new();
static STICK_DELTA: AtomicPair = AtomicPair::new();
/// When the look last ran (Р В Р’В Р вЂ™Р’В Р В РІР‚в„ўР вЂ™Р’В Р В Р’В Р В РІР‚В Р В Р’В Р Р†Р вЂљРЎв„ўР В Р вЂ Р Р†Р вЂљРЎвЂєР РЋРЎвЂєР В Р’В Р вЂ™Р’В Р В Р вЂ Р В РІР‚С™Р Р†РІР‚С›РЎС›Р В Р’В Р Р†Р вЂљРІвЂћСћР В РІР‚в„ўР вЂ™Р’Вµs since start), and the block, engine tick (ms),
/// and counts it took: a second camera blending in during the same engine tick
/// (or within 1.5 ms) gets the same counts.
static LAST_LOOK_US: AtomicU64 = AtomicU64::new(0);
static LATCH: std::sync::Mutex<(usize, u64, u32, i32, i32)> = std::sync::Mutex::new((0, 0, 0, 0, 0));

/// Optional low-FPS camera smoothing (`LARP_MOUSE_SMOOTH_MS`, default 12 ms,
/// cap 30 ms, 0 disables). Distributes burst raw counts smoothly across slow
/// frames while preserving 100% of total angle via exact fractional carry.
#[derive(Default)]
struct LookSmooth {
    pending: [f32; 2],
    carry: [f32; 2],
}

static SMOOTH: std::sync::Mutex<LookSmooth> = std::sync::Mutex::new(LookSmooth {
    pending: [0.0; 2],
    carry: [0.0; 2],
});

fn smooth_ms() -> f32 {
    static MS: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *MS.get_or_init(|| {
        std::env::var("LARP_MOUSE_SMOOTH_MS")
            .ok()
            .and_then(|s| s.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite() && *v >= 0.0)
            .unwrap_or(12.0)
            .min(30.0)
    })
}

impl LookSmooth {
    fn reset(&mut self) {
        self.pending = [0.0; 2];
        self.carry = [0.0; 2];
    }

    fn step(&mut self, dx: i32, dy: i32, dt_us: u64, tau_ms: f32) -> (i32, i32) {
        if tau_ms <= 0.0 {
            self.reset();
            return (dx, dy);
        }
        self.pending[0] += dx as f32;
        self.pending[1] += dy as f32;
        let dt_ms = (dt_us as f32 * 0.001).clamp(1.0, 200.0);
        let alpha = 1.0 - (-dt_ms / tau_ms).exp();
        let mut out = [0i32; 2];
        for i in 0..2 {
            let take = if self.pending[i].abs() < 0.25 {
                let all = self.pending[i];
                self.pending[i] = 0.0;
                all
            } else {
                let part = self.pending[i] * alpha;
                self.pending[i] -= part;
                part
            };
            let total = take + self.carry[i];
            let whole = total.trunc();
            self.carry[i] = total - whole;
            out[i] = whole as i32;
        }
        (out[0], out[1])
    }
}
/// The window raw input was registered for (fallback path when dedicated raw thread is off).
static RAW_WINDOW: AtomicUsize = AtomicUsize::new(0);
/// True while the dedicated `HWND_MESSAGE` raw-input thread has registered mouse
/// `WM_INPUT` (`RIDEV_INPUTSINK`), decoupling mouse sampling from the title's
/// once-per-frame `PeekMessageA` pump. Cleared for good if another component
/// takes the mouse's raw input from it (see [`raw_mouse_still_ours`]).
static RAW_THREAD_ACTIVE: AtomicBool = AtomicBool::new(false);
/// The raw-input thread's timer (on its own window) and period for checking it
/// still owns the mouse's raw input.
const RAW_OWNER_TIMER: usize = 1;
const RAW_OWNER_CHECK_MS: u32 = 1000;

thread_local! {
    /// Active `look_pull` calls on this thread: (real return, block).
    static LOOK_CALLS: RefCell<Vec<(u64, u64)>> = const { RefCell::new(Vec::new()) };
}

fn now_us() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_micros() as u64 + 1
}

fn ptr_ok(at: u64) -> bool {
    at >= 0x1_0000 && (at >> 47) == 0 && (at & 3) == 0
}

/// The look hook is in: the mouse aims 1:1.
pub fn installed() -> bool {
    BASE.load(Ordering::Acquire) != 0
}

/// Installs the look hook if mouse and keyboard is on (`bindings.ini`), its
/// `NativeAim` not off and the image (`blake3_hex`) is [`BUILD`]. Call
/// before the title runs.
pub fn install_for(blake3_hex: &str, base: usize) {
    let Some(aim) = crate::modules::gameinput::aim_settings() else { return };
    if !aim.native {
        tracing::info!("mouse aiming: through the right stick (NativeAim = 0)");
        return;
    }
    if blake3_hex != BUILD {
        tracing::info!("mouse aiming: through the right stick (no look hook for this build)");
        return;
    }
    // SAFETY: the image of [`BUILD`] at `base`, before the title runs.
    unsafe { install(base, aim.sensitivity, aim.invert_y, aim.menus) };
}

/// Installs the look hook: `base` the title's image, of [`BUILD`];
/// `sensitivity` radians per count (`None`: the default), `invert_y` up and
/// down swapped.
///
/// # Safety
/// `base` is the mapped title image of [`BUILD`], and no title thread runs.
pub unsafe fn install(base: usize, sensitivity: Option<f32>, invert_y: bool, menus: bool) {
    let sens = sensitivity.filter(|s| s.is_finite() && *s > 0.0).unwrap_or(DEFAULT_SENS).clamp(0.00005, 0.05);
    SENS_BITS.store(sens.to_bits(), Ordering::Relaxed);
    INVERT_Y.store(invert_y, Ordering::Relaxed);
    let stub = match callhook::after_stub(look_returned) {
        Ok(stub) => stub,
        Err(e) => {
            tracing::warn!("mouse aiming: not in, its return stub was not made: {e}");
            return;
        }
    };
    AFTER.store(stub, Ordering::Relaxed);
    BASE.store(base, Ordering::Release);
    // SAFETY: the caller's promise; `hook_entry` compares the prologue first.
    match unsafe { callhook::hook_entry(base + LOOK_PULL, &LOOK_PULL_PROLOGUE, look_entered) } {
        Ok(()) => {
            tracing::info!(
                at = format_args!("{:#x}", PREFERRED + LOOK_PULL),
                sensitivity = sens,
                invert_y,
                "mouse aiming: 1:1 through the title's look (released on its menus, F10 and the weapon wheel)"
            );
            start_raw_input_thread();
            // SAFETY: as this function.
            if menus {
                unsafe { install_menus(base) };
            }
        }
        Err(e) => {
            BASE.store(0, Ordering::Release);
            tracing::warn!("mouse aiming: not in, the look's entry is not the code expected: {e}");
        }
    }
}

unsafe extern "C" fn look_entered(regs: *mut Regs) {
    // SAFETY: `callhook`'s saved registers and return slot.
    let regs = unsafe { &mut *regs };
    let block = regs.rcx;
    if !ptr_ok(block) {
        return;
    }
    LOOK_CALLS.with(|c| c.borrow_mut().push((regs.ret, block)));
    regs.ret = AFTER.load(Ordering::Relaxed) as u64;
}

unsafe extern "C" fn look_returned(_rax: u64, slot: *mut u64) {
    let Some((ret, block)) = LOOK_CALLS.with(|c| c.borrow_mut().pop()) else {
        crate::abort_lost_return("look_returned");
    };
    // SAFETY: the stub's return-address slot.
    unsafe { *slot = ret };
    // Check if GTA VI's own `look_pull` disabled camera look on this block:
    // `0x140a050a6` zeroes heading/pitch when `[block + 0x34c] == 0`, and
    // `0x140e4e51a`/`0x140e4e52c` multiply heading/pitch by `[block + 0x20..+0x28]`
    // and `[block + 0x30..+0x38]`. When disabled, never inject 1:1 mouse deltas
    // into this block.
    let block_locked = unsafe {
        let count = (block as *const u8).add(0x34c).cast::<u32>().read_unaligned();
        let s20 = (block as *const u8).add(0x20).cast::<f32>().read_unaligned();
        let s24 = (block as *const u8).add(0x24).cast::<f32>().read_unaligned();
        let s30 = (block as *const u8).add(0x30).cast::<f32>().read_unaligned();
        let s34 = (block as *const u8).add(0x34).cast::<f32>().read_unaligned();
        count == 0 || (s20 == 0.0 && s24 == 0.0) || (s30 == 0.0 && s34 == 0.0)
    };
    let base = BASE.load(Ordering::Relaxed);
    // SAFETY: `ENGINE_TIME_MS` lies in the mapped title image when `base != 0`.
    let now_ms = if base != 0 {
        unsafe { ((base + ENGINE_TIME_MS) as *const u32).read_unaligned() }
    } else {
        0
    };
    // A secondary camera can be idle while the live camera still needs
    // this tick's counts. Publish the same decision to routing and FrameWarp.
    let mut tick = TICK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let locked = tick.record(now_us(), now_ms, block_locked);
    let changed = LOOK_LOCKED_BY_BLOCK.swap(locked, Ordering::Relaxed) != locked;
    drop(tick);
    if changed {
        tracing::info!(locked, "mouse aiming: LookInputBlock camera-look lock state changed");
    }
    if block_locked {
        if locked {
            discard_raw();
        }
        return;
    }

    let sens = f32::from_bits(SENS_BITS.load(Ordering::Relaxed));
    // SAFETY: these are the two look scales in the live LookInputBlock.
    let zoom = |at: usize| {
        let z = unsafe { (block as *const u8).add(at).cast::<f32>().read_unaligned() };
        if z.is_finite() && (0.02..=2.0).contains(&z) { z } else { 1.0 }
    };
    let (sx, sy) = (zoom(0x30), zoom(0x34));
    let inv_y = INVERT_Y.load(Ordering::Relaxed);
    let scale = [sens * sx, if inv_y { sens * sy } else { -sens * sy }];
    let (dx, dy) = take_delta(block as usize, now_ms, scale);
    if dx == 0 && dy == 0 {
        return;
    }
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: `block` is the live `LookInputBlock` the look just filled.
        unsafe {
            // RAGE axes: mouse right turns clockwise (heading down), mouse
            // up (dy < 0) raises the pitch.
            let dh = -(dx as f32) * sens * sx;
            let dp = if inv_y { dy as f32 } else { -(dy as f32) } * sens * sy;
            let heading = (block as *mut u8).cast::<f32>();
            let pitch = (block as *mut u8).add(0x04).cast::<f32>();
            let (h, p) = (heading.read_unaligned(), pitch.read_unaligned());
            heading.write_unaligned(if h.is_finite() { h + dh } else { dh });
            pitch.write_unaligned(if p.is_finite() { p + dp } else { dp });
            // As a pad's look would leave it: the input fresh, now.
            (block as *mut u8).add(0x8c).cast::<f32>().write_unaligned(1.0);
            (block as *mut u8).add(0x90).cast::<u32>().write_unaligned(now_ms);
            (block as *mut u8).add(0x94).write(1);
        }
    });
}

/// Decides whether a secondary camera block should reuse the latched delta from
/// the same engine tick (or within 1.5 ms if `engine_ms` is unavailable).
#[inline]
fn share_latched(
    last_block: usize,
    block: usize,
    last_us: u64,
    now: u64,
    last_ms: u32,
    engine_ms: u32,
) -> bool {
    if last_block == 0 || block == last_block {
        return false;
    }
    same_tick(last_us, now, last_ms, engine_ms)
}

#[inline]
fn same_tick(last_us: u64, now: u64, last_ms: u32, engine_ms: u32) -> bool {
    let dt = now.saturating_sub(last_us);
    dt < 1_500 || (engine_ms != 0 && engine_ms == last_ms && dt < 50_000)
}

/// Track whether every block in the current tick has disabled camera look.
/// The first block of the next tick confirms a lock. Any live block cancels it.
struct TickLock {
    start_us: u64,
    start_ms: u32,
    all_locked: bool,
    locked: bool,
}

static TICK_LOCK: std::sync::Mutex<TickLock> = std::sync::Mutex::new(TickLock::NEW);

impl TickLock {
    const NEW: Self = Self { start_us: 0, start_ms: 0, all_locked: false, locked: false };

    fn record(&mut self, now: u64, engine_ms: u32, block_locked: bool) -> bool {
        if self.start_us == 0 || !same_tick(self.start_us, now, self.start_ms, engine_ms) {
            self.locked = self.all_locked;
            self.start_us = now;
            self.start_ms = engine_ms;
            self.all_locked = true;
        }
        self.all_locked &= block_locked;
        self.locked &= block_locked;
        self.locked
    }
}

/// The counts for one run of the look on `block`.
fn take_delta(block: usize, engine_ms: u32, scale: [f32; 2]) -> (i32, i32) {
    let now = now_us();
    let last = LAST_LOOK_US.swap(now, Ordering::Relaxed);
    if !CAPTURED.load(Ordering::Relaxed)
        || RIGHT_STICK_OVERRIDE.load(Ordering::Relaxed)
        || STICK_ROUTED.load(Ordering::Relaxed)
        || radial_wheel_active()
    {
        discard_raw();
        return (0, 0);
    }
    let mut latch = LATCH.lock().unwrap_or_else(|e| e.into_inner());
    let (last_block, last_us, last_ms, last_dx, last_dy) = *latch;
    if share_latched(last_block, block, last_us, now, last_ms, engine_ms) {
        return (last_dx, last_dy);
    }
    let Some((raw_dx, raw_dy)) = RAW_DELTA.take(last, now) else {
        *latch = (0, 0, 0, 0, 0);
        SMOOTH.lock().unwrap_or_else(|e| e.into_inner()).reset();
        return (0, 0);
    };
    let tau = smooth_ms();
    let dt_us = if last == 0 { 16_000 } else { now.saturating_sub(last) };
    let (dx, dy) = if tau > 0.0 {
        SMOOTH.lock().unwrap_or_else(|e| e.into_inner()).step(raw_dx, raw_dy, dt_us, tau)
    } else {
        (raw_dx, raw_dy)
    };
    let _ = scale;
    *latch = (block, now, engine_ms, dx, dy);
    (dx, dy)
}

/// Temporarily yields 1:1 mouse camera look to the analog right stick
/// (e.g. while holding `RightStickMouse` for carjacking/lockpicking/fishing).
pub(crate) fn set_right_stick_override(on: bool) {
    if RIGHT_STICK_OVERRIDE.swap(on, Ordering::Relaxed) != on {
        clear_motion();
    }
}

/// Routes raw `WM_INPUT` mouse deltas to the positional right stick (Weapon Wheel,
/// `Alt` RightStickMouse, or locked-camera minigames) instead of 1:1 camera look.
pub(crate) fn set_stick_routed(on: bool) {
    if STICK_ROUTED.swap(on, Ordering::Relaxed) != on {
        clear_motion();
    }
}

/// Returns and clears raw mouse deltas accumulated while [`set_stick_routed`] is active.
pub(crate) fn take_stick_delta() -> [i32; 2] {
    let (dx, dy) = STICK_DELTA.take();
    [dx, dy]
}

/// True when the gameplay look camera (`look_pull`) has gone idle or had its
/// look inputs locked on `LookInputBlock` while the mouse is captured in-world,
/// indicating a locked-camera minigame (hotwiring, car hijack, lockpicking, fishing).
pub(crate) fn camera_locked_for_minigame() -> bool {
    if !installed() || !CAPTURED.load(Ordering::Relaxed) {
        return false;
    }
    if LOOK_LOCKED_BY_BLOCK.load(Ordering::Relaxed) {
        return true;
    }
    let last = LAST_LOOK_US.load(Ordering::Relaxed);
    last != 0 && now_us().saturating_sub(last) >= MINIGAME_LOCK_US
}

fn discard_raw() {
    let mut latch = LATCH.lock().unwrap_or_else(|e| e.into_inner());
    *latch = (0, 0, 0, 0, 0);
    RAW_DELTA.clear();
    SMOOTH.lock().unwrap_or_else(|e| e.into_inner()).reset();
}

/// Discards accumulated raw mouse counts so camera transitions do not jump.
pub(crate) fn clear_motion() {
    discard_raw();
    STICK_DELTA.clear();
}

/// Returns the current live 1:1 `AimSensitivity` (radians per mouse count).
pub(crate) fn sensitivity() -> f32 {
    let bits = SENS_BITS.load(Ordering::Relaxed);
    if bits == 0 { DEFAULT_SENS } else { f32::from_bits(bits) }
}

/// Sets the live 1:1 `AimSensitivity` (clamped to `0.00005..=0.05` rad/count).
pub(crate) fn set_sensitivity(rad: f32) -> f32 {
    let clamped = if rad.is_finite() { rad } else { DEFAULT_SENS }.clamp(0.00005, 0.05);
    SENS_BITS.store(clamped.to_bits(), Ordering::Relaxed);
    clamped
}

/// Updates live vertical look inversion (`InvertY`).
pub(crate) fn set_invert_y(on: bool) {
    INVERT_Y.store(on, Ordering::Relaxed);
}

/// Whether the mouse is captured for the look now.
pub fn captured() -> bool {
    CAPTURED.load(Ordering::Relaxed)
}

/// Captures the mouse (`on`) for the look in `hwnd`, or lets it go: held in
/// the client area while captured. Called every poll; the counts gathered
/// while not captured are dropped.
pub fn set_captured(hwnd: *mut std::ffi::c_void, on: bool) {
    use windows_sys::Win32::Foundation::{POINT, RECT};
    use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
    use windows_sys::Win32::UI::WindowsAndMessaging::{ClipCursor, GetClientRect};
    let was = CAPTURED.swap(on, Ordering::Relaxed);
    if !on {
        discard_raw();
        STICK_DELTA.clear();
        if was {
            // SAFETY: releases the clip.
            unsafe { ClipCursor(std::ptr::null()) };
        }
        return;
    }
    let mut rect = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    // SAFETY: a window of this process; plain queries and a clip.
    unsafe {
        if GetClientRect(hwnd, &mut rect) == 0 {
            return;
        }
        let mut tl = POINT { x: rect.left, y: rect.top };
        let mut br = POINT { x: rect.right, y: rect.bottom };
        if ClientToScreen(hwnd, &mut tl) == 0 || ClientToScreen(hwnd, &mut br) == 0 || br.x - tl.x <= 4 || br.y - tl.y <= 4 {
            return;
        }
        let clip = RECT { left: tl.x + 1, top: tl.y + 1, right: br.x - 1, bottom: br.y - 1 };
        ClipCursor(&clip);
    }
}

fn raw_thread_enabled() -> bool {
    !matches!(
        std::env::var("LARP_MOUSE_RAW_THREAD").ok().as_deref().map(str::trim),
        Some("0" | "off" | "OFF" | "false" | "FALSE" | "no" | "NO")
    )
}

unsafe extern "system" fn raw_wndproc(
    hwnd: *mut std::ffi::c_void,
    msg: u32,
    wparam: usize,
    lparam: isize,
) -> isize {
    use windows_sys::Win32::UI::WindowsAndMessaging::{DefWindowProcW, WM_INPUT};
    if msg == WM_INPUT && CAPTURED.load(Ordering::Relaxed) {
        raw_input(lparam);
    }
    // SAFETY: Win32 requires DefWindowProcW on WM_INPUT so the system frees the input buffer.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// Spawns a dedicated `HWND_MESSAGE` thread receiving mouse `WM_INPUT` via
/// `RIDEV_INPUTSINK` so raw mouse reports accumulate in real time (1000 Hz+)
/// instead of being batched behind the title's once-per-frame `PeekMessageA`
/// pump (which caused periodic zero-delta stalls and double-delta camera jumps
/// at locked frame rates). About once a second it checks the mouse is still
/// registered to its window, and hands back to the game window path and exits
/// if another component registered it later.
fn start_raw_input_thread() {
    static STARTED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    if !raw_thread_enabled() {
        tracing::info!("mouse aiming: dedicated raw-input thread disabled (LARP_MOUSE_RAW_THREAD=0); using game window pump");
        return;
    }
    STARTED.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);
        let spawned = std::thread::Builder::new()
            .name("vodka-raw-mouse".into())
            .spawn(move || {
                use windows_sys::Win32::Foundation::ERROR_CLASS_ALREADY_EXISTS;
                use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
                use windows_sys::Win32::System::Threading::{
                    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL,
                };
                use windows_sys::Win32::UI::Input::{
                    RAWINPUTDEVICE, RIDEV_INPUTSINK, RegisterRawInputDevices,
                };
                use windows_sys::Win32::UI::WindowsAndMessaging::{
                    CreateWindowExW, DestroyWindow, DispatchMessageW, GetMessageW, HWND_MESSAGE,
                    KillTimer, MSG, RegisterClassExW, SetTimer, WM_TIMER, WNDCLASSEXW,
                };
                // SAFETY: raising this lightweight I/O thread avoids mouse jitter under heavy CPU load.
                unsafe {
                    SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);
                }
                let class_name: Vec<u16> = "VodkaRawMouseInput\0".encode_utf16().collect();
                // SAFETY: null requests the current executable's HMODULE.
                let hinstance = unsafe { GetModuleHandleW(std::ptr::null()) };
                let wc = WNDCLASSEXW {
                    cbSize: size_of::<WNDCLASSEXW>() as u32,
                    style: 0,
                    lpfnWndProc: Some(raw_wndproc),
                    cbClsExtra: 0,
                    cbWndExtra: 0,
                    hInstance: hinstance,
                    hIcon: std::ptr::null_mut(),
                    hCursor: std::ptr::null_mut(),
                    hbrBackground: std::ptr::null_mut(),
                    lpszMenuName: std::ptr::null(),
                    lpszClassName: class_name.as_ptr(),
                    hIconSm: std::ptr::null_mut(),
                };
                // SAFETY: valid WNDCLASSEXW with static wndproc and NUL-terminated class name.
                if unsafe { RegisterClassExW(&wc) } == 0 {
                    let err = std::io::Error::last_os_error();
                    if err.raw_os_error() != Some(ERROR_CLASS_ALREADY_EXISTS as i32) {
                        let _ = tx.send(Err(format!("RegisterClassExW failed: {err}")));
                        return;
                    }
                }
                // SAFETY: creates a hidden message-only window owned by this thread.
                let hwnd = unsafe {
                    CreateWindowExW(
                        0,
                        class_name.as_ptr(),
                        std::ptr::null(),
                        0,
                        0,
                        0,
                        0,
                        0,
                        HWND_MESSAGE,
                        std::ptr::null_mut(),
                        hinstance,
                        std::ptr::null(),
                    )
                };
                if hwnd.is_null() {
                    let err = std::io::Error::last_os_error();
                    let _ = tx.send(Err(format!("CreateWindowExW(HWND_MESSAGE) failed: {err}")));
                    return;
                }
                // SAFETY: the timer posts WM_TIMER to this thread's own window.
                if unsafe { SetTimer(hwnd, RAW_OWNER_TIMER, RAW_OWNER_CHECK_MS, None) } == 0 {
                    let err = std::io::Error::last_os_error();
                    // SAFETY: the window belongs to this thread.
                    unsafe { DestroyWindow(hwnd) };
                    let _ = tx.send(Err(format!("SetTimer failed: {err}")));
                    return;
                }
                let rid = RAWINPUTDEVICE {
                    usUsagePage: 0x01,
                    usUsage: 0x02,
                    dwFlags: RIDEV_INPUTSINK,
                    hwndTarget: hwnd,
                };
                // SAFETY: registers mouse raw input for this thread's message-only window.
                if unsafe { RegisterRawInputDevices(&rid, 1, size_of::<RAWINPUTDEVICE>() as u32) } == 0 {
                    let err = std::io::Error::last_os_error();
                    // SAFETY: this thread owns the timer and window.
                    unsafe {
                        KillTimer(hwnd, RAW_OWNER_TIMER);
                        DestroyWindow(hwnd);
                    }
                    let _ = tx.send(Err(format!("RegisterRawInputDevices failed: {err}")));
                    return;
                }
                RAW_THREAD_ACTIVE.store(true, Ordering::Release);
                let _ = tx.send(Ok(()));
                let mut msg: MSG = unsafe { std::mem::zeroed() };
                // SAFETY: blocking message loop dedicated solely to our hidden raw-input window.
                while unsafe { GetMessageW(&mut msg, hwnd, 0, 0) } > 0 {
                    if msg.message == WM_TIMER && msg.wParam == RAW_OWNER_TIMER {
                        if !raw_mouse_still_ours(hwnd) {
                            break;
                        }
                        continue;
                    }
                    unsafe { DispatchMessageW(&msg) };
                }
                // Force registration even if the game window had already taken
                // over during a slow startup of the dedicated thread.
                RAW_WINDOW.store(0, Ordering::Relaxed);
                RAW_THREAD_ACTIVE.store(false, Ordering::Release);
                // SAFETY: our own timer and window, on the thread that made them. Here
                // another component took the mouse (or GetMessageW failed); either way
                // `window_message` now registers it on the game window as needed.
                unsafe {
                    KillTimer(hwnd, RAW_OWNER_TIMER);
                    DestroyWindow(hwnd);
                }
            });
        match spawned {
            Ok(_) => match rx.recv_timeout(std::time::Duration::from_millis(500)) {
                Ok(Ok(())) => {
                    tracing::info!(
                        "mouse aiming: dedicated raw-input thread active (decoupled from game window pump)"
                    );
                }
                Ok(Err(why)) => {
                    tracing::warn!(
                        why,
                        "mouse aiming: dedicated raw-input thread unavailable; falling back to game window pump"
                    );
                }
                Err(_) => {
                    tracing::warn!(
                        "mouse aiming: dedicated raw-input thread timed out starting; falling back to game window pump"
                    );
                }
            },
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    "mouse aiming: could not spawn raw-input thread; falling back to game window pump"
                );
            }
        }
    });
}

/// Where the process's mouse raw input (generic desktop page 1, usage 2) goes,
/// relative to the raw-input thread's window.
#[derive(Debug, PartialEq, Eq)]
enum MouseOwner {
    Ours,
    /// Another window (its handle; 0: no target, the input follows the focus).
    Other(usize),
    /// No registration for the mouse at all.
    Unregistered,
}

fn mouse_owner(devices: &[windows_sys::Win32::UI::Input::RAWINPUTDEVICE], ours: *mut std::ffi::c_void) -> MouseOwner {
    match devices.iter().find(|d| d.usUsagePage == 0x01 && d.usUsage == 0x02) {
        Some(d) if d.hwndTarget == ours => MouseOwner::Ours,
        Some(d) => MouseOwner::Other(d.hwndTarget as usize),
        None => MouseOwner::Unregistered,
    }
}

/// The process's raw-input registrations (`None`: could not be read).
fn registered_raw_devices() -> Option<Vec<windows_sys::Win32::UI::Input::RAWINPUTDEVICE>> {
    use windows_sys::Win32::Foundation::ERROR_INSUFFICIENT_BUFFER;
    use windows_sys::Win32::UI::Input::{GetRegisteredRawInputDevices, RAWINPUTDEVICE};
    let mut list = vec![RAWINPUTDEVICE::default(); 8];
    for _ in 0..3 {
        let mut count = list.len() as u32;
        // SAFETY: `list` has room for `count` entries of the size given.
        let got = unsafe { GetRegisteredRawInputDevices(list.as_mut_ptr(), &mut count, size_of::<RAWINPUTDEVICE>() as u32) };
        if got != u32::MAX {
            list.truncate(got as usize);
            return Some(list);
        }
        let short = std::io::Error::last_os_error().raw_os_error() == Some(ERROR_INSUFFICIENT_BUFFER as i32);
        if !short || count as usize <= list.len() {
            return None;
        }
        list.resize(count as usize, RAWINPUTDEVICE::default());
    }
    None
}

fn window_class(hwnd: usize) -> String {
    use windows_sys::Win32::UI::WindowsAndMessaging::GetClassNameW;
    let mut buf = [0u16; 128];
    // SAFETY: a plain query into a local buffer; a stale handle just fails (0).
    let n = unsafe { GetClassNameW(hwnd as *mut std::ffi::c_void, buf.as_mut_ptr(), buf.len() as i32) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

/// Windows keeps one raw mouse target per process. Only stop the thread
/// after a successful query confirms the registration changed. The game
/// window can then take over without a registration fight on every timer.
fn raw_mouse_still_ours(ours: *mut std::ffi::c_void) -> bool {
    let Some(devices) = registered_raw_devices() else { return true };
    match mouse_owner(&devices, ours) {
        MouseOwner::Ours => return true,
        MouseOwner::Other(0) => tracing::warn!(
            "mouse aiming: another component took the raw mouse input (registered without a target window); the dedicated raw-input thread stops, falling back to game window pump"
        ),
        MouseOwner::Other(hwnd) => tracing::warn!(
            target_window = format_args!("{hwnd:#x}"),
            class = %window_class(hwnd),
            "mouse aiming: another component took the raw mouse input; the dedicated raw-input thread stops, falling back to game window pump"
        ),
        MouseOwner::Unregistered => tracing::warn!(
            "mouse aiming: the raw mouse input was unregistered by another component; the dedicated raw-input thread stops, falling back to game window pump"
        ),
    }
    false
}

/// A window message for the look: when the dedicated raw-input thread is not
/// active, raw input is registered on the game window and `WM_INPUT` counts are
/// gathered while captured. Every message goes on to the window.
pub fn window_message(hwnd: *mut std::ffi::c_void, message: u32, lparam: isize) {
    use windows_sys::Win32::UI::WindowsAndMessaging::WM_INPUT;
    if !installed() || hwnd.is_null() || RAW_THREAD_ACTIVE.load(Ordering::Acquire) {
        return;
    }
    // The window with the focus (the title's or the one shown in), on its
    // own thread; again only when the focus moves to another of ours.
    // SAFETY: a plain query.
    let foreground = unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow() };
    if foreground == hwnd && RAW_WINDOW.swap(hwnd as usize, Ordering::Relaxed) != hwnd as usize {
        register_raw(hwnd);
    }
    if message == WM_INPUT && CAPTURED.load(Ordering::Relaxed) {
        raw_input(lparam);
    }
}

fn register_raw(hwnd: *mut std::ffi::c_void) {
    use windows_sys::Win32::UI::Input::{RAWINPUTDEVICE, RegisterRawInputDevices};
    // The mouse (generic desktop page, usage 2), its messages to `hwnd`.
    let rid = RAWINPUTDEVICE { usUsagePage: 0x01, usUsage: 0x02, dwFlags: 0, hwndTarget: hwnd };
    // SAFETY: one device entry for a window of this process, on its thread.
    if unsafe { RegisterRawInputDevices(&rid, 1, size_of::<RAWINPUTDEVICE>() as u32) } == 0 {
        tracing::warn!(error = %std::io::Error::last_os_error(), "mouse aiming: raw mouse input not registered");
    } else {
        tracing::info!("mouse aiming: raw mouse input registered on the game window");
    }
}

fn raw_input(lparam: isize) {
    use windows_sys::Win32::UI::Input::{
        GetRawInputData, HRAWINPUT, MOUSE_MOVE_ABSOLUTE, RAWINPUT, RAWINPUTHEADER, RID_INPUT, RIM_TYPEMOUSE,
    };
    let mut buf = [0u64; 8];
    let mut size = size_of_val(&buf) as u32;
    // SAFETY: a buffer as large as a mouse's RAWINPUT (48 bytes on x64).
    let read = unsafe {
        GetRawInputData(lparam as HRAWINPUT, RID_INPUT, buf.as_mut_ptr().cast(), &mut size, size_of::<RAWINPUTHEADER>() as u32)
    };
    if read == u32::MAX || (read as usize) < size_of::<RAWINPUTHEADER>() {
        return;
    }
    // SAFETY: aligned, and at least the header was read.
    let raw = unsafe { &*(buf.as_ptr() as *const RAWINPUT) };
    if raw.header.dwType != RIM_TYPEMOUSE {
        return;
    }
    // SAFETY: a mouse's input.
    let mouse = unsafe { &raw.data.mouse };
    // Relative motion only (a tablet's absolute positions are left out).
    if mouse.usFlags & MOUSE_MOVE_ABSOLUTE as u16 == 0 {
        if mouse.lLastX != 0 || mouse.lLastY != 0 {
            crate::vehicle::note_mouse_motion();
        }
        // Require at least 4 raw counts in a single packet so nudging the desk
        // does not switch live prompts back to keyboard/mouse.
        if mouse.lLastX.saturating_abs().saturating_add(mouse.lLastY.saturating_abs()) >= 4 {
            crate::modules::gameinput::note_input(crate::modules::gameinput::LastInput::KeyboardMouse);
        }
        if STICK_ROUTED.load(Ordering::Relaxed) {
            STICK_DELTA.add(mouse.lLastX, mouse.lLastY);
        } else {
            RAW_DELTA.add(mouse.lLastX, mouse.lLastY, now_us());
        }
    }
}

/// Whether a HUD component of `hash` shows, in the HUD manager's sorted
/// table (`entries`, `count` 16-byte entries), as the title's
/// `0x1452295a0` judges it.
///
/// # Safety
/// `entries` points at `count` entries of the live table.
unsafe fn hud_comp_visible(base: usize, entries: u64, count: usize, hash: u32) -> bool {
    let (mut lo, mut hi) = (0usize, count);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let entry = entries + (mid * 16) as u64;
        // SAFETY: inside the table (the caller).
        let entry_hash = unsafe { (entry as *const u32).read_unaligned() };
        match entry_hash.cmp(&hash) {
            std::cmp::Ordering::Less => lo = mid + 1,
            std::cmp::Ordering::Greater => hi = mid,
            std::cmp::Ordering::Equal => {
                // SAFETY: pointers checked before each read.
                unsafe {
                    let comp = ((entry + 8) as *const u64).read_unaligned();
                    if !ptr_ok(comp) {
                        return false;
                    }
                    let vtbl = (comp as *const u64).read_unaligned();
                    if !ptr_ok(vtbl) || ((vtbl + 0x28) as *const u64).read_unaligned() != (base + HUD_STD_STATE_VFN) as u64 {
                        return false;
                    }
                    if ((comp + 0x3a) as *const u8).read() != 2 || ((comp + 0x38) as *const u16).read_unaligned() != 0 {
                        return false;
                    }
                    let vis = ((comp + 0x34) as *const u32).read_unaligned();
                    return (vis & 2) != 0 || (vis & 1) == 0;
                }
            }
        }
    }
    false
}

/// The HUD manager's table: (entries, count), where it reads.
///
/// # Safety
/// `base` is the title's image of [`BUILD`].
unsafe fn hud_table(base: usize) -> Option<(u64, usize)> {
    // SAFETY: the image's data (the caller), pointers checked.
    unsafe {
        let mgr = ((base + UI_HUD_MGR) as *const u64).read_unaligned();
        if !ptr_ok(mgr) {
            return None;
        }
        let entries = ((mgr + 0x20) as *const u64).read_unaligned();
        let count = ((mgr + 0x28) as *const u16).read_unaligned() as usize;
        ((1..=4096).contains(&count) && ptr_ok(entries)).then_some((entries, count))
    }
}

/// The weapon / equipment / radio wheel shows (and no pause or shop menu).
pub fn radial_wheel_active() -> bool {
    let base = BASE.load(Ordering::Acquire);
    if base == 0 || map_active() {
        return false;
    }
    // SAFETY: `BASE` is set only for the image of [`BUILD`].
    unsafe {
        let byte = |rva: usize| *((base + rva) as *const u8);
        if byte(UI_FRONTEND_ACTIVE) != 0
            || byte(USER_PAUSE) != 0
            || byte(MENU_PAUSE) != 0
            || byte(SYS_PAUSE) != 0
            || ((base + LOCAL_PLAYER) as *const u64).read_unaligned() == 0
        {
            return false;
        }
        let Some((entries, count)) = hud_table(base) else { return false };
        if hud_comp_visible(base, entries, count, HUD_PAUSE_MENU) || hud_comp_visible(base, entries, count, HUD_SHOP_MENU) {
            return false;
        }
        hud_comp_visible(base, entries, count, HUD_QUICK_SELECT)
    }
}

/// Why the mouse is not the look's now, of the title's screens: frontend,
/// pause, no player yet, the pause or shop menu, a modal; `None` in the
/// world (the weapon wheel included).
pub fn menu_or_paused() -> Option<&'static str> {
    let state = read_menu_or_paused();
    if BASE.load(Ordering::Acquire) != 0 {
        larp_gpu::portable::menu(state);
    }
    state
}

fn read_menu_or_paused() -> Option<&'static str> {
    let base = BASE.load(Ordering::Acquire);
    if base == 0 {
        return None;
    }
    if map_active() {
        return Some("map");
    }
    // SAFETY: `BASE` is set only for the image of [`BUILD`].
    unsafe {
        let byte = |rva: usize| *((base + rva) as *const u8);
        if byte(UI_FRONTEND_ACTIVE) != 0 {
            return Some("frontend");
        }
        if byte(USER_PAUSE) != 0 {
            return Some("user_pause");
        }
        if byte(MENU_PAUSE) != 0 {
            return Some("menu_pause");
        }
        if byte(SYS_PAUSE) != 0 {
            return Some("sys_pause");
        }
        if ((base + LOCAL_PLAYER) as *const u64).read_unaligned() == 0 {
            return Some("no_local_player");
        }
        if let Some((entries, count)) = hud_table(base) {
            if hud_comp_visible(base, entries, count, HUD_PAUSE_MENU) {
                return Some("pause_menu");
            }
            if hud_comp_visible(base, entries, count, HUD_SHOP_MENU) {
                return Some("shop_menu");
            }
            if hud_comp_visible(base, entries, count, HUD_QUICK_SELECT) {
                return None;
            }
        }
        if ((base + EXTRA_PAUSE) as *const u32).read_unaligned() != 0 {
            return Some("extra_pause");
        }
        let modal = ((base + UI_MODAL_MGR) as *const u64).read_unaligned();
        if ptr_ok(modal) && ((modal + 0x14) as *const u32).read_unaligned() != 0 {
            return Some("modal");
        }
    }
    None
}

// ---- The map and the menus (Darner's map and fwui hooks) ----

const MAP_MGR: usize = 0x074f_c260;
const MAP_INPUT_HANDLER_VTABLE: usize = 0x061b_ae50;
const MAP_UPDATE_ENTRY: usize = 0x0232_2ea0;
const MAP_UPDATE_PROLOGUE: [u8; 8] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54];
const MAP_BIND_INPUT: usize = 0x0232_3df0;
const MAP_BIND_PROLOGUE: [u8; 7] = [0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x40];
const MAP_UNBIND_INPUT: usize = 0x0232_2a20;
const MAP_UNBIND_PROLOGUE: [u8; 5] = [0x56, 0x48, 0x83, 0xec, 0x20];
const MAP_UNBIND_CHECK: [u8; 10] = [0x56, 0x48, 0x83, 0xec, 0x20, 0x48, 0x83, 0x79, 0x48, 0x00];
const MAP_DTOR_ENTRY: usize = 0x0232_2dc0;
const MAP_DTOR_PROLOGUE: [u8; 6] = [0x56, 0x57, 0x48, 0x83, 0xec, 0x28];
const MAP_GET_CAM_SITE: usize = 0x0232_2ec3;
const MAP_GET_CAM_TARGET: usize = 0x0232_4020;
const MAP_CENTER_CURSOR_SITE: usize = 0x0232_3392;
const MAP_ADD_TARGET_DELTA: usize = 0x022d_aac0;
const MAP_ADD_TARGET_DELTA_PROLOGUE: [u8; 5] = [0x56, 0x48, 0x83, 0xec, 0x60];
const MAP_ZOOM_STEP_PIVOT: usize = 0x022d_af20;
const MAP_ZOOM_STEP_PIVOT_PROLOGUE: [u8; 12] = [0x48, 0x83, 0xec, 0x28, 0x48, 0x83, 0xb9, 0xc0, 0x01, 0x00, 0x00, 0x00];
const MAP_SCREEN_NORM_TO_WORLD: usize = 0x022d_a8c0;
const MAP_SCREEN_NORM_TO_WORLD_PROLOGUE: [u8; 8] = [0x56, 0x48, 0x83, 0xec, 0x30, 0x48, 0x89, 0xce];
const MAP_SET_INTERIOR_MODE: usize = 0x022d_a980;
const MAP_SET_INTERIOR_MODE_PROLOGUE: [u8; 8] = [0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x20, 0x48];
const MAP_ON_DRAG_POST: usize = 0x022c_9be0;
const MAP_ON_DRAG_POST_PROLOGUE: [u8; 8] = [0x56, 0x48, 0x83, 0xec, 0x40, 0xc4, 0xe2, 0x79];
const MAP_SET_CURSOR_NORM: usize = 0x0232_46d0;
const MAP_SET_CURSOR_NORM_PROLOGUE: [u8; 8] = [0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x50, 0xc5];
const MAP_INIT_CURSOR: usize = 0x0232_4060;
const MAP_INIT_CURSOR_PROLOGUE: [u8; 8] = [0x56, 0x57, 0x48, 0x83, 0xec, 0x48, 0x48, 0x89];
const MAP_SET_CURSOR_ACTIVE: usize = 0x0232_40c0;
const MAP_SET_CURSOR_ACTIVE_PROLOGUE: [u8; 8] = [0x48, 0x81, 0xc1, 0x59, 0x01, 0x00, 0x00, 0x45];
const MAP_MARK_PANNED: usize = 0x0232_4120;
const MAP_MARK_PANNED_PROLOGUE: [u8; 8] = [0x38, 0x91, 0x5b, 0x01, 0x00, 0x00, 0x75, 0x01];
const MAP_MGR_RESET_IDLE: usize = 0x022d_dfc0;
const MAP_MGR_RESET_IDLE_PROLOGUE: [u8; 8] = [0xc7, 0x81, 0xb8, 0x04, 0x00, 0x00, 0x00, 0x00];
/// The map counts as open this long after its handler last updated.
const MAP_UPDATE_STALE_US: u64 = 250_000;
/// Map drag: Darner's default 2.5, at which the map follows the cursor 1:1.
const MAP_DRAG_SENS: f32 = 2.5;

const UI_SCREENS_LOOP: usize = 0x022b_f310;
const UI_SCREENS_LOOP_PROLOGUE: [u8; 7] = [0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x20];
const FWUI_GET_BOUNDS: usize = 0x0108_abf0;
const FWUI_GET_BOUNDS_PROLOGUE: [u8; 8] = [0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x40, 0x48];
const FWUI_IS_FOCUSABLE_1: usize = 0x0232_f250;
const FWUI_IS_FOCUSABLE_1_PROLOGUE: [u8; 8] = [0x56, 0x57, 0x48, 0x83, 0xec, 0x28, 0x48, 0x8d];
const FWUI_IS_FOCUSABLE_2: usize = 0x02a2_95f0;
const FWUI_IS_FOCUSABLE_2_PROLOGUE: [u8; 8] = [0x56, 0x57, 0x48, 0x83, 0xec, 0x28, 0x48, 0x8d];
const FWUI_DYN_LIST_WIDGET: usize = 0x008e_84e0;
const FWUI_DYN_LIST_WIDGET_PROLOGUE: [u8; 8] = [0x56, 0x57, 0x48, 0x83, 0xec, 0x28, 0x48, 0x8d];
const FWUI_LIST_ITEM_ID0: usize = 0x02a2_bc50;
const FWUI_LIST_ITEM_ID0_PROLOGUE: [u8; 8] = [0x56, 0x57, 0x48, 0x83, 0xec, 0x28, 0x89, 0xd6];
const FWUI_CTRL_PROCESS_FOCUS: usize = 0x0232_e580;
const FWUI_CTRL_PROCESS_FOCUS_PROLOGUE: [u8; 8] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57];
const FWUI_CTRL_SET_TARGET: usize = 0x0232_f300;
const FWUI_CTRL_SET_TARGET_PROLOGUE: [u8; 8] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54];
const FWUI_MGR_PROCESS_FOCUS: usize = 0x02a2_8670;
const FWUI_MGR_PROCESS_FOCUS_PROLOGUE: [u8; 8] = [0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53];
const FWUI_MGR_SET_TARGET: usize = 0x02a2_8820;
const FWUI_MGR_SET_TARGET_PROLOGUE: [u8; 8] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57];

static MAP_CAM_AFTER: AtomicUsize = AtomicUsize::new(0);
static LIVE_MAP_HANDLER: AtomicUsize = AtomicUsize::new(0);
static LIVE_MAP_CAM: AtomicUsize = AtomicUsize::new(0);
static LAST_MAP_UPDATE_US: AtomicU64 = AtomicU64::new(0);
static MAP_HOOKED: AtomicBool = AtomicBool::new(false);
static MAP_ZOOM_HOOKED: AtomicBool = AtomicBool::new(false);
static MAP_HELPERS_OK: AtomicBool = AtomicBool::new(false);
static MAP_RAYCAST_OK: AtomicBool = AtomicBool::new(false);
static LOGGED_MAP: AtomicBool = AtomicBool::new(false);
/// The menus' and the map's mouse is on (`MenuMouse`, its hooks tried).
static MENUS_ON: AtomicBool = AtomicBool::new(false);

thread_local! {
    /// Active `get_map_cam` calls from the map's update on this thread: the real return.
    static MAP_CAM_CALLS: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
}

use crate::modules::gameinput::menumouse::{self as mm, UiMode};

/// What the mouse is for now: the map, a menu, or the world (also with F10
/// open, or without the hooks).
pub(crate) fn pad_screens_supported() -> bool {
    BASE.load(Ordering::Acquire) != 0
}

pub(crate) fn pad_gameplay() -> bool {
    menu_or_paused().is_none()
}

pub fn ui_mode() -> UiMode {
    if !MENUS_ON.load(Ordering::Relaxed) || crate::modules::gameinput::f10_open() {
        return UiMode::None;
    }
    if map_active() {
        return UiMode::Map;
    }
    if menu_or_paused().is_some() { UiMode::Menu } else { UiMode::None }
}

/// The wheel zooms the map about the cursor (else the triggers zoom it).
pub fn map_zoom_hooked() -> bool {
    MAP_ZOOM_HOOKED.load(Ordering::Relaxed)
}

/// The open map's camera pointer, or `0` when the map is closed (fallback for `mapmark`).
pub(crate) fn live_map_camera() -> usize {
    if map_active() { LIVE_MAP_CAM.load(Ordering::Acquire) } else { 0 }
}

fn image_bytes(base: usize, rva: usize, n: usize) -> &'static [u8] {
    // SAFETY: inside the image of [`BUILD`] (its offsets).
    unsafe { std::slice::from_raw_parts((base + rva) as *const u8, n) }
}

#[repr(C, align(16))]
#[derive(Clone, Copy, Default)]
struct Vec4([f32; 4]);

#[repr(C)]
struct HitTarget {
    widget: u64,
    slot_idx: i32,
    sub_idx: i32,
    item_id0: i32,
    item_id1: i32,
}

impl HitTarget {
    fn widget(widget: u64) -> Self {
        Self { widget, slot_idx: -1, sub_idx: -1, item_id0: -1, item_id1: -1 }
    }
}

unsafe fn widget_from_holder(holder: u64) -> Option<u64> {
    if !ptr_ok(holder) {
        return None;
    }
    // SAFETY: a widget holder (`0x14530dc70` reads `+0x10`).
    let w = unsafe { ((holder + 0x10) as *const u64).read_unaligned() };
    ptr_ok(w).then_some(w)
}

unsafe fn widget_visible(w: u64) -> bool {
    if !ptr_ok(w) {
        return false;
    }
    // SAFETY: an `fwuiWidget`; as `0x14530e200` reads its visibility.
    unsafe {
        ptr_ok((w as *const u64).read_unaligned())
            && ((w + 0x148) as *const u32).read_unaligned() & 0x400 == 0
            && ((w + 0x153) as *const u8).read() == 1
            && ((w + 0x155) as *const u8).read() == 1
    }
}

unsafe fn map_handler_bound(base: usize, handler: u64) -> bool {
    if base == 0 || !ptr_ok(handler) {
        return false;
    }
    // SAFETY: checked pointer; the handler's vtable, its behaviour active
    // (`+0x3c`) and its input bound (`+0x48`).
    unsafe {
        (handler as *const u64).read_unaligned() == (base + MAP_INPUT_HANDLER_VTABLE) as u64
            && ((handler + 0x3c) as *const u8).read() != 0
            && ptr_ok(((handler + 0x48) as *const u64).read_unaligned())
    }
}

unsafe fn map_active_at(base: usize, handler: u64, cam: u64, recent: bool) -> bool {
    // SAFETY: the handler checked first; the camera a visible widget with a viewport.
    unsafe {
        if !recent || !map_handler_bound(base, handler) {
            return false;
        }
        let cam = if ptr_ok(cam) && cam & 0x0f == 0 {
            cam
        } else {
            match widget_from_holder(((handler + 0x30) as *const u64).read_unaligned()) {
                Some(c) => c,
                None => return false,
            }
        };
        widget_visible(cam) && ptr_ok(((cam + 0x1c0) as *const u64).read_unaligned())
    }
}

/// The title's map is open and updating.
pub fn map_active() -> bool {
    let base = BASE.load(Ordering::Acquire);
    if base == 0 || !MAP_HOOKED.load(Ordering::Relaxed) {
        return false;
    }
    let last = LAST_MAP_UPDATE_US.load(Ordering::Acquire);
    let recent = last != 0 && now_us().saturating_sub(last) <= MAP_UPDATE_STALE_US;
    // SAFETY: the image of [`BUILD`].
    unsafe {
        map_active_at(
            base,
            LIVE_MAP_HANDLER.load(Ordering::Acquire) as u64,
            LIVE_MAP_CAM.load(Ordering::Acquire) as u64,
            recent,
        )
    }
}

fn forget_map() {
    LIVE_MAP_HANDLER.store(0, Ordering::Release);
    LIVE_MAP_CAM.store(0, Ordering::Release);
    LAST_MAP_UPDATE_US.store(0, Ordering::Release);
    mm::set_map_cursor_active(false);
}

unsafe extern "C" fn map_update_entered(regs: *mut Regs) {
    // SAFETY: `callhook`'s saved registers.
    let handler = unsafe { (*regs).rcx };
    let base = BASE.load(Ordering::Acquire);
    // SAFETY: checked pointers.
    unsafe {
        if base == 0
            || !ptr_ok(handler)
            || (handler as *const u64).read_unaligned() != (base + MAP_INPUT_HANDLER_VTABLE) as u64
        {
            return;
        }
        if map_handler_bound(base, handler) {
            LIVE_MAP_HANDLER.store(handler as usize, Ordering::Release);
            LAST_MAP_UPDATE_US.store(now_us().max(1), Ordering::Release);
        } else if LIVE_MAP_HANDLER.load(Ordering::Relaxed) == handler as usize {
            forget_map();
        }
    }
}

unsafe extern "C" fn map_bind_entered(regs: *mut Regs) {
    // SAFETY: `callhook`'s saved registers.
    let handler = unsafe { (*regs).rcx };
    let base = BASE.load(Ordering::Acquire);
    // SAFETY: checked pointers.
    unsafe {
        if !map_handler_bound(base, handler) {
            return;
        }
        LIVE_MAP_HANDLER.store(handler as usize, Ordering::Release);
        LAST_MAP_UPDATE_US.store(now_us().max(1), Ordering::Release);
        if let Some(cam) = widget_from_holder(((handler + 0x30) as *const u64).read_unaligned())
            && cam & 0x0f == 0
        {
            LIVE_MAP_CAM.store(cam as usize, Ordering::Release);
        }
    }
}

unsafe extern "C" fn map_unbound(regs: *mut Regs) {
    // SAFETY: `callhook`'s saved registers.
    let handler = unsafe { (*regs).rcx as usize };
    if handler != 0 && LIVE_MAP_HANDLER.load(Ordering::Acquire) == handler {
        forget_map();
    }
}

/// The map re-centres its cursor (`call MAP_SET_CURSOR_NORM` at
/// `0x142323392`): to the mouse's, while the mouse has the map.
unsafe extern "C" fn map_center_cursor_before(regs: *mut Regs) {
    if ui_mode() != UiMode::Map || !mm::map_cursor_active() || mm::map_panel() {
        return;
    }
    // SAFETY: `callhook`'s saved registers.
    let regs = unsafe { &*regs };
    let base = BASE.load(Ordering::Acquire);
    if base == 0 || !ptr_ok(regs.rcx) || !ptr_ok(regs.rdx) {
        return;
    }
    // SAFETY: `rdx` the call's cursor buffer (`[f32; 4]` on its stack).
    unsafe {
        (regs.rdx as *mut [f32; 2]).write_unaligned(mm::cursor_norm());
        if MAP_HELPERS_OK.load(Ordering::Relaxed) && ((regs.rcx + 0x159) as *const u8).read() == 0 {
            let set_active: unsafe extern "C" fn(u64, u8) = std::mem::transmute(base + MAP_SET_CURSOR_ACTIVE);
            set_active(regs.rcx, 1);
        }
    }
}

unsafe extern "C" fn map_get_cam_before(regs: *mut Regs) {
    // SAFETY: `callhook`'s saved registers and return slot.
    let regs = unsafe { &mut *regs };
    MAP_CAM_CALLS.with(|c| c.borrow_mut().push(regs.ret));
    regs.ret = MAP_CAM_AFTER.load(Ordering::Relaxed) as u64;
}

unsafe fn ensure_map_cursor(base: usize, handler: u64) {
    if !MAP_HELPERS_OK.load(Ordering::Relaxed) {
        return;
    }
    // SAFETY: a live handler on the map's thread; as `0x1423237a6` starts its cursor.
    unsafe {
        if ((handler + 0x159) as *const u8).read() == 0 {
            let init: unsafe extern "C" fn(u64) = std::mem::transmute(base + MAP_INIT_CURSOR);
            let set_active: unsafe extern "C" fn(u64, u8) = std::mem::transmute(base + MAP_SET_CURSOR_ACTIVE);
            init(handler);
            set_active(handler, 1);
        }
    }
}

unsafe fn after_pan_or_zoom(base: usize, handler: u64, cam: u64) {
    if !MAP_HELPERS_OK.load(Ordering::Relaxed) {
        return;
    }
    // SAFETY: live handler and camera; the helpers' prologues checked.
    unsafe {
        ((cam + 0x48b) as *mut u8).write(2);
        let on_drag_post: unsafe extern "C" fn(u64) = std::mem::transmute(base + MAP_ON_DRAG_POST);
        on_drag_post(cam);
        let mgr = ((base + MAP_MGR) as *const u64).read_unaligned();
        if ptr_ok(mgr) {
            let reset_idle: unsafe extern "C" fn(u64) = std::mem::transmute(base + MAP_MGR_RESET_IDLE);
            reset_idle(mgr);
        }
        let mark_panned: unsafe extern "C" fn(u64, u8) = std::mem::transmute(base + MAP_MARK_PANNED);
        mark_panned(handler, 1);
    }
}

unsafe fn cancel_pan_lerp(cam: u64) {
    // SAFETY: a live camera.
    unsafe {
        if ((cam + 0x350) as *const u32).read_unaligned() != 0 {
            ((cam + 0x350) as *mut u32).write_unaligned(0);
            ((cam + 0x478) as *mut u32).write_unaligned(0);
        }
    }
}

/// A drag as the world's motion under the cursor: both cursor points cast
/// onto the map's plane.
unsafe fn drag_world_delta(base: usize, cam: u64, step: mm::DragStep) -> Option<[f32; 2]> {
    if !MAP_RAYCAST_OK.load(Ordering::Relaxed) || step.prev_norm == step.cur_norm {
        return None;
    }
    let safe = |p: [f32; 2]| (0.02..=0.98).contains(&p[0]) && (0.12..=0.98).contains(&p[1]);
    let (a, b) = if safe(step.prev_norm) && safe(step.cur_norm) {
        (step.prev_norm, step.cur_norm)
    } else {
        let dx = (step.cur_norm[0] - step.prev_norm[0]).clamp(-0.8, 0.8);
        let dy = (step.cur_norm[1] - step.prev_norm[1]).clamp(-0.7, 0.7);
        ([0.5 - 0.5 * dx, 0.5 - 0.5 * dy], [0.5 + 0.5 * dx, 0.5 + 0.5 * dy])
    };
    // SAFETY: a live camera; the cast's prologue checked.
    unsafe {
        let viewport = ((cam + 0x1c0) as *const u64).read_unaligned();
        let plane = ((cam + 0x308) as *const f32).read_unaligned();
        if !ptr_ok(viewport) || !plane.is_finite() {
            return None;
        }
        let to_world: unsafe extern "C" fn(u64, *const [f32; 4], f32, *mut [f32; 4]) -> u8 =
            std::mem::transmute(base + MAP_SCREEN_NORM_TO_WORLD);
        let (pa, pb) = (Vec4([a[0], a[1], 0.0, 0.0]), Vec4([b[0], b[1], 0.0, 0.0]));
        let (mut wa, mut wb) = (Vec4([f32::NAN; 4]), Vec4([f32::NAN; 4]));
        if to_world(viewport, &pa.0, plane, &mut wa.0) == 0 || to_world(viewport, &pb.0, plane, &mut wb.0) == 0 {
            return None;
        }
        let k = MAP_DRAG_SENS / 2.5;
        let (dx, dy) = ((wa.0[0] - wb.0[0]) * k, (wa.0[1] - wb.0[1]) * k);
        (dx.is_finite() && dy.is_finite() && (dx != 0.0 || dy != 0.0) && dx.hypot(dy) <= 8_000.0).then_some([dx, dy])
    }
}

/// Without the cast: pixels rotated by the map's heading over its zoom.
fn drag_pixels_delta(dx: i32, dy: i32, heading_deg: f32, zoom: f32) -> [f32; 2] {
    let (u, v) = (-(dx as f32), dy as f32);
    let zoom = if zoom.is_finite() && zoom > 0.05 { zoom } else { 1.0 };
    let (s, c) = if heading_deg.is_finite() { heading_deg.to_radians().sin_cos() } else { (0.0, 1.0) };
    let k = MAP_DRAG_SENS / zoom;
    [(u * c + v * s) * k, (v * c - u * s) * k]
}

unsafe extern "C" fn map_cam_returned(rax: u64, slot: *mut u64) {
    let Some(ret) = MAP_CAM_CALLS.with(|c| c.borrow_mut().pop()) else {
        crate::abort_lost_return("map_cam_returned");
    };
    // SAFETY: the stub's return-address slot.
    unsafe { *slot = ret };
    let base = BASE.load(Ordering::Acquire);
    let handler = LIVE_MAP_HANDLER.load(Ordering::Acquire) as u64;
    let cam = rax;
    // SAFETY: pointers checked before the map's state is read.
    if base == 0 || !ptr_ok(cam) || cam & 0x0f != 0 || !unsafe { map_active_at(base, handler, cam, true) } {
        let _ = (mm::take_drag(), mm::take_zoom_wheel());
        return;
    }
    LIVE_MAP_CAM.store(cam as usize, Ordering::Release);
    LAST_MAP_UPDATE_US.store(now_us().max(1), Ordering::Release);
    if !LOGGED_MAP.swap(true, Ordering::Relaxed) {
        tracing::info!("menu mouse: the map is open, its cursor follows the mouse");
    }
    if ui_mode() != UiMode::Map {
        let _ = (mm::take_drag(), mm::take_zoom_wheel());
        return;
    }
    // Opening: what is queued waits.
    // SAFETY: a live camera.
    if unsafe { ((cam + 0x450) as *const u32).read_unaligned() } != 0 {
        return;
    }
    let drag = mm::take_drag();
    let wheel = mm::take_zoom_wheel();
    if mm::map_panel() { return; }
    let follow = mm::map_cursor_active();
    if !follow && drag.is_none() && wheel == 0 {
        return;
    }
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: handler and camera live on this, the map's, thread; every
        // function called had its prologue checked at install.
        unsafe {
            if follow && MAP_HELPERS_OK.load(Ordering::Relaxed) {
                ensure_map_cursor(base, handler);
                // Not locked onto a blip or pulled toward one while the mouse points.
                ((cam + 0x48b) as *mut u8).write(2);
                let norm = mm::cursor_norm();
                let set_norm: unsafe extern "C" fn(u64, *const [f32; 2]) =
                    std::mem::transmute(base + MAP_SET_CURSOR_NORM);
                let set_active: unsafe extern "C" fn(u64, u8) = std::mem::transmute(base + MAP_SET_CURSOR_ACTIVE);
                set_norm(handler, &norm);
                set_active(handler, 1);
                mm::map_positioned(norm);
            }
            if let Some(step) = drag {
                ensure_map_cursor(base, handler);
                cancel_pan_lerp(cam);
                let delta = drag_world_delta(base, cam, step).unwrap_or_else(|| {
                    let heading = ((cam + 0x238) as *const f32).read_unaligned();
                    let zoom = ((cam + 0x314) as *const f32).read_unaligned();
                    drag_pixels_delta(step.dx_px, step.dy_px, heading, zoom)
                });
                if delta.iter().all(|d| d.is_finite()) && delta != [0.0, 0.0] {
                    let d = Vec4([delta[0], delta[1], 0.0, 0.0]);
                    let add: unsafe extern "C" fn(u64, *const [f32; 4]) -> u8 =
                        std::mem::transmute(base + MAP_ADD_TARGET_DELTA);
                    let _ = add(cam, &d.0);
                    after_pan_or_zoom(base, handler, cam);
                }
            }
            if wheel != 0 && MAP_ZOOM_HOOKED.load(Ordering::Relaxed) {
                ensure_map_cursor(base, handler);
                cancel_pan_lerp(cam);
                if ((cam + 0x3cc) as *const u8).read() != 0 {
                    // An interior's map: out of it on a wheel down (unless the title locks it).
                    let mgr = ((base + MAP_MGR) as *const u64).read_unaligned();
                    let locked = ptr_ok(mgr) && ((mgr + 0x486) as *const u8).read() != 0;
                    if wheel < 0 && !locked && MAP_HELPERS_OK.load(Ordering::Relaxed) {
                        let set_interior: unsafe extern "C" fn(u64, u8, u8) =
                            std::mem::transmute(base + MAP_SET_INTERIOR_MODE);
                        let set_active: unsafe extern "C" fn(u64, u8) =
                            std::mem::transmute(base + MAP_SET_CURSOR_ACTIVE);
                        set_interior(cam, 0, 1);
                        set_active(handler, 1);
                        after_pan_or_zoom(base, handler, cam);
                    }
                } else {
                    let factor = 1.24_f32.powf((wheel as f32 / 120.0).clamp(-12.0, 12.0));
                    if factor.is_finite() && factor > 0.0 {
                        let [x, y] = mm::cursor_norm();
                        let pivot = Vec4([x, y, 0.0, 0.0]);
                        let zoom: unsafe extern "C" fn(u64, f32, *const [f32; 4]) -> u8 =
                            std::mem::transmute(base + MAP_ZOOM_STEP_PIVOT);
                        let _ = zoom(cam, factor, &pivot.0);
                        after_pan_or_zoom(base, handler, cam);
                    }
                }
            }
        }
    });
}

unsafe fn focus_input_active(node: u64) -> bool {
    // SAFETY: checked pointers; as `0x14232f2f0`.
    unsafe {
        ptr_ok(node) && {
            let p = ((node + 0x48) as *const u64).read_unaligned();
            ptr_ok(p) && ((p + 0x20) as *const u8).read() != 0
        }
    }
}

unsafe fn top_root_widget(mut w: u64) -> u64 {
    for _ in 0..16 {
        // SAFETY: checked pointers; the parent at `+0x70`.
        let parent = unsafe { ((w + 0x70) as *const u64).read_unaligned() };
        if !ptr_ok(parent) || parent == w {
            break;
        }
        w = parent;
    }
    w
}

unsafe fn widget_bounds(base: usize, w: u64) -> Option<[f32; 4]> {
    let mut rect = Vec4::default();
    // SAFETY: a live widget; the prologue checked.
    unsafe {
        let get: unsafe extern "C" fn(u64, *mut [f32; 4]) = std::mem::transmute(base + FWUI_GET_BOUNDS);
        get(w, &mut rect.0);
    }
    (rect.0.iter().all(|v| v.is_finite()) && rect.0[2] > 1e-4 && rect.0[3] > 1e-4).then_some(rect.0)
}

/// The area of `rect` (x, y, w, h) if it holds the point.
fn rect_area_at(rect: [f32; 4], px: f32, py: f32) -> Option<f32> {
    let [x, y, w, h] = rect;
    const EPS: f32 = 0.001;
    (w > 0.0 && h > 0.0 && px >= x - EPS && px <= x + w + EPS && py >= y - EPS && py <= y + h + EPS)
        .then_some(w * h)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Hover {
    /// A focus controller's (`mgr == false`) or a focus manager's widget.
    Widget { mgr: bool, root: u64, widget: u64 },
    /// An item of a list.
    ListItem { mgr: bool, root: u64, list: u64, list_widget: u64, row: u64, id0: i32 },
}

/// The smallest under the cursor wins.
fn consider(best: &mut Option<(f32, Hover)>, area: f32, hover: Hover) {
    if area > 0.0 && best.is_none_or(|(a, _)| area < a) {
        *best = Some((area, hover));
    }
}

/// Highlight background vtable present as a direct child of selectable Pause and
/// Settings list rows on build `1.0.2.1` (Settings group headers and separators
/// omit it; focusing a header snaps list selection back to item 0).
const ROW_HIGHLIGHT_VTABLE: u64 = 0x061a_0f90;

/// Whether `r` lies entirely inside `clip` (with a 2 px tolerance); no clip = yes.
/// Prevents hovering a partially scrolled row at a list's edge from causing the
/// game to auto-scroll and oscillate between two rows under a still cursor.
fn rect_inside(r: [f32; 4], clip: Option<[f32; 4]>) -> bool {
    let Some([cx, cy, cw, ch]) = clip else { return true };
    let [x, y, w, h] = r;
    const SLACK: f32 = 2.0;
    x >= cx - SLACK && y >= cy - SLACK && x + w <= cx + cw + SLACK && y + h <= cy + ch + SLACK
}

fn child_header(base: usize, parent: u64, child: u64) -> Option<(u64, bool)> {
    let mut data = [0u8; 0x158];
    if !ui_snapshot(child, &mut data) { return None; }
    let vt = u64::from_le_bytes(data[..8].try_into().unwrap()).wrapping_sub(base as u64);
    if !(0x6000000..0x7000000).contains(&vt)
        || u64::from_le_bytes(data[0x70..0x78].try_into().unwrap()) != parent { return None; }
    Some((vt, data[0x149] & 4 == 0 && data[0x153] == 1 && data[0x155] == 1))
}

fn row_has_highlight(base: usize, row: u64) -> bool {
    let mut children = [0; 64];
    let n = ui_children(row, &mut children);
    children[..n].iter().any(|&c| child_header(base,row,c).is_some_and(|(vt,_)| vt == ROW_HIGHLIGHT_VTABLE))
}

unsafe fn hovered_list_item(
    base: usize,
    root: u64,
    px: f32,
    py: f32,
    depth: usize,
    clip: Option<[f32; 4]>,
) -> Option<(i32, f32, u64)> {
    // SAFETY: live widgets; the prologues checked.
    unsafe {
        if depth > 5 || !widget_visible(root) {
            return None;
        }
        let mut children = [0u64; 512];
        let count = ui_children(root, &mut children);
        if count == 0 { return None; }
        let dyn_list: unsafe extern "C" fn(u64) -> u64 = std::mem::transmute(base + FWUI_DYN_LIST_WIDGET);
        let item_id0: unsafe extern "C" fn(u64, i32) -> i32 = std::mem::transmute(base + FWUI_LIST_ITEM_ID0);
        let is_list = dyn_list(root) != 0 || (root as *const u64).read_unaligned() == base as u64 + 0x631ad00;
        // Only filter out non-highlight rows (Settings headers/separators) when the
        // list actually uses the selectable highlight child vtable; other lists keep
        // normal fallback hover behavior.
        let mut filter_highlight = false;
        let mut best: Option<(i32, f32, u64)> = None;
        for (i, &child) in children[..count].iter().enumerate() {
            let Some((vt,true)) = child_header(base,root,child) else { continue };
            if is_list && !filter_highlight && row_has_highlight(base, child) {
                filter_highlight = true;
                best = None;
            }
            // A list owns rows. A row owns text/icons, never interpret
            // those leaf payloads as another list (Progress page).
            if !is_list && matches!(vt,0x6311fe0|0x631b060|0x631ad00|0x63100a0)
                && let Some((id, area, row)) = hovered_list_item(base, child, px, py, depth + 1, clip)
                && best.is_none_or(|(_, a, _)| area < a)
            {
                best = Some((id, area, row));
            }
            if is_list
                && (!filter_highlight || row_has_highlight(base, child))
                && let Some(bounds) = widget_bounds(base, child)
                && rect_inside(bounds, clip)
                && let Some(area) = rect_area_at(bounds, px, py)
                && best.is_none_or(|(_, a, _)| area < a)
            {
                let id = item_id0(root, i as i32);
                if id != -1 {
                    best = Some((id, area, child));
                }
            }
        }
        best
    }
}

/// Walks a focus controller's (`mgr == false`) or a sibling focus
/// manager's tree for what is under the cursor; their layouts differ by a
/// few offsets.
#[allow(clippy::too_many_arguments)]
unsafe fn walk_focus(
    base: usize,
    mgr: bool,
    root: u64,
    node: u64,
    px: f32,
    py: f32,
    depth: usize,
    best: &mut Option<(f32, Hover)>,
) {
    let (children_at, count_at, list_at, focusable) =
        if mgr { (0x58, 0x60, 0x198, base + FWUI_IS_FOCUSABLE_2) } else { (0x60, 0x68, 0x1a8, base + FWUI_IS_FOCUSABLE_1) };
    // SAFETY: live focus nodes (checked as they are reached); prologues checked.
    unsafe {
        if depth > 6 || !focus_input_active(node) {
            return;
        }
        let focusable: unsafe extern "C" fn(u64) -> u8 = std::mem::transmute(focusable);
        let count = ((node + count_at) as *const u16).read_unaligned() as usize;
        let children = ((node + children_at) as *const u64).read_unaligned();
        if (1..=256).contains(&count) && ptr_ok(children) {
            let mut nodes = [0u64; 256];
            let n = snapshot_ptrs(children,count,&mut nodes);
            for &child in &nodes[..n] {
                if !ui_snapshot(child, &mut [0u8; 0x1b0]) || !focus_input_active(child) {
                    continue;
                }
                let Some(w) = widget_from_holder(((child + 0x30) as *const u64).read_unaligned()) else { continue };
                if !widget_visible(w) {
                    continue;
                }
                let sub = ((child + count_at) as *const u16).read_unaligned();
                if sub > 0 {
                    walk_focus(base, mgr, root, child, px, py, depth + 1, best);
                }
                // Both native predicates fetch the component table at widget+0x78.
                // See 0x2330b1b / 0x2a2b36b: RCX = holder->widget, not child.
                if focusable(w) == 0 {
                    continue;
                }
                if ((child + list_at) as *const u32).read_unaligned() != 0 {
                    let clip = widget_bounds(base, w);
                    if let Some((id0, area, row)) = hovered_list_item(base, w, px, py, 0, clip) {
                        consider(best, area, Hover::ListItem { mgr, root, list: child, list_widget: w, row, id0 });
                    }
                } else if sub == 0
                    && let Some(bounds) = widget_bounds(base, w)
                    && let Some(area) = rect_area_at(bounds, px, py)
                {
                    consider(best, area, Hover::Widget { mgr, root, widget: w });
                }
            }
        } else if ((node + list_at) as *const u32).read_unaligned() != 0
            && let Some(w) = widget_from_holder(((node + 0x30) as *const u64).read_unaligned())
            && widget_visible(w)
            && (focusable(w) != 0 || (w as *const u64).read_unaligned() == base as u64 + 0x631ad00)
            && let Some((id0, area, row)) = hovered_list_item(base, w, px, py, 0, widget_bounds(base, w))
        {
            consider(best, area, Hover::ListItem { mgr, root, list: node, list_widget: w, row, id0 });
        }
    }
}

// Leaf widgets can contain arbitrary payload at the offsets used by a
// container's child vector. Alignment alone does not validate that vector.
// Copy speculative reads on the input thread only, never on the render path.
fn ui_snapshot(addr: u64, bytes: &mut [u8]) -> bool {
    use windows_sys::Win32::System::{Diagnostics::Debug::ReadProcessMemory, Threading::GetCurrentProcess};
    if !ptr_ok(addr) || addr.checked_add(bytes.len() as u64).is_none() { return false; }
    let mut copied = 0;
    // SAFETY: valid destination slice, the OS probes the full source range.
    unsafe {
        ReadProcessMemory(GetCurrentProcess(), addr as *const _, bytes.as_mut_ptr().cast(),
            bytes.len(), &mut copied) != 0 && copied == bytes.len()
    }
}

fn ui_children(w: u64, out: &mut [u64]) -> usize {
    let mut meta = [0u8; 12];
    if !ptr_ok(w) || !ui_snapshot(w + 0x16c, &mut meta) { return 0; }
    let n = u32::from_le_bytes(meta[..4].try_into().unwrap()) as usize;
    let rows = u64::from_le_bytes(meta[4..].try_into().unwrap());
    if !(1..=out.len()).contains(&n) || rows & 7 != 0 { return 0; }
    snapshot_ptrs(rows,n,out)
}

fn snapshot_ptrs(rows:u64, n:usize, out:&mut [u64]) -> usize {
    if !(1..=out.len()).contains(&n) || rows & 7 != 0 { return 0; }
    // SAFETY: u64 accepts all bit patterns. Never expose a partial copy.
    let bytes = unsafe { std::slice::from_raw_parts_mut(out.as_mut_ptr().cast::<u8>(), n*8) };
    if ui_snapshot(rows, bytes) { n } else { 0 }
}

static TAB_READY: AtomicBool = AtomicBool::new(false);
static TAB_PREVIEW: AtomicU64 = AtomicU64::new(0);

// The title has already routed the tab command to the active screen.
// Replace only its adjacent destination with the clicked absolute index.
unsafe extern "C" fn tab_destination(regs: *mut Regs) {
    // SAFETY: checked call site supplies the live native strip in RCX.
    unsafe {
        let r = &mut *regs;
        let bar = r.rcx;
        let base = BASE.load(Ordering::Acquire) as u64;
        if !ptr_ok(bar) || (bar as *const u64).read_unaligned() != base + 0x63149a0 { return; }
        let from = ((bar + 0x33c) as *const u32).read_unaligned();
        if let Some(index) = mm::tab_target(bar, from, r.r8 as u8 != 0) {
            r.rdx = u64::from(index);
            tracing::info!(from,index,"fwui: native tab destination");
        }
    }
}

// Search only the focused option row, never a sibling or an inactive page.
unsafe fn option_part(base:usize,row:u64,depth:u8,budget:&mut usize,point:[f32;2])->Option<(u64,u32,[f32;4])>{
    if depth==0 || *budget==0 {return None}
    let mut kids=[0u64;64];
    let n=ui_children(row,&mut kids);
    for &child in kids[..n].iter().rev(){
        if *budget==0 {break}
        *budget-=1;
        let Some((vt,true))=child_header(base,row,child) else{continue};
        unsafe {
            let name=((child+0x134) as *const u32).read_unaligned();
            let k=match (vt,name) {
                (0x619f340,0x6ac69923)=>SLIDER,
                (0x6310470,0xafc38984)=>LEFT_ARROW,
                (0x6310470,0x0a81dbc8)=>RIGHT_ARROW,
                _=>0
            };
            if k!=0 && let Some(mut r)=widget_bounds(base,child){
                if k==SLIDER && let Some(rr)=widget_bounds(base,row) {r[1]=rr[1];r[3]=rr[3];}
                if rect_area_at(r,point[0],point[1]).is_some(){return Some((child,k,r))}
            }
            if matches!(vt,0x63100a0|0x631ad00|0x6310470)
                && let Some(found)=option_part(base,child,depth-1,budget,point){return Some(found)}
        }
    }
    None
}

pub(crate) fn strip_ready(bar:u64, index:u32)->bool {
    let mut data=[0u8;0x34e];
    ptr_ok(bar) && ui_snapshot(bar,&mut data)
        && u64::from_le_bytes(data[..8].try_into().unwrap())==BASE.load(Ordering::Acquire) as u64+0x63149a0
        && u32::from_le_bytes(data[0x33c..0x340].try_into().unwrap())==index
        && data[0x34d]==0 && data[0x153]==1 && data[0x155]==1
}

const PREV:u32=64;
const NEXT:u32=65;
const LEFT_ARROW:u32=66;
const RIGHT_ARROW:u32=67;
const SCROLL:u32=68;
const SLIDER:u32=69;

fn slider_target(x:f32,left:f32,width:f32,min:f32,max:f32)->Option<i32> {
    if !(width>0. && min.is_finite() && max.is_finite() && max>min && max-min<=100. && x.is_finite()) {return None}
    Some((min+((x-left)/width).clamp(0.,1.)*(max-min)).round() as i32)
}

fn scroll_target(top:f32,height:f32,content_y:f32,content_h:f32,y:f32,origin:Option<f32>,wheel:i32)->Option<f32>{
    let range=content_h-height;
    if !(height>0. && range>0.) {return None}
    let thumb=height*height/content_h;
    let current=((top-content_y)/range).clamp(0.,1.);
    let value=if let Some(start)=origin {
        let offset=start-top-current*(height-thumb);
        let grip=if (0.0..=thumb).contains(&offset) {offset} else {thumb*0.5};
        (y-top-grip)/(height-thumb)
    }else{current-wheel as f32*height*0.18/range};
    value.is_finite().then(||value.clamp(0.,1.))
}

// SAFETY: called synchronously with the live stats scroll view on its owner thread.
unsafe fn stats_scroll(base:usize,view:u64,p:mm::Pointer,y:f32,start:Option<f32>) {
    unsafe {
        let mut children=[0u64;64];
        if ui_children(view,&mut children)==0 || child_header(base,view,children[0])!=Some((0x631ad00,true)) {return}
        let Some([_,top,_,height])=widget_bounds(base,view) else{return};
        let Some([_,cy,_,ch])=widget_bounds(base,children[0]) else{return};
        let Some(value)=scroll_target(top,height,cy,ch,y,start,p.wheel) else{return};
        if image_bytes(base,0x2a3f070,10)!=[0x41,0x56,0x56,0x57,0x53,0x48,0x83,0xec,0x58,0xc5]
            || ((base+0x6311fe0+117*8) as *const usize).read_unaligned()!=base+0x2a3f070 {return}
        if mm::control(p,None,true) && (p.wheel!=0 || start.is_some()) {
            let set:unsafe extern "C" fn(u64,*const [f32;2],u8)->u8=std::mem::transmute(base+0x2a3f070);
            set(view,&[0.,value],0);
        }
    }
}

// Tab buttons live outside the focus stack. Follow only validated parent
// links. Stop at the strip rather than walking into unrelated leaf payloads.
unsafe fn tab_hit(base: usize, w: u64, depth: u8, budget: &mut usize, point: [f32; 2], paint: bool) -> Option<(u64, u32)> {
    if depth > 12 || *budget == 0 { return None; }
    *budget -= 1;
    // SAFETY: the root is owned by the active listener, all descendants
    // are checked against a snapshot and their parent before use.
    unsafe {
        let q = |p: u64| (p as *const u64).read_unaligned();
        let d = |p: u64| (p as *const u32).read_unaligned();
        let mut children = [0u64; 64];
        let count = ui_children(w, &mut children);
        let strip = q(w) == base as u64 + 0x631ad00 && d(w + 0x134) == 0x32806689;
        let mut hit = None;
        for (k,&row) in children[..count].iter().enumerate().rev() {
            if *budget == 0 { break; }
            let mut header = [0u8; 0x158];
            if !ui_snapshot(row, &mut header) { continue; }
            let parent = u64::from_le_bytes(header[0x70..0x78].try_into().unwrap());
            let vt = u64::from_le_bytes(header[..8].try_into().unwrap());
            if parent != w || !(0x6000000..0x7000000).contains(&vt.wrapping_sub(base as u64))
                || header[0x155] != 1 || header[0x153] != 1 { continue; }
            let name=d(row+0x134);
            let kind=match (vt-base as u64,name) {
                (0x619d8f0,0x5a57f344|0xeac1116f)=>PREV,
                (0x619d8f0,0x5cec01fd)=>NEXT,
                (0x6310470,0xd1258796) if q(w)==base as u64+0x63100a0 =>match d(w+0x134) {
                    0x171f7042=>LEFT_ARROW,0xe52b5357=>RIGHT_ARROW,_=>0
                },
                (0x6311fe0,0x586fe9b5)=>SCROLL,
                _=>0
            };
            if kind!=0 && widget_visible(row) && let Some(mut rect)=widget_bounds(base,row) {
                if kind==SCROLL {
                    for &sibling in &children[..count] {
                        if child_header(base,w,sibling)==Some((0x6310470,true)) && d(sibling+0x134)==0x418347ed
                            && let Some([sx,_,sw,_])=widget_bounds(base,sibling) {
                            rect[2]=rect[2].max(sx+sw-rect[0]);
                        }
                    }
                }
                if rect_area_at(rect,point[0],point[1]).is_some(){return Some((row,kind))}
            }
            if strip {
                if vt != base as u64 + 0x6314590 || !widget_visible(row) { continue; }
                let Some(bounds) = widget_bounds(base, row) else { continue };
                let inside = rect_area_at(bounds, point[0], point[1]).is_some();
                // Both ancestors were visited on this same stack.
                if depth < 2 { return None; }
                let bar = q(q(w + 0x70) + 0x70);
                if q(bar) == base as u64 + 0x63149a0 && widget_visible(bar)
                    && d(bar + 0x33c) < count as u32 && ptr_ok(q(bar + 0x330)) {
                    let index = k as u32;
                    if inside { hit = Some((bar,index)); }
                    if paint && d(bar + 0x33c) != index {
                        // The same property setter used by 0x2a2f040. Only
                        // touch a row rediscovered in this live strip.
                        let set: unsafe extern "C" fn(u64,u8) = std::mem::transmute(base + 0x2a2f190);
                        if inside && TAB_PREVIEW.load(Ordering::Relaxed) != row {
                            set(row, 1);
                            // A previous row may occur later in reverse order.
                        } else if !inside && TAB_PREVIEW.load(Ordering::Relaxed) == row {
                            set(row, 0);
                        }
                    }
                }
            } else if let Some(found) = tab_hit(base, row, depth + 1, budget, point, paint) {
                return Some(found);
            }
        }
        if strip && paint {
            TAB_PREVIEW.store(hit.map_or(0, |(_,k)| children[k as usize]), Ordering::Relaxed);
        }
        hit
    }
}

// The HUD component owns a vector of screen records. On b99f876b the
// active listener is embedded in each record. Never cache its address.
pub(crate) fn pointer_tick() {
    if !mm::pending() || ui_mode() == UiMode::None { return; }
    let base = BASE.load(Ordering::Acquire);
    if base == 0 { return; }
    // SAFETY: same title update as read_menu_or_paused. Restrict the walk
    // to the observed component layouts, checking parent links and types.
    unsafe {
        let Some((entries, count)) = hud_table(base) else { return };
        let q = |p: u64| (p as *const u64).read_unaligned();
        let d = |p: u64| (p as *const u32).read_unaligned();
        let b = base as u64;
        for hash in [0x40f57733, 0x72417e17, 0x8646b488, HUD_SHOP_MENU, HUD_PAUSE_MENU] {
            if ui_mode() == UiMode::Map && hash != 0x8646b488 { continue; }
            if !hud_comp_visible(base, entries, count, hash) { continue; }
            let mut lo = 0;
            let mut hi = count;
            while lo < hi {
                let mid = (lo + hi) / 2;
                let entry = entries + mid as u64 * 16;
                match d(entry).cmp(&hash) {
                    std::cmp::Ordering::Less => lo = mid + 1,
                    std::cmp::Ordering::Greater => hi = mid,
                    std::cmp::Ordering::Equal => {
                        let comp = q(entry + 8);
                        if !ptr_ok(comp) || ![b + 0x61bc950, b + 0x61bc450, b + 0x61b0250, b + 0x61bcb10].contains(&q(comp)) { return; }
                        let list = q(comp + 0x20);
                        if !ptr_ok(list) { return; }
                        let len = d(list);
                        let rows = q(list + 8);
                        if !(1..=64).contains(&len) || len > d(list + 4) || !ptr_ok(rows) { return; }
                        for j in (0..len).rev() {
                            let row = q(rows + 8 * u64::from(j));
                            if !ptr_ok(row) || q(row) != b + 0x61a96e0 || q(row + 16) != comp + 24 { continue; }
                            let owner = row + 0x30;
                            if q(owner) != b + 0x619e180 || (owner as *const u8).add(0x20).read() != 1 { continue; }
                            let depth = d(owner + 0x5c);
                            let stack = q(owner + 0x60);
                            if !(1..=64).contains(&depth) || depth > d(owner + 0x58) || !ptr_ok(stack) { continue; }
                            let page = q(stack + u64::from(depth - 1) * 8);
                            if !ptr_ok(page) { continue; }
                            if let Some(pointer) = mm::pointer() {
                                let root = q(owner + 16);
                                if matches!(hash, 0x40f57733 | 0x72417e17 | 0x8646b488) && ptr_ok(root) && widget_visible(root)
                                    && let Some([x,y,width,height]) = widget_bounds(base, root)
                                {
                                    let target = |[nx,ny]: [f32;2], paint| tab_hit(base, root, 0, &mut 512, [x+width*nx,y+height*ny], paint);
                                    if TAB_READY.load(Ordering::Acquire) && let Some((bar,index)) = target(pointer.pos,true) {
                                        let click = pointer.down.is_some_and(|down| down == pointer.pos || target(down,false) == Some((bar,index)));
                                        if index==SCROLL {
                                            let start=pointer.origin.filter(|&o|target(o,false)==Some((bar,index))).map(|o|y+height*o[1]);
                                            stats_scroll(base,bar,pointer,y+height*pointer.pos[1],start);
                                            return;
                                        }
                                        if index>=PREV {
                                            mm::control(pointer,click.then_some((matches!(index,NEXT|RIGHT_ARROW),index<=NEXT)),false);
                                            return;
                                        }
                                        let ready = (bar as *const u8).add(0x34d).read() == 0;
                                        mm::tab(pointer, bar, d(bar + 0x33c), index, click && ready,d(bar+0x134)==0x4be16962);
                                        return;
                                    }
                                }
                            }
                            ui_targets(d(page + 0x2c) as usize, q(page + 0x30));
                            return;
                        }
                        break;
                    }
                }
            }
        }
    }
}

unsafe extern "C" fn ui_screens_before(regs: *mut Regs) {
    if mm::pending() {
        unsafe { ui_targets((*regs).rcx as u32 as usize, (*regs).rdx) };
    }
}

fn ui_targets(count: usize, screens: u64) {
    static BUSY: AtomicBool = AtomicBool::new(false);
    if BUSY.swap(true, Ordering::Acquire) { return; }
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) { BUSY.store(false, Ordering::Release); }
    }
    let _reset = Reset;
    if ui_mode() == UiMode::None { return; }
    let Some(pointer) = mm::pointer() else { return };
    let base = BASE.load(Ordering::Acquire);
    if base == 0 || !(1..=64).contains(&count) || !ptr_ok(screens) {
        return;
    }
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the screens' live focus objects, checked as read; every
        // function called had its prologue checked at install.
        unsafe {
            static SEEN: AtomicBool = AtomicBool::new(false);
            if !SEEN.swap(true, Ordering::Relaxed) {
                tracing::info!(count, "fwui: processing pointer against live screens");
            }
            let hit = |[nx, ny]: [f32; 2]| {
                let mut best = None;
                let mut wrappers = [0u64;64];
                let n = snapshot_ptrs(screens,count,&mut wrappers);
                for &wrapper in &wrappers[..n] {
                    if !ui_snapshot(wrapper, &mut [0u8;16]) {
                        continue;
                    }
                    let kind = ((wrapper + 8) as *const u8).read();
                    let obj = (wrapper as *const u64).read_unaligned();
                    if kind > 1 || !ui_snapshot(obj, &mut [0u8; 0x1b0]) || !focus_input_active(obj) {
                        continue;
                    }
                    let Some(root_w) = widget_from_holder(((obj + 0x30) as *const u64).read_unaligned()) else {
                        continue;
                    };
                    if !widget_visible(root_w) {
                        continue;
                    }
                    let (px, py) = match widget_bounds(base, top_root_widget(root_w)) {
                        Some([rx, ry, rw, rh]) => (rx + nx * rw, ry + ny * rh),
                        None => continue,
                    };
                    walk_focus(base, kind == 1, obj, obj, px, py, 0, &mut best);
                }
                best.map(|(_, hover)| hover)
            };
            let Some(hover) = hit(pointer.pos) else {
                if ui_mode() == UiMode::Map { mm::map_background(pointer); }
                else { mm::focused(pointer, false); }
                return;
            };
            static FOUND: AtomicBool = AtomicBool::new(false);
            if !FOUND.swap(true, Ordering::Relaxed) { tracing::info!("fwui: first widget under pointer"); }
            let same_target = pointer.down.is_some_and(|down| down == pointer.pos || hit(down) == Some(hover));
            let selected = |mgr: bool, root: u64, widget: u64| {
                // Same widget resolver as 0x232f300 / 0x2a28820.
                let context: unsafe extern "C" fn(u64) -> u64 = std::mem::transmute(base + 0x1601b90);
                let resolve: unsafe extern "C" fn(u64,u64,u64) -> u64 = std::mem::transmute(base + 0x1a3f1e0);
                let at = root + if mgr { 0x70 } else { 0x78 };
                let owner = context(((root + 0x30) as *const u64).read_unaligned());
                resolve((at as *const u64).read_unaligned(), ((at + 8) as *const u64).read_unaligned(), owner) == widget
            };
            let set_target = |mgr: bool, root: u64, widget: u64| {
                let (at, how) = if mgr { (FWUI_MGR_SET_TARGET, 2) } else { (FWUI_CTRL_SET_TARGET, 3) };
                let f: unsafe extern "C" fn(u64, *const HitTarget, u32) = std::mem::transmute(base + at);
                let target = HitTarget::widget(widget);
                f(root, &target, how);
            };
            let mut category = false;
            let verified = match hover {
                Hover::Widget { mgr, root, widget } => {
                    set_target(mgr, root, widget);
                    same_target && selected(mgr, root, widget)
                }
                Hover::ListItem { mgr, root, list, list_widget, row, id0 } => {
                    if list != root {
                        set_target(mgr, root, list_widget);
                    }
                    category = !mgr && ((list_widget + 0x134) as *const u32).read_unaligned() == 0xadc2a899;
                    if same_target && !category && ui_mode() == UiMode::Map {
                        // Rows with a submenu expose the native right chevron.
                        // A plain destination instead uses MAP_MENU_ACCEPT.
                        let mut kids = [0u64;64];
                        let len = ui_children(row, &mut kids);
                        category = kids[..len].iter().any(|&c| {
                            let mut snap = [0u8;0x158];
                            ui_snapshot(c, &mut snap)
                                && u64::from_le_bytes(snap[0x70..0x78].try_into().unwrap()) == row
                                && u32::from_le_bytes(snap[0x134..0x138].try_into().unwrap()) == 0xd1258796
                                && snap[0x155] == 1 && snap[0x153] == 1
                        });
                    }
                    let (current, wanted, how, process) =
                        if mgr { (0x190, 0x178, 2, FWUI_MGR_PROCESS_FOCUS) } else { (0x19c, 0x180, 3, FWUI_CTRL_PROCESS_FOCUS) };
                    if ((list + current) as *const i32).read_unaligned() != id0 {
                        ((list + wanted) as *mut u32).write_unaligned(id0 as u32);
                        ((list + wanted + 4) as *mut u32).write_unaligned(u32::MAX);
                        let f: unsafe extern "C" fn(u64, u32, u8) = std::mem::transmute(base + process);
                        f(list, how, 1);
                    }
                    if ui_mode()==UiMode::Menu && let Some(origin)=pointer.origin
                        && ((list+current) as *const i32).read_unaligned()==id0
                        && (list==root || selected(mgr,root,list_widget))
                        && let Some([x,y,w,h])=widget_bounds(base,top_root_widget(list_widget))
                        && let Some((part,k,r))=option_part(base,row,4,&mut 64,[x+w*origin[0],y+h*origin[1]]) {
                        let px=x+w*pointer.pos[0];
                        if k==SLIDER {
                            let mut raw=[0u8;16];
                            if ui_snapshot(part+0x1e0,&mut raw) {
                                let f=|j|f32::from_le_bytes(raw[j..j+4].try_into().unwrap());
                                if let Some(goal)=slider_target(px,r[0],r[2],f(0),f(4))
                                    && f(12).is_finite() && (f(0)..=f(4)).contains(&f(12)) {
                                    mm::adjust(pointer,part,f(12).round() as i32,goal);
                                    return;
                                }
                            }
                        }
                        let clicked=k!=SLIDER && same_target && rect_area_at(r,px,y+h*pointer.pos[1]).is_some();
                        mm::control(pointer,clicked.then_some((k==RIGHT_ARROW,false)),false);
                        return;
                    }
                    same_target && ((list + current) as *const i32).read_unaligned() == id0
                        && (list == root || selected(mgr, root, list_widget))
                }
            };
            if pointer.down.is_some() {
                tracing::info!(verified, expand=category, "fwui: list release");
            }
            mm::resolve(pointer, verified, category);
        }
    });
}

/// The map's and the menus' hooks, after the look's.
///
/// # Safety
/// As [`install`].
unsafe fn install_menus(base: usize) {
    MENUS_ON.store(true, Ordering::Release);
    let same = |rva: usize, bytes: &[u8]| image_bytes(base, rva, bytes.len()) == bytes;
    // SAFETY (each hook below): the image of [`BUILD`] before the title
    // runs; each entry's prologue (or call site's target) is compared first.
    match unsafe { callhook::hook_entry(base + MAP_UPDATE_ENTRY, &MAP_UPDATE_PROLOGUE, map_update_entered) } {
        Ok(()) => {
            let bind = unsafe { callhook::hook_entry(base + MAP_BIND_INPUT, &MAP_BIND_PROLOGUE, map_bind_entered) };
            let unbind = if same(MAP_UNBIND_INPUT, &MAP_UNBIND_CHECK) {
                unsafe { callhook::hook_entry(base + MAP_UNBIND_INPUT, &MAP_UNBIND_PROLOGUE, map_unbound) }
            } else {
                Ok(())
            };
            let dtor = unsafe { callhook::hook_entry(base + MAP_DTOR_ENTRY, &MAP_DTOR_PROLOGUE, map_unbound) };
            if let Err(e) = bind.and(unbind).and(dtor) {
                tracing::warn!("menu mouse: a map hook is not in ({e}); the map may keep the mouse a moment longer");
            }
            MAP_HOOKED.store(true, Ordering::Release);
        }
        Err(e) => tracing::warn!("menu mouse: no map (its update is not the code expected: {e})"),
    }
    if MAP_HOOKED.load(Ordering::Relaxed) && same(MAP_ADD_TARGET_DELTA, &MAP_ADD_TARGET_DELTA_PROLOGUE) {
        match callhook::after_stub(map_cam_returned) {
            Ok(stub) => {
                MAP_CAM_AFTER.store(stub, Ordering::Relaxed);
                match unsafe {
                    callhook::redirect_call(base + MAP_GET_CAM_SITE, base + MAP_GET_CAM_TARGET, map_get_cam_before)
                } {
                    Ok(()) => {
                        MAP_ZOOM_HOOKED
                            .store(same(MAP_ZOOM_STEP_PIVOT, &MAP_ZOOM_STEP_PIVOT_PROLOGUE), Ordering::Release);
                        MAP_RAYCAST_OK.store(
                            same(MAP_SCREEN_NORM_TO_WORLD, &MAP_SCREEN_NORM_TO_WORLD_PROLOGUE),
                            Ordering::Release,
                        );
                        let helpers = same(MAP_SET_INTERIOR_MODE, &MAP_SET_INTERIOR_MODE_PROLOGUE)
                            && same(MAP_ON_DRAG_POST, &MAP_ON_DRAG_POST_PROLOGUE)
                            && same(MAP_SET_CURSOR_NORM, &MAP_SET_CURSOR_NORM_PROLOGUE)
                            && same(MAP_INIT_CURSOR, &MAP_INIT_CURSOR_PROLOGUE)
                            && same(MAP_SET_CURSOR_ACTIVE, &MAP_SET_CURSOR_ACTIVE_PROLOGUE)
                            && same(MAP_MARK_PANNED, &MAP_MARK_PANNED_PROLOGUE)
                            && same(MAP_MGR_RESET_IDLE, &MAP_MGR_RESET_IDLE_PROLOGUE);
                        MAP_HELPERS_OK.store(helpers, Ordering::Release);
                        if helpers
                            && let Err(e) = unsafe {
                                callhook::redirect_call(
                                    base + MAP_CENTER_CURSOR_SITE,
                                    base + MAP_SET_CURSOR_NORM,
                                    map_center_cursor_before,
                                )
                            }
                        {
                            tracing::warn!("menu mouse: the map's cursor re-centring is not hooked ({e})");
                        }
                        tracing::info!(
                            zoom = map_zoom_hooked(),
                            raycast = MAP_RAYCAST_OK.load(Ordering::Relaxed),
                            helpers,
                            "menu mouse: map cursor, drag and wheel zoom hooked"
                        );
                    }
                    Err(e) => tracing::warn!("menu mouse: no map drag (its call is not the code expected: {e})"),
                }
            }
            Err(e) => tracing::warn!("menu mouse: no map drag (no return stub: {e})"),
        }
    }
    let fwui = same(0x1601b90, &[0x48,0x83,0xec,0x28,0xe8,0xd7,0xc0,0xd0,0x03])
        && same(0x1a3f1e0, &[0x56,0x57,0x48,0x83,0xec,0x28,0x48,0x8d])
        && same(FWUI_GET_BOUNDS, &FWUI_GET_BOUNDS_PROLOGUE)
        && same(FWUI_IS_FOCUSABLE_1, &FWUI_IS_FOCUSABLE_1_PROLOGUE)
        && same(FWUI_IS_FOCUSABLE_2, &FWUI_IS_FOCUSABLE_2_PROLOGUE)
        && same(FWUI_DYN_LIST_WIDGET, &FWUI_DYN_LIST_WIDGET_PROLOGUE)
        && same(FWUI_LIST_ITEM_ID0, &FWUI_LIST_ITEM_ID0_PROLOGUE)
        && same(0x2a2eb70, &[0x41,0x56,0x56,0x57,0x53,0x48,0x83,0xec,0x38,0x48,0x89,0xce])
        && same(FWUI_CTRL_PROCESS_FOCUS, &FWUI_CTRL_PROCESS_FOCUS_PROLOGUE)
        && same(FWUI_CTRL_SET_TARGET, &FWUI_CTRL_SET_TARGET_PROLOGUE)
        && same(FWUI_MGR_PROCESS_FOCUS, &FWUI_MGR_PROCESS_FOCUS_PROLOGUE)
        && same(FWUI_MGR_SET_TARGET, &FWUI_MGR_SET_TARGET_PROLOGUE);
    if !fwui {
        tracing::warn!("menu mouse: no hover-to-select (the menus' code is not as expected)");
    } else {
        if same(0x2a2f190, &[0x48,0x81,0xc1,0xd8,0x01,0,0,0x45,0x31,0xc0])
            && unsafe { callhook::redirect_call(base + 0x2a2e8f7, base + 0x2a2eb70, tab_destination) }.is_ok() {
            TAB_READY.store(true, Ordering::Release);
            tracing::info!("fwui: native tab routing enabled");
        }
        match unsafe { callhook::hook_entry(base + UI_SCREENS_LOOP, &UI_SCREENS_LOOP_PROLOGUE, ui_screens_before) } {
            Ok(()) => tracing::info!("menu mouse: hover-to-select on the title's menus hooked"),
            Err(e) => tracing::warn!("menu mouse: no hover-to-select ({e})"),
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn option_and_stats_geometry() {
        use super::{slider_target,scroll_target};
        assert_eq!(slider_target(280.,100.,360.,0.,14.),Some(7));
        assert_eq!(slider_target(600.,100.,360.,0.,14.),Some(14));
        assert_eq!(slider_target(10.,100.,360.,0.,14.),Some(0));
        assert_eq!(slider_target(100.,100.,0.,0.,14.),None);
        assert_eq!(scroll_target(0.,100.,0.,400.,100.,Some(10.),0),Some(1.));
        assert_eq!(scroll_target(0.,100.,0.,400.,0.,None,1),Some(0.));
        assert_eq!(scroll_target(0.,100.,0.,400.,0.,None,-1),Some(0.06));
    }

    #[test]
    fn tab_leaf_payload_is_not_a_child_vector() {
        let mut node = [0u64; 48];
        node[0x168 / 8] = 3 << 32;
        node[0x170 / 8] = 0x31038fd9670;
        let mut out = [0u64; 64];
        assert_eq!(super::ui_children(node.as_ptr() as u64, &mut out), 0);
        node[0x170 / 8] = 0xa0398cbf70;
        assert_eq!(super::ui_children(node.as_ptr() as u64, &mut out), 0);
        assert!(!super::row_has_highlight(0, node.as_ptr() as u64));
        let rows = [4u64, 8, 12];
        node[0x170 / 8] = rows.as_ptr() as u64;
        assert_eq!(super::ui_children(node.as_ptr() as u64, &mut out), 3);
        assert_eq!(out[..3], rows);
        node[0x168 / 8] = 65 << 32;
        assert_eq!(super::ui_children(node.as_ptr() as u64, &mut out), 0);
    }

    use super::{AtomicPair, MouseOwner, mouse_owner, rect_inside, registered_raw_devices, share_latched, window_class};

    #[test]
    fn slow_camera_ticks_still_receive_recent_motion() {
        let motion = super::LookMotion::new();
        let mut last = 1_000_000;
        // Frame intervals reported in #824, followed by an ordinary frame.
        for interval in [103_700, 109_300, 105_700, 110_800, 131_200, 33_300] {
            let now = last + interval;
            motion.add(2, -3, last + 1_000);
            motion.add(-7, 9, now - 2_500);
            assert_eq!(motion.take(last, now), Some((-5, 6)));
            assert_eq!(motion.take(now, now + 1), Some((0, 0)));
            last = now;
        }
    }

    #[test]
    fn stale_motion_and_camera_transitions_do_not_jump() {
        let motion = super::LookMotion::new();
        motion.add(10, 30, 1_000);
        motion.add(0, 0, 115_000); // button-only report cannot refresh motion
        assert_eq!(motion.take(500, 120_000), None);
        motion.add(-1, 2, 130_000);
        assert_eq!(motion.take(120_000, 135_000), Some((-1, 2)));

        // Motion during a long cutscene must not leak into the next camera.
        let resume = 135_000 + super::MINIGAME_LOCK_US;
        motion.add(30, -7, resume - 1);
        assert_eq!(motion.take(135_000, resume), None);
        motion.add(5, 6, resume + 1);
        motion.clear();
        assert_eq!(motion.take(resume, resume + 40_000), Some((0, 0)));
    }

    #[test]
    fn mouse_owner_tells_ours_from_another_window_or_none() {
        use windows_sys::Win32::UI::Input::RAWINPUTDEVICE;
        let dev = |usage: u16, hwnd: usize| RAWINPUTDEVICE {
            usUsagePage: 0x01,
            usUsage: usage,
            dwFlags: 0,
            hwndTarget: hwnd as *mut std::ffi::c_void,
        };
        let ours = 0x1230 as *mut std::ffi::c_void;
        assert_eq!(mouse_owner(&[], ours), MouseOwner::Unregistered);
        // Another device class (the keyboard, usage 6) elsewhere does not matter.
        assert_eq!(mouse_owner(&[dev(0x06, 0x9990), dev(0x02, 0x1230)], ours), MouseOwner::Ours);
        assert_eq!(mouse_owner(&[dev(0x06, 0x1230)], ours), MouseOwner::Unregistered);
        assert_eq!(mouse_owner(&[dev(0x02, 0x4560)], ours), MouseOwner::Other(0x4560));
        assert_eq!(mouse_owner(&[dev(0x02, 0)], ours), MouseOwner::Other(0));
    }

    /// Raw-input registration is process-wide: the live tests take turns.
    static RAW_INPUT_SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// A message-only window of a system class (destroy with `DestroyWindow`).
    fn message_window() -> *mut std::ffi::c_void {
        use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, HWND_MESSAGE};
        let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
        // SAFETY: a NUL-terminated system class name; no parent but the message root.
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class.as_ptr(),
                std::ptr::null(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        };
        assert!(!hwnd.is_null());
        hwnd
    }

    /// Registers (or with `RIDEV_REMOVE` and no window, removes) the mouse.
    fn register_mouse(hwnd: *mut std::ffi::c_void, flags: u32) -> bool {
        use windows_sys::Win32::UI::Input::{RAWINPUTDEVICE, RegisterRawInputDevices};
        let rid = RAWINPUTDEVICE { usUsagePage: 0x01, usUsage: 0x02, dwFlags: flags, hwndTarget: hwnd };
        // SAFETY: one entry, for a window of this process (or none to remove).
        unsafe { RegisterRawInputDevices(&rid, 1, size_of::<RAWINPUTDEVICE>() as u32) != 0 }
    }

    /// The real API, as the raw-input thread sees it: the last registration of
    /// the mouse wins and the process's registration list names the new target.
    #[test]
    fn raw_mouse_registration_follows_the_last_window() {
        use windows_sys::Win32::UI::Input::{RIDEV_INPUTSINK, RIDEV_REMOVE};
        use windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow;
        let _serial = RAW_INPUT_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let (ours, theirs) = (message_window(), message_window());
        assert!(register_mouse(ours, RIDEV_INPUTSINK));
        assert_eq!(mouse_owner(&registered_raw_devices().unwrap(), ours), MouseOwner::Ours);
        assert!(register_mouse(theirs, RIDEV_INPUTSINK));
        assert_eq!(mouse_owner(&registered_raw_devices().unwrap(), ours), MouseOwner::Other(theirs as usize));
        assert!(window_class(theirs as usize).eq_ignore_ascii_case("static"));
        assert!(register_mouse(std::ptr::null_mut(), RIDEV_REMOVE));
        assert_eq!(mouse_owner(&registered_raw_devices().unwrap(), ours), MouseOwner::Unregistered);
        // SAFETY: the windows made above, on this thread.
        unsafe {
            DestroyWindow(ours);
            DestroyWindow(theirs);
        }
    }

    /// End to end: the real `vodka-raw-mouse` thread notices a later
    /// registration of the mouse and clears `RAW_THREAD_ACTIVE` so the game
    /// window path can take over.
    #[test]
    fn raw_thread_hands_over_when_another_component_takes_the_mouse() {
        use std::sync::atomic::Ordering;
        use windows_sys::Win32::UI::Input::{RIDEV_INPUTSINK, RIDEV_REMOVE};
        use windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow;
        if !super::raw_thread_enabled() {
            return;
        }
        let _serial = RAW_INPUT_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        super::start_raw_input_thread();
        assert!(super::RAW_THREAD_ACTIVE.load(Ordering::Acquire), "raw-input thread did not start");
        let theirs = message_window();
        assert!(register_mouse(theirs, RIDEV_INPUTSINK));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while super::RAW_THREAD_ACTIVE.load(Ordering::Acquire) {
            assert!(std::time::Instant::now() < deadline, "raw-input thread kept RAW_THREAD_ACTIVE");
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        // It did not take the mouse back.
        std::thread::sleep(std::time::Duration::from_millis(1500));
        assert_eq!(mouse_owner(&registered_raw_devices().unwrap(), theirs), MouseOwner::Ours);
        assert!(!super::RAW_THREAD_ACTIVE.load(Ordering::Acquire));
        assert!(register_mouse(std::ptr::null_mut(), RIDEV_REMOVE));
        // SAFETY: the window made above, on this thread.
        unsafe { DestroyWindow(theirs) };
    }

    #[test]
    fn rect_inside_clips_partially_scrolled_rows_with_slack() {
        let clip = Some([100.0, 200.0, 400.0, 300.0]);
        assert!(rect_inside([100.0, 200.0, 400.0, 40.0], clip));
        assert!(rect_inside([99.0, 198.5, 401.5, 40.0], clip)); // within 2 px slack
        assert!(!rect_inside([100.0, 190.0, 400.0, 40.0], clip)); // clipped at top edge
        assert!(!rect_inside([100.0, 470.0, 400.0, 40.0], clip)); // clipped at bottom edge
        assert!(rect_inside([100.0, 190.0, 400.0, 40.0], None));
    }

    #[test]
    fn atomic_pair_accumulates_and_drains_signed_deltas_without_carry_leak() {
        let pair = AtomicPair::new();
        assert_eq!(pair.take(), (0, 0));
        // Negative dx must not borrow from dy, and negative dy must preserve sign.
        pair.add(-12, 7);
        pair.add(-3, -20);
        pair.add(5, 1);
        assert_eq!(pair.take(), (-10, -12));
        assert_eq!(pair.take(), (0, 0));
        pair.add(42, -99);
        pair.clear();
        assert_eq!(pair.take(), (0, 0));
    }

    #[test]
    fn share_latched_shares_across_blending_cameras_in_same_engine_tick() {
        // Same block never reuses latch (next frame of same camera drains fresh delta).
        assert!(!share_latched(0x1000, 0x1000, 10_000, 10_500, 500, 500));
        // Different block within 1.5 ms shares even without engine_ms.
        assert!(share_latched(0x1000, 0x2000, 10_000, 11_000, 0, 0));
        // Different block > 1.5 ms later in the SAME engine tick shares.
        assert!(share_latched(0x1000, 0x2000, 10_000, 18_000, 500, 500));
        // Different block in a NEW engine tick (> 1.5 ms later) drains fresh delta.
        assert!(!share_latched(0x1000, 0x2000, 10_000, 43_333, 500, 533));
        // Stale (> 50 ms) never shares even if engine clock paused.
        assert!(!share_latched(0x1000, 0x2000, 10_000, 70_000, 500, 500));
    }

    #[test]
    fn tick_lock_is_locked_only_when_every_block_of_a_tick_is() {
        // 30 fps ticks (33.333 ms) with the engine clock in step: (Р В Р’В Р вЂ™Р’В Р В РІР‚в„ўР вЂ™Р’В Р В Р’В Р В РІР‚В Р В Р’В Р Р†Р вЂљРЎв„ўР В Р вЂ Р Р†Р вЂљРЎвЂєР РЋРЎвЂєР В Р’В Р вЂ™Р’В Р В Р вЂ Р В РІР‚С™Р Р†РІР‚С›РЎС›Р В Р’В Р Р†Р вЂљРІвЂћСћР В РІР‚в„ўР вЂ™Р’Вµs, ms).
        let tick = |n: u64| (10_000 + n * 33_333, 500 + (n as u32) * 33);
        for live_first in [true, false] {
            let mut lock = super::TickLock::NEW;
            for n in 0..6 {
                let (us, ms) = tick(n);
                // A live block and an idle (locked) second one, both orders:
                // never locked, so the mouse stays on the look.
                let order = if live_first { [false, true] } else { [true, false] };
                for (k, block_locked) in order.into_iter().enumerate() {
                    let at = us + 2_000 * k as u64;
                    assert!(!lock.record(at, ms, block_locked), "tick {n}, live first {live_first}");
                }
            }
        }

        let mut lock = super::TickLock::NEW;
        let (us, ms) = tick(0);
        assert!(!lock.record(us, ms, false));
        // Only locked blocks from here on: known once their first tick ends.
        let (us, ms) = tick(1);
        assert!(!lock.record(us, ms, true));
        assert!(!lock.record(us + 3_000, ms, true));
        for n in 2..5 {
            let (us, ms) = tick(n);
            assert!(lock.record(us, ms, true));
            assert!(lock.record(us + 3_000, ms, true));
        }
        // A block that takes the mouse again unlocks at once, in its tick.
        let (us, ms) = tick(5);
        assert!(lock.record(us, ms, true));
        assert!(!lock.record(us + 3_000, ms, false));
        let (us, ms) = tick(6);
        assert!(!lock.record(us, ms, true));
    }

    #[test]
    fn tick_lock_handles_missing_and_paused_engine_clocks() {
        let mut lock = super::TickLock::NEW;
        assert!(!lock.record(1, 0, false));
        assert!(!lock.record(1_499, 0, true));
        assert!(!lock.record(2_000, 0, true));
        assert!(lock.record(4_000, 0, true));
        assert!(!lock.record(6_000, 42, false));
        assert!(!lock.record(10_000, 42, true));
        assert!(!lock.record(56_000, 42, true));
        assert!(lock.record(106_000, 42, true));
    }
}

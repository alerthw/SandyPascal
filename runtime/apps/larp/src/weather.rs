//! Dynamic weather progression and seasonal schedule fixes, installed before
//! the title runs (`larp_game::hooks::Weather`).
//!
//! Ported from the community fix by sov87
//! (<https://github.com/sov87/larp-weather-fix>, commit 4a675df,
//! GPL-3.0-or-later), whose own patch targets `larp-dilih` `rel/1.2.2`, with
//! the scripted-weather, mission/preset and weather-mutex follow-ups of
//! larp-more-better v0.7.0 (GPL-3.0-or-later); the
//! hooks here are rebased onto this tree's build table.
//!
//! All seasonal weather equivalences and cycle/subseason hashes are discovered
//! at runtime from the title's own loaded in-memory `SetEntry` / `CycleEntry` /
//! `DayPattern` tables — no title data tables or asset strings are embedded.
//!
//! On by default: the fixes are installed unless `LARP_WEATHER_FIX` is `0`,
//! `off`, `false` or `no`, and only when this build has a weather hook table
//! (`larp_game::hooks::Hooks::weather`). They are not installed, and no state
//! of theirs is armed, otherwise.
//!
//! What a script leaves behind (a lock, an override, a blend that no longer
//! moves) ends after some free roam, whatever type it holds, unless a script
//! sets it again at once. `LARP_WEATHER_LOCK_LIMIT=0` keeps those outside the
//! seasons' schedules for ever, as up to 0.5.2. The log names each change of
//! the weather and what made it, and tells what holds the weather when it
//! stands still.
//!
//! Where one of these fixes gives the weather back to the schedule and the schedule has another
//! weather by then, the sky fades there over [`FADE_SEC`] and does not change from one frame to the
//! next. `LARP_WEATHER_SMOOTH=0` turns that off.
//!
//! `LARP_WEATHER=varied` is the player's own choice and goes before `LARP_WEATHER_FIX`, which the
//! launcher sets at every start: the weather goes through all types in turn ([`VARIED`]), and the
//! fixes, which keep a schedule going, stay out.

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use larp_game::hooks::{Function, Weather};

const MAX_WEATHER_TYPES: usize = 256;
const MAX_SUBSEASONS: usize = 8;

const POST_MISSION_GRACE_SEC: f32 = 15.0;
const POST_SAVE_GRACE_SEC: f32 = 30.0;
const FREEROAM_TIMEOUT_SEC: f32 = 120.0;
/// A hold the seasons do not know: a lock on one of the base types scripts name (sunny, clouds,
/// rain), or an override or a blend that has not moved.
const IDLE_SCRIPT_SEC: f32 = 600.0;
/// Weather only the story brings (a hurricane). The story may want it in free roam, so it gets
/// much longer: 48 minutes, and less if it was there before the last mission ended (counted anew
/// from the end of each mission).
const STORY_SEC: f32 = 2880.0;
const STORY_AFTER_MISSION_SEC: f32 = 600.0;
/// A hold that is back this soon after its release belongs to a script that still runs.
const SET_AGAIN_WINDOW: Duration = Duration::from_secs(10);
/// A new type counts as a change of the weather once it has stayed this long.
const SETTLED_SEC: f32 = 3.0;
/// When the log first tells why the weather stands still; the next times after twice as long.
const STANDS_STILL_SEC: f32 = 1200.0;
const RECENT_WINDOW: Duration = Duration::from_secs(600);
const CLOCK_RUNNING_WINDOW: Duration = Duration::from_secs(5);
/// How long the weather takes back to the schedule: an hour of the game's clock.
const FADE_SEC: f32 = 120.0;
/// The largest part of the sky that may change in one frame when the schedule takes over.
const MAX_STEP: f32 = 0.05;
/// For how many updates after a release the schedule's first weather is waited for.
const RELEASE_TICKS: u32 = 120;

struct At {
    w: Weather,
    base: usize,
}

static AT: OnceLock<At> = OnceLock::new();

pub fn installed() -> bool {
    AT.get().is_some()
}

fn at() -> &'static At {
    AT.get().expect("weather hooks installed before title runs")
}

// Original trampolines populated by `larp_loader::detour`.
static ORIG_CLEAR_WEATHER_PERSIST: AtomicUsize = AtomicUsize::new(0);
static ORIG_RESET_WEATHER_OVERRIDES: AtomicUsize = AtomicUsize::new(0);
static ORIG_FIND_WEATHER_IN_SEASON: AtomicUsize = AtomicUsize::new(0);
static ORIG_HANDOFF_TO_DYNAMIC: AtomicUsize = AtomicUsize::new(0);
static ORIG_EVAL_OFFSET_HOURS: AtomicUsize = AtomicUsize::new(0);
static ORIG_GET_PREV_DAY_PATTERN: AtomicUsize = AtomicUsize::new(0);
static ORIG_UPDATE_DYNAMIC: AtomicUsize = AtomicUsize::new(0);
static ORIG_UPDATE_OVERTIME: AtomicUsize = AtomicUsize::new(0);
static ORIG_WEATHER_CLOCK_SAVE: AtomicUsize = AtomicUsize::new(0);
static ORIG_WEATHER_CLOCK_LOAD: AtomicUsize = AtomicUsize::new(0);

// Runtime equivalence map built once from the title's loaded `DayPattern` tables.
struct RuntimeSeasonMap {
    /// Generic (`arr_a`) index for a given seasonal (`arr_b`) index, or `-1`.
    b_to_a: [i16; MAX_WEATHER_TYPES],
    /// Seasonal (`arr_b`) index for `(generic_idx, subseason_rank)`, or `-1`.
    a_to_b: [[i16; MAX_SUBSEASONS]; MAX_WEATHER_TYPES],
    /// Whether a weather type appears in any of the four seasonal schedules (`arr_a` or `arr_b`).
    in_schedule: [bool; MAX_WEATHER_TYPES],
    /// True once at least one seasonal `DayPattern` entry populated `in_schedule`.
    any_populated: bool,
}

impl RuntimeSeasonMap {
    /// Returns true when `type_idx` is a valid weather type absent from all four
    /// normal seasonal schedules (e.g. scripted hurricane / chapter weather).
    fn is_scripted_only_weather(&self, type_idx: i32) -> bool {
        if !self.any_populated || type_idx < 0 {
            return false;
        }
        let idx = type_idx as usize;
        idx < MAX_WEATHER_TYPES && !self.in_schedule[idx]
    }
}

static SEASON_MAP: OnceLock<RuntimeSeasonMap> = OnceLock::new();

// Diagnostic counters (logged at powers of two / milestones).
static DAY0_WRAPS_FIXED: AtomicU32 = AtomicU32::new(0);

// Game-thread state.
static PENDING_SEASON_SYNC: AtomicBool = AtomicBool::new(true);
/// Tracks a weather type whose overtime persistence was explicitly cancelled via
/// `CLEAR_WEATHER_TYPE_PERSIST` mid-transition, or `-1` when none was cleared.
static EXPLICIT_OVER_CLEAR: AtomicI32 = AtomicI32::new(-1);
static APPLIED_WEATHER_OVERRIDE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// Maps F10 -> Mods `weather_override` setting (1..=7) to real 1.0.2.1 weather hashes.
fn weather_override_kind(mode: u8) -> Option<(u32, &'static str)> {
    match mode {
        1 => Some((0x36A8_3D84, "clear")),
        2 => Some((0x995C_7F44, "drizzle")),
        3 => Some((0x54A6_9840, "rain")),
        4 => Some((0x7C1C_4A13, "thunderstorm")),
        5 => Some((0x320D_0951, "hurricane")),
        6 => Some((0x75A9_E268, "hail")),
        7 => Some((0xB17F_6111, "sandstorm")),
        _ => None,
    }
}

unsafe fn find_type_by_kind(t: &At, target_kind: u32) -> Option<i32> {
    let count = unsafe { get::<u32>(t.g(t.w.globals.type_count)) };
    if count == 0 || count > 512 {
        return None;
    }
    (0..count as i32).find(|&i| unsafe { type_kind(t, i) } == Some(target_kind))
}
/// Updates left in which a step to the schedule's weather is one of ours, to be faded.
static RELEASED: AtomicU32 = AtomicU32::new(0);
/// The fade under way (`fade_id`), or `NO_FADE`.
static FADE: AtomicU64 = AtomicU64::new(NO_FADE);
const NO_FADE: u64 = u64::MAX;

/// What a script holds the weather with. The blend carries how far it is (bits of the f32), so
/// that one a running script moves is never the same twice.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Hold {
    force: i32,
    frozen: u8,
    override_type: i32,
    blend: Option<(i32, i32, u32)>,
}

impl Hold {
    const NONE: Self = Self { force: -1, frozen: 0, override_type: -1, blend: None };
}

/// For how long the same hold has stood in free roam.
struct HoldWatch {
    hold: Hold,
    began: Option<Instant>,
    sec: f32,
    released: Option<(Hold, Instant)>,
    /// A hold that was set again right after its release, and when it was last there.
    kept: Option<(Hold, Instant)>,
}

impl Default for HoldWatch {
    fn default() -> Self {
        Self { hold: Hold::NONE, began: None, sec: 0.0, released: None, kept: None }
    }
}

impl HoldWatch {
    /// Notes this tick's hold, wanted or not, so that its age is known when a mission ends.
    fn see(&mut self, hold: Hold, now: Instant) {
        if hold != self.hold {
            self.hold = hold;
            self.began = Some(now);
            self.sec = 0.0;
        }
        if let Some((old, at)) = self.released {
            let soon = now.saturating_duration_since(at) < SET_AGAIN_WINDOW;
            if soon && hold == old {
                self.kept = Some((old, now));
                tracing::info!("weather: a running script set {hold:?} again after its release; left alone");
            }
            if !soon || hold == old {
                self.released = None;
            }
        }
        if let Some((old, last)) = &mut self.kept {
            if *old == hold {
                *last = now;
            } else if now.saturating_duration_since(*last) >= SET_AGAIN_WINDOW {
                self.kept = None;
            }
        }
    }

    /// Whether the hold was there already at that time.
    fn there_at(&self, at: Option<Instant>) -> bool {
        matches!((self.began, at), (Some(began), Some(at)) if began <= at)
    }

    /// Counts this tick; true once the hold has stood for `limit` (`None`: it has an owner).
    fn outlasted(&mut self, limit: Option<f32>, clock_running: bool, dt: f32) -> bool {
        let Some(limit) = limit.filter(|_| self.kept.is_none()) else {
            self.sec = 0.0;
            return false;
        };
        if !clock_running {
            return false;
        }
        self.sec += dt;
        if self.sec < limit {
            return false;
        }
        self.sec = 0.0;
        true
    }

    /// This tick's hold is released and gone.
    fn let_go(&mut self, now: Instant) {
        self.released = Some((self.hold, now));
    }
}

/// The weather on screen, followed for the log.
#[derive(Default)]
struct WeatherLog {
    /// The type the log named last; none after a start or a load.
    shown: Option<i32>,
    coming: i32,
    settled: f32,
    /// How long it has been on screen, and how much of that in free roam with a running clock.
    stood: f32,
    roamed: f32,
    noted: f32,
}

#[derive(PartialEq, Debug)]
enum Note {
    Changed { from: Option<i32>, stood: f32 },
    StandsStill { stood: f32, roamed: f32 },
}

impl WeatherLog {
    fn step(&mut self, on_screen: i32, free_roam: bool, dt: f32) -> Option<Note> {
        self.stood += dt;
        if free_roam {
            self.roamed += dt;
        }
        if self.shown == Some(on_screen) {
            self.settled = 0.0;
            let due = if self.noted == 0.0 { STANDS_STILL_SEC } else { self.noted * 2.0 };
            if self.stood < due {
                return None;
            }
            self.noted = due;
            return Some(Note::StandsStill { stood: self.stood, roamed: self.roamed });
        }
        if self.coming != on_screen {
            self.coming = on_screen;
            self.settled = 0.0;
        }
        self.settled += dt;
        if self.settled < SETTLED_SEC {
            return None;
        }
        let note = Note::Changed { from: self.shown, stood: self.stood };
        *self = Self { shown: Some(on_screen), ..Self::default() };
        Some(note)
    }
}

struct WatchdogState {
    last_story_rank: i32,
    prev_on_mission: u8,
    prev_active_presets: u32,
    mission_ended_at: Option<Instant>,
    last_save_at: Option<Instant>,
    last_clock_sec_key: i32,
    last_clock_adv_at: Option<Instant>,
    last_tick_at: Option<Instant>,
    hold: HoldWatch,
    log: WeatherLog,
}

impl Default for WatchdogState {
    fn default() -> Self {
        Self {
            last_story_rank: -2,
            prev_on_mission: 0,
            prev_active_presets: 0,
            mission_ended_at: None,
            last_save_at: None,
            last_clock_sec_key: -1,
            last_clock_adv_at: None,
            last_tick_at: None,
            hold: HoldWatch::default(),
            log: WeatherLog::default(),
        }
    }
}

impl WatchdogState {
    /// Notes the game clock's second of the day; true while it has moved within
    /// `CLOCK_RUNNING_WINDOW`. Only its movement tells: the title's byte at 0x7F0_28B3 is
    /// `bCheatHasBeenActivated`, which stays set for the session, and not a paused clock (#108).
    fn see_clock(&mut self, sec_key: i32, now: Instant) -> bool {
        if sec_key != self.last_clock_sec_key {
            self.last_clock_sec_key = sec_key;
            self.last_clock_adv_at = Some(now);
        }
        self.last_clock_adv_at
            .is_some_and(|t0| now.saturating_duration_since(t0) < CLOCK_RUNNING_WINDOW)
    }
}

static WATCHDOG: OnceLock<Mutex<WatchdogState>> = OnceLock::new();

fn watchdog() -> &'static Mutex<WatchdogState> {
    WATCHDOG.get_or_init(|| Mutex::new(WatchdogState::default()))
}

// ---------------------------------------------------------------------------
// Title binary layouts (verified against build b99f876b)
// ---------------------------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct DateTime {
    weekday: i32,
    day: i32,    // 1..=31
    month: i32,  // 0..=11
    year: i32,   // >= 1970
    hour: i32,   // 0..=23
    minute: i32, // 0..=59
    second: i32, // 0..=59
    ms: i32,     // 0..=999
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct SeasonDayState {
    cycle_idx: u32,
    season_idx: u32,
    day_idx: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct WeatherEvalOut {
    prev_type: u32,
    next_type: u32,
    interp: f32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CycleEntry {
    hash: u32,
    day_of_year: i32,
    days: *const u32,
    count: u16,
    capacity: u16,
    _pad: [u8; 16],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SetEntry {
    hash: u32,
    _pad0: u32,
    cycles: *const CycleEntry,
    count: u16,
    capacity: u16,
    _pad1: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct DayPattern {
    _header: [u8; 16],
    arr_a: *const u32,
    count_a: u16,
    _cap_a: u16,
    _pad_a: u32,
    arr_b: *const u32,
    count_b: u16,
    _cap_b: u16,
    _pad_b: u32,
    cum_times: *const f32,
    count_t: u16,
    _cap_t: u16,
    _pad_t: u32,
    _tail: [u8; 16],
}

const _: () = assert!(std::mem::size_of::<DateTime>() == 32);
const _: () = assert!(std::mem::size_of::<CycleEntry>() == 40);
const _: () = assert!(std::mem::size_of::<SetEntry>() == 24);
const _: () = assert!(std::mem::size_of::<DayPattern>() == 80);

// ---------------------------------------------------------------------------
// Memory & title call helpers
// ---------------------------------------------------------------------------

/// # Safety
/// `addr` must be readable for `T`.
unsafe fn get<T: Copy>(addr: usize) -> T {
    unsafe { (addr as *const T).read_unaligned() }
}

/// # Safety
/// `addr` must be writable for `T`.
unsafe fn put<T>(addr: usize, value: T) {
    unsafe { (addr as *mut T).write_unaligned(value) }
}

impl At {
    fn g(&self, rva: usize) -> usize {
        self.base + rva
    }

    fn f(&self, rva: usize) -> usize {
        self.base + rva
    }

    unsafe fn lock_mutex(&self) {
        let f: extern "system" fn(usize) = unsafe { std::mem::transmute(self.f(self.w.calls.lock_mutex)) };
        f(self.g(self.w.globals.script_mutex));
    }

    unsafe fn unlock_mutex(&self) {
        let f: extern "system" fn(usize) = unsafe { std::mem::transmute(self.f(self.w.calls.unlock_mutex)) };
        f(self.g(self.w.globals.script_mutex));
    }

    unsafe fn lock_weather_mutex(&self) {
        let f: extern "system" fn(usize) = unsafe { std::mem::transmute(self.f(self.w.calls.lock_mutex)) };
        f(self.g(self.w.globals.weather_mutex));
    }

    unsafe fn unlock_weather_mutex(&self) {
        let f: extern "system" fn(usize) = unsafe { std::mem::transmute(self.f(self.w.calls.unlock_mutex)) };
        f(self.g(self.w.globals.weather_mutex));
    }

    unsafe fn condition_is_active(&self, hash: u32) -> bool {
        let f: extern "system" fn(u32) -> u8 =
            unsafe { std::mem::transmute(self.f(self.w.calls.condition_is_active)) };
        f(hash) != 0
    }

    unsafe fn get_ms_per_game_min(&self) -> i32 {
        let f: extern "system" fn() -> i32 = unsafe { std::mem::transmute(self.f(self.w.calls.get_ms_per_game_min)) };
        f()
    }

    unsafe fn eval_dynamic_at_date(&self, dt: *mut DateTime, sd: *mut SeasonDayState, out: *mut WeatherEvalOut) {
        let f: extern "system" fn(*mut DateTime, *mut SeasonDayState, *mut WeatherEvalOut) -> u64 =
            unsafe { std::mem::transmute(self.f(self.w.calls.eval_dynamic_at_date)) };
        f(dt, sd, out);
    }

    unsafe fn set_weather_cycle_season(&self, cycle_hash: u32, season_hash: u32) {
        let f: extern "system" fn(u32, u32) =
            unsafe { std::mem::transmute(self.f(self.w.calls.set_weather_cycle_season)) };
        f(cycle_hash, season_hash);
    }

    unsafe fn clear_forced_weather(&self) {
        let f: extern "system" fn() -> u64 =
            unsafe { std::mem::transmute(self.f(self.w.calls.clear_forced_weather)) };
        f();
    }

    unsafe fn start_overtime_weather(&self, type_idx: u32, dur_sec: f32, persist_after: u8) {
        let f: extern "system" fn(u32, f32, u8) =
            unsafe { std::mem::transmute(self.f(self.w.calls.start_overtime_weather)) };
        f(type_idx, dur_sec, persist_after);
    }

    unsafe fn find_segment_end_time(&self, state: *const SeasonDayState, frac_day: f32) -> f32 {
        let f: extern "system" fn(*const SeasonDayState, f32) -> f32 =
            unsafe { std::mem::transmute(self.f(self.w.calls.find_segment_end_time)) };
        f(state, frac_day)
    }

    unsafe fn find_segment_start_time(&self, state: *const SeasonDayState, frac_day: f32) -> f32 {
        let f: extern "system" fn(*const SeasonDayState, f32) -> f32 =
            unsafe { std::mem::transmute(self.f(self.w.calls.find_segment_start_time)) };
        f(state, frac_day)
    }

    unsafe fn get_time_scale_for_tod(&self, frac_day: f32) -> f32 {
        let f: extern "system" fn(f32) -> f32 =
            unsafe { std::mem::transmute(self.f(self.w.calls.get_time_scale_for_tod)) };
        f(frac_day)
    }

    unsafe fn frac_day_to_hms(&self, frac_day: f32, h: *mut u32, m: *mut u32, s: *mut u32) {
        let f: extern "system" fn(f32, *mut u32, *mut u32, *mut u32) =
            unsafe { std::mem::transmute(self.f(self.w.calls.frac_day_to_hms)) };
        f(frac_day, h, m, s);
    }

    unsafe fn diff_seconds(&self, a: *const DateTime, b: *const DateTime) -> i32 {
        let f: extern "system" fn(*const DateTime, *const DateTime) -> i32 =
            unsafe { std::mem::transmute(self.f(self.w.calls.diff_seconds)) };
        f(a, b)
    }

    unsafe fn add_seconds(&self, dt: *mut DateTime, seconds: i32) {
        let f: extern "system" fn(*mut DateTime, i32) -> u64 =
            unsafe { std::mem::transmute(self.f(self.w.calls.add_seconds)) };
        f(dt, seconds);
    }

    unsafe fn add_days(&self, dt: *mut DateTime, days: i32) {
        let f: extern "system" fn(*mut DateTime, i32) -> u64 =
            unsafe { std::mem::transmute(self.f(self.w.calls.add_days)) };
        f(dt, days);
    }

    unsafe fn epoch_seconds(&self, dt: *const DateTime, epoch_year: u32) -> i32 {
        let f: extern "system" fn(*const DateTime, u32) -> i32 =
            unsafe { std::mem::transmute(self.f(self.w.calls.epoch_seconds)) };
        f(dt, epoch_year)
    }

    unsafe fn days_since_year(&self, dt: *const DateTime, epoch_year: u32) -> i32 {
        let f: extern "system" fn(*const DateTime, u32) -> i32 =
            unsafe { std::mem::transmute(self.f(self.w.calls.days_since_year)) };
        f(dt, epoch_year)
    }
}

fn time_of_day_fraction(dt: &DateTime) -> f32 {
    let h = dt.hour as f32
        + (dt.minute as f32) / 60.0
        + (dt.second as f32) / 3600.0
        + (dt.ms as f32) / 3_600_000.0;
    h / 24.0
}

fn clock_is_valid(c: &DateTime) -> bool {
    (1970..2600).contains(&c.year)
        && (0..12).contains(&c.month)
        && (1..=31).contains(&c.day)
        && (0..24).contains(&c.hour)
        && (0..60).contains(&c.minute)
        && (0..60).contains(&c.second)
}

unsafe fn weather_tables_ready(t: &At) -> bool {
    let g = &t.w.globals;
    let set_count = unsafe { get::<u16>(t.g(g.weather_set_count)) };
    let pat_count = unsafe { get::<u16>(t.g(g.day_patterns_count)) };
    let sets = unsafe { get::<*const SetEntry>(t.g(g.weather_sets_ptr)) };
    let pats = unsafe { get::<*const DayPattern>(t.g(g.day_patterns_ptr)) };
    if set_count < 4 || pat_count == 0 || sets.is_null() || pats.is_null() {
        return false;
    }
    let ci = unsafe { get::<u32>(t.g(g.active_cycle_idx)) };
    let si = unsafe { get::<u32>(t.g(g.active_season_idx)) };
    if ci >= u32::from(set_count) {
        return false;
    }
    let set = unsafe { *sets.add(ci as usize) };
    if set.cycles.is_null() || si >= u32::from(set.count) {
        return false;
    }
    let cyc = unsafe { *set.cycles.add(si as usize) };
    !cyc.days.is_null() && cyc.count > 0
}

unsafe fn get_active_preset_count(t: &At) -> u32 {
    let mgr = unsafe { get::<usize>(t.g(t.w.globals.atmos_preset_mgr_ptr)) };
    if mgr == 0 {
        return 0;
    }
    unsafe { get::<u32>(mgr + 4) }
}

/// Builds the generic <-> seasonal weather equivalence map once from the
/// title's loaded in-memory `DayPattern` `arr_a` / `arr_b` pairs.
unsafe fn ensure_season_map(t: &At) -> &'static RuntimeSeasonMap {
    SEASON_MAP.get_or_init(|| {
        let mut map = RuntimeSeasonMap {
            b_to_a: [-1; MAX_WEATHER_TYPES],
            a_to_b: [[-1; MAX_SUBSEASONS]; MAX_WEATHER_TYPES],
            in_schedule: [false; MAX_WEATHER_TYPES],
            any_populated: false,
        };
        let g = &t.w.globals;
        let set_count = unsafe { get::<u16>(t.g(g.weather_set_count)) }.min(4);
        let pat_count = usize::from(unsafe { get::<u16>(t.g(g.day_patterns_count)) });
        let sets = unsafe { get::<*const SetEntry>(t.g(g.weather_sets_ptr)) };
        let pats = unsafe { get::<*const DayPattern>(t.g(g.day_patterns_ptr)) };
        if sets.is_null() || pats.is_null() || pat_count == 0 {
            return map;
        }
        for ci in 0..usize::from(set_count) {
            let set = unsafe { *sets.add(ci) };
            if set.cycles.is_null() {
                continue;
            }
            let sub_count = usize::from(set.count).min(2);
            for si in 0..sub_count {
                let rank = ci * 2 + si;
                if rank >= MAX_SUBSEASONS {
                    continue;
                }
                let cyc = unsafe { *set.cycles.add(si) };
                if cyc.days.is_null() {
                    continue;
                }
                for d in 0..usize::from(cyc.count) {
                    let pat_idx = unsafe { *cyc.days.add(d) } as usize;
                    if pat_idx >= pat_count {
                        continue;
                    }
                    let pat = unsafe { *pats.add(pat_idx) };
                    if !pat.arr_a.is_null() {
                        for j in 0..usize::from(pat.count_a) {
                            let a = unsafe { *pat.arr_a.add(j) } as usize;
                            if a < MAX_WEATHER_TYPES {
                                map.in_schedule[a] = true;
                                map.any_populated = true;
                            }
                        }
                    }
                    if !pat.arr_b.is_null() {
                        for j in 0..usize::from(pat.count_b) {
                            let b = unsafe { *pat.arr_b.add(j) } as usize;
                            if b < MAX_WEATHER_TYPES {
                                map.in_schedule[b] = true;
                                map.any_populated = true;
                            }
                        }
                    }
                    if pat.arr_a.is_null() || pat.arr_b.is_null() {
                        continue;
                    }
                    let n = usize::from(pat.count_a.min(pat.count_b));
                    for j in 0..n {
                        let a = unsafe { *pat.arr_a.add(j) } as usize;
                        let b = unsafe { *pat.arr_b.add(j) } as usize;
                        if a < MAX_WEATHER_TYPES && b < MAX_WEATHER_TYPES {
                            if map.b_to_a[b] < 0 {
                                map.b_to_a[b] = a as i16;
                            }
                            if map.a_to_b[a][rank] < 0 {
                                map.a_to_b[a][rank] = b as i16;
                            }
                        }
                    }
                }
            }
        }
        map
    })
}

/// Whether only a script brings this type. No schedule has the base types (sunny, clouds, rain)
/// that scripts name either: those are ordinary weather, and a lock on one is as much left over
/// as a lock on a seasonal type.
unsafe fn is_scripted_only_weather(t: &At, type_idx: i32) -> bool {
    unsafe {
        is_outside_schedules(t, type_idx)
            && !(lock_limits() && type_kind(t, type_idx).is_some_and(is_everyday))
    }
}

unsafe fn is_outside_schedules(t: &At, type_idx: i32) -> bool {
    if type_idx < 0 || !unsafe { weather_tables_ready(t) } {
        return false;
    }
    unsafe { ensure_season_map(t) }.is_scripted_only_weather(type_idx)
}

/// Kinds of weather by name hash: a word for the log, and whether only the story (or a trainer)
/// brings it.
const KINDS: [(u32, &str, bool); 23] = [
    (0xF5A8_7B65, "high pressure", false),
    (0x614A_1F91, "sunny", false),
    (0x36A8_3D84, "clear", false),
    (0x5974_E8E5, "misty", false),
    (0xD61B_DE01, "fog", false),
    (0x30FD_AF5C, "clouds", false),
    (0xBB89_8D2D, "overcast", false),
    (0x19D4_F1D9, "dark overcast", false),
    // Two base types go by a name of their own: #6 (`dark_overcast`) and #16 (`am_overcast_light`);
    // both names are from larp-more-better v0.8.0.
    (0x27C5_E0D7, "dark overcast", false),
    (0xCD48_9A71, "light overcast", false),
    (0x995C_7F44, "drizzle", false),
    (0xE726_79D5, "shower", false),
    (0x031E_5073, "showers", false),
    (0xE7CB_5783, "heavy shower", false),
    (0x54A6_9840, "rain", false),
    (0x7D71_0BF6, "heavy rain", false),
    (0xB677_829F, "thunder", false),
    (0x606D_FA69, "thunder and lightning", false),
    (0x7C1C_4A13, "thunderstorm", false),
    (0x75A9_E268, "hail", true),
    (0xB17F_6111, "sandstorm", true),
    (0x6515_D1FA, "tropical storm", true),
    (0x320D_0951, "hurricane", true),
];

/// A kind not listed counts as the story's, so that nothing unknown is cut short.
fn is_everyday(kind: u32) -> bool {
    KINDS.iter().any(|&(hash, _, story)| hash == kind && !story)
}

/// The kind of a type (its name hash), from the type's record in the title's table; a base type
/// is its own kind. `rain.rs` has the layout.
unsafe fn type_kind(t: &At, type_idx: i32) -> Option<u32> {
    const STRIDE: usize = 0x38;
    const BASE_TYPES: i32 = 17;
    let g = &t.w.globals;
    let count = unsafe { get::<u32>(t.g(g.type_count)) };
    let table = unsafe { get::<usize>(t.g(g.types_ptr)) };
    if table == 0 || count > 512 || !u32::try_from(type_idx).is_ok_and(|i| i < count) {
        return None;
    }
    record_kind(table + type_idx as usize * STRIDE, type_idx < BASE_TYPES)
}

/// `None` for a record that is not filled in yet. A load may rebuild the table, so Windows checks
/// each address: a stale one must not end the game.
fn record_kind(record: usize, base_type: bool) -> Option<u32> {
    const KIND: usize = 0x30;
    fn read<const N: usize>(address: usize) -> Option<[u8; N]> {
        use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        if address == 0 {
            return None;
        }
        let mut bytes = [0u8; N];
        let mut got = 0usize;
        // SAFETY: `ReadProcessMemory` safely validates readability of `address`
        // without faulting on a stale or rebuilt table pointer.
        let ok = unsafe {
            ReadProcessMemory(
                GetCurrentProcess(),
                address as *const core::ffi::c_void,
                bytes.as_mut_ptr().cast(),
                N,
                &mut got,
            )
        };
        (ok != 0 && got == N).then_some(bytes)
    }
    let name = match usize::from_le_bytes(read(record + KIND)?) {
        0 if base_type => record,
        kind => kind,
    };
    read(name).map(u32::from_le_bytes)
}

/// A type as the log names it: `rain (#8)`.
unsafe fn type_name(t: &At, type_idx: i32) -> String {
    let kind = unsafe { type_kind(t, type_idx) }.unwrap_or(0);
    match KINDS.iter().find(|k| k.0 == kind) {
        Some((_, name, _)) => format!("{name} (#{type_idx})"),
        None => format!("kind {kind:#010x} (#{type_idx})"),
    }
}

#[inline]
fn is_mission_or_preset_active(on_mission: u8, active_presets: u32) -> bool {
    on_mission != 0 || active_presets > 0
}

/// Matches `FUN_142371b40`'s exact completion threshold.
#[inline]
fn overtime_will_complete(over_rem_ms: f32, dur_ms: f32, dt: f32) -> bool {
    let next_rem = over_rem_ms - 1000.0 * dt;
    let ratio = next_rem / dur_ms;
    let interp = if ratio < 0.0 { 1.0 } else { 1.0 - ratio.min(1.0) };
    interp >= 1.0
}

/// Whether an overtime transition started with `bPersist=0` (exposed by Fix 1)
/// should still persist on completion because a mission, atmosphere preset, or
/// scripted-only non-seasonal weather (e.g. hurricane) owns it and no script
/// explicitly called `CLEAR_WEATHER_TYPE_PERSIST` mid-transition.
#[inline]
fn should_preserve_overtime_as_persist(
    on_mission: u8,
    active_presets: u32,
    rel_pending: u8,
    pers_before: u8,
    over_type: i32,
    is_scripted_only: bool,
    explicitly_cleared: bool,
) -> bool {
    rel_pending == 0
        && pers_before == 0
        && over_type >= 0
        && !explicitly_cleared
        && (is_mission_or_preset_active(on_mission, active_presets) || is_scripted_only)
}

/// Whether Fix 2b may force a dynamic fallback after `handoff_to_dynamic(type_idx, 0)`
/// left `force_type_idx` set. Blocked while a mission, atmosphere preset, or
/// scripted-only non-seasonal weather is active so we never start a 45 s sunny
/// overtime on top of scripted mission/preset weather.
#[inline]
fn should_fallback_unmapped_handoff(
    allow_fallback: u8,
    force: i32,
    over: i32,
    on_mission: u8,
    active_presets: u32,
    is_scripted_only: bool,
) -> bool {
    allow_fallback == 0
        && force >= 0
        && over == -1
        && !is_mission_or_preset_active(on_mission, active_presets)
        && !is_scripted_only
}

/// Whether Fix 5 (`_RESET_WEATHER_OVERRIDES`) may clear residual lock/freeze state.
#[inline]
fn should_reset_overrides_run(on_mission: u8, active_presets: u32) -> bool {
    !is_mission_or_preset_active(on_mission, active_presets)
}

/// Whether Fix 6 may switch the active weather cycle/subseason to `story_min_rank`.
/// Skips special non-seasonal cycle sets (`cur_ci >= 4`), explicit weather overrides,
/// missions, atmosphere presets, and active locks/transitions.
#[inline]
#[allow(clippy::too_many_arguments)]
fn should_sync_season(
    cur_ci: u32,
    override_type: i32,
    on_mission: u8,
    active_presets: u32,
    force_type: i32,
    frozen: u8,
    over_type: i32,
    script_trans_active: bool,
) -> bool {
    cur_ci < 4
        && override_type < 0
        && !is_mission_or_preset_active(on_mission, active_presets)
        && force_type < 0
        && frozen == 0
        && over_type == -1
        && !script_trans_active
}

/// The types a hold keeps on screen.
#[derive(Clone, Copy, PartialEq, Debug)]
enum HeldType {
    /// In one of the four seasons' schedules (or a freeze of whatever was there).
    Seasonal,
    /// In no schedule, but ordinary weather: the base types that scripts name.
    Everyday,
    /// Weather only a script brings (`is_scripted_only_weather`).
    Story,
}

/// Free-roam orphaned-lock watchdog policy (Fix 7). Returns `Some((grace_sec, reason))`
/// when the watchdog should accumulate time toward releasing a stuck hold, or `None`
/// when the current weather state is legitimately owned (mission, preset, special
/// cycle `cur_ci >= 4`, release/transition in flight). Without `limits`, a lock on a type
/// outside the seasons is owned as well unless a mission/preset ended just now.
#[inline]
#[allow(clippy::too_many_arguments)]
fn watchdog_policy(
    cur_ci: u32,
    on_mission: u8,
    active_presets: u32,
    release_in_flight: bool,
    hold: &Hold,
    held: HeldType,
    recent_mission: bool,
    there_at_mission_end: bool,
    recent_save: bool,
    limits: bool,
) -> Option<(f32, &'static str)> {
    // A storm that the story brings after the mission is not left over from it. Ordinary weather
    // is, also when a change that the mission started ends shortly after it.
    let left_by_mission = match held {
        HeldType::Story if limits => there_at_mission_end,
        _ => recent_mission || (limits && there_at_mission_end),
    };
    if *hold == Hold::NONE
        || cur_ci >= 4
        || is_mission_or_preset_active(on_mission, active_presets)
        || release_in_flight
        || (!limits && held != HeldType::Seasonal && !left_by_mission)
    {
        return None;
    }
    let (sec, why) = match held {
        HeldType::Story if limits && left_by_mission => {
            (STORY_AFTER_MISSION_SEC, "story weather left by a mission")
        }
        HeldType::Story if limits => (STORY_SEC, "story weather that nothing ended"),
        _ if left_by_mission => (POST_MISSION_GRACE_SEC, "post-mission grace elapsed"),
        HeldType::Everyday => (IDLE_SCRIPT_SEC, "a script's lock left in free roam"),
        _ if recent_save => (POST_SAVE_GRACE_SEC, "post-save grace elapsed"),
        _ => (FREEROAM_TIMEOUT_SEC, "free-roam timeout elapsed"),
    };
    if (hold.override_type >= 0 || hold.blend.is_some()) && sec < IDLE_SCRIPT_SEC {
        return Some((IDLE_SCRIPT_SEC, "a script's override or blend stood still"));
    }
    Some((sec, why))
}

/// The weather on screen below a timed change: one type, or a part of the way to the next.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Shown {
    prev: i32,
    next: i32,
    interp: f32,
}

impl Shown {
    fn only(type_idx: i32) -> Self {
        Self { prev: type_idx, next: type_idx, interp: 0.0 }
    }

    /// # Safety
    /// The title's weather globals must be mapped at `t`.
    unsafe fn read(t: &At) -> Self {
        let g = &t.w.globals;
        unsafe {
            let interp = get::<f32>(t.g(g.type_interp));
            Self {
                prev: get(t.g(g.prev_type_idx)),
                next: get(t.g(g.next_type_idx)),
                interp: if interp.is_finite() { interp.clamp(0.0, 1.0) } else { 0.0 },
            }
        }
    }

    /// # Safety
    /// As [`Shown::read`], on the title's weather thread.
    unsafe fn write(self, t: &At) {
        let g = &t.w.globals;
        unsafe {
            put(t.g(g.prev_type_idx), self.prev);
            put(t.g(g.next_type_idx), self.next);
            put(t.g(g.type_interp), self.interp);
        }
    }

    fn mostly(self) -> i32 {
        if self.interp >= 0.5 { self.next } else { self.prev }
    }

    /// How much of the sky is of this type, 0 to 1.
    fn part(self, type_idx: i32) -> f32 {
        let mut part = 0.0;
        if self.prev == type_idx {
            part += 1.0 - self.interp;
        }
        if self.next == type_idx {
            part += self.interp;
        }
        part
    }

    /// The largest change of any type's part from this to `to`.
    fn step(self, to: Self) -> f32 {
        [self.prev, self.next, to.prev, to.next]
            .into_iter()
            .map(|i| (self.part(i) - to.part(i)).abs())
            .fold(0.0, f32::max)
    }
}

/// A fade from what is on screen: it starts as `shown` looks and ends with `shown.next` alone.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Fade {
    shown: Shown,
    /// Whether it ends with the schedule's weather. Only two types can be on screen, so between two
    /// others the one under way is completed first and the schedule's comes after it.
    last: bool,
}

/// The way from `before` to the schedule's `after`, or `None` if the eye cannot tell them apart.
fn plan_fade(before: Shown, after: Shown) -> Option<Fade> {
    if before.step(after) <= MAX_STEP {
        return None;
    }
    let to = after.mostly();
    let turned = Shown { prev: before.next, next: before.prev, interp: 1.0 - before.interp };
    let single = before.prev == before.next || before.part(before.mostly()) >= 1.0 - MAX_STEP * 0.5;
    let (shown, last) = if single {
        (Shown { prev: before.mostly(), next: to, interp: 0.0 }, true)
    } else if to == before.next {
        (before, true)
    } else if to == before.prev {
        (turned, true)
    } else {
        (if before.mostly() == before.next { before } else { turned }, false)
    };
    Some(Fade { shown, last })
}

/// A fade as its two types and whether it is the last, to know it from a script's own.
fn fade_id(prev: i32, next: i32, last: bool) -> u64 {
    (u64::from(prev as u32 & 0xFFFF) << 32) | (u64::from(next as u32 & 0xFFFF) << 1) | u64::from(last)
}

/// The title's scripted transition, which [`fade`] borrows: it moves the weather on screen itself,
/// so clouds, light and rain go together, and then hands its last type to the schedule. How far it
/// is, its seconds in all and those gone (three f32) follow its two types.
const TRANS_INTERP: usize = 4;
const TRANS_SEC: usize = 8;
const TRANS_GONE: usize = 12;

/// # Safety
/// On the title's weather thread, with its globals mapped at `t`.
unsafe fn start_fade(t: &At, fade: Fade, sec: f32) {
    let g = &t.w.globals;
    let Fade { shown, last } = fade;
    let sec = if sec.is_finite() { sec.max(0.001) } else { FADE_SEC };
    unsafe {
        shown.write(t);
        put::<f32>(t.g(g.script_trans_next + TRANS_INTERP), shown.interp);
        put::<f32>(t.g(g.script_trans_next + TRANS_SEC), sec);
        put::<f32>(t.g(g.script_trans_next + TRANS_GONE), shown.interp * sec);
        put::<i32>(t.g(g.script_trans_prev), shown.prev);
        put::<i32>(t.g(g.script_trans_next), shown.next);
    }
    FADE.store(fade_id(shown.prev, shown.next, last), Ordering::Release);
}

/// Whether the transition under way is one of [`start_fade`]'s, and if so whether it is the last.
unsafe fn our_fade(t: &At) -> Option<bool> {
    let g = &t.w.globals;
    let (prev, next) = unsafe { (get::<i32>(t.g(g.script_trans_prev)), get::<i32>(t.g(g.script_trans_next))) };
    if prev < 0 || next < 0 {
        return None;
    }
    let fade = FADE.load(Ordering::Acquire);
    [true, false].into_iter().find(|&last| fade == fade_id(prev, next, last))
}

unsafe fn clear_transition(t: &At) {
    let g = &t.w.globals;
    unsafe {
        put::<i32>(t.g(g.script_trans_prev), -1);
        put::<i32>(t.g(g.script_trans_next), -1);
    }
}

unsafe fn is_type(t: &At, type_idx: i32) -> bool {
    let count = unsafe { get::<u32>(t.g(t.w.globals.type_count)) };
    u32::try_from(type_idx).is_ok_and(|i| i < count)
}

/// One of the fixes gave the weather back: if the schedule has another one, it is faded.
fn expect_schedule() {
    if smooth() {
        RELEASED.store(RELEASE_TICKS, Ordering::Release);
    }
}

/// Before the title's update: a fade that only completed what was on screen makes room for the
/// schedule. (The title ends the last one itself.)
unsafe fn before_schedule(t: &At) -> Shown {
    let g = &t.w.globals;
    unsafe {
        if our_fade(t) == Some(false) && get::<f32>(t.g(g.script_trans_next + TRANS_INTERP)) >= 1.0 {
            Shown::only(get(t.g(g.script_trans_next))).write(t);
            clear_transition(t);
            expect_schedule();
        }
        Shown::read(t)
    }
}

/// After the title's update: where the schedule took over with another weather than `before`, puts
/// that back and starts the fade.
unsafe fn after_schedule(t: &At, before: Shown) {
    let left = RELEASED.load(Ordering::Acquire);
    if left == 0 {
        return;
    }
    let g = &t.w.globals;
    unsafe {
        let held = get::<i32>(t.g(g.force_type_idx)) >= 0
            || get::<u8>(t.g(g.freeze_weather)) != 0
            || get::<i32>(t.g(g.override_type_idx)) >= 0
            || (get::<i32>(t.g(g.script_trans_prev)) != -1 && get::<i32>(t.g(g.script_trans_next)) != -1);
        if held {
            // A script has taken the weather meanwhile.
            RELEASED.store(0, Ordering::Release);
            return;
        }
        RELEASED.store(left - 1, Ordering::Release);
        let after = Shown::read(t);
        if ![before.prev, before.next, after.prev, after.next].into_iter().all(|i| is_type(t, i)) {
            return;
        }
        if let Some(fade) = plan_fade(before, after) {
            RELEASED.store(0, Ordering::Release);
            start_fade(t, fade, FADE_SEC);
            tracing::debug!("weather: fades from {before:?} to the schedule's {after:?} ({fade:?})");
        }
    }
}

/// What decides the weather now, for the log.
fn held_by(hold: &Hold, over_type: i32, release_pending: u8, waits: bool) -> String {
    let mut by = Vec::new();
    if hold.force >= 0 {
        by.push(format!("a script's lock on #{}", hold.force));
    }
    if hold.frozen != 0 {
        by.push("a script's freeze".to_owned());
    }
    if hold.override_type >= 0 {
        by.push(format!("a script's override with #{}", hold.override_type));
    }
    if let Some((prev, next, _)) = hold.blend {
        by.push(format!("a script's blend of #{prev} and #{next}"));
    }
    if over_type != -1 {
        let what = if release_pending != 0 { "the way back to the schedule over" } else { "a timed change to" };
        by.push(format!("{what} #{over_type}"));
    }
    if waits {
        by.push("a wait for the schedule to catch up".to_owned());
    }
    if by.is_empty() { "the schedule".to_owned() } else { by.join(", ") }
}

/// Where the schedule is (`winter 1, day 12 of 54`), and that day's types with their times.
/// Call with the tables ready and a valid clock.
unsafe fn schedule_today(t: &At, clk: &DateTime) -> (String, String) {
    let g = &t.w.globals;
    unsafe {
        let ci = get::<u32>(t.g(g.active_cycle_idx)) as usize;
        let si = get::<u32>(t.g(g.active_season_idx)) as usize;
        let cyc = *(*get::<*const SetEntry>(t.g(g.weather_sets_ptr)).add(ci)).cycles.add(si);
        let mut shifted = *clk;
        t.add_days(&mut shifted, get::<i32>(t.g(g.day_offset)));
        t.add_seconds(&mut shifted, (get::<f32>(t.g(g.time_offset)) * 86_400.0) as i32);
        let day = t.days_since_year(&shifted, 1970).max(0) as usize % usize::from(cyc.count);
        let season = match ["winter", "spring", "summer", "autumn"].get(ci) {
            Some(name) => format!("{name} {}, day {} of {}", si + 1, day + 1, cyc.count),
            None => format!("special set {ci}/{si}, day {} of {}", day + 1, cyc.count),
        };
        let pattern = *cyc.days.add(day) as usize;
        if pattern >= usize::from(get::<u16>(t.g(g.day_patterns_count))) {
            return (season, String::new());
        }
        let pat = *get::<*const DayPattern>(t.g(g.day_patterns_ptr)).add(pattern);
        let (types, count) = if pat.arr_b.is_null() || pat.count_b == 0 {
            (pat.arr_a, pat.count_a)
        } else {
            (pat.arr_b, pat.count_b)
        };
        if types.is_null() || pat.cum_times.is_null() {
            return (season, String::new());
        }
        let day: Vec<String> = (0..usize::from(count.min(pat.count_t)))
            .map(|j| format!("{} {}", hhmm(*pat.cum_times.add(j)), type_name(t, *types.add(j) as i32)))
            .collect();
        (season, day.join(", "))
    }
}

/// A fraction of a day as a time: `0.5` is `12:00`.
fn hhmm(frac: f32) -> String {
    let min = (frac.clamp(0.0, 1.0) * 1440.0).round() as u32;
    format!("{:02}:{:02}", min / 60, min % 60)
}

/// Scans the active subseason's generic `arr_a` slots directly for `type_idx`.
unsafe fn find_in_season_array_a(t: &At, type_idx: i32, out_day_off: *mut i32, out_time_off: *mut f32) -> bool {
    if type_idx < 0 || out_day_off.is_null() || out_time_off.is_null() || !unsafe { weather_tables_ready(t) } {
        return false;
    }
    let g = &t.w.globals;
    let ci = unsafe { get::<u32>(t.g(g.active_cycle_idx)) } as usize;
    let si = unsafe { get::<u32>(t.g(g.active_season_idx)) } as usize;
    let sets = unsafe { get::<*const SetEntry>(t.g(g.weather_sets_ptr)) };
    let pats = unsafe { get::<*const DayPattern>(t.g(g.day_patterns_ptr)) };
    let pat_count = usize::from(unsafe { get::<u16>(t.g(g.day_patterns_count)) });
    let cyc = unsafe { *(*sets.add(ci)).cycles.add(si) };
    let num_days = u32::from(cyc.count);
    if num_days == 0 {
        return false;
    }

    let clk = unsafe { get::<DateTime>(t.g(g.clock)) };
    if !clock_is_valid(&clk) {
        return false;
    }
    let raw_days = unsafe { t.days_since_year(&clk, 1970) }.max(0);
    let base_idx = (raw_days as u32) % num_days;
    let cur_frac = time_of_day_fraction(&clk);

    for d in 0..num_days {
        let idx = ((base_idx + d) % num_days) as usize;
        let pat_idx = unsafe { *cyc.days.add(idx) } as usize;
        if pat_idx >= pat_count {
            continue;
        }
        let pat = unsafe { *pats.add(pat_idx) };
        if pat.arr_a.is_null() || pat.cum_times.is_null() || pat.count_a == 0 || pat.count_t < pat.count_a {
            continue;
        }
        let mut found = false;
        let mut best_time = 0.0f32;
        let mut best_dist = 2.0f32;
        for j in 0..usize::from(pat.count_a) {
            if unsafe { *pat.arr_a.add(j) } as i32 == type_idx {
                let frac = unsafe { *pat.cum_times.add(j) };
                let dist = (frac - cur_frac).abs();
                if dist < best_dist {
                    best_dist = dist;
                    best_time = frac;
                    found = true;
                }
            }
        }
        if found {
            let mut diff = best_time - cur_frac;
            if diff.abs() < 0.01 {
                diff = 0.0;
            }
            unsafe {
                *out_day_off = d as i32;
                *out_time_off = diff;
            }
            return true;
        }
    }
    false
}

unsafe fn query_story_min_rank(t: &At) -> i32 {
    let g = &t.w.globals;
    let slots = unsafe { get::<u32>(t.g(g.story_cond_slots)) };
    let table = unsafe { get::<usize>(t.g(g.story_cond_table_ptr)) };
    if slots == 0 || table == 0 {
        return 0;
    }
    for &(cond_hash, ci, si) in &t.w.story_stages {
        if unsafe { t.condition_is_active(cond_hash) } {
            return (ci * 2 + si) as i32;
        }
    }
    0
}

// ---------------------------------------------------------------------------
// Detour implementations
// ---------------------------------------------------------------------------

/// Fix 2a: Season-suffix / runtime `DayPattern` lookup + non-negative `day_offset`.
extern "system" fn hook_find_weather_in_season(type_idx: i32, out_day_off: *mut i32, out_time_off: *mut f32) -> u8 {
    find_weather_in_season(at(), type_idx, out_day_off, out_time_off)
}

fn find_weather_in_season(t: &At, type_idx: i32, out_day_off: *mut i32, out_time_off: *mut f32) -> u8 {
    let orig: extern "system" fn(i32, *mut i32, *mut f32) -> u8 =
        unsafe { std::mem::transmute(ORIG_FIND_WEATHER_IN_SEASON.load(Ordering::Acquire)) };
    let mut ok = orig(type_idx, out_day_off, out_time_off);

    unsafe {
        if ok == 0 && weather_tables_ready(t) {
            let g = &t.w.globals;
            let ci = get::<u32>(t.g(g.active_cycle_idx)) as usize;
            let si = get::<u32>(t.g(g.active_season_idx)) as usize;
            let rank = ci * 2 + si;

            // 1. Direct scan of the active subseason's generic `arr_a` slots.
            if find_in_season_array_a(t, type_idx, out_day_off, out_time_off) {
                ok = 1;
                tracing::debug!("weather: matched type #{type_idx} via active subseason arr_a (cycle={ci}, sub={si})");
            }

            // 2. Runtime equivalence graph across loaded `DayPattern` tables.
            if ok == 0 && type_idx >= 0 && (type_idx as usize) < MAX_WEATHER_TYPES && rank < MAX_SUBSEASONS {
                let map = ensure_season_map(t);
                let mut candidate = i32::from(map.a_to_b[type_idx as usize][rank]);
                if candidate < 0 {
                    let canon = map.b_to_a[type_idx as usize];
                    if canon >= 0 && (canon as usize) < MAX_WEATHER_TYPES {
                        candidate = i32::from(map.a_to_b[canon as usize][rank]);
                        if candidate < 0 && find_in_season_array_a(t, i32::from(canon), out_day_off, out_time_off) {
                            ok = 1;
                            tracing::debug!(
                                "weather: remapped type #{type_idx} via canonical #{canon} in arr_a (cycle={ci}, sub={si})"
                            );
                        }
                    }
                }
                if ok == 0 && candidate >= 0 && candidate != type_idx {
                    ok = orig(candidate, out_day_off, out_time_off);
                    if ok != 0 {
                        tracing::debug!(
                            "weather: remapped type #{type_idx} -> #{candidate} (cycle={ci}, sub={si})"
                        );
                    }
                }
            }
        }

        // Keep `*out_day_off >= 0` so negative offsets never push 1970-01-XX
        // into 1969 inside `days_since_year(..., 1970)`.
        if ok != 0 && !out_day_off.is_null() && !out_time_off.is_null() && weather_tables_ready(t) {
            let g = &t.w.globals;
            let ci = get::<u32>(t.g(g.active_cycle_idx)) as usize;
            let si = get::<u32>(t.g(g.active_season_idx)) as usize;
            let sets = get::<*const SetEntry>(t.g(g.weather_sets_ptr));
            let num_days = i32::from((*(*sets.add(ci)).cycles.add(si)).count);
            if num_days > 0 {
                let mut day_off = *out_day_off;
                while day_off < 0 {
                    day_off += num_days;
                }
                let clk = get::<DateTime>(t.g(g.clock));
                let raw_days = t.days_since_year(&clk, 1970);
                if raw_days + day_off <= 0 && *out_time_off < 0.0 {
                    day_off += num_days;
                }
                *out_day_off = day_off;
            }
        }
    }
    ok
}

/// Fix 2b: Never leave `force_type_idx` stuck when `allow_fallback == 0` fails lookup
/// in free roam, while preserving active mission, atmosphere preset, and scripted-only
/// (e.g. hurricane) weather transitions.
extern "system" fn hook_handoff_to_dynamic(type_idx: i32, allow_fallback: u8) {
    handoff_to_dynamic(at(), type_idx, allow_fallback);
}

fn handoff_to_dynamic(t: &At, type_idx: i32, allow_fallback: u8) {
    let before = unsafe { Shown::read(t) };
    let orig: extern "system" fn(i32, u8) =
        unsafe { std::mem::transmute(ORIG_HANDOFF_TO_DYNAMIC.load(Ordering::Acquire)) };
    orig(type_idx, allow_fallback);

    unsafe {
        let g = &t.w.globals;
        let force = get::<i32>(t.g(g.force_type_idx));
        let over = get::<i32>(t.g(g.over_type_idx));
        let on_mission = get::<u8>(t.g(g.on_mission_flag));
        let active_presets = get_active_preset_count(t);
        let scripted_only = is_scripted_only_weather(t, type_idx) || is_scripted_only_weather(t, force);
        if should_fallback_unmapped_handoff(allow_fallback, force, over, on_mission, active_presets, scripted_only) {
            tracing::debug!("weather: unmapped handoff for type #{type_idx}, falling back to dynamic");
            if smooth() {
                t.clear_forced_weather();
                expect_schedule();
                return;
            }
            orig(type_idx, 1);
            if get::<i32>(t.g(g.force_type_idx)) >= 0 && get::<i32>(t.g(g.over_type_idx)) == -1 {
                t.clear_forced_weather();
            }
        } else if force < 0 && over == -1 && before.mostly() == type_idx {
            // The schedule was moved to this type, or to its season's kind of it: the sky should
            // stay as it is. (A type that is not on screen is a script's cut.)
            expect_schedule();
        }
    }
}

/// Fix 2c: Also clear `persist_after_over` when `CLEAR_WEATHER_TYPE_PERSIST`
/// runs mid-overtime transition, and record the explicit clear so mission/scripted
/// overtime preservation respects it.
extern "system" fn hook_clear_weather_persist() {
    clear_weather_persist(at());
}

fn clear_weather_persist(t: &At) {
    unsafe {
        let g = &t.w.globals;
        let force = get::<i32>(t.g(g.force_type_idx));
        let over = get::<i32>(t.g(g.over_type_idx));
        let pers_after = get::<u8>(t.g(g.persist_after_over));
        if over != -1 {
            EXPLICIT_OVER_CLEAR.store(over, Ordering::Release);
        }
        if force < 0 && over != -1 && pers_after == 1 {
            put::<u8>(t.g(g.persist_after_over), 0);
            tracing::debug!("weather: cleared mid-overtime persist flag for type #{over}");
        }
        if over != -1 && smooth() {
            // The title would drop the change under way in this frame, together with the lock below
            // it. It ends first, and then the schedule follows.
            put::<u8>(t.g(g.persist_after_over), 0);
            return;
        }
    }
    let orig: extern "system" fn() =
        unsafe { std::mem::transmute(ORIG_CLEAR_WEATHER_PERSIST.load(Ordering::Acquire)) };
    orig();
}

/// Ends a lock (`force_type_idx`), or lets the timed change over it end without one.
unsafe fn end_lock(t: &At) {
    let g = &t.w.globals;
    unsafe {
        let force = get::<i32>(t.g(g.force_type_idx));
        if smooth() && force >= 0 && get::<i32>(t.g(g.over_type_idx)) == -1 {
            handoff_to_dynamic(t, force, 0);
        } else {
            clear_weather_persist(t);
        }
        if get::<i32>(t.g(g.force_type_idx)) >= 0 && get::<i32>(t.g(g.over_type_idx)) == -1 {
            t.clear_forced_weather();
        }
    }
    expect_schedule();
}

/// Fix 5: Implement `_RESET_WEATHER_OVERRIDES` (empty lock/unlock stub in this build),
/// without clobbering active mission or atmosphere-preset weather.
extern "system" fn hook_reset_weather_overrides(ctx: usize) -> i64 {
    reset_weather_overrides(at(), ctx)
}

fn reset_weather_overrides(t: &At, ctx: usize) -> i64 {
    let orig: extern "system" fn(usize) -> i64 =
        unsafe { std::mem::transmute(ORIG_RESET_WEATHER_OVERRIDES.load(Ordering::Acquire)) };
    let ret = orig(ctx);
    if ctx == 0 {
        return ret;
    }

    unsafe {
        // Negative arg count at ctx+16 is a native-ID discovery query, not a script call.
        let arg_count = get::<i32>(ctx + 16);
        if arg_count < 0 {
            return ret;
        }
        t.lock_mutex();
        let g = &t.w.globals;
        let on_mission = get::<u8>(t.g(g.on_mission_flag));
        let active_presets = get_active_preset_count(t);
        if should_reset_overrides_run(on_mission, active_presets) {
            let force = get::<i32>(t.g(g.force_type_idx));
            let over = get::<i32>(t.g(g.over_type_idx));
            let freeze = get::<u8>(t.g(g.freeze_weather));
            let pers_after = get::<u8>(t.g(g.persist_after_over));
            if force >= 0 || freeze != 0 || (over != -1 && pers_after == 1) {
                put::<u8>(t.g(g.freeze_weather), 0);
                if over != -1 && pers_after == 1 {
                    put::<u8>(t.g(g.persist_after_over), 0);
                }
                end_lock(t);
                tracing::debug!("weather: _RESET_WEATHER_OVERRIDES cleared residual lock/freeze");
            }
        }
        t.unlock_mutex();
    }
    ret
}

/// The day before in a schedule of `num_days` (not 0) that repeats.
fn day_before(day: u32, num_days: u32) -> u32 {
    (day % num_days + num_days - 1) % num_days
}

/// Fix 4: Fix unsigned `(day_idx - 1) % num_days` wraparound on day 0.
extern "system" fn hook_get_prev_day_pattern(state: *const SeasonDayState) -> usize {
    get_prev_day_pattern(at(), state)
}

fn get_prev_day_pattern(t: &At, state: *const SeasonDayState) -> usize {
    let orig: extern "system" fn(*const SeasonDayState) -> usize =
        unsafe { std::mem::transmute(ORIG_GET_PREV_DAY_PATTERN.load(Ordering::Acquire)) };
    if state.is_null() || !unsafe { weather_tables_ready(t) } {
        return orig(state);
    }

    unsafe {
        let g = &t.w.globals;
        let s = *state;
        let set_count = get::<u16>(t.g(g.weather_set_count));
        if s.cycle_idx >= u32::from(set_count) {
            return orig(state);
        }
        let sets = get::<*const SetEntry>(t.g(g.weather_sets_ptr));
        let set = *sets.add(s.cycle_idx as usize);
        if set.cycles.is_null() || s.season_idx >= u32::from(set.count) {
            return orig(state);
        }
        let cyc = *set.cycles.add(s.season_idx as usize);
        let num_days = u32::from(cyc.count);
        if cyc.days.is_null() || num_days == 0 {
            return orig(state);
        }

        if s.day_idx == 0 {
            let n = DAY0_WRAPS_FIXED.fetch_add(1, Ordering::Relaxed) + 1;
            if n == 1 || n.is_power_of_two() {
                tracing::debug!("weather: day-0 previous-day wraparound prevented ({n}x)");
            }
        }
        let prev_idx = day_before(s.day_idx, num_days);
        let pat_idx = *cyc.days.add(prev_idx as usize) as usize;
        let pat_count = usize::from(get::<u16>(t.g(g.day_patterns_count)));
        if pat_idx >= pat_count {
            return orig(state);
        }
        let pat_base = get::<usize>(t.g(g.day_patterns_ptr));
        pat_base + pat_idx * std::mem::size_of::<DayPattern>()
    }
}

/// Fix 3c: Align forecast/check queries with `time_offset`.
extern "system" fn hook_eval_offset_hours(hours_ahead: f32, out: *mut WeatherEvalOut) {
    let t = at();
    let time_off_hours = unsafe { get::<f32>(t.g(t.w.globals.time_offset)) } * 24.0;
    let orig: extern "system" fn(f32, *mut WeatherEvalOut) =
        unsafe { std::mem::transmute(ORIG_EVAL_OFFSET_HOURS.load(Ordering::Acquire)) };
    orig(hours_ahead + time_off_hours, out);
}

/// Fix 3a: Align Stage-2 overtime release probe and `hold_until_epoch_sec` to
/// the shifted `(clock + day_offset + time_offset)` domain.
extern "system" fn hook_update_overtime(allow_complete: u8) -> u8 {
    update_overtime(at(), allow_complete)
}

fn update_overtime(t: &At, allow_complete: u8) -> u8 {
    let orig: extern "system" fn(u8) -> u8 =
        unsafe { std::mem::transmute(ORIG_UPDATE_OVERTIME.load(Ordering::Acquire)) };

    unsafe {
        let g = &t.w.globals;
        let over_before = get::<i32>(t.g(g.over_type_idx));
        if over_before == -1 {
            EXPLICIT_OVER_CLEAR.store(-1, Ordering::Release);
            return 0;
        }
        let saved_clear = EXPLICIT_OVER_CLEAR.load(Ordering::Acquire);
        if saved_clear != -1 && saved_clear != over_before {
            EXPLICIT_OVER_CLEAR.store(-1, Ordering::Release);
        }

        // Guard against 0/0 NaN if duration <= 0 or NaN.
        let mut dur_ms = get::<f32>(t.g(g.over_dur_ms));
        if !(dur_ms > 0.0) {
            dur_ms = 1.0;
            put::<f32>(t.g(g.over_dur_ms), dur_ms);
            put::<f32>(t.g(g.over_rem_ms), 0.0);
        }

        let pers_before = get::<u8>(t.g(g.persist_after_over));
        let rel_pending_before = get::<u8>(t.g(g.release_pending));
        let dt = get::<f32>(t.g(g.frame_dt));
        let rem_before = get::<f32>(t.g(g.over_rem_ms));

        if allow_complete == 0 || rel_pending_before != 1 {
            let on_mission = get::<u8>(t.g(g.on_mission_flag));
            let active_presets = get_active_preset_count(t);
            let scripted_only = is_scripted_only_weather(t, over_before);
            let explicitly_cleared = EXPLICIT_OVER_CLEAR.load(Ordering::Acquire) == over_before;

            // Preserve scripted mission/preset/hurricane overtime transitions whose
            // caller passed `bPersist=0` (exposed by Fix 1): promoting `persist_after_over`
            // on the completing tick lets vanilla lock the target weather instead of
            // dropping it back to sunny seasonal weather.
            let promoted_persist = allow_complete != 0
                && overtime_will_complete(rem_before, dur_ms, dt)
                && should_preserve_overtime_as_persist(
                    on_mission,
                    active_presets,
                    rel_pending_before,
                    pers_before,
                    over_before,
                    scripted_only,
                    explicitly_cleared,
                );
            if promoted_persist {
                put::<u8>(t.g(g.persist_after_over), 1);
            }

            let done = orig(allow_complete);
            if done != 0 {
                EXPLICIT_OVER_CLEAR.store(-1, Ordering::Release);
                if promoted_persist {
                    tracing::debug!(
                        "weather: preserved scripted/mission overtime type #{over_before} as persistent"
                    );
                }
            } else if promoted_persist {
                put::<u8>(t.g(g.persist_after_over), 0);
            }

            // Fix 2b (overtime completion path): if Stage 1 finished with
            // persist_after_over == 0 and HandoffToDynamic(over_before, 0)
            // left force_type_idx set, release smoothly now that over_type_idx is -1
            // (free roam + seasonal weather only).
            if done != 0 && !promoted_persist && allow_complete != 0 && rel_pending_before == 0 && pers_before == 0 {
                let force_after = get::<i32>(t.g(g.force_type_idx));
                let over_after = get::<i32>(t.g(g.over_type_idx));
                let scripted_after = scripted_only || is_scripted_only_weather(t, force_after);
                let unmapped = should_fallback_unmapped_handoff(
                    0,
                    force_after,
                    over_after,
                    on_mission,
                    active_presets,
                    scripted_after,
                );
                if smooth() {
                    // The change has ended and its type is what is on screen, but below it is still
                    // the weather from before. No season has the base types that scripts name
                    // (rain), so the schedule would be there in the next frame.
                    let let_go = unmapped || (explicitly_cleared && force_after >= 0 && over_after == -1);
                    if let_go {
                        t.clear_forced_weather();
                    }
                    if over_after == -1 && (force_after < 0 || let_go) && is_type(t, over_before) {
                        Shown::only(over_before).write(t);
                        expect_schedule();
                    }
                } else if unmapped {
                    let handoff: extern "system" fn(i32, u8) =
                        std::mem::transmute(ORIG_HANDOFF_TO_DYNAMIC.load(Ordering::Acquire));
                    handoff(over_before, 1);
                    if get::<i32>(t.g(g.force_type_idx)) >= 0 && get::<i32>(t.g(g.over_type_idx)) == -1 {
                        t.clear_forced_weather();
                    }
                    tracing::debug!("weather: released unmapped overtime handoff for type #{over_before}");
                }
            }
            return done;
        }

        // Match the title's exact completion threshold (`FUN_142371b40`).
        if !overtime_will_complete(rem_before, dur_ms, dt) {
            return orig(allow_complete);
        }

        // Let the title finish Stage 1 cleanly without running its mismatched Stage-2 block.
        let rel_dur = get::<f32>(t.g(g.release_dur));
        put::<u8>(t.g(g.release_pending), 0);
        let done = orig(allow_complete);
        if done == 0 {
            put::<u8>(t.g(g.release_pending), 1);
            return 0;
        }
        EXPLICIT_OVER_CLEAR.store(-1, Ordering::Release);

        let cur_clock = get::<DateTime>(t.g(g.clock));
        if !clock_is_valid(&cur_clock) {
            return 1;
        }

        let mut ms_per_min = t.get_ms_per_game_min();
        if ms_per_min <= 0 {
            ms_per_min = 5000;
        }
        let base_game_sec = (rel_dur * 60_000.0) / (ms_per_min as f32);
        let mut cur_scale = get::<f32>(t.g(g.clock_time_scale));
        if cur_scale <= 0.0 {
            cur_scale = 1.0;
        }

        let day_off = get::<i32>(t.g(g.day_offset));
        let time_off = get::<f32>(t.g(g.time_offset));
        let time_off_sec = (time_off * 86_400.0) as i32;

        let mut probe = cur_clock;
        t.add_seconds(&mut probe, (cur_scale * base_game_sec) as i32);
        let future_scale = t.get_time_scale_for_tod(time_of_day_fraction(&probe));
        if future_scale > cur_scale {
            probe = cur_clock;
            t.add_seconds(&mut probe, (future_scale * base_game_sec) as i32);
        }

        // Include `time_offset` before probing dynamic weather.
        t.add_seconds(&mut probe, time_off_sec);
        let mut probe_copy = probe;
        let mut sd_state = SeasonDayState::default();
        let mut eval_out = WeatherEvalOut::default();
        t.eval_dynamic_at_date(&mut probe_copy, &mut sd_state, &mut eval_out);

        if smooth() && is_type(t, over_before) && is_type(t, eval_out.next_type as i32) {
            // From the type on screen, whatever is below it by now.
            t.clear_forced_weather();
            let shown = Shown { prev: over_before, next: eval_out.next_type as i32, interp: 0.0 };
            start_fade(t, Fade { shown, last: true }, rel_dur);
        } else {
            t.start_overtime_weather(eval_out.next_type, rel_dur, 0);
        }
        put::<u8>(t.g(g.release_pending), 0);
        put::<i32>(t.g(g.hold_until_epoch_sec), 0);

        if eval_out.interp < 1.0 {
            let shifted_frac = time_of_day_fraction(&probe_copy);
            let seg_end = t.find_segment_end_time(&sd_state, shifted_frac);
            let seg_start = t.find_segment_start_time(&sd_state, shifted_frac);
            let trans_frac = get::<f32>(t.g(g.transition_frac));
            let hold_frac = (seg_start + trans_frac * (seg_end - seg_start)).clamp(0.0, 0.9999);

            let (mut h, mut m, mut s) = (0u32, 0u32, 0u32);
            t.frac_day_to_hms(hold_frac, &mut h, &mut m, &mut s);

            // Compute `hold_until` in the same shifted clock domain as expiry checks.
            let mut shifted_now = cur_clock;
            t.add_days(&mut shifted_now, day_off);
            t.add_seconds(&mut shifted_now, time_off_sec);

            let mut hold_date = shifted_now;
            hold_date.hour = h.min(23) as i32;
            hold_date.minute = m.min(59) as i32;
            hold_date.second = s.min(59) as i32;
            hold_date.ms = 0;

            if t.diff_seconds(&shifted_now, &hold_date) < 0 {
                t.add_days(&mut hold_date, 1);
            }
            put::<i32>(t.g(g.hold_until_epoch_sec), t.epoch_seconds(&hold_date, 1970));
        }

        tracing::debug!(
            "weather: synced Stage-2 release -> type #{} (rel={rel_dur:.0}s, hold={})",
            eval_out.next_type,
            get::<i32>(t.g(g.hold_until_epoch_sec))
        );
    }
    1
}

extern "system" fn hook_weather_clock_save(save_buf: usize) -> i64 {
    let orig: extern "system" fn(usize) -> i64 =
        unsafe { std::mem::transmute(ORIG_WEATHER_CLOCK_SAVE.load(Ordering::Acquire)) };
    let ret = orig(save_buf);
    if let Ok(mut wd) = watchdog().lock() {
        wd.last_save_at = Some(Instant::now());
    }
    ret
}

extern "system" fn hook_weather_clock_load(save_buf: usize) -> u64 {
    let orig: extern "system" fn(usize) -> u64 =
        unsafe { std::mem::transmute(ORIG_WEATHER_CLOCK_LOAD.load(Ordering::Acquire)) };
    let ret = orig(save_buf);
    PENDING_SEASON_SYNC.store(true, Ordering::Release);
    EXPLICIT_OVER_CLEAR.store(-1, Ordering::Release);
    // A load is a cut: nothing of the weather before it goes on.
    // SAFETY: as the title's own load, which has just written the weather's globals.
    unsafe {
        if our_fade(at()).is_some() {
            clear_transition(at());
        }
    }
    FADE.store(NO_FADE, Ordering::Release);
    RELEASED.store(0, Ordering::Release);
    if let Ok(mut wd) = watchdog().lock() {
        wd.hold = HoldWatch::default();
        wd.log = WeatherLog::default();
        wd.mission_ended_at = None;
    }
    ret
}

/// Returns whether the title let go of the lock at once.
unsafe fn release_weather_lock_on_game_thread(t: &At, reason: &str) -> bool {
    unsafe {
        t.lock_mutex();
        let g = &t.w.globals;
        let old_force = get::<i32>(t.g(g.force_type_idx));
        let old_freeze = get::<u8>(t.g(g.freeze_weather));
        let old_override = get::<i32>(t.g(g.override_type_idx));
        let old_blend = (get::<i32>(t.g(g.script_trans_prev)), get::<i32>(t.g(g.script_trans_next)));

        put::<u8>(t.g(g.freeze_weather), 0);
        put::<i32>(t.g(g.override_type_idx), -1);
        if lock_limits() || our_fade(t).is_some() {
            clear_transition(t);
        }
        put::<u8>(t.g(g.release_pending), 0);
        if get::<i32>(t.g(g.over_type_idx)) != -1 && get::<u8>(t.g(g.persist_after_over)) == 1 {
            put::<u8>(t.g(g.persist_after_over), 0);
        }
        if get::<i32>(t.g(g.force_type_idx)) >= 0 {
            end_lock(t);
        }
        expect_schedule();
        t.unlock_mutex();
        tracing::info!(
            "weather: released orphaned lock (force=#{old_force}, frozen={old_freeze}, override=#{old_override}, \
             blend={old_blend:?}) — {reason}"
        );
        get::<i32>(t.g(g.force_type_idx)) < 0
    }
}

unsafe fn sync_season_on_game_thread(t: &At, target_rank: i32) {
    if !(0..MAX_SUBSEASONS as i32).contains(&target_rank) {
        return;
    }
    let dst_ci = (target_rank as usize) / 2;
    let dst_si = (target_rank as usize) % 2;
    unsafe {
        let g = &t.w.globals;
        let set_count = usize::from(get::<u16>(t.g(g.weather_set_count)));
        let sets = get::<*const SetEntry>(t.g(g.weather_sets_ptr));
        if sets.is_null() || dst_ci >= set_count {
            return;
        }
        let set = *sets.add(dst_ci);
        if set.cycles.is_null() || dst_si >= usize::from(set.count) {
            return;
        }
        let cyc = *set.cycles.add(dst_si);
        let cur_ci = get::<u32>(t.g(g.active_cycle_idx));
        let cur_si = get::<u32>(t.g(g.active_season_idx));

        t.lock_weather_mutex();
        t.set_weather_cycle_season(set.hash, cyc.hash);
        t.unlock_weather_mutex();
        tracing::info!(
            "weather: synced season ({cur_ci}, {cur_si}) -> ({dst_ci}, {dst_si}) (DOY {})",
            cyc.day_of_year
        );
    }
}

/// Fix 3b (stale hold timer), Fix 6 (monotonic season sync), and Fix 7
/// (free-roam orphaned-lock watchdog).
extern "system" fn hook_update_dynamic() {
    update_dynamic(at(), Instant::now());
}

fn update_dynamic(t: &At, now: Instant) {
    // Fix 3b: Clear expired or mismatched hold timer before dynamic evaluation.
    unsafe {
        let g = &t.w.globals;
        let hold = get::<i32>(t.g(g.hold_until_epoch_sec));
        if hold > 0 {
            let clk = get::<DateTime>(t.g(g.clock));
            if clock_is_valid(&clk) {
                let mut shifted = clk;
                let day_off = get::<i32>(t.g(g.day_offset));
                let time_off = get::<f32>(t.g(g.time_offset));
                t.add_days(&mut shifted, day_off);
                t.add_seconds(&mut shifted, (time_off * 86_400.0) as i32);
                let now_sec = i64::from(t.epoch_seconds(&shifted, 1970));
                let hold64 = i64::from(hold);
                if hold64 < now_sec || hold64 > now_sec + 86_400 {
                    put::<i32>(t.g(g.hold_until_epoch_sec), 0);
                    expect_schedule();
                    tracing::debug!("weather: cleared stale/mismatched hold timer ({:+}h)", (hold64 - now_sec) / 3600);
                }
            }
        }
    }

    let orig: extern "system" fn() =
        unsafe { std::mem::transmute(ORIG_UPDATE_DYNAMIC.load(Ordering::Acquire)) };
    // SAFETY: on the title thread, around its own dynamic update.
    unsafe {
        let before = before_schedule(t);
        orig();
        after_schedule(t, before);
    }
    // SAFETY: still on the title thread, immediately after its dynamic update.
    unsafe { crate::rain::tick() };
    crate::snow::tick(larp_hle::settings::snow_mode());

    unsafe {
        if !weather_tables_ready(t) {
            return;
        }
        let g = &t.w.globals;
        let clk = get::<DateTime>(t.g(g.clock));
        if !clock_is_valid(&clk) {
            return;
        }

        // Prime the runtime `DayPattern` map once tables are populated.
        let _ = ensure_season_map(t);

        let on_mission = get::<u8>(t.g(g.on_mission_flag));
        let active_presets = get_active_preset_count(t);
        let force_type = get::<i32>(t.g(g.force_type_idx));
        let over_type = get::<i32>(t.g(g.over_type_idx));
        let pers_after = get::<u8>(t.g(g.persist_after_over));
        let rel_pending = get::<u8>(t.g(g.release_pending));
        let frozen = get::<u8>(t.g(g.freeze_weather));
        let override_type = get::<i32>(t.g(g.override_type_idx));
        let script_prev = get::<i32>(t.g(g.script_trans_prev));
        let script_next = get::<i32>(t.g(g.script_trans_next));
        let cur_ci = get::<u32>(t.g(g.active_cycle_idx));
        let cur_si = get::<u32>(t.g(g.active_season_idx));
        let cur_rank = (cur_ci * 2 + cur_si) as i32;
        let story_min_rank = query_story_min_rank(t);

        let release_in_flight = rel_pending != 0 || (over_type != -1 && pers_after == 0);
        let script_trans_active = script_prev != -1 && script_next != -1;
        let fading = our_fade(t).is_some();

        // The weather on screen: one type, or the way from one to the next.
        let prev_type = get::<i32>(t.g(g.prev_type_idx));
        let next_type = get::<i32>(t.g(g.next_type_idx));
        let interp = get::<f32>(t.g(g.type_interp));
        let on_screen = if next_type >= 0 && interp >= 0.5 { next_type } else { prev_type };

        let limits = lock_limits();
        let every_hold = Hold {
            force: force_type,
            frozen,
            override_type,
            blend: (script_trans_active && !fading).then_some((script_prev, script_next, interp.to_bits())),
        };
        let hold = if limits { every_hold } else { Hold { override_type: -1, blend: None, ..every_hold } };
        let (blend_prev, blend_next, _) = hold.blend.unwrap_or((-1, -1, 0));
        let types = [hold.force, hold.override_type, blend_prev, blend_next];
        let held = if types.iter().any(|&i| is_scripted_only_weather(t, i)) {
            HeldType::Story
        } else if types.iter().any(|&i| is_outside_schedules(t, i)) {
            HeldType::Everyday
        } else {
            HeldType::Seasonal
        };

        let mut release_reason: Option<&'static str> = None;
        let mut sync_target: Option<i32> = None;
        let mut seen_weather = false;
        let mut note = None;

        if let Ok(mut wd) = watchdog().lock() {
            let elapsed_sec = wd
                .last_tick_at
                .map(|prev| now.saturating_duration_since(prev).as_secs_f32().min(0.25))
                .unwrap_or(0.0);
            wd.last_tick_at = Some(now);
            seen_weather = wd.log.shown.is_some();

            let clock_running = wd.see_clock(clk.hour * 3600 + clk.minute * 60 + clk.second, now);

            if (wd.prev_on_mission != 0 && on_mission == 0)
                || (wd.prev_active_presets > 0 && active_presets == 0)
            {
                wd.mission_ended_at = Some(now);
                wd.hold.sec = 0.0;
            }
            wd.prev_on_mission = on_mission;
            wd.prev_active_presets = active_presets;

            if story_min_rank != wd.last_story_rank {
                if wd.last_story_rank >= 0 && story_min_rank > wd.last_story_rank {
                    PENDING_SEASON_SYNC.store(true, Ordering::Release);
                }
                wd.last_story_rank = story_min_rank;
            }

            // Fix 6: Monotonic season reconciliation (never demotes subseasons and never
            // overrides special non-seasonal cycle sets or explicit weather overrides).
            if PENDING_SEASON_SYNC.load(Ordering::Acquire) {
                if cur_ci < 4 && story_min_rank <= cur_rank {
                    PENDING_SEASON_SYNC.store(false, Ordering::Release);
                } else if should_sync_season(
                    cur_ci,
                    override_type,
                    on_mission,
                    active_presets,
                    force_type,
                    frozen,
                    over_type,
                    script_trans_active,
                ) {
                    PENDING_SEASON_SYNC.store(false, Ordering::Release);
                    sync_target = Some(story_min_rank);
                }
            }

            // Fix 7: Free-roam orphaned-lock / freeze watchdog.
            let recent_mission = wd
                .mission_ended_at
                .is_some_and(|t0| now.saturating_duration_since(t0) < RECENT_WINDOW);
            let recent_save = wd
                .last_save_at
                .is_some_and(|t0| now.saturating_duration_since(t0) < RECENT_WINDOW);
            wd.hold.see(hold, now);
            let limit = watchdog_policy(
                cur_ci,
                on_mission,
                active_presets,
                release_in_flight || (!limits && script_trans_active),
                &hold,
                held,
                recent_mission,
                wd.hold.there_at(wd.mission_ended_at),
                recent_save,
                limits,
            );
            if wd.hold.outlasted(limit.map(|l| l.0), clock_running, elapsed_sec) {
                wd.mission_ended_at = None;
                release_reason = limit.map(|l| l.1);
            }

            let free_roam = clock_running && !is_mission_or_preset_active(on_mission, active_presets);
            if on_screen >= 0 {
                note = wd.log.step(on_screen, free_roam, elapsed_sec).map(|n| (n, clock_running));
            }
        }

        if let Some((note, clock_running)) = note {
            let (season, today) = schedule_today(t, &clk);
            let mut by = held_by(&every_hold, over_type, rel_pending, get::<i32>(t.g(g.hold_until_epoch_sec)) > 0);
            if fading && by == "the schedule" {
                by = "the fade back to the schedule".to_owned();
            }
            let (h, m, name) = (clk.hour, clk.minute, type_name(t, on_screen));
            match note {
                Note::Changed { from: None, .. } => {
                    tracing::info!("weather: {h:02}:{m:02} starts with {name}, by {by}; {season}");
                }
                Note::Changed { from: Some(from), stood } => {
                    let from = type_name(t, from);
                    tracing::info!(
                        "weather: {h:02}:{m:02} {from} -> {name} after {:.0} min, by {by}; {season}",
                        stood / 60.0
                    );
                }
                Note::StandsStill { stood, roamed } => {
                    tracing::info!(
                        "weather: {h:02}:{m:02} still {name} after {:.0} min ({:.0} of them free roam with a running \
                         clock), by {by}; {season}: {today}; mission={on_mission} presets={active_presets} \
                         clock_running={clock_running} story_rank={story_min_rank}",
                        stood / 60.0,
                        roamed / 60.0
                    );
                }
            }
        }

        if let Some(target_rank) = sync_target {
            sync_season_on_game_thread(t, target_rank);
            // (Right after a start or a load nothing has been on screen that it could fade from.)
            if seen_weather {
                expect_schedule();
            }
        }
        let mod_weather = larp_hle::settings::weather_override();
        let applied_mod = APPLIED_WEATHER_OVERRIDE.load(Ordering::Relaxed);
        if mod_weather == 0 {
            if applied_mod != 0 {
                if on_mission == 0 && active_presets == 0 {
                    APPLIED_WEATHER_OVERRIDE.store(0, Ordering::Release);
                    t.clear_forced_weather();
                    expect_schedule();
                    tracing::info!("weather: F10 Mods override cleared -> returning to schedule");
                }
            } else if let Some(why) = release_reason
                && release_weather_lock_on_game_thread(t, why)
                && let Ok(mut wd) = watchdog().lock()
            {
                wd.hold.let_go(now);
            }
        } else if on_mission == 0 && active_presets == 0 {
            if let Some((kind_hash, label)) = weather_override_kind(mod_weather) {
                if let Some(idx) = find_type_by_kind(t, kind_hash) {
                    if mod_weather != applied_mod || (force_type != idx && over_type != idx && on_screen != idx) {
                        t.start_overtime_weather(idx as u32, 6.0, 1);
                        APPLIED_WEATHER_OVERRIDE.store(mod_weather, Ordering::Release);
                        tracing::info!("weather: F10 Mods override applied {label} (#{idx})");
                    }
                } else if mod_weather != applied_mod {
                    APPLIED_WEATHER_OVERRIDE.store(mod_weather, Ordering::Release);
                    tracing::warn!("weather: F10 Mods override {label} ({kind_hash:#010x}) not found in table");
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Installation
// ---------------------------------------------------------------------------

/// Whether `LARP_WEATHER_FIX` asks for the fixes: on by default (unset or
/// empty), and off only for `0`, `off`, `false` or `no` (any case).
fn parse_enabled(value: Option<&str>) -> bool {
    match value.map(str::trim) {
        None | Some("") => true,
        Some(v) => !matches!(v.to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"),
    }
}

fn env_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_enabled(std::env::var("LARP_WEATHER_FIX").ok().as_deref()))
}

/// Whether a hold on a type outside the seasons, an override and a blend end some time as well
/// (`LARP_WEATHER_LOCK_LIMIT`).
fn lock_limits() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_enabled(std::env::var("LARP_WEATHER_LOCK_LIMIT").ok().as_deref()))
}

/// Whether the weather fades where a fix gives it back to the schedule (`LARP_WEATHER_SMOOTH`).
fn smooth() -> bool {
    #[cfg(test)]
    if tests::sim::ABRUPT.with(std::cell::Cell::get) {
        return false;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_enabled(std::env::var("LARP_WEATHER_SMOOTH").ok().as_deref()))
}

/// Whether `LARP_WEATHER` asks for every weather in turn.
fn wants_varied(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim().eq_ignore_ascii_case("varied"))
}

/// Every weather in turn, as in the native version (`engine/weathers.rs`; from Darner's
/// `weather.rs`, GPL-3.0-or-later). The entry of the title's cycle becomes `t * 67 % n`, `n` the
/// number of entries (181 at the most), and is the type itself; the one before it is the entry of
/// `t - 1`. Six places read it: where, what is there, what goes there (whole instructions).
const VARIED: [(usize, &str, &str); 6] = [
    // The clock's entry.
    (
        0x158_1320,
        "488b1511525c09488d0c49448b4704488b4cca084b8d14800fb74cd110",
        "448b47046bc0430fb70d02525c0981f9b50000007605b9b50000006690",
    ),
    // The entry's type.
    (0x158_13DD, "488b44d008428b0480", "4489c0660f1f440000"),
    // The type before it.
    (
        0x237_0F00,
        "8b11488b052f567d08448b4104488d14524f8d0480488b54d0088b41084e8b4cc208420fb74cc210ffc831d2f7f1418b0491488d048048c1e004480305e7557d08c3",
        "8b41080fb70d26567d0881f9b50000007605b9b50000006bd14301d083e84331d2f7f189d0488d048048c1e004480305f4557d08c3cccccccccccccccccccccccccc",
    ),
    // The entry's type, in three more places.
    (0x5EA_B53A, "448b050fb0c904488b44d008428b0480", "8b0510b0c904662e0f1f840000000000"),
    (0x237_1EEC, "488b44d0088b0488", "89c8660f1f440000"),
    (0x237_1F50, "488b44d0088b0c88", "89c9660f1f440000"),
];

fn hex(text: &str) -> Result<Vec<u8>, String> {
    text.as_bytes()
        .chunks(2)
        .map(|pair| std::str::from_utf8(pair).ok().and_then(|p| u8::from_str_radix(p, 16).ok()))
        .collect::<Option<_>>()
        .ok_or_else(|| format!("not hex: {text}"))
}

/// Puts [`VARIED`] in: all six places, or none.
///
/// # Safety
/// As [`larp_loader::patch`], for each place in the image mapped at `base`.
unsafe fn put_varied(base: usize) -> Result<(), String> {
    let mut sites = Vec::with_capacity(VARIED.len());
    for (rva, old, new) in VARIED {
        sites.push((base + rva, hex(old)?, hex(new)?));
    }
    for (i, (at, old, new)) in sites.iter().enumerate() {
        // SAFETY: by contract; the bytes there are compared first.
        if let Err(e) = unsafe { larp_loader::patch(*at, old, new) } {
            for (at, old, _) in sites[..i].iter().rev() {
                // SAFETY: as above; these bytes stood there.
                unsafe { restore_code_bytes(*at, old) };
            }
            return Err(e.to_string());
        }
    }
    Ok(())
}

/// Atomically places the 1 byte patch + 10 detours; if ANY site fails to patch
/// or detour, rolls back every previously placed site and clears its original
/// trampoline pointer so the title is never left half-patched (review fix on
/// LarpCity PR #3715).
fn install_all_atomic<FPatch, FDetour, FRestore>(
    w: Weather,
    base: usize,
    detours: &[(&str, Function, usize, &AtomicUsize); 10],
    mut apply_patch: FPatch,
    mut apply_detour: FDetour,
    mut restore_bytes: FRestore,
) -> Result<usize, String>
where
    FPatch: FnMut(usize, &[u8], &[u8]) -> Result<(), String>,
    FDetour: FnMut(usize, &[u8], &[usize], usize, &AtomicUsize) -> Result<(), String>,
    FRestore: FnMut(usize, &[u8]),
{
    // Fix 1: 3-byte surgical patch (`mov r8b, 1` -> `mov r8b, bl`).
    let p = w.overtime_persist_patch;
    apply_patch(base + p.rva, p.old, p.new)
        .map_err(|e| format!("overtime persist patch at title+{:#x} failed: {e}", p.rva))?;

    let mut placed_detours: Vec<(usize, &'static [u8], &AtomicUsize)> = Vec::with_capacity(detours.len());
    for &(name, f, hook, original) in detours {
        if let Err(e) = apply_detour(base + f.rva, f.entry, f.rip_relative, hook, original) {
            // Roll back in reverse order so the mapped image is restored verbatim.
            for (addr, orig_bytes, orig_tramp) in placed_detours.into_iter().rev() {
                restore_bytes(addr, orig_bytes);
                orig_tramp.store(0, Ordering::Release);
            }
            restore_bytes(base + p.rva, p.old);
            return Err(format!("{name} at title+{:#x} not detoured: {e}; rolled back all weather hooks", f.rva));
        }
        placed_detours.push((base + f.rva, f.entry, original));
    }

    Ok(1 + placed_detours.len())
}

/// Restores original instructions over a patched/detoured site during rollback.
unsafe fn restore_code_bytes(target: usize, orig: &[u8]) {
    let mut current = vec![0u8; orig.len()];
    // SAFETY: mapped code verified readable at `target`; reading current bytes
    // lets `larp_loader::patch` restore `orig` through `VirtualProtect` + `FlushInstructionCache`.
    unsafe { core::ptr::copy_nonoverlapping(target as *const u8, current.as_mut_ptr(), orig.len()) };
    if current != orig {
        if let Err(e) = unsafe { larp_loader::patch(target, &current, orig) } {
            tracing::error!("weather: rollback at {target:#x} failed: {e}");
        }
    }
}

/// Guards title `0x3eaf1d0(out, hash)` against missing weather hashes (e.g. `0xa8`).
///
/// The original calls `0x1cd5210(hash)` and indexes `types_ptr[idx * 0x38 + 0x30]`
/// without checking `idx < type_count`, causing `0xc0000005` on `-1` (`0x37ffffffc8`).
/// Leaving `*out = 0` on a miss matches the original function's own zero-init contract.
const WEATHER_PRESET_LOOKUP_RVA: usize = 0x3EA_F1D0;
const WEATHER_FIND_INDEX_RVA: usize = 0x1CD_5210;
const WEATHER_PRESET_PROLOGUE: [u8; 16] = [
    0x56, 0x48, 0x83, 0xEC, 0x20, 0x48, 0x89, 0xCE, 0x89, 0xD1, 0xE8, 0x31, 0x60, 0xE2, 0xFD, 0x89,
];
static GUARD_FIND_FN: AtomicUsize = AtomicUsize::new(0);
static GUARD_COUNT_ADDR: AtomicUsize = AtomicUsize::new(0);
static GUARD_TYPES_ADDR: AtomicUsize = AtomicUsize::new(0);

fn safe_read_bytes<const N: usize>(addr: usize) -> Option<[u8; N]> {
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    if addr == 0 {
        return None;
    }
    let mut out = [0u8; N];
    let mut got = 0usize;
    let ok = unsafe {
        ReadProcessMemory(
            GetCurrentProcess(),
            addr as *const core::ffi::c_void,
            out.as_mut_ptr().cast(),
            N,
            &mut got,
        )
    };
    (ok != 0 && got == N).then_some(out)
}

extern "system" fn hook_weather_preset_from_hash(out: *mut usize, hash: u32) -> usize {
    if out.is_null() {
        return 0;
    }
    unsafe { *out = 0 };
    let find_addr = GUARD_FIND_FN.load(Ordering::Acquire);
    if find_addr == 0 {
        return 0;
    }
    let find: extern "system" fn(u32) -> i32 = unsafe { std::mem::transmute(find_addr) };
    let idx = find(hash);
    let count = safe_read_bytes::<4>(GUARD_COUNT_ADDR.load(Ordering::Acquire))
        .map(u32::from_le_bytes)
        .unwrap_or(0);
    let table = safe_read_bytes::<8>(GUARD_TYPES_ADDR.load(Ordering::Acquire))
        .map(usize::from_le_bytes)
        .unwrap_or(0);
    if table == 0 || count > 512 || !u32::try_from(idx).is_ok_and(|i| i < count) {
        return 0;
    }
    let rec = table.wrapping_add(idx as usize * 0x38);
    let Some(entry_ptr) = safe_read_bytes::<8>(rec + 0x30).map(usize::from_le_bytes) else {
        return 0;
    };
    if entry_ptr == 0 {
        return 0;
    }
    let val = safe_read_bytes::<8>(entry_ptr + 0x08).map(usize::from_le_bytes).unwrap_or(0);
    unsafe { *out = val };
    val
}

fn install_weather_preset_guard(base: usize, type_count_rva: usize, types_ptr_rva: usize) {
    let target = base + WEATHER_PRESET_LOOKUP_RVA;
    let Some(bytes) = safe_read_bytes::<16>(target) else {
        return;
    };
    if bytes != WEATHER_PRESET_PROLOGUE {
        tracing::warn!("weather: title+{WEATHER_PRESET_LOOKUP_RVA:#x} prologue differs; preset bounds guard skipped");
        return;
    }
    GUARD_FIND_FN.store(base + WEATHER_FIND_INDEX_RVA, Ordering::Release);
    GUARD_COUNT_ADDR.store(base + type_count_rva, Ordering::Release);
    GUARD_TYPES_ADDR.store(base + types_ptr_rva, Ordering::Release);
    match unsafe { larp_loader::replace(target, &WEATHER_PRESET_PROLOGUE, hook_weather_preset_from_hash as *const () as usize) } {
        Ok(()) => tracing::info!("weather: installed bounds guard on title+{WEATHER_PRESET_LOOKUP_RVA:#x} (fixes 0xc0000005 on unknown hash)"),
        Err(e) => tracing::warn!("weather: failed to install preset bounds guard: {e}"),
    }
}

/// Installs the dynamic weather and season fixes in the mapped image at `base`
/// if this build has a weather hook table (`larp_game::hooks::Hooks::weather`).
/// Call before the title runs. `LARP_WEATHER=varied` goes before the fixes.
pub fn install(blake3_hex: &str, base: usize) {
    let known = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.weather);
    if wants_varied(std::env::var("LARP_WEATHER").ok().as_deref()) && known.is_some() {
        // SAFETY: the table is for this exact image, mapped at `base`, and no title code runs yet.
        match unsafe { put_varied(base) } {
            Ok(()) => {
                tracing::info!("weather: goes through all types in turn (LARP_WEATHER=varied); the fixes stay out");
                return;
            }
            Err(why) => tracing::warn!("weather: LARP_WEATHER=varied left out: {why}"),
        }
    }
    if !env_enabled() {
        tracing::info!("weather: disabled (LARP_WEATHER_FIX=0)");
        return;
    }
    let Some(w) = known else {
        tracing::debug!("weather: no hook table for this build");
        return;
    };

    // Nothing is placed unless every one of the eleven sites is this build's
    // shape. A partial install leaves the title half-patched, and the fixes
    // that arm state (the season sync, whose `PENDING_SEASON_SYNC` starts set,
    // and the watchdog) would then drive a schedule the missing site was
    // supposed to feed.
    let expected: [(&str, usize, &[u8]); 11] = [
        ("overtime_persist_patch", w.overtime_persist_patch.rva, w.overtime_persist_patch.old),
        ("clear_weather_persist", w.clear_weather_persist.rva, w.clear_weather_persist.entry),
        ("reset_weather_overrides", w.reset_weather_overrides.rva, w.reset_weather_overrides.entry),
        ("find_weather_in_season", w.find_weather_in_season.rva, w.find_weather_in_season.entry),
        ("handoff_to_dynamic", w.handoff_to_dynamic.rva, w.handoff_to_dynamic.entry),
        ("eval_offset_hours", w.eval_offset_hours.rva, w.eval_offset_hours.entry),
        ("get_prev_day_pattern", w.get_prev_day_pattern.rva, w.get_prev_day_pattern.entry),
        ("update_dynamic", w.update_dynamic.rva, w.update_dynamic.entry),
        ("update_overtime", w.update_overtime.rva, w.update_overtime.entry),
        ("weather_clock_save", w.weather_clock_save.rva, w.weather_clock_save.entry),
        ("weather_clock_load", w.weather_clock_load.rva, w.weather_clock_load.entry),
    ];
    for (name, rva, want) in expected {
        // SAFETY: the table is for this exact image (its BLAKE3 hash), mapped
        // at `base`, and no title code runs yet.
        let got = unsafe { core::slice::from_raw_parts((base + rva) as *const u8, want.len()) };
        if got != want {
            tracing::warn!(
                "weather: title+{rva:#x} ({name}) is not the shape this table has for this build; \
                 the weather fix is left out"
            );
            return;
        }
    }

    let detours: [(&str, Function, usize, &AtomicUsize); 10] = [
        (
            "clear_weather_persist",
            w.clear_weather_persist,
            hook_clear_weather_persist as *const () as usize,
            &ORIG_CLEAR_WEATHER_PERSIST,
        ),
        (
            "reset_weather_overrides",
            w.reset_weather_overrides,
            hook_reset_weather_overrides as *const () as usize,
            &ORIG_RESET_WEATHER_OVERRIDES,
        ),
        (
            "find_weather_in_season",
            w.find_weather_in_season,
            hook_find_weather_in_season as *const () as usize,
            &ORIG_FIND_WEATHER_IN_SEASON,
        ),
        (
            "handoff_to_dynamic",
            w.handoff_to_dynamic,
            hook_handoff_to_dynamic as *const () as usize,
            &ORIG_HANDOFF_TO_DYNAMIC,
        ),
        (
            "eval_offset_hours",
            w.eval_offset_hours,
            hook_eval_offset_hours as *const () as usize,
            &ORIG_EVAL_OFFSET_HOURS,
        ),
        (
            "get_prev_day_pattern",
            w.get_prev_day_pattern,
            hook_get_prev_day_pattern as *const () as usize,
            &ORIG_GET_PREV_DAY_PATTERN,
        ),
        (
            "update_dynamic",
            w.update_dynamic,
            hook_update_dynamic as *const () as usize,
            &ORIG_UPDATE_DYNAMIC,
        ),
        (
            "update_overtime",
            w.update_overtime,
            hook_update_overtime as *const () as usize,
            &ORIG_UPDATE_OVERTIME,
        ),
        (
            "weather_clock_save",
            w.weather_clock_save,
            hook_weather_clock_save as *const () as usize,
            &ORIG_WEATHER_CLOCK_SAVE,
        ),
        (
            "weather_clock_load",
            w.weather_clock_load,
            hook_weather_clock_load as *const () as usize,
            &ORIG_WEATHER_CLOCK_LOAD,
        ),
    ];

    match install_all_atomic(
        w,
        base,
        &detours,
        // SAFETY: all 11 sites were verified above before any title thread runs.
        |addr, old, new| unsafe { larp_loader::patch(addr, old, new) }.map_err(|e| e.to_string()),
        |addr, entry, rip_rel, hook, orig| {
            unsafe { larp_loader::detour(addr, entry, rip_rel, hook, orig) }.map_err(|e| e.to_string())
        },
        |addr, orig| unsafe { restore_code_bytes(addr, orig) },
    ) {
        Ok(placed) => {
            // Publish `AT` ONLY after all 11 hooks succeed atomically.
            let _ = AT.set(At { w, base });
            tracing::info!("weather: dynamic weather & season fixes installed ({placed}/11 hooks)");
            install_weather_preset_guard(base, w.globals.type_count, w.globals.types_ptr);
        }
        Err(why) => {
            tracing::warn!("weather: {why}; weather fix left disabled");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AT, AtomicUsize, CLOCK_RUNNING_WINDOW, Duration, FREEROAM_TIMEOUT_SEC, HeldType, Hold, HoldWatch, IDLE_SCRIPT_SEC, Instant, KINDS,
        MAX_SUBSEASONS, MAX_WEATHER_TYPES, Note, Ordering, POST_MISSION_GRACE_SEC, POST_SAVE_GRACE_SEC,
        RuntimeSeasonMap, SET_AGAIN_WINDOW, STANDS_STILL_SEC, STORY_AFTER_MISSION_SEC, STORY_SEC, WatchdogState, WeatherLog, held_by,
        hhmm, install_all_atomic, is_everyday, overtime_will_complete, parse_enabled, record_kind,
        should_fallback_unmapped_handoff, should_preserve_overtime_as_persist, should_reset_overrides_run,
        should_sync_season, watchdog_policy,
    };
    use super::{Fade, Shown, VARIED, day_before, fade_id, hex, plan_fade, put_varied, wants_varied};

    /// The build the weather's table is for.
    const BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

    #[test]
    fn varied_is_asked_for_by_name_alone() {
        assert!(wants_varied(Some("varied")) && wants_varied(Some(" Varied ")));
        for other in [None, Some(""), Some("1"), Some("game"), Some("rain")] {
            assert!(!wants_varied(other), "{other:?}");
        }
    }

    #[test]
    fn varied_reads_the_weathers_own_numbers() {
        let g = larp_game::hooks::hooks(BUILD).and_then(|h| h.weather).expect("weather hook table").globals;
        for (rva, old, new) in VARIED {
            assert_eq!(hex(old).unwrap().len(), hex(new).unwrap().len(), "+{rva:#x}");
        }
        // Where the four bytes at `from` lead, of an instruction that ends at `next`.
        let leads = |site: usize, from: usize, next: usize| {
            let b = hex(VARIED[site].2).unwrap();
            (VARIED[site].0 + next).wrapping_add_signed(i32::from_le_bytes(b[from..from + 4].try_into().unwrap()) as isize)
        };
        assert_eq!([leads(0, 10, 14), leads(2, 6, 10)], [g.day_patterns_count; 2]);
        assert_eq!(leads(2, 0x30, 0x34), g.day_patterns_ptr);
        for n in [5u32, 100, 181] {
            assert!((1..2000).all(|t| (t * 67 % n + 67 * n - 67) % n == (t - 1) * 67 % n), "{n}");
        }
    }

    /// All six places are written, or the title stays as it was.
    #[test]
    fn varied_goes_in_whole_or_not_at_all() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };
        // SAFETY: a range of this test's own; only the places committed here are touched.
        unsafe {
            let base = VirtualAlloc(std::ptr::null(), 0x5EB_0000, MEM_RESERVE, PAGE_READWRITE) as usize;
            assert_ne!(base, 0);
            for (rva, old, _) in VARIED {
                let old = hex(old).unwrap();
                assert!(!VirtualAlloc((base + rva) as *const _, old.len(), MEM_COMMIT, PAGE_READWRITE).is_null());
                std::ptr::copy_nonoverlapping(old.as_ptr(), (base + rva) as *mut u8, old.len());
            }
            let there = |new: bool| {
                VARIED.iter().all(|&(rva, old, to)| {
                    let want = hex(if new { to } else { old }).unwrap();
                    std::slice::from_raw_parts((base + rva) as *const u8, want.len()) == want
                })
            };
            let last = (base + VARIED[5].0) as *mut u8;
            *last ^= 0xFF;
            assert!(put_varied(base).is_err());
            *last ^= 0xFF;
            assert!(there(false), "a place that does not fit leaves all as they were");
            assert_eq!(put_varied(base), Ok(()));
            assert!(there(true));
            VirtualFree(base as *mut _, 0, MEM_RELEASE);
        }
    }

    #[test]
    fn a_fade_starts_as_the_sky_looks_and_ends_with_the_schedules_weather() {
        let shown = |prev, next, interp| Shown { prev, next, interp };
        let schedule = shown(1, 2, 0.8);
        // What the eye cannot tell apart is left to the schedule.
        assert_eq!(plan_fade(Shown::only(2), shown(1, 2, 0.98)), None);
        assert_eq!(plan_fade(shown(2, 1, 0.2), schedule), None);
        // One type, also where the title has two of it or the way has only just begun.
        for before in [Shown::only(8), shown(8, 3, 0.0), shown(3, 8, 1.0)] {
            assert_eq!(plan_fade(before, schedule), Some(Fade { shown: shown(8, 2, 0.0), last: true }));
        }
        // Two types: on to the schedule's, back to it, or first to the nearer of the two.
        assert_eq!(plan_fade(shown(8, 2, 0.25), schedule), Some(Fade { shown: shown(8, 2, 0.25), last: true }));
        assert_eq!(plan_fade(shown(2, 8, 0.75), schedule), Some(Fade { shown: shown(8, 2, 0.25), last: true }));
        assert_eq!(plan_fade(shown(8, 9, 0.75), schedule), Some(Fade { shown: shown(8, 9, 0.75), last: false }));
        assert_eq!(plan_fade(shown(8, 9, 0.25), schedule), Some(Fade { shown: shown(9, 8, 0.75), last: false }));
        assert_ne!(fade_id(8, 2, true), fade_id(8, 2, false));
        assert_ne!(fade_id(8, 2, true), fade_id(2, 8, true));
    }

    #[test]
    fn the_day_before_the_first_is_the_last() {
        assert_eq!([0, 1, 53].map(|day| day_before(day, 54)), [53, 0, 52]);
        assert_eq!(day_before(0, 1), 0);
        // The title's own `(day - 1) % days` goes through 2^32 and ends elsewhere.
        assert_ne!(0u32.wrapping_sub(1) % 54, 53);
    }

    /// The title's weather as its code has it (read from the build's own instructions), on an
    /// image with this build's addresses: the hooks run on it frame by frame.
    pub(super) mod sim {
        use super::super::*;
        use super::BUILD;
        use std::cell::Cell;
        use std::sync::MutexGuard;
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };

        thread_local! {
            /// `LARP_WEATHER_SMOOTH=0`.
            pub(in super::super) static ABRUPT: Cell<bool> = const { Cell::new(false) };
            static BASE: Cell<usize> = const { Cell::new(0) };
            /// The condition of the story that holds.
            static STORY: Cell<u32> = const { Cell::new(0) };
        }

        const DT: f32 = 0.1;
        /// Game milliseconds in a frame: a minute of the game's in two seconds.
        const GAME_MS: i64 = 3000;
        const DAY_MS: i64 = 86_400_000;
        /// Base types that no season has.
        const SUNNY: i32 = 1;
        const RAIN: i32 = 8;
        const HURRICANE: i32 = 11;
        const TYPES: usize = 80;
        const DAYS: usize = 3;
        const SMOOTHEST: f32 = MAX_STEP + 0.01;

        fn title() -> At {
            let w = larp_game::hooks::hooks(BUILD).and_then(|h| h.weather).expect("weather hook table");
            At { w, base: BASE.get() }
        }

        /// (Months of 28 days, for the simulation alone.)
        fn ms(d: &DateTime) -> i64 {
            let days = i64::from(((d.year - 1970) * 12 + d.month) * 28 + d.day - 1);
            days * DAY_MS + i64::from((d.hour * 60 + d.minute) * 60 + d.second) * 1000 + i64::from(d.ms)
        }

        fn date(ms: i64) -> DateTime {
            let (days, rest) = (ms.div_euclid(DAY_MS) as i32, ms.rem_euclid(DAY_MS) as i32);
            DateTime {
                weekday: 0,
                day: days % 28 + 1,
                month: days / 28 % 12,
                year: 1970 + days / 336,
                hour: rest / 3_600_000,
                minute: rest / 60_000 % 60,
                second: rest / 1000 % 60,
                ms: rest % 1000,
            }
        }

        unsafe fn pattern(t: &At, state: &SeasonDayState) -> DayPattern {
            let g = &t.w.globals;
            unsafe {
                let set = *get::<*const SetEntry>(t.g(g.weather_sets_ptr)).add(state.cycle_idx as usize);
                let cycle = *set.cycles.add(state.season_idx as usize);
                *get::<*const DayPattern>(t.g(g.day_patterns_ptr)).add(*cycle.days.add(state.day_idx as usize) as usize)
            }
        }

        extern "system" fn nothing(_: usize) {}
        extern "system" fn condition(hash: u32) -> u8 {
            u8::from(hash == STORY.get())
        }
        extern "system" fn ms_per_min() -> i32 {
            2000
        }
        extern "system" fn add_days(d: *mut DateTime, n: i32) -> u64 {
            unsafe { *d = date(ms(&*d) + i64::from(n) * DAY_MS) };
            0
        }
        extern "system" fn add_seconds(d: *mut DateTime, n: i32) -> u64 {
            unsafe { *d = date(ms(&*d) + i64::from(n) * 1000) };
            0
        }
        extern "system" fn diff_seconds(a: *const DateTime, b: *const DateTime) -> i32 {
            unsafe { ((ms(&*b) - ms(&*a)) / 1000) as i32 }
        }
        extern "system" fn epoch_seconds(d: *const DateTime, _: u32) -> i32 {
            unsafe { (ms(&*d) / 1000) as i32 }
        }
        extern "system" fn days_since_year(d: *const DateTime, _: u32) -> i32 {
            unsafe { (ms(&*d) / DAY_MS) as i32 }
        }
        extern "system" fn time_scale(_: f32) -> f32 {
            1.0
        }
        extern "system" fn to_hms(frac: f32, h: *mut u32, m: *mut u32, s: *mut u32) {
            let sec = (frac * 86_400.0) as u32;
            unsafe { (*h, *m, *s) = (sec / 3600, sec / 60 % 60, sec % 60) };
        }
        extern "system" fn segment_end(state: *const SeasonDayState, frac: f32) -> f32 {
            let pat = unsafe { pattern(&title(), &*state) };
            (0..usize::from(pat.count_t)).map(|i| unsafe { *pat.cum_times.add(i) }).find(|&c| c > frac).unwrap_or(1.0)
        }
        extern "system" fn segment_start(state: *const SeasonDayState, frac: f32) -> f32 {
            let pat = unsafe { pattern(&title(), &*state) };
            let ends = (0..usize::from(pat.count_t)).map(|i| unsafe { *pat.cum_times.add(i) });
            ends.filter(|&c| c <= frac).fold(0.0, f32::max)
        }

        /// title+0x158_12E0.
        extern "system" fn eval(d: *mut DateTime, state: *mut SeasonDayState, out: *mut WeatherEvalOut) -> u64 {
            let t = title();
            let g = &t.w.globals;
            unsafe {
                add_days(d, get(t.g(g.day_offset)));
                *state = SeasonDayState {
                    cycle_idx: get(t.g(g.active_cycle_idx)),
                    season_idx: get(t.g(g.active_season_idx)),
                    day_idx: days_since_year(d, 1970) as u32 % DAYS as u32,
                };
                let pat = pattern(&t, &*state);
                let before = *(get_prev_day_pattern(&t, state) as *const DayPattern);
                let frac = time_of_day_fraction(&*d);
                let trans = get::<f32>(t.g(g.transition_frac));
                let end = |i: usize| *pat.cum_times.add(i);
                let i = (0..usize::from(pat.count_t)).find(|&i| end(i) > frac).unwrap_or(0);
                let (prev, start) = if i == 0 {
                    (*before.arr_b.add(usize::from(before.count_b) - 1), 0.0)
                } else {
                    (*pat.arr_b.add(i - 1), end(i - 1))
                };
                let held = get::<i32>(t.g(g.hold_until_epoch_sec)) > 0;
                let interp = if held { 1.0 } else { ((frac - start) / ((end(i) - start) * trans)).min(1.0) };
                *out = WeatherEvalOut { prev_type: prev, next_type: *pat.arr_b.add(i), interp };
            }
            0
        }

        fn now_eval(t: &At) -> WeatherEvalOut {
            let g = &t.w.globals;
            let (mut state, mut out) = (SeasonDayState::default(), WeatherEvalOut::default());
            unsafe {
                let mut d = get::<DateTime>(t.g(g.clock));
                add_seconds(&mut d, (get::<f32>(t.g(g.time_offset)) * 86_400.0) as i32);
                eval(&mut d, &mut state, &mut out);
            }
            out
        }

        /// title+0x237_0EB0.
        extern "system" fn start_overtime(type_idx: u32, sec: f32, persist: u8) {
            let t = title();
            let g = &t.w.globals;
            unsafe {
                if type_idx != u32::MAX && type_idx >= get::<u32>(t.g(g.type_count)) {
                    return;
                }
                put(t.g(g.over_rem_ms) + 4, 0f32);
                put(t.g(g.over_type_idx), type_idx);
                put(t.g(g.over_dur_ms), sec * 1000.0);
                put(t.g(g.over_rem_ms), sec * 1000.0);
                put(t.g(g.persist_after_over), persist);
            }
        }

        /// title+0x237_0E20.
        fn end_release(t: &At, hold_too: bool) {
            let g = &t.w.globals;
            unsafe {
                put(t.g(g.release_dur), 0f32);
                put(t.g(g.release_pending), 0u8);
                if hold_too {
                    put(t.g(g.hold_until_epoch_sec), 0i32);
                }
            }
        }

        /// title+0x237_0E70.
        extern "system" fn clear_forced() -> u64 {
            let t = title();
            let g = &t.w.globals;
            unsafe { put(t.g(g.force_type_idx), -1i32) };
            start_overtime(u32::MAX, 0.0, 1);
            unsafe { put(t.g(g.freeze_weather), 0u8) };
            end_release(&t, false);
            0
        }

        /// title+0x237_0940.
        fn end_transition(t: &At) {
            unsafe {
                clear_transition(t);
                for at in [TRANS_INTERP, TRANS_SEC, TRANS_GONE] {
                    put(t.g(t.w.globals.script_trans_next + at), 0f32);
                }
            }
        }

        fn show(t: &At, type_idx: i32) {
            let interp = unsafe { get(t.g(t.w.globals.type_interp)) };
            unsafe { Shown { interp, ..Shown::only(type_idx) }.write(t) };
        }

        /// title+0x237_1E60: what a script's lock is.
        fn persist(t: &At, type_idx: i32) {
            let g = &t.w.globals;
            end_transition(t);
            show(t, type_idx);
            unsafe {
                put(t.g(g.hold_until_epoch_sec), 0i32);
                put(t.g(g.force_type_idx), type_idx);
            }
            start_overtime(u32::MAX, 0.0, 1);
        }

        /// title+0x237_0A60.
        extern "system" fn title_find(type_idx: i32, day_off: *mut i32, time_off: *mut f32) -> u8 {
            let t = title();
            let g = &t.w.globals;
            unsafe {
                let clock = get::<DateTime>(t.g(g.clock));
                let (day, frac) = (days_since_year(&clock, 1970) as usize % DAYS, time_of_day_fraction(&clock));
                for ahead in 0..DAYS {
                    let state = SeasonDayState {
                        cycle_idx: get(t.g(g.active_cycle_idx)),
                        season_idx: get(t.g(g.active_season_idx)),
                        day_idx: ((day + ahead) % DAYS) as u32,
                    };
                    let pat = pattern(&t, &state);
                    let nearest = (0..usize::from(pat.count_b))
                        .filter(|&i| *pat.arr_b.add(i) as i32 == type_idx)
                        .map(|i| *pat.cum_times.add(i) - frac)
                        .min_by(|a, b| a.abs().total_cmp(&b.abs()));
                    if let Some(off) = nearest {
                        *day_off = state.day_idx as i32 - day as i32;
                        *time_off = if off.abs() < 0.01 { 0.0 } else { off };
                        return 1;
                    }
                }
            }
            0
        }

        /// title+0x237_0C10.
        extern "system" fn title_handoff(type_idx: i32, fallback: u8) {
            let t = title();
            let g = &t.w.globals;
            unsafe {
                end_transition(&t);
                end_release(&t, get::<i32>(t.g(g.force_type_idx)) < 0);
                let (mut day_off, mut time_off) = (0, 0.0);
                if find_weather_in_season(&t, type_idx, &mut day_off, &mut time_off) != 0 {
                    let now = now_eval(&t);
                    let elsewhere = now.interp < 1.0 || now.next_type as i32 != type_idx;
                    if elsewhere && get::<i32>(t.g(g.hold_until_epoch_sec)) == 0 {
                        put(t.g(g.day_offset), day_off);
                        put(t.g(g.time_offset), time_off);
                    }
                    clear_forced();
                } else if fallback != 0 {
                    // (A type of the season picked at random: always the same one here.)
                    start_overtime(30, 45.0, 0);
                }
            }
        }

        extern "system" fn title_clear_persist() {
            let t = title();
            let force = unsafe { get::<i32>(t.g(t.w.globals.force_type_idx)) };
            if force >= 0 {
                handoff_to_dynamic(&t, force, 1);
            }
        }

        extern "system" fn title_reset(_: usize) -> i64 {
            0
        }

        /// title+0x237_0890. (The simulation's names are the numbers themselves.)
        extern "system" fn set_season(cycle: u32, season: u32) {
            let t = title();
            let g = &t.w.globals;
            unsafe {
                put(t.g(g.active_cycle_idx), cycle);
                put(t.g(g.active_season_idx), season);
                put(t.g(g.day_offset), 0i32);
                put(t.g(g.time_offset), 0f32);
            }
        }

        /// title+0x237_0F50, with +0x237_0970 for the transition.
        extern "system" fn title_dynamic() {
            let t = title();
            let g = &t.w.globals;
            unsafe {
                if get::<u8>(t.g(g.freeze_weather)) != 0 {
                    return;
                }
                let (prev, next) = (get::<i32>(t.g(g.script_trans_prev)), get::<i32>(t.g(g.script_trans_next)));
                let at = |field| t.g(g.script_trans_next + field);
                let mut moved = prev != -1 && next != -1;
                if moved {
                    let interp = get::<f32>(at(TRANS_INTERP));
                    if interp < 1.0 {
                        let gone = get::<f32>(at(TRANS_GONE)) + get::<f32>(t.g(g.frame_dt));
                        put(at(TRANS_GONE), gone);
                        let interp = (gone / get::<f32>(at(TRANS_SEC))).min(1.0).max(interp);
                        put(at(TRANS_INTERP), interp);
                        Shown { prev, next, interp }.write(&t);
                    } else {
                        let (mut day_off, mut time_off) = (0, 0.0);
                        let found = find_weather_in_season(&t, next, &mut day_off, &mut time_off);
                        assert_ne!(found, 0, "#{next} is of the season");
                        handoff_to_dynamic(&t, next, 0);
                        moved = false;
                    }
                }
                if !moved && get::<i32>(t.g(g.force_type_idx)) < 0 {
                    let now = now_eval(&t);
                    Shown { prev: now.prev_type as i32, next: now.next_type as i32, interp: now.interp }.write(&t);
                }
                let over = get::<i32>(t.g(g.override_type_idx));
                if over >= 0 {
                    show(&t, over);
                }
            }
        }

        /// title+0x237_1B40 (its second stage is the hook's).
        extern "system" fn title_overtime(allow: u8) -> u8 {
            let t = title();
            let g = &t.w.globals;
            unsafe {
                let over = get::<i32>(t.g(g.over_type_idx));
                let rem = get::<f32>(t.g(g.over_rem_ms)) - 1000.0 * get::<f32>(t.g(g.frame_dt));
                let part = (1.0 - rem / get::<f32>(t.g(g.over_dur_ms))).clamp(0.0, 1.0);
                put(t.g(g.over_rem_ms), rem);
                put(t.g(g.over_rem_ms) + 4, part);
                if part < 1.0 || allow == 0 {
                    return 0;
                }
                if get::<u8>(t.g(g.persist_after_over)) == 1 {
                    persist(&t, over);
                } else {
                    handoff_to_dynamic(&t, over, 0);
                }
                start_overtime(u32::MAX, 0.0, 1);
            }
            1
        }

        struct Sim {
            at: At,
            now: Instant,
            sky: Option<Vec<f32>>,
            /// The largest step of the sky from one frame to the next so far.
            worst: f32,
            _data: Vec<Box<[u64]>>,
            _one: MutexGuard<'static, ()>,
        }

        impl Drop for Sim {
            fn drop(&mut self) {
                BASE.set(0);
                STORY.set(0);
                ABRUPT.set(false);
                unsafe { VirtualFree(self.at.base as *mut _, 0, MEM_RELEASE) };
            }
        }

        fn keep(data: &mut Vec<Box<[u64]>>, words: Vec<u64>) -> u64 {
            let words = words.into_boxed_slice();
            let at = words.as_ptr() as u64;
            data.push(words);
            at
        }

        fn four(v: [u32; 4]) -> Vec<u64> {
            vec![u64::from(v[0]) | u64::from(v[1]) << 32, u64::from(v[2]) | u64::from(v[3]) << 32]
        }

        impl Sim {
            /// Winter 1 at noon of day `day` of 3, in free roam.
            fn new(day: i64) -> Self {
                static ONE: Mutex<()> = Mutex::new(());
                let one = ONE.lock().unwrap_or_else(|e| e.into_inner());
                const IMAGE: usize = 0xABD_0000;
                let base = unsafe { VirtualAlloc(std::ptr::null(), IMAGE, MEM_RESERVE, PAGE_READWRITE) } as usize;
                assert_ne!(base, 0);
                BASE.set(base);
                let at = title();
                let (g, c) = (at.w.globals, at.w.calls);
                let commit = |rva: usize, protect| {
                    let page = unsafe { VirtualAlloc((base + rva) as *const _, 64, MEM_COMMIT, protect) };
                    assert!(!page.is_null(), "+{rva:#x}");
                };
                for rva in [
                    g.story_cond_slots,
                    g.script_mutex,
                    g.atmos_preset_mgr_ptr,
                    g.on_mission_flag,
                    g.clock,
                    g.frame_dt,
                    g.clock_time_scale,
                    g.type_count,
                    g.day_offset,
                ] {
                    commit(rva, PAGE_READWRITE);
                }
                for (rva, f) in [
                    (c.lock_mutex, nothing as *const () as usize),
                    (c.unlock_mutex, nothing as *const () as usize),
                    (c.condition_is_active, condition as *const () as usize),
                    (c.get_ms_per_game_min, ms_per_min as *const () as usize),
                    (c.eval_dynamic_at_date, eval as *const () as usize),
                    (c.set_weather_cycle_season, set_season as *const () as usize),
                    (c.clear_forced_weather, clear_forced as *const () as usize),
                    (c.start_overtime_weather, start_overtime as *const () as usize),
                    (c.find_segment_end_time, segment_end as *const () as usize),
                    (c.find_segment_start_time, segment_start as *const () as usize),
                    (c.get_time_scale_for_tod, time_scale as *const () as usize),
                    (c.frac_day_to_hms, to_hms as *const () as usize),
                    (c.diff_seconds, diff_seconds as *const () as usize),
                    (c.add_seconds, add_seconds as *const () as usize),
                    (c.add_days, add_days as *const () as usize),
                    (c.epoch_seconds, epoch_seconds as *const () as usize),
                    (c.days_since_year, days_since_year as *const () as usize),
                ] {
                    commit(rva, PAGE_EXECUTE_READWRITE);
                    // mov rax, f; jmp rax.
                    unsafe {
                        put(base + rva, [0x48u8, 0xB8]);
                        put(base + rva + 2, f);
                        put(base + rva + 10, [0xFFu8, 0xE0]);
                    }
                }
                for (original, f) in [
                    (&ORIG_CLEAR_WEATHER_PERSIST, title_clear_persist as *const () as usize),
                    (&ORIG_RESET_WEATHER_OVERRIDES, title_reset as *const () as usize),
                    (&ORIG_FIND_WEATHER_IN_SEASON, title_find as *const () as usize),
                    (&ORIG_HANDOFF_TO_DYNAMIC, title_handoff as *const () as usize),
                    (&ORIG_UPDATE_DYNAMIC, title_dynamic as *const () as usize),
                    (&ORIG_UPDATE_OVERTIME, title_overtime as *const () as usize),
                ] {
                    original.store(f, Ordering::Release);
                }

                // Four sets of two seasons. Season `s` has the types 30 + 4 s to 33 + 4 s for the
                // four parts of its days (the general ones are 20 to 23), each day from another on.
                let mut data = Vec::new();
                let times = keep(&mut data, four([0.25f32, 0.5, 0.75, 1.0].map(f32::to_bits)));
                let (mut patterns, mut sets) = (Vec::new(), Vec::new());
                for set in 0..4u32 {
                    let mut cycles = Vec::new();
                    for sub in 0..2 {
                        let mut days = [0; 4];
                        for (day, at) in days.iter_mut().enumerate().take(DAYS) {
                            *at = (patterns.len() / 10) as u32;
                            let part = |first: u32| std::array::from_fn(|i| first + (i + day) as u32 % 4);
                            let general = keep(&mut data, four(part(20)));
                            let own = keep(&mut data, four(part(30 + (set * 2 + sub) * 4)));
                            patterns.extend([0, 0, general, 4, own, 4, times, 4, 0, 0]);
                        }
                        cycles.extend([u64::from(sub), keep(&mut data, four(days)), DAYS as u64, 0, 0]);
                    }
                    sets.extend([u64::from(set), keep(&mut data, cycles), 2]);
                }
                let mut types = vec![0u64; TYPES * 7];
                for (i, kind) in [(SUNNY, 0x614A_1F91u64), (RAIN, 0x54A6_9840), (HURRICANE, 0x320D_0951)] {
                    types[i as usize * 7] = kind;
                }
                unsafe {
                    put(at.g(g.day_patterns_count), (patterns.len() / 10) as u16);
                    put(at.g(g.day_patterns_ptr), keep(&mut data, patterns));
                    put(at.g(g.weather_set_count), 4u16);
                    put(at.g(g.weather_sets_ptr), keep(&mut data, sets));
                    put(at.g(g.type_count), TYPES as u32);
                    put(at.g(g.types_ptr), keep(&mut data, types));
                    put(at.g(g.story_cond_slots), 1u32);
                    put(at.g(g.story_cond_table_ptr), 1usize);
                    put(at.g(g.transition_frac), 0.4f32);
                    put(at.g(g.frame_dt), DT);
                    put(at.g(g.clock_time_scale), 1f32);
                    put(at.g(g.clock), date((30 * 336 + day) * DAY_MS + DAY_MS / 2));
                    for rva in [
                        g.force_type_idx,
                        g.override_type_idx,
                        g.over_type_idx,
                        g.script_trans_prev,
                        g.script_trans_next,
                    ] {
                        put(at.g(rva), -1i32);
                    }
                }
                PENDING_SEASON_SYNC.store(true, Ordering::Release);
                EXPLICIT_OVER_CLEAR.store(-1, Ordering::Release);
                RELEASED.store(0, Ordering::Release);
                FADE.store(NO_FADE, Ordering::Release);
                *watchdog().lock().unwrap_or_else(|e| e.into_inner()) = WatchdogState::default();
                let mut sim = Self { at, now: Instant::now(), sky: None, worst: 0.0, _data: data, _one: one };
                sim.run(10.0);
                assert!(sim.worst <= SMOOTHEST, "the schedule alone: {}", sim.worst);
                assert!(sim.on_schedule(0));
                sim
            }

            fn read<T: Copy>(&self, rva: impl Fn(&larp_game::hooks::WeatherGlobals) -> usize) -> T {
                unsafe { get(self.at.g(rva(&self.at.w.globals))) }
            }

            fn write<T>(&self, rva: impl Fn(&larp_game::hooks::WeatherGlobals) -> usize, value: T) {
                unsafe { put(self.at.g(rva(&self.at.w.globals)), value) };
            }

            fn move_clock(&self, by: i64) {
                self.write(|g| g.clock, date(ms(&self.read(|g| g.clock)) + by));
            }

            fn frame(&mut self) {
                self.now += Duration::from_secs_f32(DT);
                self.move_clock(GAME_MS);
                update_dynamic(&self.at, self.now);
                let over = self.read::<i32>(|g| g.over_type_idx);
                if over == -1 {
                    let shown = unsafe { Shown::read(&self.at) };
                    self.see(shown, -1, 0.0);
                } else if update_overtime(&self.at, 1) != 0 {
                    // This frame still has the type that the change went to.
                    self.see(Shown::only(over), -1, 0.0);
                } else {
                    let shown = unsafe { Shown::read(&self.at) };
                    let part = unsafe { get(self.at.g(self.at.w.globals.over_rem_ms) + 4) };
                    self.see(shown, over, part);
                }
            }

            fn see(&mut self, shown: Shown, over: i32, part: f32) {
                let sky: Vec<f32> = (0..TYPES as i32)
                    .map(|i| shown.part(i) * (1.0 - part) + if i == over { part } else { 0.0 })
                    .collect();
                if let Some(old) = &self.sky {
                    let step = old.iter().zip(&sky).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
                    self.worst = self.worst.max(step);
                }
                self.sky = Some(sky);
            }

            fn run(&mut self, sec: f32) {
                for _ in 0..(sec / DT).round() as usize {
                    self.frame();
                }
            }

            fn part(&self, type_idx: i32) -> f32 {
                self.sky.as_ref().map_or(0.0, |s| s[type_idx as usize])
            }

            /// Whether the schedule alone has the weather, with season `s`'s types.
            fn on_schedule(&self, s: i32) -> bool {
                let shown = unsafe { Shown::read(&self.at) };
                let own = 30 + 4 * s..34 + 4 * s;
                self.read::<i32>(|g| g.force_type_idx) < 0
                    && self.read::<i32>(|g| g.over_type_idx) == -1
                    && self.read::<i32>(|g| g.script_trans_next) == -1
                    && self.read::<u8>(|g| g.freeze_weather) == 0
                    && own.contains(&shown.prev)
                    && own.contains(&shown.next)
            }

            /// Locks a type by a script, and forgets the script's own cut to it.
            fn lock(&mut self, type_idx: i32) {
                persist(&self.at, type_idx);
                self.run(1.0);
                assert_eq!(self.part(type_idx), 1.0);
                self.worst = 0.0;
            }

            /// Within that time the schedule has the weather again, without a jump on the way.
            fn comes_back(&mut self, within: f32, season: i32, what: &str) {
                self.run(within);
                assert!(self.worst <= SMOOTHEST, "{what}: {} of the sky changed in one frame", self.worst);
                assert!(self.on_schedule(season), "{what}: not back on the schedule");
            }
        }

        #[test]
        fn a_lock_that_expires_fades_into_the_schedule() {
            // Two that no season has, a general one of a season and one of another season's.
            for type_idx in [RAIN, SUNNY, 21, 39] {
                let mut sim = Sim::new(1);
                sim.lock(type_idx);
                let limit = if type_idx < 17 { IDLE_SCRIPT_SEC } else { FREEROAM_TIMEOUT_SEC };
                sim.run(limit - 5.0);
                assert_eq!(sim.part(type_idx), 1.0, "#{type_idx} was let go too early");
                sim.comes_back(3.0 * FADE_SEC, 0, &format!("the lock on #{type_idx}"));
            }
        }

        #[test]
        fn rain_left_by_a_mission_fades_and_is_gone_soon() {
            let mut sim = Sim::new(1);
            sim.write(|g| g.on_mission_flag, 1u8);
            sim.lock(RAIN);
            sim.run(60.0);
            assert_eq!(sim.part(RAIN), 1.0);
            sim.write(|g| g.on_mission_flag, 0u8);
            sim.run(POST_MISSION_GRACE_SEC + FADE_SEC / 2.0);
            assert!((0.2..0.8).contains(&sim.part(RAIN)), "half way there is half the rain: {}", sim.part(RAIN));
            sim.comes_back(FADE_SEC, 0, "after the mission");
            assert_eq!(sim.part(RAIN), 0.0);
        }

        /// What the player saw: rain that a script brought over some seconds, not to stay, was gone
        /// in one frame when the change had ended, because no season has a type of that name.
        #[test]
        fn rain_that_a_script_brings_for_a_while_does_not_vanish_at_its_end() {
            fn rain(sim: &mut Sim) {
                start_overtime(RAIN as u32, 20.0, 0);
                sim.worst = 0.0;
                sim.run(19.0);
                assert!(sim.part(RAIN) > 0.9 && sim.worst < SMOOTHEST);
            }
            let mut sim = Sim::new(1);
            rain(&mut sim);
            sim.comes_back(2.0 * FADE_SEC, 0, "a script's rain");
            // The same over a lock from before.
            sim.lock(SUNNY);
            rain(&mut sim);
            sim.comes_back(2.0 * FADE_SEC, 0, "a script's rain over its sun");
            drop(sim);

            let mut sim = Sim::new(1);
            ABRUPT.set(true);
            rain(&mut sim);
            sim.run(2.0);
            assert!(sim.worst > 0.9, "LARP_WEATHER_SMOOTH=0 is as it was: {}", sim.worst);
        }

        #[test]
        fn a_timed_release_starts_from_the_scripts_weather() {
            let mut sim = Sim::new(1);
            start_overtime(RAIN as u32, 20.0, 1);
            sim.write(|g| g.release_dur, 30f32);
            sim.write(|g| g.release_pending, 1u8);
            sim.worst = 0.0;
            sim.run(35.0);
            assert!((0.2..0.8).contains(&sim.part(RAIN)), "{}", sim.part(RAIN));
            sim.comes_back(60.0, 0, "a release over 30 s");
        }

        #[test]
        fn a_freeze_between_two_types_ends_in_a_fade() {
            let mut sim = Sim::new(1);
            sim.move_clock(DAY_MS / 4 - DAY_MS / 100);
            sim.run(200.0);
            let shown = unsafe { Shown::read(&sim.at) };
            assert!(shown.prev != shown.next && (0.05..0.95).contains(&shown.interp), "{shown:?}");
            sim.write(|g| g.freeze_weather, 1u8);
            // Meanwhile the schedule has gone on by half a day.
            sim.move_clock(DAY_MS / 2);
            sim.worst = 0.0;
            sim.comes_back(FREEROAM_TIMEOUT_SEC + 3.0 * FADE_SEC, 0, "a freeze");
        }

        #[test]
        fn an_override_and_a_reset_end_in_a_fade() {
            let mut sim = Sim::new(1);
            sim.write(|g| g.override_type_idx, RAIN);
            sim.run(1.0);
            sim.worst = 0.0;
            sim.comes_back(IDLE_SCRIPT_SEC + 2.0 * FADE_SEC, 0, "an override");

            let call = [0u64; 4];
            sim.lock(RAIN);
            reset_weather_overrides(&sim.at, call.as_ptr() as usize);
            sim.comes_back(2.0 * FADE_SEC, 0, "a reset");
            // And while a change that is to stay is under way.
            sim.lock(SUNNY);
            start_overtime(RAIN as u32, 20.0, 1);
            sim.run(10.0);
            reset_weather_overrides(&sim.at, call.as_ptr() as usize);
            sim.comes_back(10.0 + 2.0 * FADE_SEC, 0, "a reset in a change");
        }

        #[test]
        fn a_new_season_fades_in() {
            let spring = 0x63F7_F2EB;
            let mut sim = Sim::new(1);
            sim.worst = 0.0;
            STORY.set(spring);
            sim.comes_back(2.0 * FADE_SEC, 2, "the next season");
            drop(sim);

            let mut sim = Sim::new(1);
            ABRUPT.set(true);
            STORY.set(spring);
            sim.run(2.0);
            assert!(sim.worst > 0.9, "LARP_WEATHER_SMOOTH=0 is as it was: {}", sim.worst);
        }

        #[test]
        fn the_schedule_goes_over_its_end_without_a_jump() {
            // From the noon of the last day over midnight, where the first one follows, and on.
            let mut sim = Sim::new(2);
            sim.run((3 * DAY_MS / GAME_MS) as f32 * DT);
            assert!(sim.worst <= SMOOTHEST, "{}", sim.worst);
            assert!(sim.on_schedule(0));
            assert_eq!(sim.read::<f32>(|g| g.time_offset), 0.0, "nothing moved the schedule");
        }

        #[test]
        fn a_script_that_takes_the_weather_in_a_fade_has_it() {
            let mut sim = Sim::new(1);
            sim.lock(RAIN);
            unsafe { release_weather_lock_on_game_thread(&sim.at, "test") };
            sim.run(FADE_SEC / 2.0);
            assert!(unsafe { our_fade(&sim.at) }.is_some());
            persist(&sim.at, HURRICANE);
            sim.run(FADE_SEC);
            assert_eq!(sim.part(HURRICANE), 1.0);
            assert_eq!(unsafe { our_fade(&sim.at) }, None);
        }
    }

    /// Weather fixes default ON when unset; explicit 0/off/false/no disables them.
    #[test]
    fn weather_fix_defaults_on_and_allows_opt_out() {
        assert!(parse_enabled(None));
        assert!(parse_enabled(Some("")));
        assert!(parse_enabled(Some("1")));
        assert!(parse_enabled(Some(" 1 ")));
        assert!(parse_enabled(Some("true")));
        assert!(parse_enabled(Some("classic")));
        assert!(!parse_enabled(Some("0")));
        assert!(!parse_enabled(Some("off")));
        assert!(!parse_enabled(Some("OFF")));
        assert!(!parse_enabled(Some("false")));
    }

    /// If any detour fails mid-install, every previously placed patch/detour
    /// must be rolled back verbatim, every trampoline pointer cleared, and `AT`
    /// left unset.
    #[test]
    fn partial_detour_failure_rolls_back_all_sites_and_leaves_at_unset() {
        let w = larp_game::hooks::hooks(BUILD)
            .and_then(|h| h.weather)
            .expect("weather hook table");
        let origs: [AtomicUsize; 10] = std::array::from_fn(|_| AtomicUsize::new(0));
        let detours = [
            ("clear_weather_persist", w.clear_weather_persist, 1, &origs[0]),
            ("reset_weather_overrides", w.reset_weather_overrides, 2, &origs[1]),
            ("find_weather_in_season", w.find_weather_in_season, 3, &origs[2]),
            ("handoff_to_dynamic", w.handoff_to_dynamic, 4, &origs[3]),
            ("eval_offset_hours", w.eval_offset_hours, 5, &origs[4]),
            ("get_prev_day_pattern", w.get_prev_day_pattern, 6, &origs[5]),
            ("update_dynamic", w.update_dynamic, 7, &origs[6]),
            ("update_overtime", w.update_overtime, 8, &origs[7]),
            ("weather_clock_save", w.weather_clock_save, 9, &origs[8]),
            ("weather_clock_load", w.weather_clock_load, 10, &origs[9]),
        ];

        let patched: std::cell::RefCell<std::collections::BTreeMap<usize, Vec<u8>>> =
            std::cell::RefCell::new(std::collections::BTreeMap::new());
        let mut detour_calls = 0usize;
        let result = install_all_atomic(
            w,
            0x1000_0000,
            &detours,
            |addr, _old, new| {
                patched.borrow_mut().insert(addr, new.to_vec());
                Ok(())
            },
            |addr, entry, _rip_rel, _hook, orig| {
                detour_calls += 1;
                if detour_calls == 4 {
                    return Err("injected failure on detour #4".to_owned());
                }
                patched.borrow_mut().insert(addr, vec![0xE9; entry.len()]);
                orig.store(0xDEAD_0000 + detour_calls, Ordering::Release);
                Ok(())
            },
            |addr, orig_bytes| {
                patched.borrow_mut().insert(addr, orig_bytes.to_vec());
            },
        );

        assert!(result.is_err(), "injected failure must fail installation");
        assert!(AT.get().is_none(), "AT must stay unset on failed install");
        let patched = patched.borrow();
        // Byte patch and detours #1..#3 must all have been restored to original bytes.
        assert_eq!(patched.get(&(0x1000_0000 + w.overtime_persist_patch.rva)).map(Vec::as_slice), Some(w.overtime_persist_patch.old));
        assert_eq!(patched.get(&(0x1000_0000 + w.clear_weather_persist.rva)).map(Vec::as_slice), Some(w.clear_weather_persist.entry));
        assert_eq!(patched.get(&(0x1000_0000 + w.reset_weather_overrides.rva)).map(Vec::as_slice), Some(w.reset_weather_overrides.entry));
        assert_eq!(patched.get(&(0x1000_0000 + w.find_weather_in_season.rva)).map(Vec::as_slice), Some(w.find_weather_in_season.entry));
        for orig in &origs {
            assert_eq!(orig.load(Ordering::Acquire), 0, "all trampoline pointers must be cleared on rollback");
        }
    }

    /// Scripted hurricane/mission overtime transitions started with `bPersist=0`
    /// must be promoted back to persistent on completion unless explicitly cleared.
    #[test]
    fn hurricane_and_mission_overtime_preserved_unless_explicitly_cleared() {
        // Active mission with bPersist=0 (Fix 1) preserves even seasonal weather.
        assert!(should_preserve_overtime_as_persist(1, 0, 0, 0, 12, false, false));
        // Active atmosphere preset preserves hurricane weather even if on_mission == 0.
        assert!(should_preserve_overtime_as_persist(0, 1, 0, 0, 42, true, false));
        // Scripted-only non-seasonal weather (e.g. hurricane) is preserved even outside mission flag.
        assert!(should_preserve_overtime_as_persist(0, 0, 0, 0, 42, true, false));
        // Explicit CLEAR_WEATHER_TYPE_PERSIST mid-overtime always wins.
        assert!(!should_preserve_overtime_as_persist(1, 1, 0, 0, 42, true, true));
        // Release Stage-2 transitions (`rel_pending == 1`) or already-persistent transitions stay untouched.
        assert!(!should_preserve_overtime_as_persist(1, 0, 1, 0, 42, true, false));
        assert!(!should_preserve_overtime_as_persist(1, 0, 0, 1, 42, true, false));
        // Normal free-roam seasonal overtime with bPersist=0 is NOT forced persistent.
        assert!(!should_preserve_overtime_as_persist(0, 0, 0, 0, 5, false, false));
    }

    #[test]
    fn overtime_completion_matches_title_threshold() {
        assert!(!overtime_will_complete(1000.0, 5000.0, 0.016));
        assert!(overtime_will_complete(16.0, 5000.0, 0.016));
        assert!(overtime_will_complete(10.0, 5000.0, 0.016));
        assert!(overtime_will_complete(0.0, 1.0, 0.0));
    }

    /// Unmapped `handoff_to_dynamic(type_idx, 0)` (called by Atmosphere Preset Manager
    /// before applying a preset) must never spawn a rogue 45 s sunny overtime during
    /// missions, presets, or scripted-only hurricane weather.
    #[test]
    fn handoff_fallback_respects_missions_presets_and_scripted_weather() {
        assert!(should_fallback_unmapped_handoff(0, 7, -1, 0, 0, false));
        assert!(!should_fallback_unmapped_handoff(0, 7, -1, 1, 0, false));
        assert!(!should_fallback_unmapped_handoff(0, 7, -1, 0, 2, false));
        assert!(!should_fallback_unmapped_handoff(0, 42, -1, 0, 0, true));
        assert!(!should_fallback_unmapped_handoff(1, 7, -1, 0, 0, false));
        assert!(!should_fallback_unmapped_handoff(0, -1, -1, 0, 0, false));
        assert!(!should_fallback_unmapped_handoff(0, 7, 3, 0, 0, false));
    }

    /// `_RESET_WEATHER_OVERRIDES` (Fix 5) skips clearing during active missions or presets.
    #[test]
    fn reset_overrides_skips_active_mission_or_preset() {
        assert!(should_reset_overrides_run(0, 0));
        assert!(!should_reset_overrides_run(1, 0));
        assert!(!should_reset_overrides_run(0, 1));
    }

    /// Season sync (Fix 6) skips special non-seasonal cycle sets (`cur_ci >= 4`) and
    /// explicit weather overrides (`override_type >= 0`).
    #[test]
    fn season_sync_guards_special_cycles_and_overrides() {
        assert!(should_sync_season(1, -1, 0, 0, -1, 0, -1, false));
        assert!(!should_sync_season(4, -1, 0, 0, -1, 0, -1, false));
        assert!(!should_sync_season(1, 15, 0, 0, -1, 0, -1, false));
        assert!(!should_sync_season(1, -1, 1, 0, -1, 0, -1, false));
        assert!(!should_sync_season(1, -1, 0, 1, -1, 0, -1, false));
        assert!(!should_sync_season(1, -1, 0, 0, 3, 0, -1, false));
        assert!(!should_sync_season(1, -1, 0, 0, -1, 1, -1, false));
        assert!(!should_sync_season(1, -1, 0, 0, -1, 0, 4, false));
        assert!(!should_sync_season(1, -1, 0, 0, -1, 0, -1, true));
    }

    fn lock(force: i32) -> Hold {
        Hold { force, ..Hold::NONE }
    }

    /// The limit for a lock on a type of this sort in free roam, by how long ago a mission ended
    /// (and whether the lock was there then) and whether the game was saved just now.
    fn limit(held: HeldType, recent_mission: bool, there: bool, recent_save: bool, limits: bool) -> Option<f32> {
        watchdog_policy(1, 0, 0, false, &lock(42), held, recent_mission, there, recent_save, limits).map(|l| l.0)
    }

    /// Watchdog (Fix 7) never touches a hold that has an owner, or no hold at all.
    #[test]
    fn watchdog_leaves_owned_weather_alone() {
        for limits in [false, true] {
            let policy = |ci, mission, presets, in_flight, hold: &Hold| {
                watchdog_policy(ci, mission, presets, in_flight, hold, HeldType::Seasonal, true, true, true, limits)
            };
            assert!(policy(1, 0, 0, false, &lock(5)).is_some());
            assert_eq!(policy(1, 1, 0, false, &lock(5)), None);
            assert_eq!(policy(1, 0, 1, false, &lock(5)), None);
            assert_eq!(policy(4, 0, 0, false, &lock(5)), None);
            assert_eq!(policy(1, 0, 0, true, &lock(5)), None);
            assert_eq!(policy(1, 0, 0, false, &Hold::NONE), None);
        }
    }

    /// Seasonal locks keep the short timers; no other lock lasts for ever any more.
    #[test]
    fn every_lock_ends_some_time_in_free_roam() {
        use HeldType::{Everyday, Seasonal, Story};
        for limits in [false, true] {
            assert_eq!(limit(Seasonal, true, false, false, limits), Some(POST_MISSION_GRACE_SEC));
            assert_eq!(limit(Seasonal, false, false, true, limits), Some(POST_SAVE_GRACE_SEC));
            assert_eq!(limit(Seasonal, false, false, false, limits), Some(FREEROAM_TIMEOUT_SEC));
            // A change that the mission started and that ended after it locks its type as well.
            assert_eq!(limit(Everyday, true, false, false, limits), Some(POST_MISSION_GRACE_SEC));
        }
        assert_eq!(limit(Everyday, false, false, false, true), Some(IDLE_SCRIPT_SEC));
        assert_eq!(limit(Everyday, false, false, true, true), Some(IDLE_SCRIPT_SEC));
        // Left by a mission however long ago (the game was paused in between).
        assert_eq!(limit(Everyday, false, true, false, true), Some(POST_MISSION_GRACE_SEC));
        // The story's storm is not cut after 15 seconds, and does not stay for ever either.
        assert_eq!(limit(Story, true, true, false, true), Some(STORY_AFTER_MISSION_SEC));
        assert_eq!(limit(Story, false, true, false, true), Some(STORY_AFTER_MISSION_SEC));
        assert_eq!(limit(Story, true, false, false, true), Some(STORY_SEC));
        assert_eq!(limit(Story, false, false, false, true), Some(STORY_SEC));
        // As up to 0.5.2.
        assert_eq!(limit(Everyday, false, true, true, false), None);
        assert_eq!(limit(Story, false, true, false, false), None);
        assert_eq!(limit(Story, true, false, false, false), Some(POST_MISSION_GRACE_SEC));
    }

    #[test]
    fn overrides_and_blends_get_the_longer_limit() {
        let policy = |hold: Hold, held, recent_mission| {
            watchdog_policy(1, 0, 0, false, &hold, held, recent_mission, false, false, true).map(|l| l.0)
        };
        let over = Hold { override_type: 3, ..Hold::NONE };
        let blend = Hold { blend: Some((3, 4, 0)), ..lock(5) };
        assert_eq!(policy(over, HeldType::Seasonal, true), Some(IDLE_SCRIPT_SEC));
        assert_eq!(policy(blend, HeldType::Seasonal, false), Some(IDLE_SCRIPT_SEC));
        assert_eq!(policy(over, HeldType::Story, false), Some(STORY_SEC));
    }

    #[test]
    fn a_hold_counts_only_while_it_stands_and_the_clock_runs() {
        let now = Instant::now();
        let mut watch = HoldWatch::default();
        let tick = |watch: &mut HoldWatch, hold: Hold, limit, running| {
            watch.see(hold, now);
            watch.outlasted(limit, running, 1.0)
        };
        for _ in 0..9 {
            assert!(!tick(&mut watch, lock(5), Some(10.0), true));
        }
        assert!(!tick(&mut watch, lock(5), Some(10.0), false), "a stopped clock does not count");
        assert!(!tick(&mut watch, lock(6), Some(10.0), true), "another type starts anew");
        for _ in 0..8 {
            assert!(!tick(&mut watch, lock(6), Some(10.0), true));
        }
        assert!(!tick(&mut watch, lock(6), None, true), "an owner starts it anew");
        for _ in 0..9 {
            assert!(!tick(&mut watch, lock(6), Some(10.0), true));
        }
        assert!(tick(&mut watch, lock(6), Some(10.0), true));
        // A blend that a script moves never stands.
        for i in 0..50 {
            let hold = Hold { blend: Some((3, 4, i)), ..Hold::NONE };
            assert!(!tick(&mut watch, hold, Some(2.0), true));
        }
    }

    /// #108: a session in which a cheat was used has a clock that moves like any other, and that
    /// is all the watchdog goes by: the lock is released on time.
    #[test]
    fn a_moving_clock_ends_a_lock_also_after_a_cheat() {
        let start = Instant::now();
        let mut wd = WatchdogState::default();
        let mut released_at = None;
        for sec in 0..=FREEROAM_TIMEOUT_SEC as i32 {
            let now = start + Duration::from_secs(sec as u64);
            // Over midnight, where the second of the day goes back to 0.
            let running = wd.see_clock((86_390 + sec) % 86_400, now);
            assert!(running, "the clock moved at {sec} s");
            wd.hold.see(lock(5), now);
            if wd.hold.outlasted(Some(FREEROAM_TIMEOUT_SEC), running, 1.0) {
                released_at = Some(sec + 1);
                break;
            }
        }
        assert_eq!(released_at, Some(FREEROAM_TIMEOUT_SEC as i32));
    }

    #[test]
    fn a_clock_that_stands_still_is_paused_until_it_moves() {
        let start = Instant::now();
        let mut wd = WatchdogState::default();
        assert!(wd.see_clock(100, start));
        assert!(wd.see_clock(100, start + CLOCK_RUNNING_WINDOW - Duration::from_millis(1)));
        wd.hold.see(lock(5), start);
        for sec in 0..600 {
            let running = wd.see_clock(100, start + CLOCK_RUNNING_WINDOW + Duration::from_secs(sec));
            assert!(!running);
            assert!(!wd.hold.outlasted(Some(1.0), running, 1.0), "a paused clock does not count");
        }
        let running = wd.see_clock(101, start + CLOCK_RUNNING_WINDOW + Duration::from_secs(600));
        assert!(running && wd.hold.outlasted(Some(1.0), running, 1.0));
    }

    #[test]
    fn a_running_script_keeps_its_weather() {
        let start = Instant::now();
        let at = |sec| start + Duration::from_secs(sec);
        let mut watch = HoldWatch::default();
        watch.see(lock(5), at(0));
        assert!(watch.outlasted(Some(1.0), true, 1.0));
        // Not gone: no script set it again, and it counts anew.
        watch.see(lock(5), at(1));
        assert!(watch.kept.is_none() && watch.outlasted(Some(1.0), true, 1.0));
        watch.let_go(at(1));
        // Set again a second later: it has an owner after all.
        watch.see(Hold::NONE, at(1));
        watch.see(lock(5), at(2));
        assert!(watch.kept.is_some());
        for sec in 2..60 {
            watch.see(lock(5), at(sec));
            assert!(!watch.outlasted(Some(1.0), true, 1.0));
        }
        // The script has ended: the next lock of the same type counts again.
        let gone = 60 + SET_AGAIN_WINDOW.as_secs();
        watch.see(Hold::NONE, at(gone));
        assert!(watch.kept.is_none());
        watch.see(lock(5), at(gone + 1));
        assert!(watch.outlasted(Some(1.0), true, 1.0));
        watch.let_go(at(gone + 1));
        // One that comes much later is a new one.
        watch.see(Hold::NONE, at(gone + 2));
        watch.see(lock(5), at(gone + 1) + SET_AGAIN_WINDOW);
        assert!(watch.kept.is_none());
    }

    #[test]
    fn a_hold_set_after_the_mission_is_not_left_by_it() {
        let start = Instant::now();
        let end = start + Duration::from_secs(5);
        let mut watch = HoldWatch::default();
        assert!(!watch.there_at(Some(end)), "nothing holds the weather");
        watch.see(lock(11), start);
        assert!(watch.there_at(Some(end)) && !watch.there_at(None));
        watch.see(lock(11), end + Duration::from_secs(1));
        assert!(watch.there_at(Some(end)), "it was there before");
        watch.see(lock(12), end + Duration::from_secs(1));
        assert!(!watch.there_at(Some(end)));
    }

    #[test]
    fn ordinary_weather_is_known_and_the_rest_is_the_storys() {
        fn joaat(name: &str) -> u32 {
            let mut h = name.bytes().fold(0u32, |h, b| {
                let h = h.wrapping_add(u32::from(b));
                let h = h.wrapping_add(h << 10);
                h ^ (h >> 6)
            });
            h = h.wrapping_add(h << 3);
            h ^= h >> 11;
            h.wrapping_add(h << 15)
        }
        // The title's 17 base types in their order, by name.
        let base = [
            "highpressure", "sunny", "misty", "fog", "clouds", "overcast", "dark_overcast", "drizzle", "rain",
            "thunder", "thunderstorm", "hurricane", "shower", "hail", "sandstorm", "clear", "am_overcast_light",
        ];
        for name in base {
            let story = matches!(name, "hurricane" | "hail" | "sandstorm");
            assert!(KINDS.iter().any(|k| k.0 == joaat(name)), "{name} is not known");
            assert_eq!(is_everyday(joaat(name)), !story, "{name}");
        }
        for kind in [0x320D_0951, 0x6515_D1FA, 0, 0xDEAD_BEEF] {
            assert!(!is_everyday(kind), "{kind:#x}");
        }
        for (i, a) in KINDS.iter().enumerate() {
            assert!(KINDS[..i].iter().all(|b| a.0 != b.0), "{} twice", a.1);
        }
    }

    #[test]
    fn a_types_kind_is_read_without_trusting_the_table() {
        let sunny = 0x614A_1F91_u32;
        let mut record = [0u64; 7];
        record[0] = 0x0123_4567;
        let at = |r: &[u64; 7]| r.as_ptr() as usize;
        assert_eq!(record_kind(at(&record), true), Some(0x0123_4567), "a base type is its own kind");
        assert_eq!(record_kind(at(&record), false), None, "not filled in yet");
        record[6] = &raw const sunny as u64;
        assert_eq!(record_kind(at(&record), true), Some(sunny));
        assert_eq!(record_kind(at(&record), false), Some(sunny));
        // Pointers that lead nowhere: the first page, and above the user's half.
        for stale in [0x10, 0xFFFF_8000_0000_0000] {
            record[6] = stale;
            assert_eq!(record_kind(at(&record), true), None);
        }
        assert_eq!(record_kind(0x1000, true), None, "the table itself is gone");
    }

    #[test]
    fn the_log_names_changes_and_long_standstills() {
        let mut log = WeatherLog::default();
        assert_eq!(log.step(7, true, 1.0), None);
        assert_eq!(log.step(7, true, 1.0), None);
        assert_eq!(log.step(7, true, 1.0), Some(Note::Changed { from: None, stood: 3.0 }));
        // A flicker is no change.
        assert_eq!(log.step(8, true, 2.0), None);
        assert_eq!(log.step(7, true, 1.0), None);
        assert_eq!(log.step(8, true, 2.0), None);
        assert_eq!(log.step(8, false, 1.0), Some(Note::Changed { from: Some(7), stood: 6.0 }));
        // Then at 20, 40, 80 minutes.
        let mut noted = Vec::new();
        for min in 1..=100 {
            if let Some(note) = log.step(8, min > 15, 60.0) {
                noted.push(note);
            }
        }
        let still = |stood, roamed| Note::StandsStill { stood, roamed };
        assert_eq!(noted, [still(STANDS_STILL_SEC, 300.0), still(2400.0, 1500.0), still(4800.0, 3900.0)]);
    }

    #[test]
    fn the_log_says_what_holds_the_weather() {
        assert_eq!(held_by(&Hold::NONE, -1, 0, false), "the schedule");
        let hold = Hold { force: 1, frozen: 1, override_type: 3, blend: Some((4, 5, 0)) };
        assert_eq!(
            held_by(&hold, 8, 0, true),
            "a script's lock on #1, a script's freeze, a script's override with #3, a script's blend of #4 and #5, \
             a timed change to #8, a wait for the schedule to catch up"
        );
        assert_eq!(held_by(&Hold::NONE, 8, 1, false), "the way back to the schedule over #8");
        assert_eq!([hhmm(0.0), hhmm(0.5), hhmm(0.77), hhmm(1.0)], ["00:00", "12:00", "18:29", "24:00"]);
    }

    #[test]
    fn season_map_distinguishes_seasonal_and_scripted_only_weather() {
        let mut map = RuntimeSeasonMap {
            b_to_a: [-1; MAX_WEATHER_TYPES],
            a_to_b: [[-1; MAX_SUBSEASONS]; MAX_WEATHER_TYPES],
            in_schedule: [false; MAX_WEATHER_TYPES],
            any_populated: false,
        };
        // Unpopulated map never falsely flags weather as scripted-only.
        assert!(!map.is_scripted_only_weather(42));
        map.in_schedule[3] = true;
        map.any_populated = true;
        assert!(!map.is_scripted_only_weather(3));
        assert!(map.is_scripted_only_weather(42));
        assert!(!map.is_scripted_only_weather(-1));
        assert!(!map.is_scripted_only_weather(MAX_WEATHER_TYPES as i32));
    }
}

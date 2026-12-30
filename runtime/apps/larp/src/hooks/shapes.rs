//! From the wish for a thing's shape to the shape on the screen: a house
//! that stays a rough block while the player drives past got its detailed
//! shape too late.
//!
//! The way of a shape, as read in the title's code
//! ([`larp_game::hooks::Shapes`]):
//!
//! 1. The files of the map say what stands where. One is loaded from 150 m
//!    outside its box on.
//! 2. Once a frame the things of those files are gone through. One that is
//!    within its range and 20 m, and at speed up to 80 m more, is listed;
//!    listed without a shape it is a wish. Beyond its range it is loaded
//!    only, not drawn.
//! 3. Once a frame the wishes become requests, those in view and near first,
//!    and of the requests so many go on that no more than 512 are under way
//!    (1,024 while a place is loaded): the one fixed number on this way.
//! 4. A thread of the title's leads them through their states: the files they
//!    build on, memory, reading. It is woken once a frame, so what was read
//!    meanwhile waits until then ([`rest`]). What builds on another file
//!    learns once a frame that it came.
//! 5. Once a frame what came is marked as there, and the things listed get
//!    their shapes, all of them. A thing that is a part of its stand-in hides
//!    that part. The others' stand-in goes as a whole, when the last of its
//!    things in view has its shape.
//!
//! So a shape comes about four frames after the wish however fast the disk is,
//! and about eight after it where two more files lie under it: 0.13 to 0.27 s
//! at the console's 30 a second, 0.25 to 0.5 s at 16. Two switches answer that.
//! `stream_pace` lets as many more be under way as a frame is longer
//! ([`pace::under_way`]), never more than the title does while it loads, and
//! has the thread look for what was read before the frame is over: in the
//! title's fast drives shapes came 0.35 s sooner with it (0.86 s after the
//! wish instead of 1.2), at the same frame times. `look_ahead` asks for the
//! world a second of way earlier ([`pace::ahead`], [`pace::reaching`]), which
//! costs no draws, but the requests, memory and time of what is asked for and
//! then passed by. It is off: shapes came no sooner with it there.
//!
//! Every five seconds a line tells what became of the wishes, and with that
//! whether any of this holds shapes up.

use std::sync::atomic::{
    AtomicBool, AtomicU32, AtomicUsize,
    Ordering::{Acquire, Relaxed},
};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use larp_game::hooks::ShapeLists;
use larp_gpu::live::{Live, on};
use waits::{Standin, Waits};

mod pace;
mod rest;
mod waits;

/// How long a line's time lasts.
const EVERY: Duration = Duration::from_secs(5);

/// The lists of the title's, where they are in memory.
static LISTS: OnceLock<ShapeLists> = OnceLock::new();

/// The title's functions as they were, by [`Step`].
static ORIGINALS: [AtomicUsize; 6] = [const { AtomicUsize::new(0) }; 6];

#[derive(Clone, Copy)]
enum Step {
    Search,
    Scan,
    Take,
    Make,
    Admit,
    Sleep,
}

/// How long a frame takes, the velocity of what the world is loaded around
/// (f32 each, [`pace::Going`]), and how many shapes the last frame made.
static FRAME: AtomicU32 = AtomicU32::new(0);
static VELOCITY: [AtomicU32; 3] = [const { AtomicU32::new(0) }; 3];
static MADE: AtomicU32 = AtomicU32::new(0);

/// The title has room for 47,500 listed things and 12,288 wishes, and what
/// finds none is not drawn, or not asked for. With so many of the one or the
/// other nothing is asked for earlier.
const LISTED_ENOUGH: usize = 36_000;
const WISHES_ENOUGH: u32 = 8_000;
static CROWDED: [AtomicBool; 2] = [const { AtomicBool::new(false) }; 2];

static TRACK: Mutex<Option<(Instant, pace::Track)>> = Mutex::new(None);
static STATE: Mutex<Option<State>> = Mutex::new(None);

/// # Safety
/// `at` is mapped, aligned memory that holds a `T` of the title's.
unsafe fn get<T: Copy>(at: usize) -> T {
    // SAFETY: the caller's.
    unsafe { (at as *const T).read_volatile() }
}

/// # Safety
/// As for [`get`], and nothing else is to write there now.
unsafe fn put<T>(at: usize, value: T) {
    // SAFETY: the caller's.
    unsafe { (at as *mut T).write_volatile(value) }
}

/// The function as it was. Each takes one argument at most, and what it
/// returns goes on as it is.
fn original(step: Step, argument: usize) -> usize {
    // SAFETY: a hook runs only once its detour stored what to call.
    let original: extern "system" fn(usize) -> usize =
        unsafe { std::mem::transmute(ORIGINALS[step as usize].load(Acquire)) };
    original(argument)
}

/// What is counted between two lines.
#[derive(Default)]
struct Sums {
    /// Of each time the world was gone through: how many, the speed, and how
    /// far beyond their range the title asked for things, how far it means to
    /// at that speed, and how far they were asked for.
    scans: u32,
    speed: f64,
    ahead: [f64; 3],
    /// Around what the world was loaded at last ([`ShapeLists::focus`]) and
    /// where, in metres, and how often that was elsewhere all at once: around
    /// the wrong place nothing comes, however long one waits.
    around: (u32, [f32; 2]),
    jumps: u32,
    /// Of each frame's lists: how many things were listed, how many of
    /// them had no shape, and how many of the detailed ones among these
    /// (of those watched) were in view and within their range.
    frames: u32,
    listed: u64,
    wishes: u64,
    missing: u32,
    /// The most shapes made in one frame, and the detailed ones made in all
    /// (of those watched).
    made_most: u32,
    detailed: u32,
    /// Of each time requests were let in: how often, and how often while the
    /// title loads a place; how many were under way and might be; how often
    /// more waited than there was room for, and how many had to stay; and how
    /// many files were in which state.
    rounds: u32,
    loading: u32,
    under_way: u64,
    under_way_most: u32,
    limit: u64,
    full: u32,
    left: u64,
    states: [u64; STATES],
    /// What all this took.
    cost: Duration,
}

struct State {
    /// The clock of [`Waits`] begins a second before this.
    start: Instant,
    waits: Waits<Parent>,
    sums: Sums,
    /// When this line's time began, and with which switches on.
    since: Instant,
    ways: [bool; 2],
}

impl State {
    fn new(now: Instant, ways: [bool; 2]) -> Self {
        Self { start: now, waits: Waits::default(), sums: Sums::default(), since: now, ways }
    }

    fn clock(&self, now: Instant) -> u32 {
        now.saturating_duration_since(self.start).as_millis() as u32 + 1000
    }

    /// The wishes of this frame are complete, and are taken next. How many
    /// there are.
    ///
    /// # Safety
    /// `lists` are the title's, and no other thread changes them now.
    unsafe fn wished(&mut self, lists: &ShapeLists, now: Instant) -> u32 {
        let now = self.clock(now);
        // SAFETY: the caller's.
        let (count, list) = unsafe { (get::<u32>(lists.wish_count), get::<usize>(lists.wishes)) };
        let count = if list == 0 { 0 } else { count.min(WISHES) };
        self.sums.frames += 1;
        self.sums.wishes += u64::from(count);
        for i in 0..count as usize {
            // SAFETY: the caller's: `count` of them are written.
            let thing = unsafe { get::<usize>(list + i * WISH) };
            if thing == 0 || !waits::watched(thing) {
                continue;
            }
            // SAFETY: a listed thing is alive, and the title reads the same of it next.
            let look = unsafe { Look::at(thing) };
            if look.detailed {
                self.sums.missing += u32::from(look.missing);
                self.waits.wish(thing, look.missing, now);
            }
        }
        // SAFETY: a stand-in's pool says whether it is there still.
        self.waits.look(now, |parent| unsafe { parent.look() });
        count
    }

    /// The things whose shapes came are all listed, and get them next. How
    /// many there are, and how many things are listed in all.
    ///
    /// # Safety
    /// As for [`State::wished`].
    unsafe fn made(&mut self, lists: &ShapeLists, now: Instant) -> (u32, usize) {
        let now = self.clock(now);
        // SAFETY: the caller's.
        let (count, end) = unsafe { (get::<u32>(lists.make_count).min(MAKES), get::<usize>(lists.listed_end)) };
        let listed = end.saturating_sub(lists.listed) / LISTED;
        self.sums.listed += listed as u64;
        self.sums.made_most = self.sums.made_most.max(count);
        for i in 0..count as usize {
            // SAFETY: the caller's: `count` of them are written.
            let thing = unsafe { get::<usize>(lists.makes + i * MAKE) };
            // SAFETY: as in `wished`.
            if thing == 0 || !waits::watched(thing) || unsafe { !Look::at(thing).detailed } {
                continue;
            }
            self.sums.detailed += 1;
            if let Some(wish) = self.waits.made(thing, now) {
                // SAFETY: as above.
                self.waits.shown(unsafe { Parent::of(lists.pools, thing) }, wish.first, now);
            }
        }
        (count, listed)
    }

    fn admitted(&mut self, requests: &Requests, limit: u32) {
        let room = limit.saturating_sub(requests.under_way);
        let sums = &mut self.sums;
        sums.rounds += 1;
        sums.loading += u32::from(requests.loading);
        sums.under_way += u64::from(requests.under_way);
        sums.under_way_most = sums.under_way_most.max(requests.under_way);
        sums.limit += u64::from(limit);
        if requests.waiting > room {
            sums.full += 1;
            sums.left += u64::from(requests.waiting - room);
        }
        for (sum, state) in sums.states.iter_mut().zip(requests.states) {
            *sum += u64::from(state);
        }
    }

    /// The line that is due at `now`, if one is: after five seconds, or
    /// where a switch was flipped, so that a line tells of one way only.
    fn line(&mut self, now: Instant, ways: [bool; 2]) -> Option<Line> {
        let lasted = now.saturating_duration_since(self.since);
        if lasted < EVERY && ways == self.ways {
            return None;
        }
        let waits = &mut self.waits;
        let line = Line {
            lasted,
            ways: std::mem::replace(&mut self.ways, ways),
            sums: std::mem::take(&mut self.sums),
            asked: std::mem::take(&mut waits.asked),
            behind: waits.behind(),
            slept: rest::take(),
            times: [&mut waits.shape, &mut waits.late, &mut waits.shown].map(std::mem::take),
        };
        self.since = now;
        (line.sums.frames > 0).then_some(line)
    }
}

/// `stream_pace` and `look_ahead`.
fn ways() -> [bool; 2] {
    [on(Live::StreamPace), on(Live::LookAhead)]
}

struct Line {
    lasted: Duration,
    ways: [bool; 2],
    sums: Sums,
    asked: u32,
    behind: usize,
    slept: rest::Slept,
    times: [Vec<u32>; 3],
}

impl Line {
    fn log(self) {
        let Self { lasted, ways: [pace, ahead], sums, asked, behind, slept, mut times } = self;
        let each = |sum: u64, of: u32| sum as f64 / f64::from(of.max(1));
        // One thing in so many is watched: what is counted of those stands for all.
        let all = |watched: usize| watched as u64 * u64::from(waits::SHARE);
        let (scans, frames, rounds) = (f64::from(sums.scans.max(1)), sums.frames, sums.rounds);
        let [waited, late, shown] = times.each_ref().map(Vec::len);
        let [waited_ms, late_ms, shown_ms] = times.each_mut().map(|times| {
            let [middle, most] = waits::middle_and_most(times);
            format!("{middle}/{most}")
        });
        let detailed = sums.detailed as usize;
        // (A sleep counts where it ends, and may have begun before the line did.)
        let [asleep, reading] =
            [slept.all, slept.reading].map(|t| (100.0 * t.as_secs_f64() / lasted.as_secs_f64().max(0.001)).min(100.0));
        let states: Vec<String> = (0..STATES)
            .map(|state| (state, each(sums.states[state], rounds)))
            .filter(|&(_, files)| files >= 0.5)
            .map(|(state, files)| format!("{state:x}:{files:.0}"))
            .collect();
        tracing::info!(
            stream_pace = pace,
            look_ahead = ahead,
            seconds = format_args!("{:.1}", lasted.as_secs_f64()),
            frames,
            speed = format_args!("{:.1}", sums.speed / scans),
            around = format_args!("{}:{:.0},{:.0}", sums.around.0, sums.around.1[0], sums.around.1[1]),
            jumps = sums.jumps,
            title_ahead_m = format_args!("{:.0}", sums.ahead[0] / scans),
            meant_ahead_m = format_args!("{:.0}", sums.ahead[1] / scans),
            ahead_m = format_args!("{:.0}", sums.ahead[2] / scans),
            listed = format_args!("{:.0}", each(sums.listed, frames)),
            wishes = format_args!("{:.0}", each(sums.wishes, frames)),
            missing = format_args!("{:.0}", each(all(sums.missing as usize), frames)),
            asked = all(asked as usize),
            made = all(detailed),
            at_once = all(detailed.saturating_sub(waited)),
            waited_ms = %waited_ms,
            late_percent = format_args!("{:.0}", 100.0 * late as f64 / detailed.max(1) as f64),
            late_ms = %late_ms,
            shown = all(shown),
            shown_ms = %shown_ms,
            behind_standin = all(behind),
            made_most = sums.made_most,
            under_way = format_args!("{:.0}/{}", each(sums.under_way, rounds), sums.under_way_most),
            limit = format_args!("{:.0}", each(sums.limit, rounds)),
            loading = sums.loading,
            full = format_args!("{}/{:.0}", sums.full, each(sums.left, sums.full)),
            states = %states.join(" "),
            woken = format_args!("{}+{}", slept.woken, slept.looks),
            asleep_percent = format_args!("{asleep:.0}/{reading:.0}"),
            cost_us = format_args!("{:.0}", sums.cost.as_secs_f64() * 1e6 / f64::from(frames.max(1))),
            "shapes: from the wish to the screen"
        );
    }
}

/// The bytes of a listed thing, of a wish and of a thing that gets its shape,
/// with the thing's address at +0 in each, and how many there may be of the
/// last two.
const LISTED: usize = 32;
const WISH: usize = 24;
const WISHES: u32 = 12_288;
const MAKE: usize = 16;
const MAKES: u32 = 8_192;

/// What a thing says of itself: +0x90 how much of it is to be seen (0 beyond
/// its range, 255 within), +0x95 bit 3 in view, +0x96 bits 0-3 its level: 0
/// detailed, 5 detailed without a stand-in, the others are stand-ins.
struct Look {
    detailed: bool,
    /// The picture lacks it. The title goes by the same to keep a stand-in.
    missing: bool,
}

impl Look {
    /// # Safety
    /// `thing` is one of the title's, and alive.
    unsafe fn at(thing: usize) -> Self {
        // SAFETY: the caller's.
        let [seen, flags, level] = unsafe { [0x90, 0x95, 0x96].map(|at| get::<u8>(thing + at)) };
        Self { detailed: matches!(level & 0xF, 0 | 5), missing: seen == u8::MAX && flags & 8 != 0 }
    }
}

/// The stand-in of a thing (+0x80), and which of those that lay at its place
/// it is. A pool of the title's says how long a thing is (+8), how many it
/// holds (+0xC), and for each place (+0x28, u32 each) whether it is taken
/// (the bits of +0x30) and how often it was given out (bits 17-26).
struct Parent {
    thing: usize,
    /// Where the pool's address is, the pool, where its things lie, where its
    /// word for this place is, the bits of it that count, and what they were.
    slot: usize,
    pool: usize,
    things: usize,
    word: usize,
    bits: u32,
    was: u32,
}

impl Parent {
    /// The stand-in that goes as a whole once `thing` and all the others it
    /// stands for have their shapes, or None where `thing` is a part of it
    /// (+0x92, -1 for none) or has none.
    ///
    /// # Safety
    /// `pools` are the title's, `thing` is in one of them and alive.
    unsafe fn of(pools: usize, thing: usize) -> Option<Self> {
        // SAFETY: the caller's. A stand-in lives as long as its things.
        unsafe {
            let parent = get::<usize>(thing + 0x80);
            if parent == 0 || get::<i16>(thing + 0x92) != -1 {
                return None;
            }
            let slot = pools + usize::from(get::<u8>(parent + 0x30)) * 8;
            let pool = get::<usize>(slot);
            if pool == 0 {
                return None;
            }
            let (things, long) = (get::<usize>(pool), get::<u32>(pool + 8) as usize);
            let place = parent.checked_sub(things)?.checked_div(long)?;
            if place >= get::<u32>(pool + 0xC) as usize {
                return None;
            }
            let word = get::<usize>(pool + 0x28) + place * 4;
            let bits = get::<u32>(pool + 0x30) | 0x3FF << 17;
            Some(Self { thing: parent, slot, pool, things, word, bits, was: get::<u32>(word) & bits })
        }
    }

    /// # Safety
    /// The title's pools are where they were, or their slot says otherwise.
    unsafe fn look(&self) -> Standin {
        // SAFETY: the caller's.
        unsafe {
            if get::<usize>(self.slot) != self.pool
                || get::<usize>(self.pool) != self.things
                || get::<u32>(self.word) & self.bits != self.was
            {
                return Standin::Gone;
            }
            // Bit 5: all its things are there, and those in view have their shapes.
            if get::<u8>(self.thing + 0x94) & 0x20 != 0 { Standin::Goes } else { Standin::Stays }
        }
    }
}

/// The states a request goes through.
const STATES: usize = 16;

/// What the title's manager of requests says before it lets more in: +0 what
/// goes on (1 and 2: a place is loaded, or the title waits for what it asked
/// for), +0x16528 how many are under way, as of this frame, and from +0x18
/// there how many files are in each state (24 bytes apart); its lists of
/// requests that wait, 0x2CA8 bytes each (+0x1670C how many, +0x16710 where),
/// with +0x14 how many are on one.
struct Requests {
    loading: bool,
    under_way: u32,
    waiting: u32,
    states: [u32; STATES],
}

const UNDER_WAY: usize = 0x1_6528;
const WAITING: usize = 0x1_670C;
const WAITING_LIST: usize = 0x2CA8;

impl Requests {
    /// # Safety
    /// `manager` is the title's, on the thread that lets the requests in.
    unsafe fn read(manager: usize) -> Self {
        // SAFETY: the caller's.
        unsafe {
            let (count, lists) = (get::<u32>(manager + WAITING) as usize, get::<usize>(manager + WAITING + 4));
            let count = if lists == 0 { 0 } else { count };
            Self {
                loading: matches!(get::<u32>(manager), 1 | 2),
                under_way: get(manager + UNDER_WAY),
                waiting: (0..count).map(|i| get::<u32>(lists + i * WAITING_LIST + 0x14)).sum(),
                states: std::array::from_fn(|state| get(manager + UNDER_WAY + 0x18 + state * 0x18)),
            }
        }
    }
}

/// The title looks for the files of the map around the player: with
/// `look_ahead` also around the place he reaches in a second.
extern "system" fn searching(task: usize) -> usize {
    if let Some(lists) = LISTS.get()
        && on(Live::LookAhead)
    {
        let velocity = VELOCITY.each_ref().map(|v| f32::from_bits(v.load(Relaxed)));
        // SAFETY: the title's own list of searches, which this thread works off next.
        unsafe { reach(lists, velocity) };
    }
    original(Step::Search, task)
}

/// # Safety
/// `lists` are the title's, and no other thread changes them now.
unsafe fn reach(lists: &ShapeLists, velocity: [f32; 3]) {
    // SAFETY: the caller's. A search has 0x60 bytes: two corners, +0x50 its
    // kind (0: a box), +0x5C whether what it finds is asked for.
    unsafe {
        let (searches, count) = (get::<usize>(lists.searches), get::<u16>(lists.searches + 8));
        let [x, y, z, _] = get::<[f32; 4]>(lists.place);
        if searches == 0 {
            return;
        }
        for search in (0..usize::from(count)).map(|i| searches + i * 0x60) {
            if get::<u32>(search + 0x50) == 0
                && get::<u8>(search + 0x5C) == 1
                && let Some(longer) = pace::reaching(get(search), [x, y, z], velocity)
            {
                put(search, longer);
                return;
            }
        }
    }
}

/// The things of the world are gone through: how far beyond their range they
/// are asked for is `look_ahead`'s for as long as that takes, then the title's
/// again, for others go by it too.
extern "system" fn scanning(argument: usize) -> usize {
    let Some(lists) = LISTS.get() else { return original(Step::Scan, argument) };
    let began = Instant::now();
    // SAFETY: the title's own numbers, which this thread reads next.
    let ([x, y, z, _], title) = unsafe { (get::<[f32; 4]>(lists.place), get::<f32>(lists.ahead)) };
    // SAFETY: as above.
    let focus = unsafe { get::<u32>(lists.focus) };
    let (going, jumps) = {
        let mut track = TRACK.lock().unwrap_or_else(PoisonError::into_inner);
        let (start, track) = track.get_or_insert_with(|| (began, pace::Track::default()));
        let going = track.step(began.saturating_duration_since(*start).as_secs_f64(), [x, y, z]);
        (going, std::mem::take(&mut track.jumps))
    };
    FRAME.store(going.frame.to_bits(), Relaxed);
    for (v, now) in VELOCITY.iter().zip(going.velocity) {
        v.store(now.to_bits(), Relaxed);
    }
    let [meant, ours] = pace::ahead(going.speed());
    let room = !CROWDED.iter().any(|crowded| crowded.load(Relaxed));
    let ours = (on(Live::LookAhead) && ours > title && room).then_some(ours);
    if let Some(ours) = ours {
        // SAFETY: as above.
        unsafe { put(lists.ahead, ours) };
    }
    counted(began, |state, _| {
        let sums = &mut state.sums;
        sums.scans += 1;
        sums.speed += f64::from(going.speed());
        (sums.around, sums.jumps) = ((focus, [x, y]), sums.jumps + jumps);
        for (sum, ahead) in sums.ahead.iter_mut().zip([title, meant, ours.unwrap_or(title)]) {
            *sum += f64::from(ahead);
        }
    });
    let result = original(Step::Scan, argument);
    if let Some(ours) = ours {
        // SAFETY: as above. (What the title wrote meanwhile stays.)
        unsafe {
            if get::<f32>(lists.ahead) == ours {
                put(lists.ahead, title);
            }
        }
    }
    result
}

/// The wishes of the frame are taken.
extern "system" fn taking(argument: usize) -> usize {
    let began = Instant::now();
    counted(began, |state, lists| {
        // SAFETY: the thread that takes the wishes, once they are complete.
        let wishes = unsafe { state.wished(lists, began) };
        CROWDED[1].store(wishes > WISHES_ENOUGH, Relaxed);
    });
    original(Step::Take, argument)
}

/// The things whose shapes came get them.
extern "system" fn making(argument: usize) -> usize {
    let began = Instant::now();
    counted(began, |state, lists| {
        // SAFETY: the thread that makes the shapes, once the list is complete.
        let (made, listed) = unsafe { state.made(lists, began) };
        MADE.store(made, Relaxed);
        CROWDED[0].store(listed > LISTED_ENOUGH, Relaxed);
    });
    original(Step::Make, argument)
}

/// What a hook that `began` counts, unless another is at it.
fn counted(began: Instant, count: impl FnOnce(&mut State, &ShapeLists)) {
    if let Some(lists) = LISTS.get()
        && let Ok(mut state) = STATE.try_lock()
        && let Some(state) = state.as_mut()
    {
        count(state, lists);
        state.sums.cost += began.elapsed();
    }
}

/// Requests are let in until as many are under way as may be: with
/// `stream_pace` that many more as a frame is longer than on the console.
extern "system" fn admitting(manager: usize) -> usize {
    let began = Instant::now();
    // SAFETY: the title's manager, on the thread that lets the requests in.
    let requests = unsafe { Requests::read(manager) };
    let limit = if requests.loading {
        pace::MOST
    } else if on(Live::StreamPace) {
        pace::under_way(f32::from_bits(FRAME.load(Relaxed)), MADE.load(Relaxed))
    } else {
        pace::OWN
    };
    let mut line = None;
    counted(began, |state, _| {
        state.admitted(&requests, limit);
        line = state.line(began, ways());
    });
    if let Some(line) = line {
        line.log();
    }
    if requests.loading || limit == pace::OWN {
        return original(Step::Admit, manager);
    }
    let told = pace::told(requests.under_way, limit);
    // SAFETY: as above. Only the function that runs next reads this number,
    // and the title writes it anew every frame. It may run more than once
    // before that, so the number is what it was again afterwards.
    unsafe {
        put(manager + UNDER_WAY, told);
        let result = original(Step::Admit, manager);
        if get::<u32>(manager + UNDER_WAY) == told {
            put(manager + UNDER_WAY, requests.under_way);
        }
        result
    }
}

/// Places the hooks. Call before the title runs.
pub(super) fn install(blake3_hex: &str, base: usize) {
    let Some(shapes) = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.shapes) else {
        tracing::warn!("shapes: unknown in this build: neither counted nor asked for earlier");
        return;
    };
    let _ = LISTS.set(shapes.lists.at(base));
    *STATE.lock().unwrap_or_else(PoisonError::into_inner) = Some(State::new(Instant::now(), ways()));
    let hooks: [(Step, _, extern "system" fn(usize) -> usize); 6] = [
        (Step::Search, shapes.search, searching),
        (Step::Scan, shapes.scan, scanning),
        (Step::Take, shapes.take, taking),
        (Step::Make, shapes.make, making),
        (Step::Admit, shapes.admit, admitting),
        (Step::Sleep, shapes.sleep, rest::sleeping),
    ];
    for (step, f, hook) in hooks {
        let original = &ORIGINALS[step as usize];
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, and no title code runs yet. The hooks pass on the one
        // argument the functions take at most, and what they return.
        match unsafe { larp_loader::detour(base + f.rva, f.entry, f.rip_relative, hook as *const () as usize, original) } {
            Ok(()) => tracing::debug!("shapes: hook at title+{:#x}", f.rva),
            Err(e) => tracing::warn!("shapes: no hook at title+{:#x}: {e}", f.rva),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Memory laid out as the title's.
    struct Memory(Vec<u64>);

    impl Memory {
        fn new(bytes: usize) -> Self {
            Self(vec![0; bytes / 8])
        }

        fn at(&mut self, offset: usize) -> usize {
            assert!(offset < self.0.len() * 8);
            self.0.as_mut_ptr() as usize + offset
        }

        fn put<T>(&mut self, offset: usize, value: T) {
            // SAFETY: in the vector, aligned as the title's.
            unsafe { put(self.at(offset), value) }
        }
    }

    /// A pool of 64 things, in the first of the title's slots for pools: the
    /// one at 0 the stand-in of all others, each of them in its range and in
    /// view, and the lists, all empty.
    const LONG: usize = 0x160;
    const POOL: usize = 64 * LONG;
    const WORDS: usize = POOL + 0x40;
    const LISTS_AT: usize = WORDS + 64 * 4;

    fn world() -> (Memory, ShapeLists) {
        let mut m = Memory::new(LISTS_AT + 0x1000);
        let (things, words, pool) = (m.at(0), m.at(WORDS), m.at(POOL));
        m.put(POOL, things);
        m.put(POOL + 8, [LONG as u32, 64]);
        m.put(POOL + 0x28, words);
        m.put(POOL + 0x30, 1u32 << 31);
        for i in 0..64 {
            m.put(WORDS + i * 4, 1u32 << 31 | 7 << 17 | 3);
        }
        m.put(0x96, 1u16);
        for thing in (1..64).map(|i| i * LONG) {
            m.put(thing + 0x80, things);
            m.put(thing + 0x90, 255u8);
            m.put(thing + 0x92, -1i16);
            m.put(thing + 0x95, 8u8);
        }
        m.put(LISTS_AT, pool);
        let wishes = m.at(LISTS_AT + 0x100);
        m.put(LISTS_AT + 0x10, wishes);
        let at = m.at(LISTS_AT);
        let lists = ShapeLists {
            place: at + 0x20,
            focus: at + 0x58,
            searches: at + 0x30,
            ahead: at + 0x40,
            listed: at,
            listed_end: at + 0x48,
            wish_count: at + 0x50,
            wishes: at + 0x10,
            make_count: at + 0x54,
            makes: at + 0x700,
            pools: at,
            loader: at + 0x60,
        };
        (m, lists)
    }

    /// Two of the things that are watched.
    fn watched(m: &mut Memory) -> [usize; 2] {
        let first = m.at(0);
        let mut found = (1..64).map(|i| i * LONG).filter(|&thing| waits::watched(first + thing));
        [found.next().unwrap(), found.next().unwrap()]
    }

    #[test]
    fn a_house_is_wished_for_gets_its_shape_and_is_shown_once_its_stand_in_goes() {
        let (mut m, lists) = world();
        let [house, other] = watched(&mut m);
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut state = State::new(start, [false; 2]);
        // Wished for beyond its range at first.
        let [house_at, other_at] = [house, other].map(|thing| m.at(thing));
        m.put(house + 0x90, 0u8);
        m.put(LISTS_AT + 0x100, house_at);
        m.put(LISTS_AT + 0x100 + WISH, 0usize);
        m.put(LISTS_AT + 0x100 + 2 * WISH, other_at);
        m.put(LISTS_AT + 0x50, 3u32);
        // SAFETY: the memory just laid out, here and below.
        assert_eq!(unsafe { state.wished(&lists, at(0)) }, 3);
        m.put(house + 0x90, 255u8);
        unsafe { state.wished(&lists, at(60)) };
        assert_eq!((state.sums.frames, state.sums.wishes, state.sums.missing, state.waits.asked), (2, 6, 3, 2));
        // The house gets its shape. The other one lacks it still.
        m.put(LISTS_AT + 0x700, house_at);
        m.put(LISTS_AT + 0x54, 1u32);
        m.put(LISTS_AT + 0x48, lists.listed + 5 * LISTED);
        assert_eq!(unsafe { state.made(&lists, at(200)) }, (1, 5));
        assert_eq!((&state.waits.shape[..], &state.waits.late[..]), (&[200][..], &[140][..]));
        m.put(LISTS_AT + 0x50, 0u32);
        unsafe { state.wished(&lists, at(220)) };
        assert_eq!((state.waits.behind(), state.waits.shown.len()), (1, 0));
        m.put(0x94, 0x20u8);
        unsafe { state.wished(&lists, at(280)) };
        assert_eq!((state.waits.behind(), &state.waits.shown[..]), (0, &[280][..]));
    }

    #[test]
    fn a_part_of_a_stand_in_waits_for_none_and_a_stand_in_can_go_for_good() {
        let (mut m, lists) = world();
        let [house, _] = watched(&mut m);
        let house_at = m.at(house);
        // SAFETY: the memory just laid out, here and below.
        let parent = unsafe { Parent::of(lists.pools, house_at) }.unwrap();
        assert_eq!(parent.thing, m.at(0));
        assert_eq!(unsafe { parent.look() }, Standin::Stays);
        // The bits of its place that say something else do not count.
        m.put(WORDS, 1u32 << 31 | 7 << 17 | 9);
        assert_eq!(unsafe { parent.look() }, Standin::Stays);
        // Another thing lies there now, or none.
        for word in [1u32 << 31 | 8 << 17 | 3, 7 << 17 | 3] {
            m.put(WORDS, word);
            assert_eq!(unsafe { parent.look() }, Standin::Gone);
        }
        m.put(house + 0x92, 2i16);
        assert!(unsafe { Parent::of(lists.pools, house_at) }.is_none());
        m.put(house + 0x92, -1i16);
        m.put(house + 0x80, 0usize);
        assert!(unsafe { Parent::of(lists.pools, house_at) }.is_none());
    }

    #[test]
    fn stand_ins_are_no_detailed_things_and_what_is_out_of_view_is_not_missing() {
        let (mut m, _) = world();
        let mut look = |level: u16, seen: u8, flags: u8| {
            m.put(LONG + 0x96, level);
            m.put(LONG + 0x90, seen);
            m.put(LONG + 0x95, flags);
            // SAFETY: the memory just laid out.
            let look = unsafe { Look::at(m.at(LONG)) };
            (look.detailed, look.missing)
        };
        assert_eq!(look(0x40, 255, 8), (true, true));
        assert_eq!(look(0x45, 255, 0x4A), (true, true));
        assert_eq!(look(0x41, 255, 8), (false, true));
        assert_eq!(look(0, 254, 8), (true, false));
        assert_eq!(look(0, 255, 0x42), (true, false));
    }

    #[test]
    fn the_search_for_files_is_made_longer_in_its_place() {
        let (mut m, lists) = world();
        let searches = m.at(LISTS_AT + 0x800);
        m.put(LISTS_AT + 0x20, [10.0f32, 20.0, 30.0, 0.0]);
        m.put(LISTS_AT + 0x30, searches);
        m.put(LISTS_AT + 0x38, 2u16);
        // One of another kind, then the one around the player.
        let around = [[9.9f32, 19.9, 29.9, 0.0], [10.1, 20.1, 30.1, 0.0]];
        for (search, kind) in [(0x800, 1u32), (0x860, 0)] {
            m.put(LISTS_AT + search, around);
            m.put(LISTS_AT + search + 0x50, kind);
            m.put(LISTS_AT + search + 0x5C, 1u8);
        }
        // SAFETY: the memory just laid out, here and below.
        unsafe { reach(&lists, [40.0, 0.0, 0.0]) };
        let read = |i: usize| unsafe { get::<pace::Bounds>(searches + i * 0x60) };
        assert_eq!((read(0), read(1)), (around, [around[0], [50.1, 20.1, 30.1, 0.0]]));
        // Once is enough, also where the title asks again.
        unsafe { reach(&lists, [40.0, 0.0, 0.0]) };
        assert_eq!(read(1)[1][0], 50.1);
    }

    #[test]
    fn requests_that_find_no_room_are_counted() {
        let mut m = Memory::new(0x1_7000);
        let mut waiting = Memory::new(3 * WAITING_LIST);
        for (i, count) in [100u32, 0, 60].into_iter().enumerate() {
            waiting.put(i * WAITING_LIST + 0x14, count);
        }
        m.put(UNDER_WAY, 400u64);
        m.put(UNDER_WAY + 0x18 + 5 * 0x18, 90u64);
        m.put(WAITING, 3u32);
        let lists = waiting.at(0);
        m.put(WAITING + 4, lists);
        // SAFETY: the memory just laid out, here and below.
        let requests = unsafe { Requests::read(m.at(0)) };
        assert_eq!((requests.loading, requests.under_way, requests.waiting, requests.states[5]), (false, 400, 160, 90));
        let start = Instant::now();
        let mut state = State::new(start, [false; 2]);
        state.admitted(&requests, 512);
        state.admitted(&requests, 768);
        assert_eq!((state.sums.rounds, state.sums.full, state.sums.left), (2, 1, 48));
        m.put(0, 1u32);
        assert!(unsafe { Requests::read(m.at(0)) }.loading);
    }

    #[test]
    fn a_line_ends_after_five_seconds_or_where_a_switch_is_flipped() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut state = State::new(start, [false; 2]);
        state.sums.frames = 1;
        assert!(state.line(at(4999), [false; 2]).is_none());
        assert_eq!(state.line(at(5000), [false; 2]).unwrap().ways, [false; 2]);
        state.sums.frames = 1;
        assert_eq!(state.line(at(5001), [true, false]).unwrap().ways, [false; 2]);
        assert!(state.line(at(5100), [true, false]).is_none());
        state.sums.frames = 1;
        let line = state.line(at(11_000), [true, false]).unwrap();
        assert_eq!((line.ways, line.lasted), ([true, false], Duration::from_millis(5999)));
        line.log();
        // Nothing to say where the title went through no world.
        assert!(state.line(at(20_000), [true, false]).is_none());
    }
}

//! The layer's own hold of the game tick, in place of the driver's sleep.
//!
//! Ported/adapted from recompdev/tequila 2dc2158 (GPL-3.0-or-later).
//!
//! The driver's sleep ([`crate::reflex`]) lets a tick begin so late that its
//! frame reaches the card just as the card is done with the frame before.
//! Without any sleep (or on Pascal + MVFG where `NvAPI_D3D_Sleep` sleeps ~0 ms),
//! every frame queues behind 2-4 frames in front of the card, inflating input
//! latency (`behind_med = 3..4`).
//!
//! This hold sits between the two: it observes every graphics submission's
//! send time and landing time (`host.rs`), computes how early each frame's most
//! urgent submission was (its slack) and how long before the card is free the
//! tick must begin (its need), and holds the next tick until `max(need) + margin`
//! before the card finishes the frame ahead of it — keeping GPU utilization near
//! 100% while cutting GPU queue depth to `behind_med <= 1.5..2.0`.
//!
//! Controlled by `LARP_TICK_HOLD` (default on; `0` / `off` / `false` / `no` disables).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

/// The frames whose needs count.
const WINDOW: usize = 24;
/// At most this many of them are a long frame's own and that of the one it
/// held up, and do not count: those larger than all the others by over
/// [`STRAY`], in microseconds.
const STRAYS: usize = 2;
const STRAY: i64 = 4_000;
/// Frames between two finished ones that the period is a middle of.
const PERIODS: usize = 9;
/// Submissions kept until their frame's present is known to have finished.
const FLIGHTS: usize = 1024;
/// How many frames ahead of the last finished one a tick may still be
/// planned from it: beyond that the title stood still, or loads.
const AHEAD: u64 = 5;
/// A present that takes this long stood behind the line, in microseconds.
const STOOD: i64 = 1_500;
/// A frame the render thread takes this soon after it was ready was waited for,
/// in microseconds.
const MISSED: i64 = 300;
/// How much later than the one before a tick begins while presents stand, at
/// least. [`EASE_PART`]: this part of the card's work on a frame, if that is
/// more.
const EASE: i64 = 700;
const EASE_PART: i64 = 16;
/// Held ticks behind standing presents, less twice those behind none, after
/// which the hold gives up: a line of two frames is out after 40 or so.
const STUCK: u32 = 300;
/// How long it gives up for the first time, in milliseconds. Twice as long
/// each time after.
const REST_MS: u64 = 30_000;

/// How much sooner and how much later than a frame's time after the one before
/// it a tick may begin, in microseconds.
const STEP: [i64; 2] = [2_000, 1_000];
/// The part of what a tick is off by that is made up for at once, and at least
/// this one where that is far more than [`STEP`].
const PULL: i64 = 4;
const FAR: i64 = 6;
/// A tick that is ready this much after its time sets a new beat, in
/// microseconds; before that the next ones keep to the old one.
const OFF_BEAT: i64 = 6_000;

/// The share of a synced screen's refreshes the pictures may take, in
/// hundredths, for the ticks to become the hold's, and to stay so.
const ROOM: [i64; 2] = [80, 90];
/// The frames in a row that have to say otherwise before the ticks change
/// hands: to the hold, and back.
const ROOM_FRAMES: [u32; 2] = [60, 8];

/// The ticks looked at before they change hands between the driver and the
/// hold, and how many of them the hold has to hold for how long, in
/// microseconds: to take them, and to keep them.
const LOOKS: u32 = 120;
const TAKES: (u32, i64) = (90, 2_000);
const KEEPS: (u32, i64) = (30, 1_000);
/// How many looks the driver keeps the ticks for after the hold took them and
/// had nothing to hold: twice as many each time, up to the second.
const PAUSES: [u32; 2] = [4, 256];
const SETTLED: u32 = 8;
/// The looks the driver has the ticks for at most when they are lent to it, and
/// how long the card may stand without work before a frame's lists, in
/// microseconds, for that ([`Lend`]).
const LENT: u32 = 3;
const LENT_DRY: i64 = 1_500;

/// What a frame is early by beyond the largest recent need.
const MARGIN_US: i64 = 2_000;
/// The same for the render thread ([`Hold::turn`]).
const READY_US: i64 = 2_000;

fn env_opt_in(var: &str) -> bool {
    std::env::var(var).ok().is_some_and(|v| {
        let v = v.trim();
        v == "1" || v.eq_ignore_ascii_case("on") || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("yes")
    })
}

fn env_default_on_quiet(var: &str) -> bool {
    crate::perf_flags::default_on_flag(std::env::var(var).ok().as_deref())
}

/// Master toggle `LARP_TICK_HOLD` (default on; `0` / `off` / `false` / `no` disables).
pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::perf_flags::env_default_on("LARP_TICK_HOLD", "adaptive GPU-paced game tick hold"))
}

/// A frame on its way. Every time is in microseconds from one origin.
#[derive(Clone, Copy, Default, Debug)]
struct Way {
    held_us: i64,
    frame: u64,
    /// When its tick began, and had it ready for the render thread (0: did not say).
    began: i64,
    built: i64,
    /// When the render thread took it.
    taken: i64,
    /// The number of its present's submission, 0 until it is sent.
    present: u64,
    /// When the card was done with that, 0 until then.
    done: i64,
    /// The need its tick was planned by.
    counted: Option<i64>,
}

/// A submission the card is done with.
#[derive(Clone, Copy)]
struct Flown {
    number: u64,
    /// When the card was done with it.
    done: i64,
    /// By how much it was sent before the card was done with the one ahead.
    slack: i64,
}

#[derive(Default)]
struct Hold {
    starvation: u8,
    resume_after: u64,
    ways: VecDeque<Way>,
    flown: VecDeque<Flown>,
    /// How long before the card is free each of the last frames had to
    /// begin; `None` where a present held it up.
    needs: VecDeque<Option<i64>>,
    /// The last frame the render thread took, and when.
    took: Option<(u64, i64)>,
    /// How long after the render thread took the frame before it each of the
    /// last ticks could have begun without its frame being missed, and whether
    /// the last frame was: the render thread stood waiting for it.
    rooms: VecDeque<i64>,
    missed: bool,
    /// How long the last presents took, by their frames.
    presents: VecDeque<(u64, i64)>,
    /// From one frame's end on the card to the next, and the last end.
    periods: VecDeque<i64>,
    last: Option<Way>,
    /// What the card worked on each of the same frames: from end to end less
    /// what it stood without work.
    works: VecDeque<i64>,
    /// How long before the card was to be free the last tick began.
    lead: Option<i64>,
    /// The need the tick about to begin was planned by.
    counted: Option<i64>,
    /// When the card was done with the last submission told, 0 at first.
    free: i64,
    /// [`STUCK`]'s count.
    stuck: u32,
    /// [`Hold::roomy`]'s last answer, and the frames in a row that said
    /// otherwise.
    room: bool,
    turned: u32,
    /// [`Hold::useful`]'s last answer, the ticks looked at since, and those of
    /// them that were held long enough.
    useful: bool,
    looks: u32,
    long: u32,
    /// The looks left of the pause, how long the next one is, and the looks the
    /// hold has kept the ticks for ([`PAUSES`]); the frames generated to each of
    /// the title's, whose change ends the pause.
    pause: u32,
    pauses: u32,
    kept: u32,
    each: u32,
    margin: i64,
    /// `LARP_TICK_HOLD_TURN`: how long before the render thread takes it a
    /// frame is to be ready, in microseconds; `None`: [`Hold::turn`] is not
    /// asked.
    ready: Option<i64>,
    /// `LARP_TICK_HOLD_KEEP`: a tick nothing is known for begins as early as
    /// the one before it, not at once ([`Hold::plan`]).
    keep: bool,
    /// `LARP_TICK_HOLD_BY_FRAME`: [`Hold::ease`] and [`Hold::most`] go by how
    /// long the frames take.
    by_frame: bool,
    /// `LARP_TICK_HOLD_STEADY` ([`STEP`]; `0`: a tick begins where it should
    /// whatever the one before it did; or two numbers).
    steady: Option<[i64; 2]>,
    /// When the tick about to begin was to begin, and the last frame's.
    aim: Option<i64>,
    beat: Option<(u64, i64)>,
    counts: Counts,
    /// Since the log's last line, for every frame that followed the one before
    /// it: `(motion_stray_us, card_delta_us)`.
    strays: Vec<(i64, i64)>,
    lend: Lend,
}

/// Since the log's last line.
#[derive(Clone, Copy, Default)]
struct Counts {
    ticks: u32,
    held: u32,
    held_us: i64,
    longest_us: i64,
    frames: u32,
    pressed: u32,
    dry: u32,
    dry_us: i64,
    slack_us: i64,
    late_us: i64,
}

#[derive(Clone, Copy)]
struct Lend {
    ticks: u32,
    long: u32,
    frames: u32,
    dry: i64,
    left: u32,
    rest: u32,
    rests: u32,
    good: u32,
}

impl Default for Lend {
    fn default() -> Self {
        Self { ticks: 0, long: 0, frames: 0, dry: 0, left: 0, rest: 0, rests: PAUSES[0], good: 0 }
    }
}

impl Lend {
    fn done(&mut self, dry: i64) {
        self.frames += 1;
        self.dry += dry;
    }

    /// Whether the driver has the next tick. `held`: how long the last one was
    /// held, or would have been, in microseconds.
    fn tick(&mut self, held: i64) -> bool {
        let (most, least) = if self.left == 0 { KEEPS } else { TAKES };
        self.ticks += 1;
        self.long += u32::from(held >= least);
        if self.ticks < LOOKS {
            return self.left != 0;
        }
        let long = self.long >= most;
        let busy = self.frames >= LOOKS / 2 && self.dry < LENT_DRY * i64::from(self.frames);
        (self.ticks, self.long, self.frames, self.dry) = (0, 0, 0, 0);
        if self.left != 0 {
            self.left = if long { 0 } else { self.left - 1 };
            if self.left == 0 {
                (self.rest, self.rests, self.good) = (self.rests, (self.rests * 2).min(PAUSES[1]), 0);
            }
            return self.left != 0;
        }
        self.good = if long { self.good + 1 } else { 0 };
        if self.good >= SETTLED {
            self.rests = PAUSES[0];
        }
        if self.rest != 0 {
            self.rest -= 1;
        } else if !long && busy {
            self.left = LENT;
        }
        self.left != 0
    }
}

fn keep<T>(q: &mut VecDeque<T>, value: T, most: usize) {
    q.push_back(value);
    while q.len() > most {
        q.pop_front();
    }
}

fn middle(of: &VecDeque<i64>) -> Option<i64> {
    if of.len() < PERIODS {
        return None;
    }
    let mut p: Vec<i64> = of.iter().copied().collect();
    p.sort_unstable();
    Some(p[p.len() / 2])
}

impl Hold {
    const MOST: i64 = 40_000;
    const EVER: i64 = 100_000;

    fn new(margin: i64) -> Self {
        Self {
            margin,
            ready: Some(READY_US),
            keep: true,
            by_frame: true,
            steady: Some(STEP),
            pauses: PAUSES[0],
            ..Self::default()
        }
    }

    fn forget(&mut self) {
        let Self { margin, ready, keep, by_frame, steady, counts, free, room, turned, .. } = *self;
        let Self { useful, looks, long, pause, pauses, kept, each, lend, .. } = *self;
        let strays = std::mem::take(&mut self.strays);
        *self = Self {
            margin,
            ready,
            keep,
            by_frame,
            steady,
            counts,
            free,
            room,
            turned,
            useful,
            looks,
            long,
            pause,
            pauses,
            lend,
            kept,
            each,
            strays,
            ..Self::default()
        };
    }

    fn most(&self) -> i64 {
        let period = if self.by_frame { self.period() } else { None };
        period.unwrap_or(0).clamp(Self::MOST, Self::EVER)
    }

    fn ease(&self) -> i64 {
        let work = if self.by_frame { self.work() } else { None };
        EASE.max(work.unwrap_or(0) / EASE_PART)
    }

    fn period(&self) -> Option<i64> {
        middle(&self.periods)
    }

    fn work(&self) -> Option<i64> {
        middle(&self.works).zip(self.works.back()).map(|(usual, &last)| usual.min(last))
    }

    fn pace(&self) -> Option<i64> {
        if self.periods.len() < PERIODS {
            return None;
        }
        let mut p: Vec<i64> = self.periods.iter().copied().collect();
        p.sort_unstable();
        let p = &p[2..PERIODS - 2];
        Some(p.iter().sum::<i64>() / p.len() as i64)
    }

    fn evenly(&self, frame: u64, at: i64) -> i64 {
        let (Some([sooner, later]), Some((before, was)), Some(pace)) = (self.steady, self.beat, self.pace()) else {
            return at;
        };
        if frame != before + 1 {
            return at;
        }
        let off = at - (was + pace);
        let quick = self.periods.back().map_or(0, |&last| (pace - last).max(0));
        let most = -sooner - quick;
        was + pace
            + if self.pressed() {
                off.clamp(most, later.max(self.ease()))
            } else if off < -PULL * sooner {
                off.max(most)
            } else {
                (off / PULL).min(later.max(off / FAR))
            }
    }

    fn card_free(&self, frame: u64) -> Option<i64> {
        let (last, work) = (self.last?, self.work()?);
        let ahead = frame.checked_sub(last.frame + 1).filter(|a| *a < AHEAD)?;
        Some(last.done + ahead as i64 * work)
    }

    fn pressed(&self) -> bool {
        self.presents.iter().rev().take(2).any(|p| p.1 >= STOOD)
    }

    fn need(&self) -> Option<i64> {
        let mut needs: Vec<i64> = self.needs.iter().flatten().copied().collect();
        needs.sort_unstable();
        let usual = *needs.get(needs.len().saturating_sub(1 + STRAYS))?;
        needs.into_iter().rev().find(|&n| n <= usual + STRAY)
    }

    // A stalled Present is not the only failure mode. A hold can itself
    // starve the graphics queue, lengthening the period used by evenly().
    fn observe_starvation(&mut self, frame: u64, held: i64, dry: i64, took: i64) {
        if held >= 16_000 && dry >= 12_000 && dry * 3 >= took {
            self.starvation = self.starvation.saturating_add(1);
        } else {
            self.starvation = 0;
        }
        if self.starvation >= 4 {
            self.starvation = 0;
            self.resume_after = frame.saturating_add(2 * WINDOW as u64);
            self.beat = None;
            self.aim = None;
            self.rooms.clear();
            self.periods.clear();
            self.needs.clear();
            tracing::warn!(frame, held, dry, "tick hold: graphics queue starved, rebuilding timing history");
        }
    }

    fn plan(&mut self, frame: u64, now: i64) -> Option<i64> {
        if frame < self.resume_after {
            self.aim = None;
            self.counted = None;
            return None;
        }
        self.aim = self.target(frame).map(|at| self.evenly(frame, at));
        self.aim.filter(|&at| at > now).map(|at| at.min(now + self.most()))
    }

    fn target(&mut self, frame: u64) -> Option<i64> {
        self.latest(frame).max(self.turn(frame))
    }

    fn turn(&self, frame: u64) -> Option<i64> {
        let (ready, (last, took)) = (self.ready?, self.took?);
        if last + 1 != frame || self.missed || self.rooms.len() < WINDOW {
            return None;
        }
        let mut rooms: Vec<i64> = self.rooms.iter().copied().collect();
        rooms.sort_unstable();
        let usual = rooms[STRAYS];
        let least = rooms.into_iter().find(|&r| r + STRAY >= usual)?;
        Some(took + least - ready)
    }

    fn latest(&mut self, frame: u64) -> Option<i64> {
        self.counted = None;
        let free = self.card_free(frame)?;
        self.counted = self.need();
        let need = self.counted.map(|n| n + self.margin);
        let lead = if self.pressed() {
            (self.lead? - self.ease()).max(need.unwrap_or(0))
        } else if self.needs.len() < WINDOW {
            return None;
        } else if self.keep {
            need.or(self.lead.filter(|&lead| lead > 0))?
        } else {
            need?
        };
        Some(free - lead)
    }

    fn roomy(&mut self, refresh: i64, pictures: i64) -> bool {
        let Some(period) = self.period() else { return self.room };
        let at = usize::from(self.room);
        let room = refresh * pictures * 100 < period * ROOM[at];
        self.turned = if room == self.room { 0 } else { self.turned + 1 };
        if self.turned >= ROOM_FRAMES[at] {
            (self.room, self.turned) = (room, 0);
        }
        self.room
    }

    fn useful(&mut self, held: i64) -> bool {
        let (most, least) = if self.useful { KEEPS } else { TAKES };
        self.looks += 1;
        self.long += u32::from(held >= least);
        if self.looks >= LOOKS {
            let long = std::mem::take(&mut self.long) >= most;
            self.looks = 0;
            if !self.useful {
                (self.useful, self.kept) = (long && self.pause == 0, 0);
                self.pause = self.pause.saturating_sub(1);
            } else if long {
                self.kept += 1;
                if self.kept >= SETTLED {
                    self.pauses = PAUSES[0];
                }
            } else {
                (self.useful, self.pause) = (false, self.pauses);
                self.pauses = (self.pauses * 2).min(PAUSES[1]);
            }
        }
        self.useful
    }

    fn generated(&mut self, each: u32) {
        if std::mem::replace(&mut self.each, each) != each {
            (self.pause, self.pauses, self.lend) = (0, PAUSES[0], Lend::default());
        }
    }

    fn would(&mut self, frame: u64, at: i64) -> i64 {
        let until = self.target(frame);
        self.counted = None;
        until.map_or(0, |until| (until - at).clamp(0, self.most()))
    }

    fn stuck(&mut self) -> bool {
        self.stuck = if self.pressed() { self.stuck + 1 } else { self.stuck.saturating_sub(2) };
        let stuck = self.stuck >= STUCK;
        if stuck {
            self.stuck = 0;
        }
        stuck
    }

    fn began(&mut self, frame: u64, now: i64, held: i64) {
        self.counts.ticks += 1;
        if held > 0 {
            self.counts.held += 1;
            self.counts.held_us += held;
            self.counts.longest_us = self.counts.longest_us.max(held);
        }
        self.lead = self.card_free(frame).map(|free| free - now);
        let beat = self.aim.take().filter(|aim| (0..OFF_BEAT).contains(&(now - aim)));
        self.beat = Some((frame, beat.unwrap_or(now)));
        let counted = self.counted.take();
        keep(&mut self.ways, Way { frame, began: now, held_us: held, counted, ..Way::default() }, 16);
    }

    fn built(&mut self, frame: u64, now: i64) {
        if let Some(way) = self.ways.iter_mut().rev().find(|w| w.frame == frame) {
            way.built = now;
        }
    }

    fn taken(&mut self, frame: u64, now: i64) {
        let before = self.took.replace((frame, now));
        let Some(way) = self.ways.iter_mut().rev().find(|w| w.frame == frame && w.built != 0) else { return };
        way.taken = now;
        let stood = now - way.built;
        self.missed = stood < MISSED;
        if let Some((last, at)) = before
            && last + 1 == frame
            && now - at < 250_000
        {
            let less = if self.missed { self.ready.unwrap_or(0) } else { 0 };
            keep(&mut self.rooms, way.began - at + stood.max(0) - less, WINDOW);
        }
    }

    fn presented(&mut self, frame: u64, number: u64) {
        if let Some(way) = self.ways.iter_mut().find(|w| w.frame == frame) {
            way.present = number;
        }
        self.finish();
    }

    fn returned(&mut self, frame: u64, took: i64) {
        keep(&mut self.presents, (frame, took), 8);
    }

    fn landed(&mut self, number: u64, sent: i64, now: i64) {
        let ahead = if self.free == 0 { sent } else { self.free };
        self.free = now;
        keep(&mut self.flown, Flown { number, done: now, slack: ahead - sent }, FLIGHTS);
        self.finish();
    }

    fn finish(&mut self) {
        while let Some(at) = self.ways.iter().position(|w| w.present != 0) {
            let mut way = self.ways[at];
            let Some(end) = self.flown.iter().position(|f| f.number >= way.present) else { return };
            self.ways.drain(..=at);
            way.done = self.flown[end].done;
            let least = self.flown.iter().take(end + 1).map(|f| f.slack).min();
            let dry: i64 = self.flown.iter().take(end + 1).map(|f| (-f.slack).max(0)).sum();
            let ahead = self.last;
            self.flown.drain(..=end);
            self.last = Some(way);
            let (Some(least), Some(ahead)) = (least, ahead) else { continue };
            if way.frame <= ahead.frame || way.frame - ahead.frame > AHEAD || way.done - ahead.done > 250_000 {
                self.forget();
                self.last = Some(way);
                continue;
            }
            let (took, frames) = (way.done - ahead.done, (way.frame - ahead.frame) as i64);
            if frames == 1 && self.strays.len() < 1 << 12 {
                self.strays.push((took - (way.began - ahead.began), took - self.periods.back().copied().unwrap_or(took)));
            }
            self.observe_starvation(way.frame, way.held_us, dry, took);
            note(&way, least, dry);
            self.lend.done(dry);
            keep(&mut self.periods, took / frames, PERIODS);
            keep(&mut self.works, (took - dry).max(0) / frames, PERIODS);
            let pressed = self.presents.iter().any(|&(f, took)| f < way.frame && f + 2 >= way.frame && took >= STOOD);
            let mut need = (ahead.done - way.began) - least;
            if let Some(counted) = way.counted
                && least >= self.margin
            {
                need = need.min(counted);
            }
            keep(&mut self.needs, (!pressed).then_some(need), WINDOW);
            let c = &mut self.counts;
            c.frames += 1;
            c.pressed += u32::from(pressed);
            c.slack_us += least;
            c.late_us += way.done - way.began;
            if least < 0 {
                c.dry += 1;
                c.dry_us += dry;
            }
        }
    }
}

fn note(way: &Way, least: i64, dry: i64) {
    static OUT: OnceLock<Option<Mutex<std::io::BufWriter<std::fs::File>>>> = OnceLock::new();
    let out = OUT.get_or_init(|| {
        let path = std::env::var_os("LARP_TICK_HOLD_TIMES").filter(|p| !p.is_empty())?;
        let file = std::fs::OpenOptions::new().create(true).append(true).open(&path);
        let file = file.inspect_err(|e| tracing::warn!(error = %e, "LARP_TICK_HOLD_TIMES: the file could not be opened")).ok()?;
        Some(Mutex::new(std::io::BufWriter::new(file)))
    });
    if let Some(out) = out {
        use std::io::Write;
        let mut out = out.lock().unwrap_or_else(PoisonError::into_inner);
        let counted = way.counted.unwrap_or(0);
        let _ = writeln!(
            out,
            "{} {} {} {least} {dry} {counted} {} {}",
            way.frame, way.began, way.done, way.built, way.taken
        );
        if way.frame.is_multiple_of(64) {
            let _ = out.flush();
        }
    }
}

fn origin() -> Instant {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    *ORIGIN.get_or_init(Instant::now)
}

fn us(at: Instant) -> i64 {
    at.saturating_duration_since(origin()).as_micros() as i64 + 1
}

fn hold() -> std::sync::MutexGuard<'static, Hold> {
    static HOLD: OnceLock<Mutex<Hold>> = OnceLock::new();
    HOLD.get_or_init(|| {
        origin();
        let margin = std::env::var("LARP_TICK_HOLD_MARGIN_US").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(MARGIN_US);
        let mut hold = Hold::new(margin.clamp(0, 20_000));
        hold.keep = env_default_on_quiet("LARP_TICK_HOLD_KEEP");
        hold.by_frame = env_default_on_quiet("LARP_TICK_HOLD_BY_FRAME");
        hold.steady = std::env::var("LARP_TICK_HOLD_STEADY").map_or(Some(STEP), |v| steps(&v));
        hold.ready = match std::env::var("LARP_TICK_HOLD_TURN").ok().and_then(|v| v.trim().parse().ok()) {
            Some(0) => None,
            Some(us @ 2..=20_000) => Some(us),
            _ => Some(READY_US),
        };
        Mutex::new(hold)
    })
    .lock()
    .unwrap_or_else(PoisonError::into_inner)
}

fn steps(value: &str) -> Option<[i64; 2]> {
    let mut parts = value.split(',').map(|v| v.trim().parse::<i64>().ok().filter(|v| (0..=50_000).contains(v)));
    match (parts.next().flatten(), parts.next().flatten()) {
        (Some(sooner), Some(later)) => Some([sooner, later]),
        (Some(0), None) => None,
        _ => Some(STEP),
    }
}

static REST_UNTIL: AtomicU64 = AtomicU64::new(0);
static RESTS: AtomicU32 = AtomicU32::new(0);

fn rest_ms(n: u32) -> u64 {
    REST_MS << n.min(8)
}

/// A rest that began before the world, on a loading screen or in the front end.
static LOADING_REST: AtomicBool = AtomicBool::new(false);

/// Whether the ticks are the world's: it has been drawn for two seconds without a break.
/// (Tequila 42feefa, after COROQ 1.5.1 bc35c60 and 68c7dc7, GPL-3.0-or-later.
/// `LARP_TICK_HOLD_LOADING=0`: as before.)
fn in_world() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    !*ON.get_or_init(|| env_default_on_quiet("LARP_TICK_HOLD_LOADING"))
        || crate::draw::world_drawn_for().is_some_and(|t| t >= Duration::from_secs(2))
}

/// How long a rest lasts and whether it makes the next one longer: one taken outside the world does not.
fn rest_for(in_world: bool, rests: u32) -> (u64, bool) {
    (rest_ms(rests), in_world)
}

pub(crate) fn given_up() -> bool {
    let until = REST_UNTIL.load(Relaxed);
    if until == 0 || crate::host::now_ms() >= until {
        return false;
    }
    if LOADING_REST.load(Relaxed) && in_world() {
        LOADING_REST.store(false, Relaxed);
        REST_UNTIL.store(0, Relaxed);
        tracing::info!("tick hold: what presents did on the loading screen says nothing of the world; the ticks are held again");
        return false;
    }
    true
}

#[cold]
fn give_up() {
    let world = in_world();
    let (rest, longer) = rest_for(world, RESTS.load(Relaxed));
    if longer {
        RESTS.fetch_add(1, Relaxed);
    }
    LOADING_REST.store(!world, Relaxed);
    REST_UNTIL.store(crate::host::now_ms() + rest, Relaxed);
    tracing::info!(
        "tick hold: presents stand however late the ticks begin; the driver paces them for {} s{}",
        rest / 1_000,
        if world { "" } else { " (or until the world comes)" }
    );
}

static REFRESH_US: AtomicU32 = AtomicU32::new(0);
static ROOMY: AtomicBool = AtomicBool::new(false);
static USEFUL: AtomicBool = AtomicBool::new(false);
static LENDS: AtomicBool = AtomicBool::new(false);

pub(crate) fn useful() -> bool {
    const NAME: &str = "LARP_TICK_HOLD_USEFUL";
    static LOOK: OnceLock<(bool, bool)> = OnceLock::new();
    match *LOOK.get_or_init(|| (env_opt_in(NAME), env_default_on_quiet(NAME))) {
        (true, _) => USEFUL.load(Relaxed),
        (_, true) => !LENDS.load(Relaxed),
        _ => true,
    }
}

/// The refresh of the screen the title is on, with V-Sync on (`(num, den)` Hz).
#[allow(dead_code)]
pub(crate) fn synced_to(refresh: Option<(u32, u32)>) {
    let us = refresh.filter(|&(num, _)| num != 0).map_or(0, |(num, den)| u64::from(den) * 1_000_000 / u64::from(num));
    REFRESH_US.store(us.min(u64::from(u32::MAX)) as u32, Relaxed);
}

pub(crate) fn roomy() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    ROOMY.load(Relaxed) && *ON.get_or_init(|| env_default_on_quiet("LARP_TICK_HOLD_VSYNC"))
}

pub(crate) fn tick(frame: u64, keep: bool, slept: u64) -> u64 {
    let before = us(Instant::now());
    let at = if keep {
        let mut hold = hold();
        if hold.stuck() {
            give_up();
        }
        hold.plan(frame, before)
    } else {
        None
    };
    if let Some(at) = at {
        let _zone = larp_tracy::zone!("the layer's hold before the game tick");
        crate::frame::sleep_precise_tail(Duration::from_micros((at - before) as u64), Duration::from_micros(500));
    }
    let now = us(Instant::now());
    let held = if at.is_some() { now - before } else { 0 };
    let each = crate::dlssfg::generated_each();
    let mut hold = hold();
    hold.generated(each);
    let look = if keep { held } else { hold.would(frame, before - slept as i64) };
    USEFUL.store(hold.useful(look), Relaxed);
    LENDS.store(hold.lend.tick(look), Relaxed);
    hold.began(frame, now, held);
    let refresh = REFRESH_US.load(Relaxed);
    if refresh != 0 {
        let room = hold.roomy(i64::from(refresh), i64::from(each) + 1);
        ROOMY.store(room, Relaxed);
    }
    held as u64
}

pub(crate) fn built(frame: u64) {
    let now = us(Instant::now());
    hold().built(frame, now);
}

pub(crate) fn taken(frame: u64) {
    let now = us(Instant::now());
    hold().taken(frame, now);
}

pub(crate) fn presented(frame: u64, number: u64) {
    if frame != 0 && number != 0 {
        hold().presented(frame, number);
    }
}

pub(crate) fn blocked(frame: u64, us: u64) {
    if frame != 0 {
        hold().returned(frame, us as i64);
    }
}

pub(crate) fn landed(number: u64, sent: Instant, now: Instant) {
    hold().landed(number, us(sent), us(now));
}

pub(crate) fn line() {
    let mut hold = hold();
    let c = std::mem::take(&mut hold.counts);
    if c.frames == 0 {
        return;
    }
    let (need, period) = (hold.need().unwrap_or(0), hold.period().unwrap_or(0));
    let strays = std::mem::take(&mut hold.strays);
    drop(hold);
    let ms = |us: i64, n: u32| us as f64 / 1e3 / f64::from(n.max(1));
    let (motion, card): (Vec<_>, Vec<_>) = strays.into_iter().unzip();
    let ([motion, motion95], [card, card95]) = (spread(motion), spread(card));
    tracing::info!(
        "tick hold since the last line: {} of {} ticks held, {:.1} ms each, the longest {:.1} ms; {} frames, {} behind a present that \
         stood, from the tick to the card being done {:.1} ms each; the most urgent submission early by {:.1} ms on average; the card without work in {} frames, \
         {:.2} ms per frame; needed {:.1} ms before the card is free, a frame every {:.1} ms; a picture off the world's time by {:.2} ms, 95th \
         percentile {:.2}; the card's time from one frame to the next off by {:.2} ms, 95th percentile {:.2}",
        c.held,
        c.ticks,
        ms(c.held_us, c.held),
        c.longest_us as f64 / 1e3,
        c.frames,
        c.pressed,
        ms(c.late_us, c.frames),
        ms(c.slack_us, c.frames),
        c.dry,
        ms(c.dry_us, c.frames),
        need as f64 / 1e3,
        period as f64 / 1e3,
        motion,
        motion95,
        card,
        card95,
    );
}

fn spread(mut of: Vec<i64>) -> [f64; 2] {
    of.iter_mut().for_each(|v| *v = v.abs());
    of.sort_unstable();
    [50, 95].map(|share| of.get(of.len().saturating_sub(1) * share / 100).map_or(0.0, |&v| v as f64 / 1e3))
}

#[cfg(test)]
mod tests {
    #[test]
    fn long_holds_with_idle_gpu_recover_without_a_blocked_present() {
        let mut h = super::Hold::new(2000);
        for f in 1..10 { h.observe_starvation(f, 79_000, 400, 112_000); }
        assert_eq!(h.resume_after, 0);
        for f in 10..14 { h.observe_starvation(f, 77_700, 65_330, 112_300); }
        assert!(h.resume_after > 14);
        assert_eq!(h.plan(14, 100), None);
        assert!(h.periods.is_empty());
    }
    use super::*;

    struct Title {
        hold: Hold,
        free: [i64; 4],
        number: u64,
        air: Vec<(u64, i64, i64)>,
        shown: Vec<i64>,
        begun: Vec<i64>,
    }

    const PIECES: i64 = 10;

    impl Title {
        fn new(margin: i64) -> Self {
            Self { hold: Hold::new(margin), free: [1; 4], number: 0, air: Vec::new(), shown: Vec::new(), begun: Vec::new() }
        }

        fn tell(&mut self, now: i64) {
            let (told, air) = std::mem::take(&mut self.air).into_iter().partition(|a: &(u64, i64, i64)| a.2 <= now);
            self.air = air;
            for (number, sent, done) in told {
                self.hold.landed(number, sent, done);
            }
        }

        fn frame(&mut self, tick: i64, render: i64, card: i64, keep: bool) {
            let frame = self.begun.len() as u64 + 1;
            let ready = self.free[0];
            self.tell(ready);
            let began = if keep { self.hold.plan(frame, ready).unwrap_or(ready) } else { ready };
            assert!(began - ready <= self.hold.most());
            self.hold.began(frame, began, began - ready);
            self.begun.push(began);
            let built = (began + tick).max(self.free[1]);
            self.free[0] = built;
            self.hold.built(frame, began + tick);
            self.hold.taken(frame, built);
            for piece in 1..=PIECES {
                self.number += 1;
                let sent = (built + render * piece / PIECES).max(self.free[2]);
                let done = sent.max(self.free[3]) + card / PIECES;
                self.free[3] = done;
                self.air.push((self.number, sent, done));
            }
            self.hold.presented(frame, self.number);
            let ahead = self.shown.last().copied().unwrap_or(0);
            let call = (built + render).max(self.free[2]);
            self.free[1] = call;
            self.free[2] = call.max(ahead);
            self.hold.returned(frame, self.free[2] - call);
            self.shown.push(self.free[3]);
        }

        fn period(&self, last: usize) -> i64 {
            let s = &self.shown[self.shown.len() - last - 1..];
            (s[last] - s[0]) / last as i64
        }

        fn uneven(&self, last: usize) -> i64 {
            let n = self.shown.len();
            let mut off: Vec<i64> = (n - last..n)
                .map(|i| ((self.shown[i] - self.shown[i - 1]) - (self.begun[i] - self.begun[i - 1])).abs())
                .collect();
            off.sort_unstable();
            off[last * 19 / 20]
        }

        fn age(&self, last: usize) -> i64 {
            let n = self.shown.len();
            (n - last..n).map(|i| self.shown[i] - self.begun[i]).sum::<i64>() / last as i64
        }
    }

    fn jitter(i: usize, of: i64) -> i64 {
        (i as i64 * 7919 + 13) % (2 * of + 1) - of
    }

    #[test]
    fn a_busy_card_keeps_its_pace_and_frames_get_younger() {
        let run = |keep: bool| {
            let mut t = Title::new(3_000);
            for i in 0..600 {
                t.frame(11_000 + jitter(i, 800), 9_000 + jitter(i * 3, 800), 26_000, keep);
            }
            (t.period(300), t.age(300))
        };
        let (free, held) = (run(false), run(true));
        assert!((free.0 - 26_000).abs() < 50, "{free:?}");
        assert!((held.0 - 26_000).abs() < 50, "{held:?}");
        assert!(held.1 + 12_000 < free.1, "{held:?} {free:?}");
    }

    #[test]
    fn held_ticks_keep_a_beat() {
        let run = |keep: bool, steady: Option<[i64; 2]>| {
            let mut t = Title::new(2_000);
            t.hold.steady = steady;
            for i in 0..900 {
                let long = if i % 31 == 0 { 5_000 } else { 0 };
                t.frame(9_000 + jitter(i, 1_500) + long, 8_000 + jitter(i * 3, 1_500), 23_000 + jitter(i * 7, 600), keep);
            }
            (t.period(400), t.age(400), t.uneven(400))
        };
        let (free, loose, steady) = (run(false, None), run(true, None), run(true, Some(STEP)));
        assert!((steady.0 - free.0).abs() < 100, "{free:?} {steady:?}");
        assert!(steady.1 + 8_000 < free.1, "{free:?} {steady:?}");
        assert!(steady.2 < loose.2 && steady.2 <= 2_000, "{loose:?} {steady:?}");
    }

    #[test]
    fn ticks_that_would_wait_for_the_render_thread_begin_later() {
        let run = |keep: bool, ready: Option<i64>| {
            let mut t = Title::new(2_000);
            t.hold.ready = ready;
            for i in 0..600 {
                t.frame(13_000 + jitter(i, 700), 22_500 + jitter(i * 3, 700), 19_000, keep);
            }
            (t.period(300), t.age(300), t.uneven(300))
        };
        let (free, card, both) = (run(false, None), run(true, None), run(true, Some(READY_US)));
        assert_eq!(free, card);
        assert!((both.0 - free.0).abs() < 60, "{free:?} {both:?}");
        assert!(both.1 + 4_000 < free.1 && both.2 <= free.2, "{free:?} {both:?}");
        let mut t = Title::new(2_000);
        for i in 0..600 {
            t.frame(24_000 + jitter(i, 700), 9_000, 19_000, true);
        }
        assert!((t.period(300) - 24_000).abs() < 60, "{}", t.period(300));
    }

    #[test]
    fn a_line_that_is_there_is_let_out_without_losing_the_card() {
        let mut t = Title::new(3_000);
        for i in 0..200 {
            t.frame(11_000 + jitter(i, 800), 9_000, 26_000, false);
        }
        let (old, from) = (t.age(50), t.shown.len());
        for i in 0..200 {
            t.frame(11_000 + jitter(i, 800), 9_000, 26_000, true);
        }
        let worst = t.shown[from - 1..].windows(2).map(|w| w[1] - w[0]).max().unwrap();
        assert!(worst < 26_050, "{worst}");
        assert!(t.age(50) + 25_000 < old, "{} {old}", t.age(50));
    }

    fn let_out(t: &mut Title, card: i64, held: usize) -> (Vec<i64>, u32) {
        for i in 0..200 {
            t.frame(12_800 + jitter(i, 800), 17_000, card, false);
        }
        let mut stuck = 0;
        let leads = (0..held).map(|i| {
            t.frame(12_800 + jitter(i, 800), 17_000, card, true);
            stuck += u32::from(t.hold.stuck());
            t.hold.lead.unwrap()
        });
        (leads.collect(), stuck)
    }

    #[test]
    fn a_line_that_was_let_out_does_not_come_back() {
        for card in [26_000, 34_000, 41_500] {
            let mut t = Title::new(3_000);
            let from = 200;
            let (leads, stuck) = let_out(&mut t, card, 400);
            let back = leads.windows(2).map(|l| l[1] - l[0]).max().unwrap();
            assert!(back < 3_000, "{card}: {back} {leads:?}");
            assert_eq!(stuck, 0, "{card}");
            let worst = t.shown[from - 1..].windows(2).map(|w| w[1] - w[0]).max().unwrap();
            assert!(worst < card + 50, "{card}: {worst}");
            assert!(t.age(100) < card + 25_000, "{card}: {}", t.age(100));
        }
    }

    #[test]
    fn a_tick_nothing_is_known_for_is_never_held_past_the_card() {
        let plan = |lead: i64, keep: bool| {
            let last = Way { frame: 40, done: 100_000, ..Way::default() };
            let mut hold = Hold { last: Some(last), lead: Some(lead), keep, ..Hold::new(2_000) };
            hold.needs.extend([None; WINDOW]);
            hold.works.extend([42_000; PERIODS]);
            hold.presents.extend([(38, 9_000), (39, 100), (40, 100)]);
            hold.plan(41, 60_000)
        };
        assert_eq!(plan(25_000, true), Some(75_000));
        assert_eq!((plan(0, true), plan(-15_000, true)), (None, None));
        assert_eq!(plan(25_000, false), None);
    }

    #[test]
    fn a_line_of_slow_frames_is_let_out_as_well() {
        for card in [56_000, 60_000, 80_000] {
            let mut t = Title::new(3_000);
            let (leads, stuck) = let_out(&mut t, card, 200);
            let out = leads.iter().position(|&l| l < 40_000);
            assert!(out.is_some_and(|n| n < 60), "{card}: {out:?}");
            assert_eq!(stuck, 0, "{card}");
            assert!((t.period(100) - card).abs() < 50, "{card}: {}", t.period(100));
            assert!(t.age(100) < card + 25_000, "{card}: {}", t.age(100));
        }
    }

    #[test]
    fn the_longest_hold_goes_by_the_frames() {
        let of = |period: i64, by_frame: bool| {
            let mut hold = Hold { by_frame, ..Hold::new(0) };
            hold.periods.extend([period; PERIODS]);
            hold.most()
        };
        assert_eq!(Hold::new(0).most(), Hold::MOST);
        assert_eq!((of(26_000, true), of(60_000, true), of(240_000, true)), (Hold::MOST, 60_000, Hold::EVER));
        assert_eq!(of(60_000, false), Hold::MOST);
    }

    #[test]
    fn a_line_built_behind_slow_threads_is_let_out_again() {
        let mut t = Title::new(3_000);
        for round in 0..6 {
            for i in 0..100 {
                t.frame(33_000 + jitter(i, 1_000), 12_000, 20_000, true);
            }
            for i in 0..200 {
                t.frame(11_000 + jitter(i, 800), 9_000, 26_000, true);
            }
            assert!(t.age(50) < 55_000, "{round}: {}", t.age(50));
            assert!((t.period(100) - 26_000).abs() < 60, "{round}: {}", t.period(100));
        }
    }

    #[test]
    fn a_rest_outside_the_world_does_not_make_the_next_longer() {
        assert_eq!(rest_for(false, 0), (30_000, false));
        assert_eq!(rest_for(false, 3), (240_000, false));
        assert_eq!(rest_for(true, 0), (30_000, true));
    }

    #[test]
    fn presents_that_stand_whatever_it_does_make_it_give_up() {
        let mut h = Hold::new(2_000);
        let mut ticks = 0;
        for frame in 1.. {
            h.returned(frame, 8_000);
            ticks += 1;
            if h.stuck() {
                break;
            }
        }
        assert_eq!(ticks, STUCK);
        for frame in 0..20_000 {
            h.returned(frame, if frame % 400 < 130 || frame % 7 == 0 { 8_000 } else { 100 });
            assert!(!h.stuck(), "{frame}");
        }
        assert_eq!((rest_ms(0), rest_ms(1), rest_ms(200)), (30_000, 60_000, 7_680_000));
    }

    #[test]
    fn the_need_leaves_out_a_long_frame_but_not_what_the_scene_does() {
        let of = |needs: &[i64]| {
            let mut hold = Hold::new(0);
            hold.needs.extend(needs.iter().map(|&n| Some(n)));
            hold.need()
        };
        assert_eq!(of(&[]), None);
        assert_eq!(of(&[9_000]), Some(9_000));
        assert_eq!(of(&[9_000, 9_100, 40_000, 35_000, 9_300]), Some(9_300));
        assert_eq!(of(&[9_000, 9_100, 12_000, 9_300]), Some(12_000));
        assert_eq!(of(&[9_000, 40_000, 41_000, 39_000]), Some(41_000));
    }

    #[test]
    fn one_long_frame_leaves_the_hold_to_those_behind_it() {
        for (tick, render) in [(30_000, 0), (0, 30_000)] {
            let mut t = Title::new(3_000);
            for i in 0..300 {
                t.frame(11_000 + jitter(i, 800), 9_000 + jitter(i * 3, 800), 26_000, true);
            }
            let calm = t.age(100);
            t.frame(11_000 + tick, 9_000 + render, 26_000, true);
            for i in 0..8 {
                t.frame(11_000 + jitter(i, 800), 9_000 + jitter(i * 3, 800), 26_000, true);
            }
            for i in 0..WINDOW {
                t.frame(11_000 + jitter(i, 800), 9_000 + jitter(i * 3, 800), 26_000, true);
            }
            let after = t.age(WINDOW);
            assert!(after < calm + 2_000, "{after} after {calm}");
        }
    }

    #[test]
    fn slow_threads_are_not_held() {
        let run = |keep: bool| {
            let mut t = Title::new(3_000);
            for i in 0..600 {
                t.frame(33_000 + jitter(i, 1_000), 12_000, 20_000, keep);
            }
            t.period(300)
        };
        assert!((run(true) - run(false)).abs() < 100, "{} {}", run(true), run(false));
    }

    #[test]
    fn a_scene_that_gets_heavier_takes_the_hold_back_at_once() {
        let mut t = Title::new(3_000);
        for i in 0..300 {
            t.frame(8_000 + jitter(i, 500), 6_000, 26_000, true);
        }
        let before = t.shown.len();
        for i in 0..200 {
            t.frame(17_000 + jitter(i, 500), 9_000, 27_000, true);
        }
        let lost: i64 = t.shown[before - 1..].windows(2).map(|w| w[1] - w[0] - 27_000).sum();
        assert!(lost < 30_000, "{lost}");
        assert!((t.period(100) - 27_000).abs() < 50, "{}", t.period(100));
    }

    #[test]
    fn a_scene_that_gets_lighter_keeps_the_card_busy() {
        let mut t = Title::new(3_000);
        for i in 0..300 {
            t.frame(11_000 + jitter(i, 800), 9_000 + jitter(i * 3, 800), 35_000, true);
        }
        let before = t.shown.len();
        for i in 0..100 {
            t.frame(11_000 + jitter(i, 800), 9_000 + jitter(i * 3, 800), 22_000, true);
        }
        let lost: i64 = t.shown[before - 1..].windows(2).map(|w| w[1] - w[0] - 22_000).sum();
        assert!(lost < 30_000, "{lost}");
        assert!((t.period(50) - 22_000).abs() < 50, "{}", t.period(50));
    }

    #[test]
    fn a_long_frame_or_a_stop_never_holds_for_long() {
        let mut t = Title::new(3_000);
        for i in 0..300 {
            let long = if i % 50 == 49 { 90_000 } else { 26_000 };
            t.frame(9_000, 7_000, long, true);
        }
        for f in &mut t.free {
            *f += 60_000_000;
        }
        for _ in 0..100 {
            t.frame(9_000, 7_000, 26_000, true);
        }
        assert!((t.period(50) - 26_000).abs() < 50, "{}", t.period(50));
    }

    #[test]
    fn presents_told_after_their_landing_count_too() {
        let mut h = Hold::new(3_000);
        for f in 1..=40u64 {
            let t = f as i64 * 20_000;
            h.began(f, t, 0);
            h.landed(2 * f, t + 10_000, t + 15_000);
            h.landed(2 * f + 1, t + 11_000, t + 28_000);
            h.presented(f, 2 * f + 1);
        }
        assert_eq!(h.last.map(|w| w.frame), Some(40));
        assert_eq!(h.period(), Some(20_000));
        assert_eq!(h.needs.len(), WINDOW);
        assert_eq!(h.plan(41 + AHEAD, 0), None);
    }

    #[test]
    fn a_synced_screen_with_room_leaves_the_ticks_to_the_hold() {
        let run = |hold: &mut Hold, period: i64, pictures: i64, frames: u32| {
            hold.periods = [period; PERIODS].into();
            (0..frames).map(|_| hold.roomy(6_667, pictures)).last().unwrap()
        };
        let mut hold = Hold::new(0);
        assert!(!run(&mut hold, 23_800, 1, ROOM_FRAMES[0] - 1) && run(&mut hold, 23_800, 1, 1));
        assert!(run(&mut hold, 23_800, 2, 200));
        assert!(run(&mut hold, 27_000, 4, ROOM_FRAMES[1] - 1) && !run(&mut hold, 27_000, 4, 1));
        let between = 6_667 * 100 / 85;
        assert!(!run(&mut hold, between, 1, 200));
        assert!(run(&mut hold, 23_800, 1, 200) && run(&mut hold, between, 1, 200));
        assert!(run(&mut hold, 7_000, 1, 1) && run(&mut hold, 23_800, 1, 1) && run(&mut hold, 7_000, 1, ROOM_FRAMES[1] - 1));
        hold.forget();
        assert!(hold.roomy(6_667, 1));
    }

    #[test]
    fn the_ticks_are_the_drivers_until_the_hold_would_hold_them() {
        let run = |hold: &mut Hold, held: i64, ticks: u32| (0..ticks).map(|_| hold.useful(held)).last().unwrap();
        let mut hold = Hold::new(0);
        assert!(!run(&mut hold, 0, 10 * LOOKS) && !run(&mut hold, TAKES.1 - 1, LOOKS));
        assert!(!run(&mut hold, 8_000, LOOKS - 1) && run(&mut hold, 8_000, 1));
        for _ in 0..3 {
            assert!(run(&mut hold, KEEPS.1, KEEPS.0) && run(&mut hold, 0, LOOKS - KEEPS.0));
        }
        hold.forget();
        assert!(hold.useful && !run(&mut hold, 0, LOOKS));
        assert!(!run(&mut hold, 8_000, TAKES.0 - 1) && !run(&mut hold, 0, LOOKS + 1 - TAKES.0));
    }

    #[test]
    fn a_hold_that_had_nothing_to_hold_waits_longer_each_time() {
        let run = |hold: &mut Hold, held: i64, looks: u32| (0..looks * LOOKS).map(|_| hold.useful(held)).last().unwrap();
        let mut hold = Hold::new(0);
        let mut pause = PAUSES[0];
        for _ in 0..10 {
            assert!(run(&mut hold, 7_000, 1) && !run(&mut hold, 0, 1));
            assert!(!run(&mut hold, 7_000, pause), "{pause}");
            pause = (pause * 2).min(PAUSES[1]);
        }
        assert_eq!(pause, PAUSES[1]);
        assert!(run(&mut hold, 7_000, 1 + SETTLED) && !run(&mut hold, 0, 1));
        assert!(!run(&mut hold, 7_000, PAUSES[0]) && run(&mut hold, 7_000, 1));
        assert!(!run(&mut hold, 0, 1));
        hold.generated(1);
        assert!(run(&mut hold, 7_000, 1));
        assert!(!run(&mut hold, 0, 1));
        hold.generated(1);
        assert!(!run(&mut hold, 7_000, PAUSES[0]));
    }

    #[test]
    fn what_a_tick_would_have_been_held_changes_nothing() {
        let mut title = Title::new(2_000);
        for _ in 0..80 {
            title.frame(6_000, 6_000, 20_000, true);
        }
        let frame = title.begun.len() as u64 + 1;
        let now = title.free[0];
        let (lead, ways) = (title.hold.lead, title.hold.ways.len());
        let would = title.hold.would(frame, now);
        title.hold.steady = None;
        assert_eq!(would, title.hold.plan(frame, now).map_or(0, |at| at - now));
        assert!(would > 0, "{would}");
        title.hold.would(frame, now);
        assert!(title.hold.counted.is_none() && title.hold.lead == lead && title.hold.ways.len() == ways);
    }

    #[test]
    fn a_tick_without_a_present_is_left_out() {
        let mut h = Hold::new(3_000);
        h.began(1, 1, 0);
        h.began(2, 20_000, 0);
        h.presented(2, 5);
        h.landed(5, 30_000, 40_000);
        assert_eq!(h.last.map(|w| w.frame), Some(2));
        assert!(h.ways.is_empty());
    }

    fn look(lend: &mut Lend, held: i64, dry: i64) -> bool {
        let mut has = false;
        for _ in 0..LOOKS {
            lend.done(dry);
            has = lend.tick(held);
        }
        has
    }

    #[test]
    fn a_line_nothing_can_be_held_for_is_lent_to_the_driver_until_the_hold_holds() {
        let mut lend = Lend::default();
        assert!(!look(&mut lend, 3_000, 200));
        assert!(look(&mut lend, 0, 200));
        assert!(!look(&mut lend, 4_000, 200));
        for _ in 0..50 {
            assert!(!look(&mut lend, 4_000, 200));
        }
        assert_eq!((lend.rest, lend.rests), (0, PAUSES[0]));
    }

    #[test]
    fn nothing_is_lent_where_the_card_stands_without_work() {
        let mut lend = Lend::default();
        assert!((0..500).all(|_| !look(&mut lend, 0, 3_300)));
        let mut lend = Lend::default();
        assert!((0..LOOKS * 9).all(|_| !lend.tick(0)));
    }

    #[test]
    fn ticks_the_driver_does_not_help_are_lent_ever_more_seldom() {
        let mut lend = Lend::default();
        let had: Vec<bool> = (0..2_000).map(|_| look(&mut lend, 0, 0)).collect();
        assert_eq!(had[..12], [true, true, true, false, false, false, false, false, true, true, true, false]);
        assert!(had[1_000..].iter().filter(|&&h| h).count() <= 16);
        let mut hold = Hold::new(1_000);
        hold.lend = lend;
        hold.forget();
        assert_eq!(hold.lend.rests, PAUSES[1]);
        hold.generated(3);
        assert_eq!(hold.lend.rests, PAUSES[0]);
    }
}

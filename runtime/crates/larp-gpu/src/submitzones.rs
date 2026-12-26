//! The submit path's zones in the profiler (builds that are its client,
//! `larp_tracy::ON`; nothing otherwise): the title's queue calls and
//! present, the frame event wait, the layer's places around a submission
//! ([`enter`]), the stages of a submission one after another inside it
//! ([`submission`], [`to`]), and the waits and host calls inside those
//! ([`within`], [`host`]).
//!
//! A place entered is a zone until its guard goes; a stage is a zone from
//! its [`to`] until the next one or the end of the place it is in. A place
//! entered inside a stage is a zone inside the stage's, its own stages end
//! with it, and the stage goes on after it: zones end in the order they
//! began.
//! A reader of the trace finds the frames by "the title's present".

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;
use larp_tracy::Zone;

/// Number of `Host::submit` stages tracked by lightweight atomic counters
/// (`Place::Lock` through `Place::After`).
const STAGE_COUNT: usize = 16;

static STAGE_US: [AtomicU64; STAGE_COUNT] = [const { AtomicU64::new(0) }; STAGE_COUNT];

#[inline]
fn stage_index(place: Place) -> Option<usize> {
    match place {
        Place::Lock => Some(0),
        Place::Plan => Some(1),
        Place::Blocked => Some(2),
        Place::Sweep => Some(3),
        Place::Begin => Some(4),
        Place::AskOnce => Some(5),
        Place::Steps => Some(6),
        Place::Preludes => Some(7),
        Place::Flush => Some(8),
        Place::Snapshots => Some(9),
        Place::PiecesSend => Some(10),
        Place::TextureSend => Some(11),
        Place::SmallSend => Some(12),
        Place::CardBefore => Some(13),
        Place::Execute => Some(14),
        Place::After => Some(15),
        _ => None,
    }
}

/// Sub-breakdown of `Place::SmallSend` (`heap_send`, `small_send`, `early_pieces`, `sig_tiles`).
static SMALL_SUB_US: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

pub(crate) const SMALL_HEAP: usize = 0;
pub(crate) const SMALL_OWNED: usize = 1;
pub(crate) const SMALL_EARLY_PIECES: usize = 2;
pub(crate) const SMALL_SIG_TILES: usize = 3;

#[inline]
pub(crate) fn add_small_sub(slot: usize, started: Instant) {
    SMALL_SUB_US[slot].fetch_add(started.elapsed().as_micros() as u64, Relaxed);
}

/// Hybrid 28: sub-breakdown of `texture_send` and `heap_scatter_send` + async GPU frame time.
static DETAIL_SUB_US: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
pub(crate) const SUB_TEX_MIPS: usize = 0;
pub(crate) const SUB_TEX_DRAIN: usize = 1;
pub(crate) const SUB_TEX_MIRROR: usize = 2;
pub(crate) const SUB_HEAP_PREP: usize = 3;
pub(crate) const SUB_HEAP_REC: usize = 4;

#[inline]
pub(crate) fn add_detail_sub(slot: usize, started: Instant) {
    DETAIL_SUB_US[slot].fetch_add(started.elapsed().as_micros() as u64, Relaxed);
}

static GPU_FRAME_RENDER_US: AtomicU64 = AtomicU64::new(0);
static GPU_FRAME_GAP_US: AtomicU64 = AtomicU64::new(0);
static GPU_FRAME_SAMPLES: AtomicU64 = AtomicU64::new(0);

#[inline]
pub(crate) fn note_gpu_frame(render_us: u64, gap_us: u64) {
    GPU_FRAME_RENDER_US.fetch_add(render_us, Relaxed);
    GPU_FRAME_GAP_US.fetch_add(gap_us, Relaxed);
    GPU_FRAME_SAMPLES.fetch_add(1, Relaxed);
}

/// Logs average per-frame milliseconds for every stage of `Host::submit`
/// alongside the periodic `submitahead` summary line.
pub(crate) fn line(frames: f64) {
    if frames <= 0.0 {
        return;
    }
    let s: [u64; STAGE_COUNT] = std::array::from_fn(|i| STAGE_US[i].swap(0, Relaxed));
    let sub: [u64; 4] = std::array::from_fn(|i| SMALL_SUB_US[i].swap(0, Relaxed));
    let det: [u64; 5] = std::array::from_fn(|i| DETAIL_SUB_US[i].swap(0, Relaxed));
    let gpu_n = GPU_FRAME_SAMPLES.swap(0, Relaxed);
    let gpu_render = GPU_FRAME_RENDER_US.swap(0, Relaxed);
    let gpu_gap = GPU_FRAME_GAP_US.swap(0, Relaxed);
    let total: u64 = s.iter().sum();
    if total == 0 {
        return;
    }
    let ms = |i: usize| s[i] as f64 / 1e3 / frames;
    let sms = |i: usize| sub[i] as f64 / 1e3 / frames;
    let dms = |i: usize| det[i] as f64 / 1e3 / frames;
    tracing::info!(
        "submit phases/frame (ms, total {:.2}): lock={:.2} plan={:.2} blocked={:.2} sweep={:.2} begin={:.2} \
         ask={:.2} steps={:.2} preludes={:.2} flush={:.2} snap={:.2} pieces={:.2} tex={:.2} (mips={:.2} drain={:.2} \
         mirror={:.2}) small={:.2} (heap={:.2} [prep={:.2} rec={:.2}] owned={:.2} epieces={:.2} tiles={:.2}) \
         card={:.2} exec={:.2} after={:.2}",
        total as f64 / 1e3 / frames,
        ms(0), ms(1), ms(2), ms(3), ms(4),
        ms(5), ms(6), ms(7), ms(8), ms(9), ms(10), ms(11),
        dms(0), dms(1), dms(2),
        ms(12),
        sms(0), dms(3), dms(4), sms(1), sms(2), sms(3),
        ms(13), ms(14), ms(15),
    );
    if gpu_n > 0 {
        let r = gpu_render as f64 / 1e3 / gpu_n as f64;
        let g = gpu_gap as f64 / 1e3 / gpu_n as f64;
        tracing::info!(
            "gpu_frame (GTX1070Ti async, n={gpu_n}): render={r:.2} ms gap={g:.2} ms span={:.2} ms",
            r + g,
        );
    }
}

/// A place or stage that has a zone.
#[derive(Clone, Copy)]
pub(crate) enum Place {
    // `Host::submit`, stage by stage.
    /// Waiting for the submission lock.
    Lock,
    /// `plan_card_order`.
    Plan,
    /// `late_blocked` and the settle or wait it asks for.
    Blocked,
    /// The sweep, with the settle made for it.
    Sweep,
    /// `make_waiting`, `shadow::preparing`.
    Begin,
    /// The one write-watch asking, its rechecks and the settles they ask for.
    AskOnce,
    /// `run_deferred` of each list (with its planned fills' wait).
    Steps,
    /// `prelude` of each list.
    Preludes,
    /// `Batch::flush`.
    Flush,
    /// `ask_once_end`, `take_snapshots`, the settle for card results.
    Snapshots,
    PiecesSend,
    TextureSend,
    SmallSend,
    CardBefore,
    /// The host's `ExecuteCommandLists` of the lists, its `Signal`, the
    /// card clock's signal.
    Execute,
    /// After the send: the ranges the flight declares, until the return.
    After,
    /// A submission that is waited for: from its execute to the return.
    Sync,
    // Outside `Host::submit`.
    /// The title's `ExecuteCommandLists`, outside what is below.
    Queue,
    /// `execute_late` around its submission: joining the line of flights.
    Join,
    /// `execute_late` after the join: the settle or wait it asks for
    /// (fewer than 256 lists in the air; bottom-of-pipe writes).
    Most,
    /// `land`: landed flights' lists reset and kept.
    Land,
    /// `queue::release_held`, outside the submissions it makes.
    Release,
    /// The title's present, outside the above.
    Present,
    /// The title's queue `Signal`.
    Signal,
    /// The title's queue `Wait`.
    Wait,
    /// The frame event wait (`frame::wait`, sleeping to the tick).
    FrameWait,
}

/// A wait or host call inside a place ([`within`]).
#[derive(Clone, Copy)]
pub(crate) enum Kind {
    /// Waiting for flights to land, or for the card.
    Landings,
    /// Waiting for the submission lock outside a submission.
    Lock,
    /// A host call of the layer's own: list resets and closes,
    /// `ExecuteCommandLists`, `UpdateTileMappings`, signals.
    Host,
}

thread_local! {
    /// The zone of the stage this thread is in.
    static STAGE: RefCell<Option<Zone>> = const { RefCell::new(None) };
    /// Active lightweight timer for `Host::submit` stage breakdown (always-on, zero locks).
    static ACTIVE_STAGE: Cell<Option<(usize, Instant)>> = const { Cell::new(None) };
}

fn of(place: Place) -> Zone {
    use larp_tracy::location as at;
    if !larp_tracy::connected() {
        return Zone::off();
    }
    Zone::at(match place {
        Place::Lock => at!("submit: the submission lock"),
        Place::Plan => at!("submit: plan_card_order"),
        Place::Blocked => at!("submit: late_blocked"),
        Place::Sweep => at!("submit: sweep"),
        Place::Begin => at!("submit: make_waiting"),
        Place::AskOnce => at!("submit: the write-watch asking"),
        Place::Steps => at!("submit: steps (copies, refreshes, fills)"),
        Place::Preludes => at!("submit: preludes"),
        Place::Flush => at!("submit: flushes"),
        Place::Snapshots => at!("submit: snapshots"),
        Place::PiecesSend => at!("submit: pieces_send"),
        Place::TextureSend => at!("submit: texture_send"),
        Place::SmallSend => at!("submit: small_send"),
        Place::CardBefore => at!("submit: card_before"),
        Place::Execute => at!("submit: execute and signal"),
        Place::After => at!("submit: after the send"),
        Place::Sync => at!("submit: waited-for submission"),
        Place::Queue => at!("the title's ExecuteCommandLists"),
        Place::Join => at!("execute_late: join the line"),
        Place::Most => at!("execute_late: the wait under 256 lists"),
        Place::Land => at!("land: lists reset"),
        Place::Release => at!("release_held"),
        Place::Present => at!("the title's present"),
        Place::Signal => at!("the title's queue Signal"),
        Place::Wait => at!("the title's queue Wait"),
        Place::FrameWait => at!("frame event wait"),
    })
}

/// A place's zone and the stage it interrupts, until the guard goes.
#[must_use]
pub(crate) struct Opened {
    zone: Option<Zone>,
    outer: Option<Zone>,
    prev_stage: Option<(usize, Instant)>,
    tracks_stage: bool,
}

/// In `place` until the guard goes.
pub(crate) fn enter(place: Place) -> Opened {
    if !larp_tracy::ON {
        return Opened { zone: None, outer: None, prev_stage: None, tracks_stage: false };
    }
    let zone = of(place);
    let outer = STAGE.with(|s| s.take());
    Opened { zone: Some(zone), outer, prev_stage: None, tracks_stage: false }
}

/// `Host::submit` until the guard goes: its first stage is the lock.
pub(crate) fn submission() -> Opened {
    let now = Instant::now();
    let prev_stage = ACTIVE_STAGE.replace(Some((0, now)));
    if !larp_tracy::ON {
        return Opened { zone: None, outer: None, prev_stage, tracks_stage: true };
    }
    let zone = larp_tracy::zone!("submission");
    let outer = STAGE.with(|s| s.replace(Some(of(Place::Lock))));
    Opened { zone: Some(zone), outer, prev_stage, tracks_stage: true }
}

impl Drop for Opened {
    fn drop(&mut self) {
        if self.tracks_stage {
            if let Some((idx, started)) = ACTIVE_STAGE.replace(self.prev_stage) {
                STAGE_US[idx].fetch_add(started.elapsed().as_micros() as u64, Relaxed);
            }
        }
        if !larp_tracy::ON {
            return;
        }
        // Its last stage, then itself, then the stage it interrupted
        // goes on: zones end in the order they began.
        drop(STAGE.with(|s| s.take()));
        drop(self.zone.take());
        let outer = self.outer.take();
        STAGE.with(|s| *s.borrow_mut() = outer);
    }
}

/// The next stage of a submission (or the next part of a place).
pub(crate) fn to(place: Place) {
    if let Some(next_idx) = stage_index(place) {
        let now = Instant::now();
        if let Some((prev_idx, started)) = ACTIVE_STAGE.replace(Some((next_idx, now))) {
            STAGE_US[prev_idx].fetch_add(now.saturating_duration_since(started).as_micros() as u64, Relaxed);
        }
    }
    if !larp_tracy::ON {
        return;
    }
    drop(STAGE.with(|s| s.take()));
    let next = of(place);
    STAGE.with(|s| *s.borrow_mut() = Some(next));
}

/// A wait or host call, a zone until it goes.
pub(crate) fn within(kind: Kind) -> Zone {
    use larp_tracy::location as at;
    if !larp_tracy::connected() {
        return Zone::off();
    }
    Zone::at(match kind {
        Kind::Landings => at!("wait: landings or the card"),
        Kind::Lock => at!("wait: the submission lock"),
        Kind::Host => at!("host call"),
    })
}

/// `f`, a host call of the layer's own ([`Kind::Host`]).
pub(crate) fn host<R>(f: impl FnOnce() -> R) -> R {
    let _host = within(Kind::Host);
    f()
}

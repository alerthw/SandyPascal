//! Optional breakdown of long frames. Like HITCH_US, sample all submissions
//! between presents. Different workers can contribute to the same interval.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// The steps `prep_send_ms` is made of. [`SendLaps`] charges all of its
/// time to one of them, so they add up to it.
#[derive(Clone, Copy)]
pub(super) enum SendPart {
    /// Tile mappings of reserved resources.
    Tiles,
    /// Streamed textures' mip handles.
    Mips,
    /// Textures of the title's events, and the slots that show them.
    Textures,
    /// Buffer objects used under an open write lock.
    Objects,
    /// Geometry pieces, with the slab clears and mappings they need.
    Pieces,
    /// Taken buffers and the fed heap.
    Buffers,
    /// Publishing the copy queue's work and its signal.
    CopyQueue,
    /// Copies in the card's memory brought up to date.
    Card,
    /// The uploads' signal and closing the submission's command lists.
    Close,
}

const SEND_PARTS: usize = SendPart::Close as usize + 1;

/// One submission's way through the steps of `prep_send_ms`.
pub(super) struct SendLaps {
    at: Instant,
    parts: [Duration; SEND_PARTS],
}

impl SendLaps {
    pub(super) fn new(at: Instant) -> Self {
        Self {
            at,
            parts: [Duration::ZERO; SEND_PARTS],
        }
    }

    /// Charges the time since the last mark to `part`.
    pub(super) fn mark(&mut self, part: SendPart) {
        self.mark_at(part, Instant::now());
    }

    /// The parts, with what is left up to `ready` charged to the closes.
    pub(super) fn finish(mut self, ready: Instant) -> [Duration; SEND_PARTS] {
        self.mark_at(SendPart::Close, ready);
        self.parts
    }

    fn mark_at(&mut self, part: SendPart, now: Instant) {
        self.parts[part as usize] += now - self.at;
        self.at = now;
    }
}

/// What the takes of heap and buffer uploads did with those a title thread was
/// still copying ([`crate::live::Live::Uploads`]).
#[derive(Clone, Copy)]
pub(crate) enum Unfinished {
    /// Large heap copies left to the next take, and their bytes.
    HeapLeft,
    /// Of those, the ones waited for because the lists write there (the time
    /// is in `heapfeed_ms`).
    HeapAwaited,
    /// Closes' uploads left to the next take, and their bytes.
    ClosesLeft,
    /// Waits for closes, either way of the switch, and their microseconds.
    ClosesAwaited,
}

#[derive(Default)]
pub(super) struct Totals {
    phases: [AtomicU64; 5],
    send_parts: [AtomicU64; SEND_PARTS],
    /// By [`Unfinished`]: how many, and their bytes or microseconds.
    unfinished: [[AtomicU64; 2]; 4],
    synchronous_us: AtomicU64,
    relay_us: [AtomicU64; 11],
}

pub(super) struct Sample {
    pub phases: [f64; 5],
    /// By [`SendPart`].
    pub send_parts: [f64; SEND_PARTS],
    pub unfinished: [[u64; 2]; 4],
    pub synchronous_ms: f64,
    pub relay_ms: f64,
    pub largest_reason: &'static str,
    pub largest_ms: f64,
}

pub(super) fn enabled() -> Option<&'static Totals> {
    static DETAIL: OnceLock<Option<Totals>> = OnceLock::new();
    DETAIL.get_or_init(|| {
        (super::hitch_threshold_us() != 0
            && std::env::var("LARP_LOG_HITCH_DETAIL").as_deref() == Ok("1"))
            .then(Totals::default)
    }).as_ref()
}

impl Totals {
    pub(super) fn locked(&self, elapsed: Duration) {
        self.add(0, elapsed);
    }

    // Both checkpoints carry the cumulative time spent settling earlier
    // flights. Only asynchronous submissions subtract it from prep_ms.
    pub(super) fn preparation(
        &self,
        start: Instant,
        (setup, first): (Instant, Duration),
        (refresh, total): (Instant, Duration),
        ready: Instant,
        late: bool,
    ) {
        let (first, total) = if late { (first, total) } else { (Duration::ZERO, Duration::ZERO) };
        self.add(1, (setup - start).saturating_sub(first));
        self.add(2, (refresh - setup).saturating_sub(total.saturating_sub(first)));
        self.add(3, ready - refresh);
    }

    pub(super) fn send_parts(&self, parts: [Duration; SEND_PARTS]) {
        for (total, part) in self.send_parts.iter().zip(parts) {
            total.fetch_add(part.as_nanos() as u64, Ordering::Relaxed);
        }
    }

    // Time on the CPU from preparation through the asynchronous queue call.
    pub(super) fn sent(&self, elapsed: Duration) {
        self.add(4, elapsed);
    }

    pub(super) fn unfinished(&self, what: Unfinished, count: usize, amount: u64) {
        let [counts, amounts] = &self.unfinished[what as usize];
        counts.fetch_add(count as u64, Ordering::Relaxed);
        amounts.fetch_add(amount, Ordering::Relaxed);
    }

    fn add(&self, slot: usize, elapsed: Duration) {
        self.phases[slot].fetch_add(elapsed.as_nanos() as u64, Ordering::Relaxed);
    }

    // gpu_wait_ms includes both the synchronous submission path and CPU
    // waits for outstanding flights. Reuse those timers, not GPU timestamps.
    pub(super) fn synchronous(&self, us: u64) {
        self.synchronous_us.fetch_add(us, Ordering::Relaxed);
    }

    pub(super) fn relay(&self, why: usize, us: u64) {
        self.relay_us.get(why).unwrap_or(&self.relay_us[0]).fetch_add(us, Ordering::Relaxed);
    }

    pub(super) fn take(&self) -> Sample {
        let waits = self.relay_us.each_ref().map(|v| v.swap(0, Ordering::Relaxed));
        let (why, &largest) = waits.iter().enumerate().max_by_key(|(_, us)| **us).unwrap();
        let reason = match why {
            _ if largest == 0 => "none",
            super::WHY_SYNC => "sync",
            super::WHY_VALUE => "memory_value",
            super::WHY_STALE => "stale",
            super::WHY_READ => "read",
            super::WHY_RUN => "step",
            super::WHY_MOST => "list_limit",
            super::WHY_FENCE => "fence",
            _ => "other",
        };
        Sample {
            phases: self.phases.each_ref().map(|v| v.swap(0, Ordering::Relaxed) as f64 / 1e6),
            send_parts: self.send_parts.each_ref().map(|v| v.swap(0, Ordering::Relaxed) as f64 / 1e6),
            unfinished: self.unfinished.each_ref().map(|v| v.each_ref().map(|v| v.swap(0, Ordering::Relaxed))),
            synchronous_ms: self.synchronous_us.swap(0, Ordering::Relaxed) as f64 / 1e3,
            relay_ms: waits.iter().map(|&v| v as f64).sum::<f64>() / 1e3,
            largest_reason: reason,
            largest_ms: largest as f64 / 1e3,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_wait_sources_per_interval_and_rank_accumulated_reasons() {
        let totals = Totals::default();
        totals.synchronous(1_250);
        totals.relay(super::super::WHY_READ, 700);
        totals.relay(super::super::WHY_MOST, 1_000);
        totals.relay(super::super::WHY_READ, 800);
        let sample = totals.take();
        assert_eq!((sample.synchronous_ms, sample.relay_ms), (1.25, 2.5));
        assert_eq!((sample.largest_reason, sample.largest_ms), ("read", 1.5));
        let empty = totals.take();
        assert_eq!((empty.synchronous_ms, empty.relay_ms, empty.largest_reason), (0., 0., "none"));
        totals.relay(usize::MAX, 1_000);
        assert_eq!(totals.take().largest_reason, "other");
    }

    #[test]
    fn unfinished_uploads_add_up_by_what_became_of_them() {
        let totals = Totals::default();
        totals.unfinished(Unfinished::HeapLeft, 2, 9_000_000);
        totals.unfinished(Unfinished::HeapLeft, 1, 65_536);
        totals.unfinished(Unfinished::ClosesAwaited, 1, 750);
        assert_eq!(totals.take().unfinished, [[3, 9_065_536], [0, 0], [0, 0], [1, 750]]);
        assert_eq!(totals.take().unfinished, [[0; 2]; 4]);
    }

    #[test]
    fn separate_lock_and_queue_and_exclude_each_async_wait_once() {
        let sample = Totals::default();
        let start = Instant::now();
        let ms = Duration::from_millis;
        let setup = (start + ms(10), ms(3));
        let refresh = (start + ms(30), ms(8));
        let ready = start + ms(34);
        sample.locked(ms(5));
        sample.preparation(start, setup, refresh, ready, true);
        sample.sent(ms(6));
        assert_eq!(sample.take().phases, [5., 7., 15., 4., 6.]);
        assert_eq!(sample.take().phases, [0.; 5]);
        sample.preparation(start, setup, refresh, ready, false);
        sample.preparation(start, setup, refresh, ready, true);
        assert_eq!(sample.take().phases, [0., 17., 35., 8., 0.]);
    }

    #[test]
    fn send_parts_add_up_to_prep_send_and_a_repeated_part_accumulates() {
        let totals = Totals::default();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut laps = SendLaps::new(at(10));
        for (part, ms) in [
            (SendPart::Tiles, 11),
            (SendPart::Mips, 13),
            (SendPart::Textures, 16),
            (SendPart::Objects, 20),
            (SendPart::Pieces, 25),
            (SendPart::Buffers, 31),
            (SendPart::CopyQueue, 38),
            (SendPart::Tiles, 46),
            (SendPart::Card, 55),
        ] {
            laps.mark_at(part, at(ms));
        }
        totals.preparation(start, (start, Duration::ZERO), (at(10), Duration::ZERO), at(65), true);
        totals.send_parts(laps.finish(at(65)));
        let sample = totals.take();
        assert_eq!(sample.send_parts, [9., 2., 3., 4., 5., 6., 7., 9., 10.]);
        assert_eq!(sample.send_parts.iter().sum::<f64>(), sample.phases[3]);
        assert_eq!(totals.take().send_parts, [0.; SEND_PARTS]);
    }
}

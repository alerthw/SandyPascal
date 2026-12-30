//! Per-status timing for stream score. Each slot belongs to its status
//! array. The scheduler serializes publishers, but polls and reuse can race
//! them. Keep these generations independent of the scheduling hints.
use super::{E_PENDING, HRESULT, S_OK, score};
use std::sync::atomic::{AtomicU64, Ordering::{Acquire, AcqRel, Relaxed, Release}};

const POLLED: u64 = 1;
const PUBLISHED: u64 = 2;
const STEP: u64 = 4;
const MASK: u64 = !(STEP - 1);

#[derive(Default)]
struct Counts {
    never_polled: AtomicU64,
    recycled: AtomicU64,
    errors: AtomicU64,
    empty: AtomicU64,
}

static COUNTS: Counts = Counts {
    never_polled: AtomicU64::new(0),
    recycled: AtomicU64::new(0),
    errors: AtomicU64::new(0),
    empty: AtomicU64::new(0),
};

pub(super) fn counts() -> [u64; 4] {
    COUNTS.take()
}

impl Counts {
    fn take(&self) -> [u64; 4] {
        [&self.never_polled, &self.recycled, &self.errors, &self.empty].map(|c| c.swap(0, Relaxed))
    }

    fn published(&self, done: u64, result: HRESULT) {
        if result != S_OK {
            self.errors.fetch_add(1, Relaxed);
        } else if done == 0 {
            self.empty.fetch_add(1, Relaxed);
        }
    }

    // Only final reuse or destruction proves a published status was never
    // polled. A pending-only poll counts as a poll, but not an observation.
    fn retire(&self, state: u64, reused: bool) {
        if state == 0 { return; }
        if reused { self.recycled.fetch_add(1, Relaxed); }
        if state & (PUBLISHED | POLLED) == PUBLISHED {
            self.never_polled.fetch_add(1, Relaxed);
        }
    }
}

#[derive(Default)]
pub(super) struct Slot {
    state: AtomicU64,
    done: AtomicU64,
    published: AtomicU64,
}

pub(super) fn slots(capacity: usize) -> Box<[Slot]> {
    if !score::enabled() { return Box::default(); }
    (0..capacity).map(|_| Slot::default()).collect()
}

impl Drop for Slot {
    fn drop(&mut self) {
        COUNTS.retire(*self.state.get_mut(), false);
    }
}

impl Slot {
    pub(super) fn begin(&self) -> u64 {
        static NEXT: AtomicU64 = AtomicU64::new(STEP);
        let generation = NEXT.fetch_add(STEP, Relaxed);
        COUNTS.retire(self.state.swap(generation, AcqRel), true);
        generation
    }

    pub(super) fn generation(&self) -> u64 {
        self.state.load(Acquire) & MASK
    }

    // Called under lanes immediately before the HRESULT release store.
    // No score lock, allocation or log on the worker.
    pub(super) fn publish(&self, generation: u64, done: u64, result: HRESULT, now: impl FnOnce() -> u64) {
        if generation == 0 || self.generation() != generation { return; }
        COUNTS.published(done, result);
        self.done.store(done, Relaxed);
        self.published.store(now(), Relaxed);
        let _ = self.state.fetch_update(Release, Relaxed, |s| {
            (s & MASK == generation).then_some(s | PUBLISHED)
        });
    }

    // The generation must be sampled BEFORE the HRESULT acquire load.
    // The final CAS validates both timestamps and claims the sole sample.
    pub(super) fn poll(&self, generation: u64, result: HRESULT, now: impl FnOnce() -> u64) -> Option<(bool, [u64; 2])> {
        if generation == 0 { return None; }
        if result == E_PENDING {
            let _ = self.state.fetch_update(Relaxed, Relaxed, |s| {
                (s & MASK == generation && s & POLLED == 0).then_some(s | POLLED)
            });
            return None;
        }
        let observed = now();
        let done = self.done.load(Relaxed);
        let published = self.published.load(Relaxed);
        let state = self.state.fetch_update(AcqRel, Acquire, |s| {
            (s & MASK == generation && s & PUBLISHED != 0).then_some(0)
        }).ok()?;
        if result != S_OK || done == 0 { return None; }
        Some((state & POLLED != 0, [published.saturating_sub(done), observed.saturating_sub(published)]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn observations_split_first_ready_from_pending_and_count_only_once() {
        let slot = Slot::default();
        for pending in [false, true] {
            let g = slot.begin();
            if pending {
                for _ in 0..3 {
                    assert_eq!(slot.poll(g, E_PENDING, || unreachable!()), None);
                }
            }
            slot.publish(g, 100, S_OK, || 104);
            assert_eq!(slot.poll(g, S_OK, || 150), Some((pending, [4, 46])));
            assert_eq!(slot.poll(g, S_OK, || 160), None);
            assert_eq!(slot.generation(), 0);
        }
    }

    #[test]
    fn late_poll_cannot_clear_or_mark_the_reused_slot() {
        let slot = Slot::default();
        let first = slot.begin();
        slot.publish(first, 5, S_OK, || 10);
        assert_eq!(slot.poll(first, S_OK, || {
            let next = slot.begin();
            slot.publish(next, 20, S_OK, || 30);
            40
        }), None);
        assert_eq!(slot.poll(first, E_PENDING, || unreachable!()), None);
        slot.publish(first, 100, S_OK, || unreachable!());
        assert_eq!(slot.poll(slot.generation(), S_OK, || 48), Some((false, [10, 18])));
    }

    #[test]
    fn racing_successful_queries_claim_a_single_sample() {
        let slot = Slot::default();
        let g = slot.begin();
        slot.publish(g, 10, S_OK, || 20);
        let start = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            let poll = || slot.poll(g, S_OK, || { start.wait(); 50 });
            let peer = scope.spawn(poll);
            let samples = [poll(), peer.join().unwrap()];
            assert_eq!(samples.into_iter().flatten().collect::<Vec<_>>(), [(false, [10, 30])]);
        });
    }

    #[test]
    fn errors_and_empty_markers_never_enter_the_latency_distribution() {
        let slot = Slot::default();
        for (done, result) in [(0, S_OK), (11, super::super::END_OF_FILE)] {
            let g = slot.begin();
            slot.publish(g, done, result, || 12);
            assert_eq!(slot.poll(g, result, || 20), None);
            assert_eq!(slot.generation(), 0);
        }
    }

    #[test]
    fn retire_counts_only_unobserved_generations_and_resets_per_window() {
        let c = Counts::default();
        c.retire(0, true);
        c.retire(STEP | PUBLISHED, true);
        c.retire(STEP | PUBLISHED, false);
        c.retire(STEP | POLLED | PUBLISHED, true);
        c.retire(STEP, true);
        c.published(8, S_OK);
        c.published(0, S_OK);
        c.published(0, super::super::END_OF_FILE);
        assert_eq!(c.take(), [2, 3, 1, 1]);
        assert_eq!(c.take(), [0; 4]);
    }
}

//! What a frame's submissions slept for (`LARP_LOG_HITCH_DETAIL=1`): one line
//! for a frame in which a single list kept a submission asleep for [`TOLD`] or
//! longer. It tells a translator that had no processor from one that had that
//! much to translate: priorities help against the first and not the second.

use super::{Recording, WORKER_SLOTS, held, trace, unpack_owner};
use std::sync::atomic::{AtomicU64, Ordering::*};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The shortest sleep for one list that is told.
const TOLD: Duration = Duration::from_millis(8);

/// The processor time a thread had, and the clock it is counted by.
#[derive(Clone, Copy)]
struct Ran {
    cycles: u64,
    clock: u64,
}

/// What the translator of `slot` has run up to now.
fn ran(slot: usize) -> Option<Ran> {
    // (Not worth a wait for whoever raises it just now.)
    let handle = WORKER_SLOTS[slot].ctrl.try_lock().ok().map(|ctrl| ctrl.handle)?;
    let cycles = trace::cycles_of(handle)?;
    // SAFETY: every x86-64 processor has the counter.
    Some(Ran { cycles, clock: unsafe { core::arch::x86_64::_rdtsc() } })
}

/// A submission's sleep for one list, all its parts together.
#[derive(Clone, Copy, Default)]
struct Nap {
    list: usize,
    slept: Duration,
    /// The words still to translate when it began.
    words: u64,
    /// Whether a translator was at the list then, and whether one at it was
    /// raised before the end.
    begun: bool,
    raised: bool,
    /// While it slept: the cycles of the list's translator, of those the clock
    /// counted.
    cycles: u64,
    clock: u64,
}

impl Nap {
    /// How much of the sleep the list's translator had a processor, in percent.
    fn on_processor(&self) -> Option<u64> {
        (self.clock != 0).then(|| (100 * self.cycles / self.clock).min(100))
    }
}

/// One sleep that has begun.
pub(super) struct Sleep {
    at: Instant,
    translator: Option<(usize, Option<Ran>)>,
}

/// The sleeps of one submission. Nothing is taken down without the switch.
pub(super) struct Naps {
    on: bool,
    nap: Option<Nap>,
}

#[derive(Default)]
struct Frame {
    longest: Option<Nap>,
    lists: u32,
    slept: Duration,
    pass: Duration,
}

impl Frame {
    fn take_down(&mut self, nap: Nap) {
        self.lists += 1;
        self.slept += nap.slept;
        if self.longest.is_none_or(|longest| nap.slept > longest.slept) {
            self.longest = Some(nap);
        }
    }
}

static FRAME: Mutex<Frame> =
    Mutex::new(Frame { longest: None, lists: 0, slept: Duration::ZERO, pass: Duration::ZERO });
/// Translators raised before they had a list a submission waited for
/// ([`super::raises_early`]).
pub(super) static RAISED: AtomicU64 = AtomicU64::new(0);

impl Naps {
    pub(super) fn new() -> Self {
        Self { on: crate::host::hitch_details(), nap: None }
    }

    /// The submission is about to sleep for `rec`.
    pub(super) fn begin(&mut self, rec: &Arc<Recording>) -> Option<Sleep> {
        if !self.on {
            return None;
        }
        let list = Arc::as_ptr(rec) as usize;
        let slot = unpack_owner(rec.owner.load(Acquire)).map(|(slot, _)| slot);
        if self.nap.is_none_or(|nap| nap.list != list) {
            self.end();
            self.nap = Some(Nap { list, words: rec.remaining_work(), begun: slot.is_some(), ..Nap::default() });
        }
        Some(Sleep { at: Instant::now(), translator: slot.map(|slot| (slot, ran(slot))) })
    }

    pub(super) fn woke(&mut self, sleep: Option<Sleep>) {
        let (Some(sleep), Some(nap)) = (sleep, &mut self.nap) else { return };
        nap.slept += sleep.at.elapsed();
        if let Some((slot, before)) = sleep.translator {
            nap.raised |= WORKER_SLOTS[slot].is_boosted();
            if let (Some(before), Some(now)) = (before, ran(slot)) {
                nap.cycles += now.cycles.saturating_sub(before.cycles);
                nap.clock += now.clock.saturating_sub(before.clock);
            }
        }
    }

    fn end(&mut self) {
        if let Some(nap) = self.nap.take() {
            held(&FRAME).take_down(nap);
        }
    }
}

impl Drop for Naps {
    fn drop(&mut self) {
        self.end();
    }
}

/// The time of what every translator waits for ([`super::others_will_wait`]),
/// until it is dropped.
pub(crate) struct Pass(Option<Instant>);

impl Pass {
    pub(super) fn begin() -> Self {
        Self(crate::host::hitch_details().then(Instant::now))
    }
}

impl Drop for Pass {
    fn drop(&mut self) {
        if let Some(since) = self.0 {
            held(&FRAME).pass += since.elapsed();
        }
    }
}

/// A frame was presented.
pub(super) fn frame() {
    if !crate::host::hitch_details() {
        return;
    }
    let frame = std::mem::take(&mut *held(&FRAME));
    let raised = RAISED.swap(0, Relaxed);
    let Some(nap) = frame.longest.filter(|nap| nap.slept >= TOLD) else { return };
    let ms = |time: Duration| time.as_secs_f64() * 1e3;
    tracing::info!(
        longest_ms = format_args!("{:.1}", ms(nap.slept)),
        words = nap.words,
        begun = nap.begun,
        translator_raised = nap.raised,
        translator_ran_pct = nap.on_processor(),
        lists = frame.lists,
        all_ms = format_args!("{:.1}", ms(frame.slept)),
        heap_pass_ms = format_args!("{:.1}", ms(frame.pass)),
        raised_early = raised,
        "deferred lists: a list kept a submission of this frame asleep for long"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_keeps_its_longest_nap_and_the_sum_of_all() {
        let mut frame = Frame::default();
        for (list, ms) in [(1, 3), (2, 11), (3, 7)] {
            frame.take_down(Nap { list, slept: Duration::from_millis(ms), ..Nap::default() });
        }
        assert_eq!((frame.lists, frame.slept), (3, Duration::from_millis(21)));
        assert_eq!(frame.longest.map(|nap| nap.list), Some(2));
    }

    #[test]
    fn the_translators_share_is_told_only_when_it_was_measured() {
        let nap = |cycles, clock| Nap { cycles, clock, ..Nap::default() };
        assert_eq!(nap(0, 0).on_processor(), None);
        assert_eq!(nap(25, 100).on_processor(), Some(25));
        // (The two are not read in the same moment.)
        assert_eq!(nap(101, 100).on_processor(), Some(100));
    }

    #[test]
    fn sleeps_for_one_list_add_up_and_another_list_begins_anew() {
        let recs = [Arc::new(Recording::new(0)), Arc::new(Recording::new(0))];
        recs[0].handed_words.store(500, Release);
        let mut naps = Naps { on: true, nap: None };
        let part = Duration::from_millis(1);
        let mut last = Duration::ZERO;
        for _ in 0..2 {
            let mut sleep = naps.begin(&recs[0]);
            sleep.as_mut().unwrap().at -= part;
            naps.woke(sleep);
            let nap = naps.nap.unwrap();
            assert!(nap.slept >= last + part);
            assert_eq!((nap.words, nap.begun, nap.raised, nap.on_processor()), (500, false, false, None));
            last = nap.slept;
        }
        let sleep = naps.begin(&recs[1]);
        assert_eq!(naps.nap.unwrap().slept, Duration::ZERO);
        naps.woke(sleep);
        // Without the switch nothing is taken down, and nothing is looked at.
        let mut off = Naps { on: false, nap: None };
        let sleep = off.begin(&recs[0]);
        assert!(sleep.is_none());
        off.woke(sleep);
        assert!(off.nap.is_none());
    }
}

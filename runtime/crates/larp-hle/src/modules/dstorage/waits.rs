//! How long the title's reads wait from its Submit on, and for how much of
//! the time it has any open. The lines of [`super::readers`] say how much was
//! read, which looks the same whether the title asked for no more or got it
//! late: these say which of the two it was.
//!
//! All of it is counted where the queues' lock is held anyway, a few
//! additions a read. They are atomic only so that the lines can be written
//! without that lock.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// What the times are told apart by: the queues' classes, lowest first, and
/// the one queue of reads that a thread of the title stands still for.
const KINDS: [&str; 5] = ["low", "normal", "high", "realtime", "synchronous"];

/// That queue ([`super::score`] knows it by the same number).
const SYNCHRONOUS: u64 = 16;

pub(super) fn kind(class: usize, lane: u64) -> usize {
    if lane == SYNCHRONOUS { KINDS.len() - 1 } else { class }
}

/// Four steps to each doubling of a time, from a microsecond to two minutes:
/// a time read from them is off by an eighth at most.
const STEPS: usize = 104;

fn step(us: u64) -> usize {
    let Some(doublings) = us.checked_ilog2().filter(|&n| n >= 2) else { return us as usize };
    let quarter = us >> (doublings - 2) & 3;
    (doublings as usize * 4 - 4 + quarter as usize).min(STEPS - 1)
}

/// The shortest time of a step.
fn least(step: usize) -> u64 {
    if step < 4 { step as u64 } else { (4 + step as u64 % 4) << (step / 4 - 1) }
}

/// Times by their length.
struct Times {
    steps: [AtomicU32; STEPS],
    longest: AtomicU64,
}

/// Some times in short: how many, and in milliseconds what half of them and
/// what 95 in a hundred stayed within, and the longest.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Short {
    pub count: u64,
    pub p50: f64,
    pub p95: f64,
    pub max: f64,
}

impl Times {
    const fn new() -> Self {
        Self { steps: [const { AtomicU32::new(0) }; STEPS], longest: AtomicU64::new(0) }
    }

    fn add(&self, time: Duration) {
        let us = time.as_micros() as u64;
        self.steps[step(us)].fetch_add(1, Relaxed);
        if us > self.longest.load(Relaxed) {
            self.longest.fetch_max(us, Relaxed);
        }
    }

    /// The times since the last call.
    fn take(&self) -> Short {
        // (Most are zero, and only looking leaves them in the other
        // processors' caches.)
        let steps = self.steps.each_ref().map(|n| if n.load(Relaxed) == 0 { 0 } else { u64::from(n.swap(0, Relaxed)) });
        let longest = self.longest.swap(0, Relaxed) as f64;
        let count = steps.iter().sum::<u64>();
        let within = |percent: u64| {
            let mut left = (count * percent).div_ceil(100);
            let step = steps.iter().position(|n| {
                left = left.saturating_sub(*n);
                left == 0
            });
            let middle = step.map_or(0.0, |step| (least(step) + least(step + 1)) as f64 / 2.0);
            middle.min(longest) / 1e3
        };
        Short { count, p50: within(50), p95: within(95), max: longest / 1e3 }
    }
}

/// What is counted from one line to the next.
pub(super) struct Counts {
    /// By [`KINDS`], from Submit: until a worker took the read, until it was
    /// complete, and until the entry behind its batch said so, which is what
    /// the title looks at. (An entry with no read before it is written at
    /// Submit. Nothing waited, and it is not counted.)
    taken: [Times; KINDS.len()],
    done: [Times; KINDS.len()],
    batches: [Times; KINDS.len()],
    /// From taken to complete: with a worker, and with a helper, which runs
    /// below the title's threads and can keep a whole batch waiting.
    ran: [Times; 2],
    /// The most reads without a worker, and the most bytes of such.
    most: [AtomicU64; 2],
    /// Nanoseconds with such a read; with any not complete; and with only
    /// helpers at work and none waiting.
    spent: [AtomicU64; 3],
}

/// The counts of the title's reads.
pub(super) static COUNTS: Counts = Counts::new();

impl Counts {
    pub(super) const fn new() -> Self {
        Self {
            taken: [const { Times::new() }; KINDS.len()],
            done: [const { Times::new() }; KINDS.len()],
            batches: [const { Times::new() }; KINDS.len()],
            ran: [const { Times::new() }; 2],
            most: [const { AtomicU64::new(0) }; 2],
            spent: [const { AtomicU64::new(0) }; 3],
        }
    }

    /// A batch's entry is written, this long after its Submit.
    pub(super) fn batch(&self, kind: usize, waited: Duration) {
        self.batches[kind].add(waited);
    }

    /// The counts since the last call.
    pub(super) fn take(&self) -> Waits {
        let short = |times: &[Times; KINDS.len()]| times.each_ref().map(Times::take);
        Waits {
            taken: short(&self.taken),
            done: short(&self.done),
            batches: short(&self.batches),
            ran: self.ran.each_ref().map(Times::take),
            most: self.most.each_ref().map(|n| n.swap(0, Relaxed)),
            spent: self.spent.each_ref().map(|n| n.swap(0, Relaxed)),
        }
    }
}

/// The reads submitted and not complete. Kept under the queues' lock.
pub(super) struct Open {
    pub counts: &'static Counts,
    /// Those without a worker, and their bytes in the title's files.
    waiting: u64,
    bytes: u64,
    /// Those with a worker, and with a helper.
    running: [u64; 2],
    /// Until when their time is counted.
    until: Option<Instant>,
}

impl Open {
    pub(super) const fn new(counts: &'static Counts) -> Self {
        Self { counts, waiting: 0, bytes: 0, running: [0; 2], until: None }
    }

    /// Something changes at `now`: until then the reads were as they are.
    fn pass(&mut self, now: Instant) {
        let Some(until) = self.until.replace(now) else { return };
        let passed = now.saturating_duration_since(until).as_nanos() as u64;
        let [worker, helper] = self.running.map(|reads| reads != 0);
        let waiting = self.waiting != 0;
        let so = [waiting, waiting || worker || helper, helper && !worker && !waiting];
        for (spent, _) in self.counts.spent.iter().zip(so).filter(|&(_, so)| so) {
            spent.fetch_add(passed, Relaxed);
        }
    }

    pub(super) fn submitted(&mut self, reads: u64, bytes: u64, now: Instant) {
        self.pass(now);
        self.waiting += reads;
        self.bytes += bytes;
        for (most, n) in self.counts.most.iter().zip([self.waiting, self.bytes]) {
            most.fetch_max(n, Relaxed);
        }
    }

    /// A worker or `helper` took a read of `bytes` that had waited so long.
    pub(super) fn taken(&mut self, kind: usize, helper: bool, bytes: u64, waited: Duration, now: Instant) {
        self.left(1, bytes, now);
        self.running[usize::from(helper)] += 1;
        self.counts.taken[kind].add(waited);
    }

    /// `reads` wait for a worker no more: one has them, or their queue closed.
    pub(super) fn left(&mut self, reads: u64, bytes: u64, now: Instant) {
        self.pass(now);
        self.waiting = self.waiting.saturating_sub(reads);
        self.bytes = self.bytes.saturating_sub(bytes);
    }

    /// A read is complete, `done` after its Submit, of which it had waited so
    /// long for the worker or `helper`.
    pub(super) fn finished(&mut self, kind: usize, helper: bool, waited: Duration, done: Duration, now: Instant) {
        self.pass(now);
        let running = &mut self.running[usize::from(helper)];
        *running = running.saturating_sub(1);
        self.counts.done[kind].add(done);
        self.counts.ran[usize::from(helper)].add(done.saturating_sub(waited));
    }

    /// The reads and bytes without a worker, and the reads with one or a
    /// helper.
    #[cfg(test)]
    pub(super) fn now(&self) -> [u64; 3] {
        [self.waiting, self.bytes, self.running.iter().sum()]
    }
}

/// The counts of one line's time ([`Counts`]).
pub(super) struct Waits {
    pub taken: [Short; KINDS.len()],
    pub done: [Short; KINDS.len()],
    pub batches: [Short; KINDS.len()],
    pub ran: [Short; 2],
    pub most: [u64; 2],
    pub spent: [u64; 3],
}

impl Waits {
    /// A line for each kind of queue that had reads, to go with the workers'.
    pub(super) fn tell(&self, loading: bool, seconds: f64) {
        for (kind, name) in KINDS.iter().enumerate() {
            let [taken, done, batches] = [&self.taken, &self.done, &self.batches].map(|of| of[kind]);
            if taken.count + done.count + batches.count == 0 {
                continue;
            }
            tracing::info!(
                loading,
                queues = name,
                seconds = format_args!("{seconds:.1}"),
                reads = done.count,
                wait_p50_ms = format_args!("{:.2}", taken.p50),
                wait_p95_ms = format_args!("{:.2}", taken.p95),
                wait_max_ms = format_args!("{:.2}", taken.max),
                done_p50_ms = format_args!("{:.2}", done.p50),
                done_p95_ms = format_args!("{:.2}", done.p95),
                done_max_ms = format_args!("{:.2}", done.max),
                batches = batches.count,
                batch_p50_ms = format_args!("{:.2}", batches.p50),
                batch_p95_ms = format_args!("{:.2}", batches.p95),
                batch_max_ms = format_args!("{:.2}", batches.max),
                "dstorage: how long the reads waited"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn a_step_holds_its_times_and_none_is_wide() {
        let mut before = 0;
        for us in (0..5000).chain((13..27).flat_map(|n| [(1 << n) - 1, 1 << n, 3 << (n - 1)])) {
            let at = step(us);
            assert!(least(at) <= us && us < least(at + 1), "{us} us in step {at}");
            assert!(at < 4 || (least(at + 1) - least(at)) * 4 <= least(at), "step {at}");
            if us < 5000 {
                assert!(at == before || at == before + 1, "{us} us");
                before = at;
            }
        }
        assert_eq!(step((1 << 27) - 1), STEPS - 1);
        assert_eq!(step(u64::MAX), STEPS - 1);
    }

    #[test]
    fn half_and_95_of_a_hundred_are_told_to_an_eighth_and_the_longest_exactly() {
        let times = Times::new();
        for n in 1..=100 {
            times.add(ms(n));
        }
        let short = times.take();
        assert_eq!((short.count, short.max), (100, 100.0));
        assert!((short.p50 - 50.0).abs() <= 50.0 / 8.0, "{short:?}");
        assert!((short.p95 - 95.0).abs() <= 95.0 / 8.0, "{short:?}");
        // Each begins anew, and nothing says more than the longest did.
        assert_eq!(times.take(), Short { count: 0, p50: 0.0, p95: 0.0, max: 0.0 });
        times.add(Duration::from_micros(4100));
        assert_eq!(times.take(), Short { count: 1, p50: 4.1, p95: 4.1, max: 4.1 });
    }

    #[test]
    fn time_counts_while_a_read_has_no_worker_while_one_is_open_and_while_only_helpers_work() {
        let counts: &'static Counts = Box::leak(Box::new(Counts::new()));
        let mut open = Open::new(counts);
        let start = Instant::now();
        let at = |n: u64| start + ms(n);
        open.submitted(2, 300, at(0));
        assert_eq!(open.now(), [2, 300, 0]);
        open.taken(3, false, 100, ms(5), at(5));
        open.taken(3, true, 200, ms(7), at(7));
        assert_eq!(open.now(), [0, 0, 2]);
        open.finished(3, false, ms(5), ms(10), at(10));
        open.finished(3, true, ms(7), ms(12), at(12));
        // Nothing is open for a while, then a read goes with its queue.
        open.submitted(1, 50, at(100));
        open.left(1, 50, at(103));
        open.submitted(0, 0, at(200));
        assert_eq!(open.now(), [0, 0, 0]);
        let waits = counts.take();
        assert_eq!(waits.spent, [10_000_000, 15_000_000, 2_000_000]);
        assert_eq!(waits.most, [2, 300]);
        assert_eq!(waits.taken.map(|times| times.count), [0, 0, 0, 2, 0]);
        assert_eq!((waits.taken[3].max, waits.done[3].max), (7.0, 12.0));
        assert_eq!(waits.ran.map(|times| (times.count, times.max)), [(1, 5.0), (1, 5.0)]);
    }
}

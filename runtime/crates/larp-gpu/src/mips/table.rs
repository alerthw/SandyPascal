//! How long threads stand at the lock of the handles' table.
//!
//! Everything about a streamed texture goes through that table, so one thread
//! that keeps it holds up all the others. Each tries the lock first, which
//! costs what taking it does, and only one that finds it taken looks at the
//! clock. The periodic line tells the sums, and beside them how long the
//! worker of [`super::maintenance`] had the table, its own waits for it not
//! counted: what the others can come to stand behind.

use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard, TryLockError};
use std::time::{Duration, Instant};

/// Who stands there.
#[derive(Clone, Copy)]
#[repr(usize)]
pub(super) enum Who {
    /// The thread that submits. It passes by where it can ([`passed`]).
    Submission,
    /// The title's thread that updates its textures' residency.
    Updates,
    /// All the others: who reads, detiles and makes textures.
    Others,
}

thread_local! {
    static WHO: Cell<Who> = const { Cell::new(Who::Others) };
    /// Nanoseconds this thread stood there since it began.
    static STOOD: Cell<u64> = const { Cell::new(0) };
}

/// This thread is `who` from now on.
pub(super) fn here(who: Who) {
    WHO.set(who);
}

/// Nanoseconds this thread stood there since it began.
pub(super) fn stood() -> u64 {
    STOOD.get()
}

/// Times since the last look: how many, their nanoseconds, the longest's.
struct Times([AtomicU64; 3]);

#[derive(Debug, PartialEq)]
struct Taken {
    times: u64,
    ms: f64,
    longest_ms: f64,
}

impl Times {
    const fn new() -> Times {
        Times([const { AtomicU64::new(0) }; 3])
    }

    fn add(&self, took: Duration) {
        let [times, ns, longest] = &self.0;
        let took = took.as_nanos() as u64;
        times.fetch_add(1, Relaxed);
        ns.fetch_add(took, Relaxed);
        longest.fetch_max(took, Relaxed);
    }

    fn take(&self) -> Taken {
        let [times, ns, longest] = self.0.each_ref().map(|n| n.swap(0, Relaxed));
        Taken { times, ms: ns as f64 / 1e6, longest_ms: longest as f64 / 1e6 }
    }
}

/// By [`Who`].
static WAITS: [Times; 3] = [const { Times::new() }; 3];
static WORKER: Times = Times::new();
static PASSED: AtomicU64 = AtomicU64::new(0);

/// The submission found the table taken, and went on without it.
pub(super) fn passed() {
    PASSED.fetch_add(1, Relaxed);
}

/// How many stand there now.
static STANDING: AtomicU64 = AtomicU64::new(0);

/// How long it takes one that is woken to be there.
const WAY: Duration = Duration::from_micros(100);

/// For a thread that let go of the table and wants it back at once: those that
/// stand there go first. Who gives a lock back wakes one that waits, but does
/// not keep the lock for it: it would find it taken again and sleep on.
pub(super) fn give_way() {
    if STANDING.load(Relaxed) != 0 {
        std::thread::sleep(WAY);
    }
}

/// The worker had the table for so long.
pub(super) fn worked(took: Duration) {
    WORKER.add(took);
}

/// `take` waits for the table, which was taken.
fn stand<G>(waits: &Times, take: impl FnOnce() -> G) -> G {
    let began = Instant::now();
    STANDING.fetch_add(1, Relaxed);
    let guard = take();
    STANDING.fetch_sub(1, Relaxed);
    let took = began.elapsed();
    waits.add(took);
    STOOD.set(STOOD.get() + took.as_nanos() as u64);
    guard
}

pub(super) fn write<T>(lock: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    match lock.try_write() {
        Ok(guard) => guard,
        Err(TryLockError::Poisoned(e)) => e.into_inner(),
        Err(TryLockError::WouldBlock) => {
            stand(&WAITS[WHO.get() as usize], || lock.write().unwrap_or_else(|e| e.into_inner()))
        }
    }
}

pub(super) fn read<T>(lock: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    match lock.try_read() {
        Ok(guard) => guard,
        Err(TryLockError::Poisoned(e)) => e.into_inner(),
        Err(TryLockError::WouldBlock) => {
            stand(&WAITS[WHO.get() as usize], || lock.read().unwrap_or_else(|e| e.into_inner()))
        }
    }
}

/// The periodic line, if there is anything to tell.
pub(super) fn line() {
    let [submission, updates, others] = WAITS.each_ref().map(Times::take);
    let worker = WORKER.take();
    let passed = PASSED.swap(0, Relaxed);
    if passed == 0 && [&submission, &updates, &others, &worker].iter().all(|t| t.times == 0) {
        return;
    }
    tracing::info!(
        submission = submission.times,
        submission_ms = format_args!("{:.2}", submission.ms),
        submission_longest_ms = format_args!("{:.2}", submission.longest_ms),
        submission_passed = passed,
        updates = updates.times,
        updates_ms = format_args!("{:.2}", updates.ms),
        updates_longest_ms = format_args!("{:.2}", updates.longest_ms),
        others = others.times,
        others_ms = format_args!("{:.2}", others.ms),
        others_longest_ms = format_args!("{:.2}", others.longest_ms),
        worker = worker.times,
        worker_ms = format_args!("{:.2}", worker.ms),
        worker_longest_ms = format_args!("{:.2}", worker.longest_ms),
        "waits for the streamed textures' table"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_thread_that_finds_the_table_taken_counts() {
        let lock = RwLock::new(0);
        // (Its own thread: what it stood is counted by thread.)
        std::thread::scope(|s| {
            s.spawn(|| {
                *write(&lock) += 1;
                assert_eq!(*read(&lock), 1);
                assert_eq!(stood(), 0);
            });
        });
        for writes in [true, false] {
            // (A thread that got no processor for so long finds it free again:
            // once more, then.)
            let stands = || {
                let held = lock.write().unwrap();
                std::thread::scope(|s| {
                    let waits = s.spawn(|| {
                        if writes { drop(write(&lock)) } else { drop(read(&lock)) }
                        stood()
                    });
                    std::thread::sleep(Duration::from_millis(20));
                    drop(held);
                    waits.join().unwrap() > 0
                })
            };
            assert!((0..100).any(|_| stands()), "{writes}");
        }
    }

    #[test]
    fn times_add_up_and_the_next_line_starts_from_nothing() {
        let times = Times::new();
        for ms in [2, 5, 1] {
            times.add(Duration::from_millis(ms));
        }
        assert_eq!(times.take(), Taken { times: 3, ms: 8.0, longest_ms: 5.0 });
        assert_eq!(times.take(), Taken { times: 0, ms: 0.0, longest_ms: 0.0 });
    }

    #[test]
    fn a_table_somebody_panicked_with_is_still_a_table() {
        let lock = RwLock::new(7);
        std::thread::scope(|s| {
            let panics = s.spawn(|| {
                let _held = lock.write().unwrap();
                std::panic::resume_unwind(Box::new(()));
            });
            assert!(panics.join().is_err());
        });
        assert!(lock.is_poisoned());
        assert_eq!(*read(&lock), 7);
        assert_eq!(*write(&lock), 7);
    }
}

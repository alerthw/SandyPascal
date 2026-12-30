//! A helper runs below the title's threads, because what it reads is meant to
//! be extra. But the title takes what it streams in the order it asked for
//! it: a read that a helper has begun and cannot go on with holds up all that
//! comes after it. While the title and other programs keep the processors
//! full, a thread below them gets none until Windows takes pity on it, after
//! four seconds or so, and for so long nothing new appears in the world.
//!
//! So a worker that finds nothing left to take lends the helpers still at a
//! read the priority of the title's threads until that read is complete: with
//! nothing else waiting it is no longer extra.
//!
//! And a helper is below them only while it sleeps, reads and decodes, not
//! where it wants a lock. Whoever gives a lock back wakes the first of those
//! that wait for it and no more: they sleep on until that one has had its
//! turn, though the lock is free. Were it a helper without a processor, a
//! worker behind it could not say that its read is complete.
//!
//! `LARP_SMOOTH_LOADING=0` leaves the helpers below throughout.

use super::Lanes;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Condvar, MutexGuard, Once, OnceLock};
use std::thread::Thread;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::Threading::{
    GetCurrentThreadId, OpenThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL, THREAD_SET_LIMITED_INFORMATION,
};

/// What is lent: a turn among the title's threads, not a place before them.
/// The thread that sends a frame and the list it waits for run above this.
pub(super) const PRIORITY: i32 = THREAD_PRIORITY_ABOVE_NORMAL;

/// How long a worker relies on a loan. A helper that lowers itself just as it
/// is lent a priority can undo that, and lose its processor before it finds
/// out; and who lends can lose its own before it has done so. So with the read
/// still not complete it is lent once more.
const AGAIN: Duration = Duration::from_millis(10);

/// Where the workers sleep until there may be something to take: at the
/// [`Condvar`] this stands for. The helpers sleep on their own (`park`), since
/// who wakes at a [`Condvar`] wants its lock at once, at whatever priority it
/// fell asleep with.
pub(super) struct Work {
    workers: Condvar,
    helpers: [OnceLock<Thread>; 2],
}

impl std::ops::Deref for Work {
    type Target = Condvar;

    fn deref(&self) -> &Condvar {
        &self.workers
    }
}

impl Work {
    pub(super) const fn new() -> Self {
        Self { workers: Condvar::new(), helpers: [const { OnceLock::new() }; 2] }
    }

    /// Whether [`Self::notify_all`] ends this helper's `park` from now on.
    pub(super) fn join(&self) -> bool {
        self.helpers.iter().any(|free| free.set(std::thread::current()).is_ok())
    }

    /// A worker's sleep until there may be something to take. One that
    /// `lends` looks again after a while if a helper is still at a read.
    pub(super) fn sleep<'a>(&self, lanes: MutexGuard<'a, Lanes>, lends: bool) -> MutexGuard<'a, Lanes> {
        if lends && lanes.helping.any() {
            return self.workers.wait_timeout(lanes, AGAIN).unwrap_or_else(|e| e.into_inner()).0;
        }
        self.workers.wait(lanes).unwrap_or_else(|e| e.into_inner())
    }

    /// Wakes the workers and the helpers.
    pub(super) fn notify_all(&self) {
        self.workers.notify_all();
        self.helpers.iter().filter_map(OnceLock::get).for_each(Thread::unpark);
    }
}

/// A helper's thread, as the other workers see it.
pub(super) struct Helper {
    thread: usize,
    /// Another thread set its priority, which it has not made up for yet.
    raised: AtomicBool,
}

impl Helper {
    /// This thread, which must be one that never ends: neither does this.
    pub(super) fn here() -> Option<&'static Self> {
        // SAFETY: opens this thread itself, to set its priority and no more.
        let thread = unsafe { OpenThread(THREAD_SET_LIMITED_INFORMATION, 0, GetCurrentThreadId()) };
        if thread.is_null() {
            let error = std::io::Error::last_os_error();
            tracing::warn!(%error, "dstorage: nobody can lend this helper a priority");
            return None;
        }
        Some(Box::leak(Box::new(Self { thread: thread as usize, raised: AtomicBool::new(false) })))
    }

    fn raise(&self) {
        // It may be setting a priority of its own right now. Told before, it
        // finds out that this undid ours ([`Self::raised`]); told after, it
        // finds out that ours came last, and lowers itself after this read
        // or, at worst, after the next ([`Self::settle`]). (Unless it has no
        // processor to find out with: [`AGAIN`].)
        self.raised.store(true, SeqCst);
        // SAFETY: a handle that stays open, of a thread that never ends.
        if unsafe { SetThreadPriority(self.thread as HANDLE, PRIORITY) } == 0 {
            let error = std::io::Error::last_os_error();
            static SAID: Once = Once::new();
            SAID.call_once(|| tracing::warn!(%error, "dstorage: lending a helper a priority failed (said once)"));
        }
        self.raised.store(true, SeqCst);
    }

    /// For the helper: whether another thread set its priority.
    pub(super) fn raised(&self) -> bool {
        self.raised.load(SeqCst)
    }

    /// The same, for the last time: it sets its own now.
    pub(super) fn settle(&self) -> bool {
        self.raised() && self.raised.swap(false, SeqCst)
    }
}

/// A helper's read that is not complete.
struct Read {
    helper: &'static Helper,
    seq: u64,
    /// When it was last lent a priority.
    lent: Option<Instant>,
}

/// Those reads, of two helpers at most. Kept under the queues' lock.
#[derive(Default)]
pub(super) struct Helping([Option<Read>; 2]);

impl Helping {
    pub(super) fn begins(&mut self, helper: &'static Helper, seq: u64) {
        if let Some(free) = self.0.iter_mut().find(|read| read.is_none()) {
            *free = Some(Read { helper, seq, lent: None });
        }
    }

    pub(super) fn ends(&mut self, seq: u64) {
        for read in &mut self.0 {
            read.take_if(|read| read.seq == seq);
        }
    }

    fn any(&self) -> bool {
        self.0.iter().any(Option::is_some)
    }

    /// For a worker that found nothing left to take: the helpers it lends its
    /// priority to, each once a read, and once more where that did not help
    /// in time ([`AGAIN`]).
    pub(super) fn lend(&mut self, now: Instant) -> Loans {
        let due = |lent: Instant| now.saturating_duration_since(lent) >= AGAIN;
        Loans(self.0.each_mut().map(|read| {
            let read = read.as_mut().filter(|read| read.lent.is_none_or(due))?;
            Some((read.helper, read.lent.replace(now).is_none()))
        }))
    }
}

/// Helpers to raise, once the queues' lock is given back: one of them may
/// take this thread's processor on the spot, and then want that lock. With
/// each, whether it is the first time for its read.
#[must_use]
pub(super) struct Loans([Option<(&'static Helper, bool)>; 2]);

impl Loans {
    pub(super) fn any(&self) -> bool {
        self.0.iter().any(Option::is_some)
    }

    pub(super) fn give(self) {
        for (helper, first) in self.0.into_iter().flatten() {
            helper.raise();
            if first {
                super::readers::lent();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};

    fn nobody() -> &'static Helper {
        Box::leak(Box::new(Helper { thread: 0, raised: AtomicBool::new(false) }))
    }

    #[test]
    fn a_helper_is_lent_to_once_a_read_and_again_where_that_did_not_help() {
        let (first, second) = (nobody(), nobody());
        let whom = |loans: Loans| loans.0.map(|loan| loan.map(|(h, new)| (if std::ptr::eq(h, first) { 1 } else { 2 }, new)));
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut helping = Helping::default();
        assert!(!helping.any() && !helping.lend(at(0)).any());
        helping.begins(first, 10);
        assert!(helping.any());
        assert_eq!(whom(helping.lend(at(0))), [Some((1, true)), None]);
        helping.begins(second, 11);
        assert_eq!(whom(helping.lend(at(4))), [None, Some((2, true))]);
        assert!(!helping.lend(at(9)).any());
        // Both are still at it.
        assert_eq!(whom(helping.lend(at(10))), [Some((1, false)), None]);
        assert_eq!(whom(helping.lend(at(19))), [None, Some((2, false))]);
        assert_eq!(whom(helping.lend(at(20))), [Some((1, false)), None]);
        // Its next read is another matter.
        helping.ends(10);
        helping.begins(first, 12);
        assert_eq!(whom(helping.lend(at(21))), [Some((1, true)), None]);
        helping.ends(11);
        helping.ends(12);
        assert!(!helping.any() && !helping.lend(at(99)).any());
    }

    #[test]
    fn a_loan_counts_whichever_thread_sets_the_priority_last() {
        std::thread::spawn(|| {
            // SAFETY: the pseudo-handle denotes the isolated test thread.
            let priority = || unsafe { GetThreadPriority(GetCurrentThread()) };
            // SAFETY: as above.
            let lower = || assert_ne!(unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) }, 0);
            lower();
            let helper = Helper::here().unwrap();
            assert!(!helper.raised() && !helper.settle());
            helper.raise();
            assert_eq!(priority(), PRIORITY);
            // The helper sets its own for the read it has just begun, and
            // sees what it undid. That it was raised stays known until then.
            lower();
            assert!(helper.raised() && helper.raised());
            assert!(helper.settle());
            assert!(!helper.raised() && !helper.settle());
        }).join().unwrap();
    }
}

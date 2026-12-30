//! A thread that runs below the title's threads, while it has something they
//! need.
//!
//! On full processors a thread below the others loses its processor the moment
//! any of them is ready, in the middle of a lock as well, and gets it back
//! late: after tens of milliseconds, after four seconds at worst. For so long
//! nobody else gets the lock. It is no better while it only stands in line for
//! it: who gives a lock back wakes the first of those that wait and no more,
//! and the others sleep on until that one has had its turn.
//!
//! So it is lent a priority from just before it takes the lock until it has
//! let go, and no longer: the processors are the title's.
//!
//! `LARP_SMOOTH_LOCKS=0` leaves such a thread below throughout.

use std::marker::PhantomData;
use std::sync::Once;

use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL};

use crate::live::{Live, on};

/// What is lent: a turn among the title's threads, not a place before them.
/// The threads that send a frame run above this.
const PRIORITY: i32 = THREAD_PRIORITY_ABOVE_NORMAL;

/// A priority lent to this thread, until this is dropped. What is made first
/// is dropped last: so it is made before the lock is taken.
pub(crate) struct Lent {
    /// The thread's own priority.
    own: i32,
    /// Nobody but the thread itself can give it back.
    here: PhantomData<*const ()>,
}

impl Lent {
    /// For this thread, whose own priority is `own`. `None`: it stays there.
    pub(crate) fn here(own: i32) -> Option<Self> {
        (on(Live::Locks) && set(PRIORITY)).then_some(Self { own, here: PhantomData })
    }
}

impl Drop for Lent {
    fn drop(&mut self) {
        set(self.own);
    }
}

/// Gives this thread a priority: whether it has it.
fn set(priority: i32) -> bool {
    // SAFETY: this thread's pseudo-handle.
    if unsafe { SetThreadPriority(GetCurrentThread(), priority) } != 0 {
        return true;
    }
    let error = std::io::Error::last_os_error();
    static SAID: Once = Once::new();
    SAID.call_once(|| tracing::warn!(%error, priority, "a background thread's priority could not be set (said once)"));
    false
}

#[cfg(test)]
mod tests {
    use windows_sys::Win32::System::Threading::{GetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};

    use super::*;

    #[test]
    fn a_thread_below_is_lent_a_priority_and_gives_it_back_whatever_the_switch_says_by_then() {
        const OWN: i32 = THREAD_PRIORITY_BELOW_NORMAL;
        // (The priorities are a thread's own: not the test runner's.)
        std::thread::spawn(|| {
            // SAFETY: this thread's pseudo-handle.
            let has = || unsafe { GetThreadPriority(GetCurrentThread()) };
            assert!(set(OWN));
            crate::live::set(Live::Locks, false);
            assert!(Lent::here(OWN).is_none());
            assert_eq!(has(), OWN);
            crate::live::set(Live::Locks, true);
            for flipped in [false, true] {
                let lent = Lent::here(OWN);
                assert!(lent.is_some());
                assert_eq!(has(), PRIORITY);
                crate::live::set(Live::Locks, !flipped);
                drop(lent);
                assert_eq!(has(), OWN);
                crate::live::set(Live::Locks, true);
            }
            // It gives it back before the thread goes on with anything else.
            let panicked = std::panic::catch_unwind(|| {
                let _lent = Lent::here(OWN);
                std::panic::resume_unwind(Box::new(()));
            });
            assert!(panicked.is_err());
            assert_eq!(has(), OWN);
        })
        .join()
        .unwrap();
    }
}

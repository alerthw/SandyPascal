//! Indirect budget zeroing policy (`LARP_BUDGET_ZERO_AT_CLOSE`).
//!
//! Ported/adapted from recompdev/tequila 2dc2158 (GPL-3.0-or-later), originally
//! from larp-more-better v0.6.3 `crates/larp-gpu/src/host/bubbles.rs`, via
//! DanShag/deVIant-2 007b08a (GPL-3.0).
//!
//! Each host list that clamps indirect work charges a small budget buffer in
//! the card's memory (`HostList::budget`). It used to be zeroed at the first
//! clamp of every recording: `COMMON -> COPY_DEST`, `WriteBufferImmediate`,
//! `COPY_DEST -> UNORDERED_ACCESS`, a barrier pair near the start of the
//! list that drains the pipe before its first draw or dispatch (the "list
//! start, before a draw or dispatch" GPU bubble). With the switch on, a list
//! that was submitted before zeroes the words at its *close* instead, after
//! the mapped copy has taken them, and leaves the buffer `COMMON`. Its next
//! recording then records no barrier at all: the first clamp's dispatch
//! promotes the buffer implicitly (buffers promote from `COMMON` to any
//! state), and [`HostList::budget_charged`](crate::host::HostList) notes it.
//!
//! On (default) unless `LARP_BUDGET_ZERO_AT_CLOSE=0` / `off`.

use std::sync::OnceLock;

/// The budget words a list's card copy holds: word 0 the budget spent,
/// 1-2 mesh notes, 3-4 gather notes, 5-6 clamp notes, 7-9 the record check
/// (`crate::indirect::record_check`).
pub(crate) const BUDGET_WORDS: usize = 10;

/// [`HostList`](crate::host::HostList)'s per-recording state of its card
/// budget: still `COMMON` (primed and not yet charged by any clamp), or in
/// `UNORDERED_ACCESS` (zeroed at begin, or promoted by a charging dispatch).
pub(crate) const STATE_COMMON: u8 = 0;
pub(crate) const STATE_UAV: u8 = 1;

/// Whether lists zero their card budget at close (see the module notes).
pub(crate) fn budget_zero_at_close() -> bool {
    #[cfg(test)]
    if let Some(on) = BUDGET_ZERO_AT_CLOSE_OVERRIDE.with(std::cell::Cell::get) {
        return on;
    }
    static ENABLED: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::env_bool(
        &ENABLED,
        "LARP_BUDGET_ZERO_AT_CLOSE",
        "indirect budget zeroed at list close",
    )
}

#[cfg(test)]
thread_local! {
    static BUDGET_ZERO_AT_CLOSE_OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Runs `f` with [`budget_zero_at_close`] forced to `on` on this thread.
#[cfg(test)]
pub(crate) fn with_budget_zero_at_close<R>(on: bool, f: impl FnOnce() -> R) -> R {
    struct Restore(Option<bool>);
    impl Drop for Restore {
        fn drop(&mut self) {
            BUDGET_ZERO_AT_CLOSE_OVERRIDE.with(|cell| cell.set(self.0));
        }
    }
    let _restore = Restore(BUDGET_ZERO_AT_CLOSE_OVERRIDE.with(|cell| cell.replace(Some(on))));
    f()
}

/// Whether a recording zeroes its card budget at its first use: always,
/// unless zeroing at close is on and the list's last submitted recording
/// left the words zeroed (`previously_submitted`, the list's "primed" flag).
pub(crate) fn zero_at_begin(zero_at_close: bool, previously_submitted: bool) -> bool {
    !zero_at_close || !previously_submitted
}

/// What a list's close does with its card budget.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Close {
    /// The budget was not used by this recording: nothing.
    Untouched,
    /// Primed and never charged: still `COMMON` and still zeroed. Nothing
    /// is recorded; the list stays primed exactly when it was.
    KeepPrimed,
    /// Charged (in `UNORDERED_ACCESS`): the mapped copy takes the words if
    /// there is one, then back to `COMMON`, zeroed first when `zero`.
    Out { zero: bool },
}

/// [`Close`] for a recording: whether it used the budget (`zeroed`), the
/// budget's state, and whether zeroing at close is on.
pub(crate) fn at_close(zeroed: bool, state: u8, zero_at_close: bool) -> Close {
    if !zeroed {
        Close::Untouched
    } else if state == STATE_COMMON {
        Close::KeepPrimed
    } else {
        Close::Out {
            zero: zero_at_close,
        }
    }
}

/// Whether a list whose recording closed as `close` leaves the card budget
/// zeroed for its next recording, given whether it was primed before.
pub(crate) fn leaves_zeroed(close: Close, zero_at_close: bool, primed: bool) -> bool {
    match close {
        Close::Untouched => primed,
        Close::KeepPrimed => zero_at_close && primed,
        Close::Out { zero } => zero,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_use_zeros_even_when_zeroing_at_close_is_enabled() {
        assert!(zero_at_begin(true, false));
    }

    #[test]
    fn only_a_submitted_close_enables_transition_only_recording() {
        assert!(!zero_at_begin(true, true));
        assert!(zero_at_begin(false, true));
        assert!(zero_at_begin(false, false));
    }

    #[test]
    fn close_records_nothing_for_an_unused_or_uncharged_budget() {
        assert_eq!(at_close(false, STATE_UAV, true), Close::Untouched);
        assert_eq!(at_close(false, STATE_COMMON, false), Close::Untouched);
        assert_eq!(at_close(true, STATE_COMMON, true), Close::KeepPrimed);
        assert_eq!(at_close(true, STATE_UAV, true), Close::Out { zero: true });
        assert_eq!(at_close(true, STATE_UAV, false), Close::Out { zero: false });
    }

    #[test]
    fn primed_state_survives_only_zeroed_closes() {
        assert!(leaves_zeroed(Close::Out { zero: true }, true, false));
        assert!(!leaves_zeroed(Close::Out { zero: false }, false, true));
        assert!(leaves_zeroed(Close::KeepPrimed, true, true));
        assert!(!leaves_zeroed(Close::KeepPrimed, true, false));
        assert!(!leaves_zeroed(Close::KeepPrimed, false, true));
        assert!(leaves_zeroed(Close::Untouched, true, true));
        assert!(!leaves_zeroed(Close::Untouched, true, false));
    }

    #[test]
    fn a_steady_state_list_alternates_zero_free_begins() {
        let mut primed = false;
        for round in 0..4 {
            let begin = zero_at_begin(true, primed);
            assert_eq!(begin, round == 0);
            let state = if begin { STATE_UAV } else { STATE_COMMON };
            let state = state.max(STATE_UAV);
            primed = leaves_zeroed(at_close(true, state, true), true, primed);
            assert!(primed);
        }
    }

    #[test]
    fn skipped_submissions_never_publish_a_speculative_zero() {
        for policy in [false, true] {
            for mut sequence in 0..4usize.pow(5) {
                let mut primed = false;
                let mut card_zero = false;
                for _ in 0..5 {
                    let action = sequence % 4;
                    sequence /= 4;
                    let begin = zero_at_begin(policy, primed);
                    assert!(begin || card_zero);
                    let used = action != 1;
                    let charged = action == 3;
                    let state = if begin || charged { STATE_UAV } else { STATE_COMMON };
                    let close = at_close(used, state, policy);
                    if action == 0 {
                        continue;
                    }
                    if used && (begin || charged) {
                        card_zero = policy;
                    }
                    primed = leaves_zeroed(close, policy, primed);
                    assert_eq!(primed, card_zero);
                }
            }
        }
    }

    #[test]
    fn override_is_scoped_to_the_closure() {
        let outer = budget_zero_at_close();
        with_budget_zero_at_close(!outer, || assert_eq!(budget_zero_at_close(), !outer));
        assert_eq!(budget_zero_at_close(), outer);
    }
}

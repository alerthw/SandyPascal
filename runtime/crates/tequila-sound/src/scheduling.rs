//! The mixer's thread under Windows' "Pro Audio" (MMCSS), so that a busy processor does not make the sound crackle.
//!
//! The engine asks for the highest usual priority for it, and that is how it is known here: by its first look at a voice. `LARP_AUDIO_MMCSS=0` leaves it at
//! that; `LARP_AUDIO_PRIO=<number>` is another priority, `LARP_AUDIO_MIXER_DEMOTE=1` a little above the usual one, both without "Pro Audio".
//!
//! The threads that decode are there only if the player asks for it (`LARP_AUDIO_REALTIME=1`, "Real-time audio"): on a processor with few cores, or with
//! two kinds of them, they can hold up the game's own. They then stand a step below the mixer, as in COROQ 1.5.1 (rad:z4UZCHMaBaq3yLXwHoG1q5DXVQL5U,
//! `coroq-hle/src/modules/media/realtime_host.rs`, GPL-3.0-or-later). COROQ leaves the mixer out too unless it is asked for; here it has been in
//! since before that choice, and stays.
//!
//! What is under "Pro Audio" goes before every thread of the game's, whatever its priority. With up to 16 logical processors only the first of the
//! threads that decode goes there, so that a burst of sounds never takes three cores from the engine's main and recording threads at once; the others
//! keep their usual priority (`LARP_PC_AUDIO_OPT=0`: all of them go).
//!
//! From Tequila's `larp-hle/src/modules/audio/scheduling.rs` (GPL-3.0-or-later).
use std::cell::Cell;

use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Threading::{
    AVRT_PRIORITY, AVRT_PRIORITY_CRITICAL, AVRT_PRIORITY_HIGH, AvSetMmThreadCharacteristicsW, AvSetMmThreadPriority, GetCurrentThread, GetThreadPriority, SetThreadPriority, THREAD_PRIORITY, THREAD_PRIORITY_ABOVE_NORMAL,
    THREAD_PRIORITY_TIME_CRITICAL,
};
use windows::core::w;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Policy {
    priority: i32,
    pro_audio: bool,
}

/// What becomes of a thread with the priority `now`; `None` for one that is not the mixer's.
fn policy(now: i32, priority: Option<&str>, demote: Option<&str>, mmcss: Option<&str>) -> Option<Policy> {
    if now != THREAD_PRIORITY_TIME_CRITICAL.0 {
        return None;
    }
    let explicit = priority.and_then(|s| s.trim().parse().ok());
    let demote = demote.is_some_and(|s| s.trim() == "1");
    let off = mmcss.is_some_and(|s| ["0", "off", "false", "no"].iter().any(|no| s.trim().eq_ignore_ascii_case(no)));
    let priority = explicit.unwrap_or(if demote { THREAD_PRIORITY_ABOVE_NORMAL.0 } else { now });
    Some(Policy { priority, pro_audio: !demote && explicit.is_none() && !off })
}

/// Puts the calling thread under "Pro Audio", for as long as it lives: Windows takes it out at its end. `rank`: where it stands among those there; none:
/// where Windows puts it.
fn join(rank: Option<AVRT_PRIORITY>) -> windows::core::Result<()> {
    // SAFETY: the name of a class, and room for its number.
    let class: HANDLE = unsafe { AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut 0) }?;
    if let Some(rank) = rank {
        // SAFETY: what the call above gave to this thread.
        if let Err(e) = unsafe { AvSetMmThreadPriority(class, rank) } {
            once!(info, "sound: Windows ranks the threads under Pro Audio by itself: {e}");
        }
    }
    Ok(())
}

/// Up to so many logical processors (eight cores with two each) there is room for one decoder under "Pro Audio" beside the mixer.
const FEW: usize = 16;

/// How many of the threads that decode may go under "Pro Audio".
fn decoders_there(processors: usize, optimized: bool) -> usize {
    if optimized && processors <= FEW { 1 } else { usize::MAX }
}

/// Whether the thread `n` (from 1) of those that decode goes under "Pro Audio": if it is asked for, unless a priority was (`asked`), and `most` do.
fn decoder_joins(realtime: bool, asked: bool, n: usize, most: usize) -> bool {
    realtime && !asked && n <= most
}

/// The calling thread is number `n` (from 1) of those that decode, and begins. `asked`: its priority was asked for by a variable.
pub fn decoder_is_here(n: usize, asked: bool) {
    let processors = std::thread::available_parallelism().map_or(4, |n| n.get());
    let most = decoders_there(processors, crate::choice::optimized());
    if !decoder_joins(crate::choice::realtime(), asked, n, most) {
        return;
    }
    match join(Some(AVRT_PRIORITY_HIGH)) {
        Ok(()) if most == 1 => once!(info, "sound: one decoding thread is under Windows' Pro Audio, for {processors} processors (LARP_AUDIO_REALTIME)"),
        Ok(()) => once!(info, "sound: the decoding threads are under Windows' Pro Audio (LARP_AUDIO_REALTIME)"),
        Err(e) => once!(warn, "sound: a decoding thread keeps its own priority, Windows has no Pro Audio for it: {e}"),
    }
}

/// The engine's mixer is here, on its own thread: the first time on each thread, that is seen to.
pub fn mixer_is_here() {
    thread_local!(static SEEN: Cell<bool> = const { Cell::new(false) });
    if SEEN.replace(true) {
        return;
    }
    // SAFETY: this thread's own handle.
    let now = unsafe { GetThreadPriority(GetCurrentThread()) };
    let said = |name| std::env::var(name).ok();
    let (priority, demote, mmcss) = (said("LARP_AUDIO_PRIO"), said("LARP_AUDIO_MIXER_DEMOTE"), said("LARP_AUDIO_MMCSS"));
    let Some(policy) = policy(now, priority.as_deref(), demote.as_deref(), mmcss.as_deref()) else { return };
    // SAFETY: as above.
    let set = policy.priority == now || unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY(policy.priority)) }.is_ok();
    // (Above the decoders, if they are there too.)
    let rank = crate::choice::realtime().then_some(AVRT_PRIORITY_CRITICAL);
    match policy.pro_audio.then(|| join(rank)) {
        Some(Ok(())) => tracing::info!("sound: the mixer's thread is under Windows' Pro Audio"),
        Some(Err(e)) => tracing::warn!("sound: the mixer's thread keeps its own priority, Windows has no Pro Audio for it: {e}"),
        None => tracing::info!("sound: the mixer's thread has the priority {} (set: {set}), not Pro Audio", policy.priority),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_mixers_thread_goes_under_pro_audio() {
        assert_eq!(policy(15, None, None, None), Some(Policy { priority: 15, pro_audio: true }));
        assert_eq!(policy(15, None, Some("0"), Some("1")), Some(Policy { priority: 15, pro_audio: true }));
        assert_eq!(policy(2, None, None, None), None);
    }

    #[test]
    fn a_priority_that_was_asked_for_leaves_pro_audio_out() {
        assert_eq!(policy(15, None, Some("1"), None), Some(Policy { priority: 1, pro_audio: false }));
        assert_eq!(policy(15, Some("0"), Some("1"), None), Some(Policy { priority: 0, pro_audio: false }));
        assert_eq!(policy(15, Some("invalid"), None, None), Some(Policy { priority: 15, pro_audio: true }));
        for off in ["0", "off", "FALSE", " no "] {
            assert_eq!(policy(15, None, None, Some(off)), Some(Policy { priority: 15, pro_audio: false }));
        }
    }

    #[test]
    fn decoders_go_there_only_if_that_is_asked_for() {
        assert_eq!([(false, false), (false, true), (true, true), (true, false)].map(|(on, asked)| decoder_joins(on, asked, 1, 1)), [false, false, false, true]);
        std::thread::spawn(|| {
            join(Some(AVRT_PRIORITY_HIGH)).unwrap();
            decoder_is_here(1, false);
        })
        .join()
        .unwrap();
    }

    #[test]
    fn on_few_processors_only_one_decoder_goes_before_the_game() {
        let go = |processors, optimized| (1..=3).filter(|&n| decoder_joins(true, false, n, decoders_there(processors, optimized))).count();
        // Six and eight cores, with one and two threads each; then more; then as before.
        assert_eq!([6, 8, 12, 16, 24, 32].map(|processors| go(processors, true)), [1, 1, 1, 1, 3, 3]);
        assert_eq!([6, 16, 32].map(|processors| go(processors, false)), [3; 3]);
    }

    #[test]
    fn windows_takes_a_thread_into_the_class() {
        std::thread::spawn(|| {
            // SAFETY: this thread's own handle, the name of a class and room for its number.
            unsafe {
                SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL).unwrap();
                mixer_is_here();
                assert_eq!(GetThreadPriority(GetCurrentThread()), THREAD_PRIORITY_TIME_CRITICAL.0);
            }
        })
        .join()
        .unwrap();
    }
}

//! What the player chose for the sound: where it goes, how loud, for which loudspeakers, how far ahead it is decoded, and how its threads run.
//!
//! The program around calls the `set_` functions with what its settings say, before the engine begins and whenever something is changed. Everything
//! at its default leaves the way out to Windows exactly as the engine makes it: only another choice brings [`crate::proxy`] and [`crate::level`] in.
//!
//! The choices, their words and what they do are those of COROQ 1.5.1 (rad:z4UZCHMaBaq3yLXwHoG1q5DXVQL5U, `coroq-hle/src/modules/media/`,
//! GPL-3.0-or-later).
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering::Relaxed};

use crate::{endpoint, level, lock};

/// Whether the savings of processor time in here and around the films (`system/skip.rs`) are on. `LARP_PC_AUDIO_OPT=0`: all as it was before them.
pub fn optimized() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| optimized_with(std::env::var("LARP_PC_AUDIO_OPT").ok().as_deref()))
}

fn optimized_with(value: Option<&str>) -> bool {
    !value.is_some_and(|v| ["0", "off", "false", "no"].iter().any(|no| v.trim().eq_ignore_ascii_case(no)))
}

/// The loudspeakers the engine mixes for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Speakers {
    /// As many as the output has.
    #[default]
    Auto,
    Stereo,
    Surround51,
    Surround71,
}

impl Speakers {
    /// How many channels the output is said to have.
    pub(crate) fn channels(self) -> Option<u16> {
        match self {
            Speakers::Auto => None,
            Speakers::Stereo => Some(2),
            Speakers::Surround51 => Some(6),
            Speakers::Surround71 => Some(8),
        }
    }
}

/// How much of every wave is decoded ahead of the engine's own ring.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum Latency {
    #[default]
    Auto,
    Low,
    /// Four frames more, 43 ms, against crackling while the processor is busy.
    Safe,
}

/// An output by Windows' name for it, and the name people see.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Output {
    pub id: String,
    pub name: String,
}

struct Chosen {
    output: Option<Output>,
    speakers: Speakers,
}

static CHOSEN: Mutex<Chosen> = Mutex::new(Chosen { output: None, speakers: Speakers::Auto });
/// In hundredths.
static VOLUME: AtomicU8 = AtomicU8::new(100);
static MUTE: AtomicBool = AtomicBool::new(false);
static LATENCY: AtomicU8 = AtomicU8::new(Latency::Auto as u8);
static REALTIME: AtomicBool = AtomicBool::new(false);

/// Plays on this output; none: on the one Windows names. While the chosen one is not there, or does not play the game's sound, Windows' is taken, and
/// the sound goes to it as soon as it can. The change cuts the sound for about a second.
pub fn set_output(output: Option<Output>) {
    let same = |a: &Option<Output>, b: &Option<Output>| match (a, b) {
        (Some(a), Some(b)) => a.id.eq_ignore_ascii_case(&b.id),
        (a, b) => a.is_none() && b.is_none(),
    };
    let before = std::mem::replace(&mut lock(&CHOSEN).output, output.clone());
    if !same(&before, &output) {
        tracing::info!("sound: the player's output is {}", output.map_or("the one Windows names".into(), |output| output.name));
        endpoint::begin_anew();
    }
}

pub(crate) fn output() -> Option<Output> {
    lock(&CHOSEN).output.clone()
}

/// Mixes for these loudspeakers, whatever the output has. The change cuts the sound for about a second.
pub fn set_speakers(speakers: Speakers) {
    if std::mem::replace(&mut lock(&CHOSEN).speakers, speakers) != speakers {
        tracing::info!("sound: mixed for {speakers:?} loudspeakers");
        endpoint::begin_anew();
    }
}

pub(crate) fn speakers() -> Speakers {
    lock(&CHOSEN).speakers
}

/// How loud the game is, in hundredths, at once.
pub fn set_volume(hundredths: u8) {
    if VOLUME.swap(hundredths.min(100), Relaxed) != hundredths.min(100) {
        level::changed();
    }
}

pub(crate) fn volume() -> u8 {
    VOLUME.load(Relaxed)
}

/// Whether the game is silent while another program's window is in front, at once.
pub fn set_mute_in_background(on: bool) {
    if MUTE.swap(on, Relaxed) != on {
        level::changed();
    }
}

pub(crate) fn mutes_in_background() -> bool {
    MUTE.load(Relaxed)
}

/// How far ahead waves are decoded, at once.
pub fn set_latency(latency: Latency) {
    LATENCY.store(latency as u8, Relaxed);
}

pub(crate) fn latency() -> Latency {
    match LATENCY.load(Relaxed) {
        1 => Latency::Low,
        2 => Latency::Safe,
        _ => Latency::Auto,
    }
}

/// Whether the threads that decode go under Windows' "Pro Audio" too ([`crate::scheduling`]). They ask once, when they begin.
pub fn set_realtime(on: bool) {
    REALTIME.store(on, Relaxed);
}

pub(crate) fn realtime() -> bool {
    REALTIME.load(Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_savings_are_on_unless_they_are_turned_off() {
        assert!([None, Some(""), Some("1"), Some("nonsense")].into_iter().all(optimized_with));
        assert!(!["0", " off ", "FALSE", "no"].into_iter().any(|v| optimized_with(Some(v))));
    }

    #[test]
    fn everything_is_as_the_engine_has_it_until_something_is_chosen() {
        assert_eq!((output(), speakers(), volume(), mutes_in_background()), (None, Speakers::Auto, 100, false));
        assert!(!realtime(), "off by default");
        assert_eq!([Speakers::Auto, Speakers::Stereo, Speakers::Surround51, Speakers::Surround71].map(Speakers::channels), [None, Some(2), Some(6), Some(8)]);
        // (Nothing else in these tests goes by it.)
        for one in [Latency::Low, Latency::Safe, Latency::Auto] {
            set_latency(one);
            assert_eq!(latency(), one);
        }
    }
}

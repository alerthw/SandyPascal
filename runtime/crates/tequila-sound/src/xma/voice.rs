//! Our voices: a decoder each, the one or two waves it has before it, and the samples it has decoded ahead.
//!
//! The engine has one decoder object per playing sound and queues waves in it, two at most; the object has a voice of ours from its first wave until
//! its last one is over. A thread of ours decodes a frame at a time while there is room, one voice after the other; the engine's own thread takes
//! what is there and never waits for it. The waves behind each other go through the same decoder, so that a sound in several waves has no
//! seams, and a wave that is stopped is not looked at any more once the engine has its answer.
use std::cell::UnsafeCell;
use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering::*};
use std::time::Instant;

use larp_formats::xma::Decoder;

use super::wave::{FRAME, Wave, Work};
use crate::choice::{self, Latency};
use crate::counts::{add, time};
use crate::crew::{Haste, Job};
use crate::{Sound, lock};

/// More than the engine ever has: it made room for 350 waves.
pub const VOICES: usize = 384;
/// The samples decoded ahead: four frames, for the engine has some eighty milliseconds of its own behind them. More if the player asks for it
/// ([`room_for`]), and more or less with "Audio latency" ([`ahead_with`]).
const ROOM: usize = 4 * FRAME;
/// What "Safe" adds to it: 43 ms.
const SAFE: usize = 4 * FRAME;
/// What is left of it with "Low". (The engine's own ring stays, and the mixer decodes a frame itself before that is empty.)
const LOW: usize = 2 * FRAME;

/// The room for so many milliseconds of the fastest sounds, in whole frames.
pub fn room_for(milliseconds: u32) -> usize {
    (milliseconds.min(500) as usize * 48).next_multiple_of(FRAME).max(ROOM)
}

/// The samples decoded ahead with the player's choice, where they are `usual` without one. (COROQ 1.5.1's `Ahead::frames`, for these rings.)
fn ahead_with(latency: Latency, usual: usize) -> usize {
    match latency {
        Latency::Auto => usual,
        Latency::Low => LOW,
        Latency::Safe => usual + SAFE,
    }
}

/// The samples from the thread that decodes to the one that mixes.
struct Ahead {
    samples: Box<[UnsafeCell<i16>]>,
    /// All that were ever written and taken; what is between them is there.
    written: AtomicUsize,
    taken: AtomicUsize,
}

// SAFETY: one thread at a time writes, the one that holds the voice's `decoding`, and only past `written`, up to a round after `taken`. One reads,
// the engine's, which has the voice's object to itself, and only what is before `written`. Each tells the other by its own count.
unsafe impl Sync for Ahead {}

impl Ahead {
    fn new(room: usize) -> Ahead {
        Ahead { samples: (0..room).map(|_| UnsafeCell::new(0)).collect(), written: AtomicUsize::new(0), taken: AtomicUsize::new(0) }
    }

    fn room(&self) -> usize {
        self.samples.len()
    }

    /// Where the samples are.
    fn all(&self) -> *mut i16 {
        UnsafeCell::raw_get(self.samples.as_ptr())
    }

    fn len(&self) -> usize {
        // (In this order, or a third thread could find more taken than written.)
        let taken = self.taken.load(Acquire);
        self.written.load(Acquire) - taken
    }

    /// For who holds `decoding`; there is room for them.
    fn write(&self, samples: &[i16]) {
        let written = self.written.load(Relaxed);
        debug_assert!(self.len() + samples.len() <= self.room());
        let at = written % self.room();
        let first = samples.len().min(self.room() - at);
        // SAFETY: both parts are inside the array, and nobody reads them before the count says that they are there.
        unsafe {
            let all = self.all();
            all.add(at).copy_from_nonoverlapping(samples.as_ptr(), first);
            all.copy_from_nonoverlapping(samples.as_ptr().add(first), samples.len() - first);
        }
        self.written.store(written + samples.len(), Release);
    }

    /// For the engine's thread: `count` samples, no more than there are, in one or two parts.
    fn take(&self, count: usize, mut give: impl FnMut(&[i16])) {
        let taken = self.taken.load(Relaxed);
        let at = taken % self.room();
        let first = count.min(self.room() - at);
        for (at, count) in [(at, first), (0, count - first)] {
            if count > 0 {
                // SAFETY: inside the array, and nobody writes there before the count says that they were taken.
                give(unsafe { std::slice::from_raw_parts(self.all().add(at), count) });
            }
        }
        self.taken.store(taken + count, Release);
    }

    /// For the engine's thread, while nobody writes.
    fn clear(&self) {
        self.taken.store(self.written.load(Acquire), Release);
    }
}

/// A wave and where the engine has its data.
struct Queued {
    wave: Wave,
    data: *const [u8],
}

#[derive(Default)]
struct Decoding {
    /// The waves with something left to decode, the one being decoded first.
    waves: VecDeque<Queued>,
    decoder: Option<Box<Decoder>>,
    rate: u32,
    /// The decoder comes from the end of a wave.
    follows: bool,
    work: Work,
}

// SAFETY: the engine's data may be read from any thread until the wave is stopped or over, and are read only under the voice's lock.
unsafe impl Send for Decoding {}

pub struct Voice {
    ahead: Ahead,
    decoding: Mutex<Decoding>,
    /// Something is left to decode. Changed by who holds `decoding`.
    left: AtomicBool,
    /// An order for this voice is in the crew's list.
    ordered: AtomicBool,
    /// Which of the object's two places have a wave in this voice (a bit each), and whether the engine's update has come by since the voice was
    /// begun: both for the engine's thread alone.
    places: AtomicU8,
    seen: AtomicBool,
    /// The engine has taken nothing yet since the voice was begun, and is to find [`super::LOW`] samples when it does.
    fresh: AtomicBool,
}

impl Voice {
    fn new(room: usize) -> Voice {
        Voice {
            ahead: Ahead::new(room),
            decoding: Mutex::default(),
            left: AtomicBool::new(false),
            ordered: AtomicBool::new(false),
            places: AtomicU8::new(0),
            seen: AtomicBool::new(false),
            fresh: AtomicBool::new(false),
        }
    }

    /// There is something to decode, and less than `most` ahead already.
    ///
    /// A wave seldom begins with a frame's first sample, so the two frames of "Low" are less than the mixer wants in hand, and it decoded the third
    /// one itself, for nearly every sound. A voice just begun gets that frame here instead.
    fn wants(&self, most: usize) -> bool {
        let (ahead, room) = (self.ahead.len(), self.ahead.room());
        let begins = ahead < super::LOW && self.fresh.load(Relaxed);
        self.left.load(Acquire) && ahead + FRAME <= if begins { room } else { most.min(room) }
    }
}

pub struct Voices {
    /// So many samples of each are decoded ahead unless the player chose otherwise.
    usual: usize,
    /// A voice just begun is filled up to what the mixer wants in hand (`LARP_PC_AUDIO_OPT=0`: only as far as any other).
    pub(super) fills: bool,
    all: Vec<Voice>,
    free: Mutex<Vec<usize>>,
}

impl Voices {
    /// Each with `usual` samples decoded ahead, and room for as many as the player may choose while they play.
    pub fn new(usual: usize) -> Voices {
        let room = ahead_with(Latency::Safe, usual);
        Voices { usual, fills: choice::optimized(), all: (0..VOICES).map(|_| Voice::new(room)).collect(), free: Mutex::new((0..VOICES).rev().collect()) }
    }

    /// How many samples are to be decoded ahead now.
    fn most(&self) -> usize {
        ahead_with(choice::latency(), self.usual)
    }

    /// The voice of a wave's number, and the bit of its place there.
    fn of(&self, number: i32) -> Option<(usize, &Voice, u8)> {
        let voice = usize::try_from(number).ok()? / 2;
        Some((voice, self.all.get(voice)?, 1 << (number & 1)))
    }
}

impl Sound {
    /// Queues a wave for the object's place `place` (0 or 1): in the voice that has the object's other wave, `beside`, or else in a free
    /// one. The wave's number, or `None` when no voice is free. `rate` is for the decoder, `played` the sound's own.
    ///
    /// # Safety
    /// The `data` may be read until the wave has given its last sample or [`Sound::stop_voice`] was called with its number.
    pub unsafe fn queue_in_voice(&self, beside: Option<i32>, place: usize, wave: Wave, data: *const [u8], rate: u32, played: u32) -> Option<i32> {
        let at = match beside {
            Some(number) => self.voices.of(number)?.0,
            None => lock(&self.voices.free).pop()?,
        };
        let voice = &self.voices.all[at];
        let mut decoding = lock(&voice.decoding);
        if beside.is_none() {
            decoding.waves.clear();
            decoding.follows = false;
            voice.ahead.clear();
            voice.seen.store(false, Relaxed);
            voice.fresh.store(self.voices.fills, Relaxed);
            add(&self.counts.voices, 1);
            add(&self.counts.running, 1);
            if let Some(record) = &self.record {
                record.begin(at, played);
            }
        }
        if decoding.rate != rate {
            (decoding.rate, decoding.decoder) = (rate, None);
        }
        voice.places.fetch_or(1 << place, Relaxed);
        if !wave.over() {
            decoding.waves.push_back(Queued { wave, data });
            voice.left.store(true, Release);
        }
        drop(decoding);
        add(&self.counts.waves, 1);
        self.order_voice(at);
        Some((at * 2 + place) as i32)
    }

    /// Sends a thread to the voice if there is something for it to do and none is on its way. (Every update of the engine's comes by here, so an
    /// order that two threads left to each other is only late.)
    fn order_voice(&self, at: usize) {
        let voice = &self.voices.all[at];
        let most = self.voices.most();
        if voice.wants(most) {
            let low = voice.ahead.len() < most / 2;
            if !voice.ordered.swap(true, AcqRel) {
                self.crew.send(Job::Voice(at), if low { Haste::Soon } else { Haste::Later });
            } else if low {
                self.crew.hurry();
            }
        }
    }

    /// A thread's turn at a voice: one frame, and to the end of the list again if there is room for more.
    pub fn decode_voice(&self, at: usize) {
        let voice = &self.voices.all[at];
        // First, so that whoever finds something to do from here on sends for the next one.
        voice.ordered.store(false, Release);
        self.decode_frame(at, &mut lock(&voice.decoding));
        self.order_voice(at);
    }

    fn decode_frame(&self, at: usize, decoding: &mut Decoding) {
        let voice = &self.voices.all[at];
        if !voice.wants(self.voices.most()) {
            return;
        }
        let begun = Instant::now();
        let Decoding { waves, decoder, rate, follows, work } = decoding;
        let Some(queued) = waves.front_mut() else {
            return;
        };
        let decoder = decoder.get_or_insert_with(|| Box::new(Decoder::new(1, *rate)));
        // SAFETY: by the contract of `queue_in_voice`: the wave is neither over nor stopped, for it would not be here.
        let data = unsafe { &*queued.data };
        let decoded = catch_unwind(AssertUnwindSafe(|| queued.wave.decode(data, decoder, std::mem::take(follows), work)));
        let Ok((heard, good)) = decoded else {
            once!(error, "sound: a wave of {} bytes was given up after an error of ours: silence for the rest of it", data.len());
            // Without data every frame is a missing one. (Should even that fail, the voice has nothing left to do: it must not keep a thread at it
            // for ever.)
            if data.is_empty() {
                waves.clear();
                voice.left.store(false, Release);
            } else {
                queued.data = &[];
            }
            return;
        };
        let samples = &work.samples[heard];
        voice.ahead.write(samples);
        if let Some(record) = &self.record {
            record.add(at, samples);
        }
        if !good {
            add(&self.counts.bad_frames, 1);
            once!(warn, "sound: a wave of {} bytes has a frame that cannot be decoded: silence in its place", data.len());
        }
        if queued.wave.over() {
            waves.pop_front();
            *follows = true;
            voice.left.store(!waves.is_empty(), Release);
        }
        time(&self.counts.frames, &self.counts.frame_time, begun);
    }

    /// For the engine's update: up to `most` samples of the voice go to `give`. How many there were.
    pub fn take_from_voice(&self, number: i32, most: usize, give: impl FnMut(&[i16])) -> usize {
        let Some((at, voice, _)) = self.voices.of(number) else {
            return 0;
        };
        let count = voice.ahead.len().min(most);
        voice.ahead.take(count, give);
        if count > 0 {
            voice.fresh.store(false, Relaxed);
        }
        self.order_voice(at);
        count
    }

    /// Also for the engine's update, when it has little left and there was nothing to take: decodes a frame here and now, unless a thread is at
    /// it this moment. Not at the first update, which comes on the heels of the first wave.
    pub fn decode_in_place(&self, number: i32) {
        if let Some((at, voice, _)) = self.voices.of(number)
            && voice.seen.load(Relaxed)
            && voice.ahead.len() == 0
            && voice.wants(self.voices.most())
            && let Ok(mut decoding) = voice.decoding.try_lock()
        {
            self.decode_frame(at, &mut decoding);
            add(&self.counts.in_place, 1);
        }
    }

    /// The engine's update has been at the voice. `dry`: it left without a sample in hand.
    pub fn seen_voice(&self, number: i32, dry: bool) {
        if let Some((_, voice, _)) = self.voices.of(number)
            && voice.seen.swap(true, Relaxed)
            && dry
            && voice.left.load(Acquire)
        {
            add(&self.counts.dry, 1);
        }
    }

    /// A wave has given its last sample: its place is free, and the voice with its last wave.
    pub fn wave_over(&self, number: i32) {
        let Some((at, voice, bit)) = self.voices.of(number) else {
            return;
        };
        let places = voice.places.fetch_and(!bit, Relaxed);
        if places & bit == 0 {
            once!(warn, "sound: the engine gave back a wave that was over already");
        } else if places == bit {
            self.counts.running.fetch_sub(1, Relaxed);
            if let Some(record) = &self.record {
                record.end(at);
            }
            lock(&self.voices.free).push(at);
        }
    }

    /// The engine stops a wave, and with it all the object has (it never stops one of two). When this returns nobody reads its data any more.
    pub fn stop_voice(&self, number: i32) {
        let Some((_, voice, _)) = self.voices.of(number) else {
            return;
        };
        // (At the most as long as it takes to decode one frame, if a thread is at this very voice.)
        let mut decoding = lock(&voice.decoding);
        decoding.waves.clear();
        voice.left.store(false, Release);
        voice.ahead.clear();
        drop(decoding);
        self.wave_over(number);
    }

    /// Nothing of the engine's data is read after this.
    pub fn stop_voices(&self) {
        for voice in &self.voices.all {
            lock(&voice.decoding).waves.clear();
            voice.left.store(false, Release);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::{RATE, linear, stream};
    use super::super::wave::samples;
    use super::*;

    fn queue(sound: &Sound, beside: Option<i32>, place: usize, data: &[u8], wave: Wave) -> i32 {
        // SAFETY: the tests keep their data until they are done with the voice.
        unsafe { sound.queue_in_voice(beside, place, wave, data, RATE, RATE) }.unwrap()
    }
    fn take(sound: &Sound, number: i32, most: usize) -> Vec<i16> {
        let mut heard = Vec::new();
        let count = sound.take_from_voice(number, most, |samples| heard.extend_from_slice(samples));
        assert_eq!(count, heard.len());
        heard
    }
    /// Does all that is ordered.
    fn work(sound: &Sound) {
        while let Some(job) = sound.crew.take() {
            sound.work(job);
        }
    }

    #[test]
    fn as_much_is_decoded_ahead_as_is_asked_for() {
        assert_eq!([0, 40, 60, 500, 9000].map(room_for), [2048, 2048, 3072, 24_064, 24_064]);
        let sound = Sound::of(crate::Host { ahead: 100, ..Default::default() });
        let data = stream(40, 3);
        let number = queue(&sound, None, 0, &data, Wave::new(0, samples(&data).unwrap(), None));
        work(&sound);
        let ahead = &sound.voices.all[number as usize / 2].ahead;
        assert_eq!((sound.voices.usual, ahead.room()), (5120, 5120 + 2048));
        assert!((5120 - FRAME + 1..=5120).contains(&ahead.len()));
        // Around the end of the room, too, nothing is lost and nothing twice.
        let plain = Sound::new(None);
        let other = queue(&plain, None, 0, &data, Wave::new(0, samples(&data).unwrap(), None));
        let all = |sound: &Sound, number| {
            std::iter::repeat_with(|| {
                work(sound);
                take(sound, number, 700)
            })
            .take_while(|some| !some.is_empty())
            .flatten()
            .collect::<Vec<_>>()
        };
        assert_eq!(all(&sound, number), all(&plain, other));
    }

    #[test]
    fn low_keeps_less_ahead_and_safe_so_many_milliseconds_more() {
        assert_eq!([Latency::Auto, Latency::Low, Latency::Safe].map(|latency| ahead_with(latency, ROOM)), [2048, 1024, 4096]);
        assert_eq!((ahead_with(Latency::Safe, ROOM) - ROOM) * 1000 / 48_000, 42);
        assert_eq!(ahead_with(Latency::Low, room_for(500)), 1024);
        // The same samples come of all of them, also when it is changed in the middle.
        let data = stream(40, 3);
        let whole = linear(&data);
        let voice = Voice::new(ahead_with(Latency::Safe, ROOM));
        voice.left.store(true, Release);
        for latency in [Latency::Safe, Latency::Low, Latency::Auto] {
            let most = ahead_with(latency, ROOM);
            voice.ahead.clear();
            let mut frames = whole.chunks_exact(FRAME);
            while voice.wants(most) {
                voice.ahead.write(frames.next().unwrap());
            }
            assert_eq!(voice.ahead.len(), most, "{latency:?}");
        }
        // More than wanted is ahead after the choice became a smaller one: it is only waited for.
        assert!(!voice.wants(LOW));
    }

    #[test]
    fn a_voice_decodes_ahead_as_far_as_there_is_room_and_no_further() {
        let sound = Sound::new(None);
        let data = stream(20, 11);
        let whole = linear(&data);
        let number = queue(&sound, None, 0, &data, Wave::new(100, 20 * 512, None));
        let at = number as usize / 2;
        work(&sound);
        // The first frame gave 412 samples, three whole ones follow, and there is no room for a fourth.
        assert_eq!(sound.voices.all[at].ahead.len(), 412 + 3 * 512);
        let mut heard = take(&sound, number, 99);
        assert_eq!(sound.crew.take(), None, "no room for a frame yet");
        while heard.len() < 20 * 512 - 100 {
            // An odd number, so that the samples lie across the end of the ring in every way.
            heard.extend(take(&sound, number, 733));
            work(&sound);
        }
        assert!(heard == whole[100..]);
        assert!(take(&sound, number, 733).is_empty());
        assert_eq!(sound.counts.running.load(Relaxed), 1);
        sound.wave_over(number);
        assert_eq!(sound.counts.running.load(Relaxed), 0);
    }

    #[test]
    fn a_lone_voice_is_decoded_though_no_other_order_wakes_a_thread() {
        let sound: &'static Sound = Box::leak(Box::new(Sound::new(None)));
        sound.begin();
        let data = stream(20, 16);
        let number = queue(sound, None, 0, &data, Wave::new(0, 20 * 512, None));
        let ahead = &sound.voices.all[number as usize / 2].ahead;
        let mut left = 20 * 512;
        while left > 0 {
            // Until there is no room for another frame, or to the end; then a little more than half of it is taken.
            assert!(crate::crew::soon(|| ahead.len() + FRAME > ROOM || ahead.len() == left), "{} samples of {left}", ahead.len());
            left -= take(sound, number, ROOM / 2 + 1).len();
        }
        sound.wave_over(number);
    }

    #[test]
    fn a_stopped_voice_is_silent_at_once_and_as_new_for_the_next_sound() {
        let sound = Sound::new(None);
        let (one, two) = (stream(30, 12), stream(30, 13));
        let first = queue(&sound, None, 0, &one, Wave::new(0, 30 * 512, None));
        let behind = queue(&sound, Some(first), 1, &two, Wave::new(0, 30 * 512, None));
        assert_eq!(behind, first + 1);
        work(&sound);
        take(&sound, first, 700);
        // An order for it is on its way when it is stopped.
        assert!(sound.voices.all[first as usize / 2].ordered.load(Relaxed));
        sound.stop_voice(first);
        assert!(take(&sound, behind, 99).is_empty());
        sound.stop_voice(behind);
        assert_eq!(sound.counts.running.load(Relaxed), 0);
        // The engine may free their data now: whoever comes by too late must not read them.
        let (voice, frames) = (&sound.voices.all[first as usize / 2], sound.counts.frames.load(Relaxed));
        sound.decode_frame(first as usize / 2, &mut lock(&voice.decoding));
        assert_eq!(sound.counts.frames.load(Relaxed), frames);
        drop(one);
        // The same voice again, at once: nothing of the first sound is in it, and the late order does its work.
        let again = queue(&sound, None, 0, &two, Wave::new(0, 30 * 512, None));
        assert_eq!(again, first);
        work(&sound);
        assert!(take(&sound, again, 2000) == linear(&two)[..2000]);
        sound.stop_voice(again);
        // Given back twice does no harm.
        sound.stop_voice(again);
        assert_eq!(lock(&sound.voices.free).len(), VOICES);
        assert!(take(&sound, -1, 10).is_empty() && take(&sound, i32::MAX, 10).is_empty());
    }

    #[test]
    fn a_voice_whose_sound_is_over_begins_the_next_one_from_nothing() {
        let sound = Sound::new(None);
        let (one, two) = (stream(3, 17), stream(3, 18));
        let play = |data: &[u8]| {
            let number = queue(&sound, None, 0, data, Wave::new(0, 3 * 512, None));
            work(&sound);
            let heard = take(&sound, number, 4 * 512);
            sound.wave_over(number);
            (number, heard)
        };
        let ((first, _), (second, heard)) = (play(&one), play(&two));
        assert_eq!(first, second, "the same voice");
        // Behind the first, as a piece of the same sound, its beginning would be another.
        assert!(heard == linear(&two));
    }

    #[test]
    fn there_are_as_many_voices_as_there_are_and_then_none() {
        let sound = Sound::new(None);
        let data = stream(1, 14);
        let all: Vec<i32> = (0..VOICES).map(|_| queue(&sound, None, 0, &data, Wave::new(0, 512, None))).collect();
        // SAFETY: nothing is queued.
        let none = unsafe { sound.queue_in_voice(None, 0, Wave::new(0, 512, None), &*data, RATE, RATE) };
        assert_eq!(none, None);
        all.into_iter().for_each(|number| sound.stop_voice(number));
        assert_eq!(lock(&sound.voices.free).len(), VOICES);
    }

    #[test]
    fn threads_in_any_order_and_stops_in_between_change_no_sample() {
        let sound: &Sound = Box::leak(Box::new(Sound::new(None)));
        let data = stream(60, 15);
        let whole = linear(&data);
        assert_eq!(samples(&data), Some(60 * 512));
        let done = &AtomicBool::new(false);
        std::thread::scope(|threads| {
            for _ in 0..3 {
                threads.spawn(move || {
                    while !done.load(Relaxed) {
                        match sound.crew.take() {
                            Some(job) => sound.work(job),
                            None => std::thread::yield_now(),
                        }
                    }
                });
            }
            let engines: Vec<_> = (0..4u32)
                .map(|engine| {
                    let (data, whole) = (&data, &whole);
                    threads.spawn(move || {
                        for round in 0..15 {
                            let begin = (engine * 977 + round * 313) % 9000;
                            let mut numbers: Vec<i32> = Vec::new();
                            for _ in 0..8 {
                                numbers.push(queue(sound, None, 0, data, Wave::new(begin, 60 * 512, None)));
                            }
                            // Some to their end, the others only a part of the way.
                            for (n, number) in numbers.into_iter().enumerate() {
                                let most = if n % 2 == 0 { whole.len() - begin as usize } else { 1000 + 700 * n };
                                let mut heard = Vec::new();
                                while heard.len() < most {
                                    heard.extend(take(sound, number, (most - heard.len()).min(256)));
                                }
                                assert!(heard == whole[begin as usize..][..most], "engine {engine}, round {round}, voice {number}");
                                sound.stop_voice(number);
                            }
                        }
                    })
                })
                .collect();
            let all_well = engines.into_iter().all(|engine| engine.join().is_ok());
            done.store(true, Relaxed);
            assert!(all_well);
        });
        assert_eq!((sound.counts.running.load(Relaxed), sound.counts.bad_frames.load(Relaxed)), (0, 0));
    }
}

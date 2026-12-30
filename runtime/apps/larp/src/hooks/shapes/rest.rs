//! The sleep of the thread that loads what the shapes are made of.
//!
//! The title wakes that thread once a frame: right after it took what the
//! thread had finished, and let in what comes next. The thread sends for the
//! files and sleeps. A file is there in a few milliseconds, but that only
//! leaves a mark at its request, and nobody looks at it before the thread is
//! woken again. By then the title has been by for what is finished, and the
//! file waits for the frame after: two frames for each, however fast the disk
//! is, and anew for every file that another one builds on. In a record of what
//! the processors did, the thread slept and nobody read for a quarter of the
//! time in which most was loaded, and what was read last lay for half a frame.
//!
//! With `stream_pace` the thread looks again before the frame is over, as long
//! as files are being read. Where a request waits for memory it goes round
//! again by itself, so a round more is nothing new to the title. It costs one
//! to two milliseconds of that thread, and makes a job of the textures wished
//! for meanwhile. So there are [`LOOKS`] of them at most each time the title
//! wakes it, and none after a frame that had many shapes to make
//! ([`pace::MANY`]).

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use larp_gpu::live::{Live, on};

use super::{FRAME, LISTS, MADE, Step, get, original, pace};
use crate::hooks::texture_jobs;

/// How often the thread looks by itself before the title wakes it. It falls
/// asleep early in the frame, and the title is by for what is finished late in
/// it: with a quarter of a frame between them the looks come in time for that.
const LOOKS: u32 = 3;

/// How long the thread sleeps before it looks again, in milliseconds, where a
/// frame takes `frame` seconds. After less than 10 hardly anything new would
/// be there, and a look every 25 is enough in the longest frame.
fn nap(frame: f32) -> u32 {
    let part = frame * 1000.0 / (LOOKS + 1) as f32;
    // (What is no number is no time either.)
    if part >= 10.0 { part.min(25.0) as u32 } else { 10 }
}

/// What a wait answers: the event was set, or the time is up.
const WOKEN: u32 = 0;
const TIME_IS_UP: u32 = 0x102;

/// Where the title counts the files in each state, how far apart, and the
/// states in which one waits for the disk: it is being read, or its second
/// part is.
const COUNTS: usize = 0x248;
const COUNT: usize = 0x18;
const READING: [usize; 2] = [4, 9];

/// How many files were being read when the thread's round ended: none for an
/// event that is not the thread's.
///
/// # Safety
/// `loader` is where the title keeps the address of what the thread works
/// with, and this is the thread.
unsafe fn reading(loader: usize, event: usize) -> u64 {
    // SAFETY: the caller's.
    unsafe {
        let loader = get::<usize>(loader);
        if loader == 0 || get::<usize>(loader) != event {
            return 0;
        }
        READING.iter().map(|state| get::<u64>(loader + COUNTS + state * COUNT)).sum()
    }
}

/// Sleeps until `event` is set, for so many milliseconds at most.
fn sleep(event: usize, milliseconds: u32) -> u32 {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn WaitForSingleObject(handle: usize, milliseconds: u32) -> u32;
    }
    // SAFETY: the title waits for the same event. One that is none is an answer.
    unsafe { WaitForSingleObject(event, milliseconds) }
}

/// What the thread's sleeps came to.
struct Sleeps {
    /// How often it looked by itself since the title woke it.
    since: AtomicU32,
    /// Since the last line: how often the title woke it, how often it looked
    /// by itself, and how long it slept, in all and while files were being
    /// read, in microseconds.
    woken: AtomicU32,
    looks: AtomicU32,
    slept: [AtomicU64; 2],
}

static SLEEPS: Sleeps = Sleeps::new();

/// What a line says of it.
pub(super) struct Slept {
    pub woken: u32,
    pub looks: u32,
    pub all: Duration,
    pub reading: Duration,
}

impl Sleeps {
    const fn new() -> Self {
        Self {
            since: AtomicU32::new(0),
            woken: AtomicU32::new(0),
            looks: AtomicU32::new(0),
            slept: [const { AtomicU64::new(0) }; 2],
        }
    }

    /// Whether the thread is to look again by itself, with so many files
    /// being read, after a frame in which `made` things got their shape.
    fn looks_again(&self, reading: u64, made: u32) -> bool {
        reading > 0 && made <= pace::MANY && self.since.load(Relaxed) < LOOKS
    }

    fn ended(&self, woken: bool, lasted: Duration, reading: u64) {
        if woken {
            self.since.store(0, Relaxed);
            self.woken.fetch_add(1, Relaxed);
        } else {
            self.since.fetch_add(1, Relaxed);
            self.looks.fetch_add(1, Relaxed);
        }
        let lasted = lasted.as_micros() as u64;
        self.slept[0].fetch_add(lasted, Relaxed);
        if reading > 0 {
            self.slept[1].fetch_add(lasted, Relaxed);
        }
    }

    fn take(&self) -> Slept {
        let [all, reading] = self.slept.each_ref().map(|slept| Duration::from_micros(slept.swap(0, Relaxed)));
        Slept { woken: self.woken.swap(0, Relaxed), looks: self.looks.swap(0, Relaxed), all, reading }
    }
}

/// What came together since the last line.
pub(super) fn take() -> Slept {
    SLEEPS.take()
}

/// In place of the title's wait for `event`, which has no end.
pub(super) extern "system" fn sleeping(event: usize) -> usize {
    // SAFETY: the title's own, and only this thread waits here.
    let reading = LISTS.get().map_or(0, |lists| unsafe { reading(lists.loader, event) });
    let again = on(Live::StreamPace) && SLEEPS.looks_again(reading, MADE.load(Relaxed));
    let began = Instant::now();
    let answer = match again.then(|| sleep(event, nap(f32::from_bits(FRAME.load(Relaxed))))) {
        Some(answer @ (WOKEN | TIME_IS_UP)) => answer,
        // The title's own has no end: once it is back, the event was set.
        // (Where the wait failed, it says so in its way.)
        _ => {
            original(Step::Sleep, event);
            WOKEN
        }
    };
    SLEEPS.ended(answer == WOKEN, began.elapsed(), reading);
    texture_jobs::woken();
    answer as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    const LONG: Duration = Duration::from_millis(14);

    #[test]
    fn while_files_are_read_the_thread_looks_a_few_times_and_then_sleeps_until_it_is_woken() {
        let sleeps = Sleeps::new();
        assert!(!sleeps.looks_again(0, 0), "nothing to look for");
        for _ in 0..3 {
            for _ in 0..LOOKS {
                assert!(sleeps.looks_again(40, 0));
                sleeps.ended(false, LONG, 40);
            }
            assert!(!sleeps.looks_again(40, 0));
            sleeps.ended(true, LONG, 40);
        }
        // Woken before its time was up: that was no look of its own.
        assert!(sleeps.looks_again(1, 0));
        sleeps.ended(true, LONG, 0);
        assert!(sleeps.looks_again(1, 0));
        let slept = sleeps.take();
        assert_eq!((slept.woken, slept.looks), (4, 3 * LOOKS));
        assert_eq!((slept.all, slept.reading), (LONG * 13, LONG * 12));
        let none = sleeps.take();
        assert_eq!((none.woken, none.looks, none.all), (0, 0, Duration::ZERO));
    }

    #[test]
    fn a_frame_that_made_many_shapes_is_not_answered_with_more_of_them() {
        let sleeps = Sleeps::new();
        assert!(sleeps.looks_again(40, pace::MANY));
        assert!(!sleeps.looks_again(40, pace::MANY + 1));
    }

    #[test]
    fn only_files_that_wait_for_the_disk_count_and_only_for_the_threads_own_event() {
        const EVENT: usize = 0x1234;
        let mut title = vec![0u64; 0x400 / 8];
        title[0] = EVENT as u64;
        for state in 0..16 {
            title[(COUNTS + state * COUNT) / 8] = 1 << (4 * (state % 8));
        }
        let title = [title.as_ptr() as usize];
        let loader = title.as_ptr() as usize;
        // SAFETY: memory laid out as the title's, just above.
        unsafe {
            assert_eq!(reading(loader, EVENT), (1 << 16) + (1 << 4));
            assert_eq!(reading(loader, EVENT + 4), 0);
            assert_eq!(reading([0usize].as_ptr() as usize, EVENT), 0);
        }
    }

    #[test]
    fn the_looks_are_a_quarter_of_a_frame_apart() {
        assert_eq!([0.05, 0.065, 0.08].map(nap), [12, 16, 20]);
        assert_eq!([0.0, 1.0 / 60.0, 0.5, f32::NAN].map(nap), [10, 10, 25, 10]);
        // The last one ends before the frame does.
        for frame in [0.045f32, 0.05, 0.065, 0.1] {
            assert!((LOOKS * nap(frame)) as f32 <= 0.76 * frame * 1000.0, "{frame}");
        }
    }

    #[test]
    fn a_sleep_ends_with_the_event_or_with_its_time() {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn CreateEventW(attributes: usize, manual: i32, set: i32, name: usize) -> usize;
            fn SetEvent(event: usize) -> i32;
            fn CloseHandle(handle: usize) -> i32;
        }
        // SAFETY: an event of our own, as the title makes its: nameless, and
        // set for one wait at a time.
        let event = unsafe { CreateEventW(0, 0, 0, 0) };
        assert_ne!(event, 0);
        let began = Instant::now();
        assert_eq!(sleep(event, 50), TIME_IS_UP);
        // Windows may end a wait a tick of its clock early: 15.6 ms.
        assert!(began.elapsed() >= Duration::from_millis(30));
        // SAFETY: as above.
        unsafe { SetEvent(event) };
        assert_eq!(sleep(event, 12), WOKEN);
        assert_eq!(sleep(event, 0), TIME_IS_UP);
        // SAFETY: as above, closed once.
        unsafe { CloseHandle(event) };
        assert!(!matches!(sleep(0, 0), WOKEN | TIME_IS_UP));
    }
}

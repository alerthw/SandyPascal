//! What the title's residency updates spend their time on: one line for each
//! long frame that had one, with `LARP_LOG_HITCH_DETAIL=1`.
//!
//! An update holds the title's lock on its drawing thread. Its time by the
//! clock says how long the frame waited, and the part of it the thread had a
//! processor whether it worked all that time, or stood in line for a lock or
//! for its turn on full processors.

use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering::{Acquire, Relaxed, Release};
use std::time::{Duration, Instant};

/// Where an update's time goes.
#[derive(Clone, Copy)]
pub enum Part {
    /// Handles given back together.
    Release,
    /// The rest of the drops, their handles' release in it where they are
    /// given back one by one.
    Drops,
    /// The loads, and the end of the job.
    Loads,
}

/// Sums over the updates that ended since the last look. A present looks at any
/// time, and nearly always in the middle of a long update: one still running
/// has nothing here but the blocks it made, and is told whole with the frame
/// it ends in, as the update's time in the long frame's own line is.
struct Totals {
    /// Nanoseconds, by [`Part`].
    parts: [AtomicU64; 3],
    /// Nanoseconds of all of them on a processor, and at the handles' table
    /// while somebody else had it ([`super::table`]).
    ran: AtomicU64,
    stood: AtomicU64,
    /// The updates, and those of them that gave handles back together.
    updates: [AtomicU64; 2],
    /// Handles given back together.
    released: AtomicU64,
    /// Blocks made for reads the pool had none for, and their bytes.
    blocks: [AtomicU64; 2],
    /// Jobs left to the next frame, and their textures; jobs that ran later
    /// for it, and the most frames one of them did.
    held: [AtomicU64; 2],
    late: [AtomicU64; 2],
}

static SINCE: Totals = Totals::new();

impl Totals {
    const fn new() -> Totals {
        Totals {
            parts: [const { AtomicU64::new(0) }; 3],
            ran: AtomicU64::new(0),
            stood: AtomicU64::new(0),
            updates: [const { AtomicU64::new(0) }; 2],
            released: AtomicU64::new(0),
            blocks: [const { AtomicU64::new(0) }; 2],
            held: [const { AtomicU64::new(0) }; 2],
            late: [const { AtomicU64::new(0) }; 2],
        }
    }

    /// An update is over: its time by part, how much of it the thread ran,
    /// and the handles given back, all at once if `together`.
    fn update(&self, parts: [Duration; 3], ran: Duration, together: bool, released: u64) {
        for (sum, took) in self.parts.iter().zip(parts) {
            sum.fetch_add(took.as_nanos() as u64, Relaxed);
        }
        self.ran.fetch_add(ran.as_nanos() as u64, Relaxed);
        self.released.fetch_add(released, Relaxed);
        self.updates[1].fetch_add(u64::from(together), Relaxed);
        // (Last, as a look asks for it first.)
        self.updates[0].fetch_add(1, Release);
    }

    fn take(&self) -> Option<Taken> {
        if self.updates[0].load(Acquire) == 0 {
            return None;
        }
        let sum = |n: &AtomicU64| n.swap(0, Relaxed);
        let ms = |n: &AtomicU64| sum(n) as f64 / 1e6;
        Some(Taken {
            parts: self.parts.each_ref().map(ms),
            ran: ms(&self.ran),
            stood: ms(&self.stood),
            updates: self.updates.each_ref().map(sum),
            released: sum(&self.released),
            blocks: self.blocks.each_ref().map(sum),
            held: self.held.each_ref().map(sum),
            late: self.late.each_ref().map(sum),
        })
    }
}

/// [`Totals`], in milliseconds.
pub(crate) struct Taken {
    parts: [f64; 3],
    ran: f64,
    stood: f64,
    updates: [u64; 2],
    released: u64,
    blocks: [u64; 2],
    held: [u64; 2],
    late: [u64; 2],
}

/// The updates that ended since the last look, if any did.
pub(crate) fn take() -> Option<Taken> {
    SINCE.take()
}

impl Taken {
    /// The line, for a frame of `dt_us` microseconds.
    pub(crate) fn say(&self, dt_us: u32) {
        let [release, drops, loads] = self.parts;
        tracing::warn!(
            dt_ms = format_args!("{:.1}", f64::from(dt_us) / 1e3),
            update_ms = format_args!("{:.2}", release + drops + loads),
            ran_ms = format_args!("{:.2}", self.ran),
            release_ms = format_args!("{release:.2}"),
            drops_ms = format_args!("{drops:.2}"),
            loads_ms = format_args!("{loads:.2}"),
            updates = self.updates[0],
            together = self.updates[1],
            released = self.released,
            new_buffers = self.blocks[0],
            new_buffers_mb = format_args!("{:.1}", self.blocks[1] as f64 / 1e6),
            held = self.held[0],
            held_textures = self.held[1],
            late = self.late[0],
            most_late = self.late[1],
            table_ms = format_args!("{:.2}", self.stood),
            "mip update detail for long frame"
        );
    }
}

/// A block of `bytes` was made for a read.
pub(super) fn made_block(bytes: usize) {
    SINCE.blocks[0].fetch_add(1, Relaxed);
    SINCE.blocks[1].fetch_add(bytes as u64, Relaxed);
}

/// `jobs` that could run, of `textures`, were left to the next frame.
pub fn held(jobs: usize, textures: u64) {
    SINCE.held[0].fetch_add(jobs as u64, Relaxed);
    SINCE.held[1].fetch_add(textures, Relaxed);
}

/// A job ran `frames` later than it could have.
pub fn late(frames: u32) {
    SINCE.late[0].fetch_add(1, Relaxed);
    SINCE.late[1].fetch_max(u64::from(frames), Relaxed);
}

/// One update, timed part by part on its own thread. Nothing is timed unless
/// long frames are told in detail.
pub struct Timed(Option<Running>);

struct Running {
    cycles: Option<[u64; 2]>,
    /// [`super::table::stood`] as it began.
    stood: u64,
    last: Instant,
    parts: [Duration; 3],
}

impl Running {
    fn part(&mut self, part: Part, now: Instant) {
        self.parts[part as usize] += now - self.last;
        self.last = now;
    }

    fn end(self, now: Option<[u64; 2]>, together: bool, released: u64, totals: &Totals) {
        let took: Duration = self.parts.iter().sum();
        let share = self.cycles.zip(now).map(|(before, now)| share(before, now));
        totals.update(self.parts, took.mul_f64(share.unwrap_or(1.0)), together, released);
    }
}

impl Timed {
    pub fn begin() -> Timed {
        super::table::here(super::table::Who::Updates);
        Timed(crate::host::hitch_details().then(|| Running {
            last: Instant::now(),
            cycles: cycles(),
            stood: super::table::stood(),
            parts: [Duration::ZERO; 3],
        }))
    }

    /// The time since the part before ended was `part`'s.
    pub fn part(&mut self, part: Part) {
        if let Some(running) = &mut self.0 {
            running.part(part, Instant::now());
        }
    }

    /// The update is over: `released` handles were given back, all at once
    /// if `together`.
    pub fn end(self, together: bool, released: u64) {
        if let Some(running) = self.0 {
            SINCE.stood.fetch_add(super::table::stood() - running.stood, Relaxed);
            running.end(cycles(), together, released, &SINCE);
        }
    }
}

/// The part of the time from `before` to `now` ([`cycles`]) the thread ran.
fn share(before: [u64; 2], now: [u64; 2]) -> f64 {
    let [ran, passed] = [0, 1].map(|i| now[i].saturating_sub(before[i]) as f64);
    if passed > 0.0 { (ran / passed).min(1.0) } else { 1.0 }
}

/// The processor's cycles this thread had so far, and the counter they are
/// counted by.
fn cycles() -> Option<[u64; 2]> {
    #[cfg(all(windows, target_arch = "x86_64"))]
    {
        use windows_sys::Win32::Foundation::HANDLE;
        use windows_sys::Win32::System::Threading::GetCurrentThread;

        // (As the trace of the translating threads: the binding is behind a
        // feature nothing else needs.)
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn QueryThreadCycleTime(thread: HANDLE, cycles: *mut u64) -> i32;
        }
        let mut ran = 0;
        // SAFETY: this thread's pseudo-handle, and a u64 of ours to write.
        if unsafe { QueryThreadCycleTime(GetCurrentThread(), &mut ran) } == 0 {
            return None;
        }
        // SAFETY: reads the time stamp counter.
        #[allow(unused_unsafe)]
        let passed = unsafe { core::arch::x86_64::_rdtsc() };
        Some([ran, passed])
    }
    #[cfg(not(all(windows, target_arch = "x86_64")))]
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_s_updates_add_up_and_the_next_frame_starts_from_nothing() {
        let totals = Totals::new();
        let ms = Duration::from_millis;
        assert!(totals.take().is_none());
        for (together, released) in [(true, 40), (false, 0)] {
            totals.update([ms(2), ms(4), ms(5)], ms(10), together, released);
        }
        let taken = totals.take().unwrap();
        assert_eq!((taken.parts, taken.ran), ([4.0, 8.0, 10.0], 20.0));
        assert_eq!((taken.updates, taken.released), ([2, 1], 40));
        assert!(totals.take().is_none());
    }

    /// A long update has a present in the middle of it as a rule: that look
    /// takes nothing away from what the next one tells.
    #[test]
    fn a_look_in_the_middle_of_an_update_leaves_it_to_the_next() {
        let totals = Totals::new();
        let began = Instant::now();
        let at = |ms: u64| began + Duration::from_millis(ms);
        let mut running = Running { cycles: Some([10, 100]), stood: 0, last: began, parts: [Duration::ZERO; 3] };
        running.part(Part::Drops, at(1));
        running.part(Part::Release, at(9));
        totals.blocks[0].fetch_add(3, Relaxed);
        totals.held[1].fetch_add(5, Relaxed);
        totals.late[1].fetch_max(2, Relaxed);
        assert!(totals.take().is_none());
        running.part(Part::Drops, at(12));
        running.part(Part::Loads, at(40));
        running.end(Some([60, 200]), true, 7, &totals);
        let taken = totals.take().unwrap();
        assert_eq!((taken.parts, taken.ran), ([8.0, 4.0, 28.0], 20.0));
        assert_eq!((taken.updates, taken.released, taken.blocks), ([1, 1], 7, [3, 0]));
        assert_eq!((taken.held, taken.late), ([0, 5], [0, 2]));
        assert!(totals.take().is_none());
    }

    #[test]
    fn a_thread_that_waits_runs_for_a_part_of_the_time_only() {
        assert_eq!(share([10, 100], [35, 200]), 0.25);
        // Counted a little past the clock, and a clock that stood still.
        assert_eq!(share([10, 100], [120, 200]), 1.0);
        assert_eq!(share([10, 100], [10, 100]), 1.0);
    }
}

//! How many of the title's texture jobs one frame runs (`Live::TextureWork`).
//!
//! The title puts its changes of the textures' levels into jobs of up to 512
//! textures, and once a frame its pump runs all that wait, on the thread that
//! draws ([`super::residency_update`], one call each). A job takes a few
//! milliseconds. But they come in packs, above all after frames in which the
//! first of them had to wait for a read still to land: 19 at once made one
//! frame 47 ms longer.
//!
//! No job has to run in the first frame it could. The levels it loads are read
//! from the disk after it and seen frames later, and those it takes away only
//! stay a little longer. So a frame runs jobs as long as they fit in
//! [`BUDGET`], one at least, and leaves the rest to the next frames, for
//! [`LATE`] of them at most: a pack too large for the budgets of that time is
//! spread evenly over it ([`Pace::waits`]). Over a second as many textures come
//! as before.
//!
//! The pump takes the jobs in their order, and none before the frame it names
//! ([`DUE`]; the title has a job wait two frames when lists may still read what
//! it takes away). A job is held by naming the next frame there, once its own
//! has come. The pump stops at it, as at any other job that waits, and starts
//! with it in the next frame, whatever the switch says then: the title calls
//! its pump where it ends and counts a frame, in its menus and while it loads
//! as well (0x11FD60), so none is held for good. The pump that is to finish
//! everything at once does not look at the frame.

use std::sync::Mutex;
use std::time::Duration;

use larp_gpu::live::{Live, on};

use super::layer::updates;
use super::{At, get, put};

/// What the jobs of a frame may take, in nanoseconds, before the next waits.
const BUDGET: u64 = 4_000_000;
/// The frames a job waits at most.
const LATE: u32 = 2;
/// The jobs the title has.
const JOBS: usize = 64;

/// In a job: the frame of the title's it is to wait for (0: none), as the
/// title counts them (`larp_game::mips::Globals::frame`).
const DUE: usize = 0x88;

static PACE: Mutex<Pace> = Mutex::new(Pace::new());

/// The job at `job` just ran, and took `took`: holds the next one if this
/// frame has done its share.
///
/// # Safety
/// The title's job and lists, under its lock, as its pump calls the update.
pub(super) unsafe fn job_ran(t: &At, job: usize, took: Duration) {
    let mut pace = PACE.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: as the caller says.
    unsafe { pace.job_ran(t, job, took, on(Live::TextureWork)) }
}

/// The textures of the job at `job`: its entries in the ring, which may go
/// round its end.
///
/// # Safety
/// The title's job, not given back.
unsafe fn textures(job: usize) -> u64 {
    // SAFETY: the job's place in the ring, and the ring's size.
    unsafe {
        let (from, to) = (get::<u32>(job + 0x68), get::<u32>(job + 0x6C));
        let round = if to < from { get::<u32>(get::<usize>(job + 0x60) + 0x10) } else { 0 };
        u64::from(to.wrapping_add(round).wrapping_sub(from))
    }
}

struct Pace {
    /// The title's frame the last job ran in, and what that frame's jobs took.
    frame: u32,
    spent: u64,
    /// What a job takes for each of its textures, going by the last ones.
    each: u64,
    /// The jobs that could run and were left, each with the first frame it
    /// could have run in.
    left: Vec<(usize, u32)>,
}

impl Pace {
    const fn new() -> Pace {
        Pace { frame: 0, spent: 0, each: 12_000, left: Vec::new() }
    }

    /// [`job_ran`], with the switch as `on`.
    ///
    /// # Safety
    /// As [`job_ran`].
    unsafe fn job_ran(&mut self, t: &At, job: usize, took: Duration, on: bool) {
        if !on {
            self.left.clear();
            return;
        }
        // SAFETY: the title's count of its frames, its pending jobs from the
        // first on, and the frame each names.
        unsafe {
            let frame = get::<u32>(t.g(t.m.globals.frame));
            let late = self.ran(frame, job, textures(job), took);
            if late != 0 {
                updates::late(late);
            }
            let comes = |job: usize| job != 0 && get::<u32>(job + DUE) <= frame;
            let first = get::<usize>(t.g(t.m.globals.jobs_pending));
            if !comes(first) || self.spent + textures(first) * self.each <= BUDGET {
                return;
            }
            let mut jobs = Vec::with_capacity(JOBS);
            let mut next = first;
            while comes(next) && jobs.len() < JOBS {
                jobs.push((next, textures(next)));
                next = get::<usize>(next);
            }
            if self.waits(&jobs) {
                put::<u32>(first + DUE, frame.wrapping_add(1));
                updates::held(jobs.len(), jobs.iter().map(|(_, textures)| textures).sum());
            }
        }
    }

    /// The job at `job`, of `textures`, took `took` in the title's `frame`.
    /// How many frames it waited.
    fn ran(&mut self, frame: u32, job: usize, textures: u64, took: Duration) -> u32 {
        let passed = frame.wrapping_sub(self.frame);
        if passed != 0 {
            // (In a frame between, without a job, the title could run none: it
            // is not one of those they were left for.)
            for (_, first) in &mut self.left {
                *first = first.wrapping_add(passed - 1);
            }
            (self.frame, self.spent) = (frame, 0);
        }
        let took = took.as_nanos() as u64;
        self.spent += took;
        // (Of a small job most is the job's own, and one that lost the
        // processor is not to count for more than a slow one.)
        if textures >= 16 {
            self.each = (self.each * 7 + (took / textures).min(50_000)) / 8;
        }
        let at = self.left.iter().position(|(left, _)| *left == job);
        at.map_or(0, |at| frame.wrapping_sub(self.left.swap_remove(at).1))
    }

    /// Whether the first of `jobs` waits for the next frame. They are all that
    /// can run in this one, in their order, each with its textures, and the
    /// first is past the budget.
    ///
    /// Up to each of them there is so much to do by the last frame it may run
    /// in, what this frame did already among it. An even part of that for each
    /// of those frames, the largest there is, is this frame's share.
    fn waits(&mut self, jobs: &[(usize, u64)]) -> bool {
        let before = std::mem::take(&mut self.left);
        let (mut all, mut share) = (self.spent, 0);
        for &(job, textures) in jobs {
            let first = before.iter().find(|(left, _)| *left == job).map_or(self.frame, |(_, first)| *first);
            let frames = 1 + LATE.saturating_sub(self.frame.wrapping_sub(first));
            // (One without textures has its limit too.)
            all += textures.max(1) * self.each;
            share = share.max(all / u64::from(frames));
            self.left.push((job, first));
        }
        let waits = self.spent >= share;
        if !waits {
            // (Nothing is left to the next frame yet. If the title stops at one
            // of them now, for a read still to land, it is none of this that
            // the rest waits for: they are to have their frames after it.)
            self.left.retain(|(_, first)| *first != self.frame);
        }
        waits
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The entries of the stand-in's ring, few enough to go round it often.
    const RING: u32 = 4_096;
    /// What a texture takes.
    const EACH: Duration = Duration::from_micros(10);

    /// The title as far as a job needs it: the first job that waits, its count
    /// of frames, and its pump. (What it has of memory stays.)
    struct Title {
        at: At,
        pending: *mut usize,
        frame: *mut u32,
        ring: *mut [u64; 3],
        /// Where the entries of the last job end.
        end: u32,
    }

    impl Title {
        fn new() -> Title {
            let (pending, frame) = (Box::into_raw(Box::new(0usize)), Box::into_raw(Box::new(1u32)));
            let m = larp_game::mips::mips("b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93").unwrap();
            let globals = larp_game::mips::Globals { jobs_pending: pending as usize, frame: frame as usize, ..m.globals };
            let m = Box::leak(Box::new(larp_game::mips::Mips { globals, ..*m }));
            let ring = Box::into_raw(Box::new([0, 0, u64::from(RING)]));
            Title { at: At { m, base: 0 }, pending, frame, ring, end: 0 }
        }

        /// The title's next frame begins.
        fn next(&mut self) -> u32 {
            // SAFETY: from [`Title::new`].
            unsafe {
                *self.frame += 1;
                *self.frame
            }
        }

        /// The title sends off a job of `textures`, to run from frame `due` on.
        fn sends(&mut self, textures: u32, due: u32) -> usize {
            let job = Box::into_raw(Box::new([0u64; 0x98 / 8])) as usize;
            // SAFETY: the job above, and those in the list.
            unsafe {
                put(job + 0x60, self.ring as usize);
                put(job + 0x68, self.end);
                self.end = (self.end + textures) % RING;
                put(job + 0x6C, self.end);
                put(job + DUE, due);
                let mut last = self.pending as usize;
                while get::<usize>(last) != 0 {
                    last = get(last);
                }
                put(last, job);
            }
            job
        }

        /// The title's pump: the jobs in their order, up to the first whose
        /// frame has not come, or `all` of them. Those that ran.
        fn pump(&mut self, pace: &mut Pace, on: bool, all: bool) -> Vec<usize> {
            let mut ran = Vec::new();
            // SAFETY: the list, and its jobs, from [`Title::sends`].
            unsafe {
                while *self.pending != 0 {
                    let job = *self.pending;
                    if !all && *self.frame < get::<u32>(job + DUE) {
                        break;
                    }
                    *self.pending = get(job);
                    put(job, 0usize);
                    pace.job_ran(&self.at, job, takes(job), on);
                    ran.push(job);
                }
            }
            ran
        }
    }

    fn takes(job: usize) -> Duration {
        // SAFETY: a job from [`Title::sends`].
        EACH * unsafe { textures(job) } as u32
    }

    fn paced() -> Pace {
        Pace { each: EACH.as_nanos() as u64, ..Pace::new() }
    }

    #[test]
    fn a_pack_ends_in_even_parts_two_frames_late_at_most() {
        let (mut title, mut pace) = (Title::new(), paced());
        // 2.5 ms each: 47.5 ms for one frame.
        let jobs: Vec<usize> = (0..19).map(|_| title.sends(250, 0)).collect();
        let mut ran = Vec::new();
        let mut parts = Vec::new();
        while ran.len() < jobs.len() {
            let now = title.pump(&mut pace, true, false);
            parts.push(now.len());
            ran.extend(now);
            title.next();
        }
        assert_eq!(parts, [7, 6, 6]);
        assert_eq!(ran, jobs);
        assert!(pace.left.is_empty());
    }

    #[test]
    fn what_fits_runs_at_once_and_a_frame_runs_one_at_least() {
        let (mut title, mut pace) = (Title::new(), paced());
        for _ in 0..8 {
            title.sends(50, 0);
        }
        assert_eq!(title.pump(&mut pace, true, false).len(), 8);
        title.next();
        // Each longer than the budget.
        title.sends(500, 0);
        title.sends(500, 0);
        for left in [1, 0] {
            assert_eq!(title.pump(&mut pace, true, false).len(), 1);
            // (Also for a pump that comes again in this frame.)
            assert_eq!(title.pump(&mut pace, true, false).len(), 0);
            assert_eq!(pace.left.len(), left);
            title.next();
        }
    }

    #[test]
    fn a_frame_the_title_could_run_no_job_in_is_none_they_were_left_for() {
        let mut pace = paced();
        assert_eq!(pace.ran(5, 1, 400, EACH * 400), 0);
        assert!(pace.waits(&[(2, 400), (3, 400)]));
        // None in the frames 6 to 8.
        assert_eq!(pace.ran(9, 2, 400, EACH * 400), 1);
        assert!(pace.waits(&[(3, 400)]));
        assert_eq!(pace.ran(10, 3, 400, EACH * 400), 2);
        assert!(pace.left.is_empty());
    }

    #[test]
    fn jobs_the_title_itself_stopped_at_were_not_left_by_this() {
        let mut pace = paced();
        // So much waits that this frame runs on, but the title stops at the
        // next job: a read of what it takes away has still to land.
        assert_eq!(pace.ran(5, 1, 100, EACH * 100), 0);
        assert!(!pace.waits(&[(2, 400), (3, 400), (4, 400)]));
        // It has in frame 9, and the others get all their frames from there.
        assert_eq!(pace.ran(9, 2, 400, EACH * 400), 0);
        assert!(pace.waits(&[(3, 400), (4, 400)]));
        assert_eq!(pace.ran(10, 3, 400, EACH * 400), 1);
        assert!(pace.waits(&[(4, 400)]));
        assert_eq!(pace.ran(11, 4, 400, EACH * 400), 2);
        assert!(pace.left.is_empty());
    }

    #[test]
    fn a_job_is_priced_by_those_before_it() {
        let mut pace = Pace::new();
        for frame in 0..64 {
            pace.ran(frame, 1, 100, Duration::from_micros(500));
        }
        assert!((4_900..5_100).contains(&pace.each), "{}", pace.each);
        // A small one says nothing, and one that lost the processor little.
        pace.ran(64, 1, 15, Duration::from_millis(5));
        assert!((4_900..5_100).contains(&pace.each), "{}", pace.each);
        pace.ran(65, 1, 100, Duration::from_millis(90));
        assert!(pace.each < 11_000, "{}", pace.each);
    }

    /// Whatever comes, and however often the switch is flipped: the jobs run
    /// in the title's order, none before the frame it named, and none more
    /// than [`LATE`] of the frames the pump had later than without this.
    #[test]
    fn the_title_s_order_and_its_frames_stand() {
        let mut seed = 1u32;
        let mut random = |below: u32| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 16) % below
        };
        for flips in [false, true] {
            // The same jobs for the title alone, and with this.
            let mut titles = [Title::new(), Title::new()];
            let mut paces = [paced(), paced()];
            let mut sent = [const { Vec::new() }; 2];
            let mut dues = Vec::new();
            // Each job that ran, with which of the pump's frames it was.
            let mut ran: [Vec<(usize, u32)>; 2] = [const { Vec::new() }; 2];
            let mut most = [Duration::ZERO; 2];
            let (mut on, mut turn, mut frame) = (true, 0, 1);
            for step in 0..4_000 {
                // (None in the last frames, so that all have run at the end.)
                let count = if step < 3_990 && random(4) == 0 { random(9) } else { 0 };
                for _ in 0..count {
                    let (textures, due) = (random(400), if random(3) == 0 { frame + 2 } else { 0 });
                    dues.push(due);
                    for (title, sent) in titles.iter_mut().zip(&mut sent) {
                        sent.push(title.sends(textures, due));
                    }
                }
                on ^= flips && random(20) == 0;
                // In some frames the pump can run none, in a few it has to
                // run all.
                let all = random(200) == 0;
                if all || random(5) != 0 {
                    turn += 1;
                    for (i, title) in titles.iter_mut().enumerate() {
                        let now = title.pump(&mut paces[i], i == 1 && on, all);
                        if !all {
                            most[i] = most[i].max(now.iter().map(|job| takes(*job)).sum());
                        }
                        for job in now {
                            assert!(all || dues[ran[i].len()] <= frame);
                            ran[i].push((job, turn));
                        }
                    }
                }
                frame = titles.each_mut().map(Title::next)[0];
            }
            assert!(dues.len() > 3_000);
            for (ran, sent) in ran.iter().zip(&sent) {
                assert!(ran.iter().map(|(job, _)| job).eq(sent), "in the order they were sent");
            }
            let late: Vec<u32> = ran[0].iter().zip(&ran[1]).map(|((_, alone), (_, with))| with - alone).collect();
            assert_eq!(late.iter().max(), Some(&LATE));
            assert!(late.iter().filter(|late| **late != 0).count() > dues.len() / 10);
            // No frame has more to do than the title's worst, but for a job.
            if !flips {
                assert!(most[1] <= most[0] + EACH * 400, "{most:?}");
            }
        }
    }
}

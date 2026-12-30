//! The title's streaming thread and the texture jobs it makes.
//!
//! What the title wishes for, finer levels of what comes near and fewer of
//! what stays behind, goes through a thread of its own. Once a round it sorts
//! the new wishes into lists and makes one job of them, of 512 textures at
//! most: first those that nobody needs any more, then those that lose levels,
//! those with nothing yet, and last those that want finer ones
//! (`larp_game::hooks::StreamJobs`). That is made for a round each frame. But
//! the same thread makes the pieces of the world, which is most of its work,
//! and it has a priority below every other's. With all processors busy the job
//! after a full one came 2 to 11 frames later while the camera drove, and in a
//! tenth to a third of that time there was more to do than one job takes. What
//! had been left behind filled job after job then, for up to four seconds, and
//! what lay ahead stood in line behind it.
//!
//! So, each with a switch of its own (`larp_gpu::live`):
//!
//! - `texture_jobs`: what wants levels goes first, in jobs of its own, as long
//!   as the card and the title's pool have room to take it before the rest is
//!   given back ([`Title::has_room`]). Such a job also need not wait two
//!   frames, as every job must that takes something away. And a round makes up
//!   for the frames since the last one, [`MOST`] of them at most, with a job
//!   for each. The thread that draws still gets one job's worth a frame: the
//!   later ones name the frame they are for ([`Plan`]). The thread also comes
//!   round several times in a frame, at once again whenever a request of its
//!   waits for memory, and the title makes a job in each of these rounds, all
//!   for the same frame. Here they fill what the next two frames have left of
//!   their share, and the rest waits in the lists for the next frame's round.
//! - `stream_thread`: the thread has the normal priority. It does no more for
//!   it, only sooner, and others wait for the locks it holds.
//! - `stream_first` (off): with that one on, it goes ahead of the threads that
//!   have the normal priority too, among the title's own, for [`FIRST`] percent
//!   of the time. Whether the normal one is enough is not known: in the fullest
//!   seconds of a recorded drive, with its own, it had 58 % of the time it
//!   wanted, and the two threads that read first, at the normal one for most of
//!   it, 53 and 89 %. It is asked when the thread wakes and near the end of each
//!   round, and at no other time: a long round (one took about 200 ms of a
//!   processor there) may be ahead to its end.
//!
//! Without them the calls are the title's own, one for one. The numbers
//! ([`line`]) are taken either way.
//!
//! No wish waits for a job that is never made. The title counts a frame with
//! each picture it shows, while it loads as well, and runs its jobs right after
//! (0x14011FD60). Where it waits for its streaming and shows none, it makes
//! jobs of the same lists itself, and after 100 ms on one count it has all of
//! them run, whatever frame they name (0x141474E00). After as long a round
//! makes its job the title's way too ([`STILL`]).

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use Ordering::Relaxed;
use larp_gpu::live::{Live, on};
use larp_hle::modules::placement::{Allowance, Lift};

/// The title's lists of wishes a job is made of, in its order: what is needed
/// no more, what loses levels, what has none yet, what wants finer ones.
const TITLES: [u32; 4] = [3, 2, 0, 1];
/// Those among them that want levels.
const WANTING: [u32; 2] = [0, 1];
/// What a frame is to run of the jobs, in textures: the title's largest job.
const SHARE: u32 = 512;
/// The frames a round makes up for at most.
const MOST: u32 = 8;
/// How long the title's count of its frames may stand still, in milliseconds,
/// before the rounds make their jobs the title's way until it moves again: as
/// long as the title waits itself before it runs its jobs without regard to
/// frames (0x141474E67). Hardly a frame takes that long.
const STILL: u32 = 100;
/// For how much of the time the streaming thread goes first, in percent of one
/// processor's: as much as the two that read first have together.
const FIRST: u32 = 60;
/// The jobs the title has, and how many of them under way from which on a
/// round makes one and no more.
const RING: usize = 64;
const BUSY: usize = 32;
/// What the title's pool and the card's memory must have left for loads to go
/// before what makes room for them. A full job loads 64 MiB.
const POOL_ROOM: u64 = 256 << 20;
const CARD_ROOM: u64 = 64 << 20;

/// In a job: its textures, the pages it takes for what they want (64 KiB each,
/// one for what is smaller), the title's frame it waits for (0: none), and the
/// textures with nothing yet. (+0x78 is no count of what it loads: only what
/// the pool holds back for the pieces smaller than a page.)
const ENTRIES: usize = 0x70;
const PAGES: usize = 0x74;
const FRAME: usize = 0x88;
const FRESH: usize = 0x90;

/// The title's functions and globals, where they are in this process.
struct Title {
    new_job: extern "system" fn(u64) -> usize,
    fill: extern "system" fn(*mut u32, usize, u32, u32) -> u32,
    submit: extern "system" fn(usize) -> i32,
    free_job: extern "system" fn(usize),
    settle: extern "system" fn(u32, u32),
    lock: extern "system" fn(usize),
    unlock: extern "system" fn(usize),
    lists: usize,
    items: usize,
    pages: usize,
    pump_lock: usize,
    jobs: [usize; 3],
    limits: usize,
    used: usize,
    budget: usize,
    frame: usize,
}

static TITLE: OnceLock<Title> = OnceLock::new();

/// A value of `T` at `at`.
///
/// # Safety
/// `at` is readable for `T`.
unsafe fn get<T: Copy>(at: usize) -> T {
    // SAFETY: as the caller says.
    unsafe { (at as *const T).read_unaligned() }
}

/// # Safety
/// `at` is writable for `T`.
unsafe fn put<T>(at: usize, value: T) {
    // SAFETY: as the caller says.
    unsafe { (at as *mut T).write_unaligned(value) }
}

/// The work of the job at `job`, a frame's being [`SHARE`]: each of the title's
/// limits is as much of it. (The last texture may take a job far past the limit
/// of its pages. It is a full one all the same, and none can be cut in two.)
///
/// # Safety
/// The title's job, not given back.
unsafe fn work(job: usize) -> u32 {
    // SAFETY: as the caller says.
    let [fresh, entries, pages] = [FRESH, ENTRIES, PAGES].map(|at| unsafe { get::<u32>(job + at) });
    entries.max(fresh.saturating_mul(4)).max((pages / 2).min(SHARE))
}

/// Who asks for a job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum By {
    /// A round of the streaming thread, which makes its jobs our way.
    Ours,
    /// One that makes its job as the title does.
    Titles,
    /// The title where it waits for its streaming, again and again within a
    /// frame, and after a while without regard to frames. That stays as it is.
    Waiting,
}

/// A job that was sent off.
struct Made {
    /// It has all it may have, so more of the same may be waiting.
    full: bool,
    /// The pool, or the jobs' ring, had no room for one more texture.
    short: bool,
    /// The wishes for levels it took from the lists.
    wanting: u32,
}

/// What a round has sent off so far.
#[derive(Debug, Default)]
struct Sent {
    jobs: u32,
    full: u32,
    /// The jobs of loads alone.
    ahead: u32,
    /// The jobs' work, a frame's being [`SHARE`].
    share: u32,
    /// The wishes for levels that were waiting, and those taken from the lists.
    waiting: u32,
    wanting: u32,
    /// The bytes they take for what they load.
    loads: u64,
    /// It was not the first of its frame; it left what waits, the next frames
    /// having their share; it made its job the title's way, no frame coming.
    again: bool,
    no_room: bool,
    still: bool,
}

/// What the coming frames have to do: the title's frame the last job is for
/// that waits, and the work of that one. The title runs its jobs in their
/// order, so none that is sent off later runs before it.
#[derive(Debug, Clone, Copy)]
struct Plan {
    at: u32,
    filled: u32,
}

impl Plan {
    /// With no job waiting. The title's frame is `now`, whose jobs have run:
    /// it counts a frame, and right after that its pump runs what is for this
    /// one. A new job so runs in the next, at the earliest.
    fn new(now: u32) -> Self {
        Self { at: now.wrapping_add(1), filled: 0 }
    }

    /// How many frames after `now` it ends.
    fn ahead(self, now: u32) -> u32 {
        self.at.wrapping_sub(now)
    }

    /// Whether the two frames after `now` have something of their share left.
    /// (The second is the first that the title lets a job have which takes
    /// something away.)
    fn has_room(self, now: u32) -> bool {
        (self.ahead(now), self.filled) < (2, SHARE)
    }

    /// The title's frame for a job of `share` that may run from `own` on: the
    /// first that does not have its share already from the jobs before it.
    fn frame_for(&mut self, own: u32, share: u32) -> u32 {
        if own.wrapping_sub(self.at) as i32 > 0 {
            *self = Self { at: own, filled: 0 };
        }
        if self.filled > 0 && self.filled.saturating_add(share) > SHARE {
            *self = Self { at: self.at.wrapping_add(1), filled: 0 };
        }
        self.filled = self.filled.saturating_add(share);
        self.at
    }
}

impl Title {
    /// Whether loads may go before what is given back: the title's pool and
    /// the card (`card`: what it has left below its target) then have room for
    /// both for a while. `sent` is what this round has sent, which the card's
    /// figure does not know of yet.
    ///
    /// # Safety
    /// The title's globals are mapped.
    unsafe fn has_room(&self, card: Option<u64>, sent: &Sent) -> bool {
        // SAFETY: two aligned u64 of the title's, read as it reads them.
        let pool = unsafe { get::<u64>(self.budget).saturating_sub(get::<u64>(self.used)) };
        pool >= POOL_ROOM && card.is_some_and(|card| card >= CARD_ROOM + sent.loads)
    }

    /// What the waiting jobs have the frames after `now` do.
    ///
    /// Each names a frame since it was made, but not all of them ran in it.
    /// The pump stops at the first job with a texture that is still being read,
    /// for some frames at times, and what these were to do is due at once then.
    /// So is what the title made its own way, and what is for frames it counted
    /// without a picture. What is more than a frame's share of that names the
    /// next ones from here on.
    ///
    /// # Safety
    /// Under the lock of the jobs.
    unsafe fn planned(&self, now: u32) -> Plan {
        let mut plan = Plan::new(now);
        let next = plan.at;
        // SAFETY: the title's list of the jobs that wait, each with the next
        // at +0.
        let mut job = unsafe { get::<usize>(self.jobs[0]) };
        for _ in 0..RING {
            if job == 0 {
                break;
            }
            // SAFETY: a job of that list, as for the rest here.
            let (named, share) = unsafe { (get::<u32>(job + FRAME), work(job)) };
            // (One that names none waits for none.)
            let later = named.wrapping_sub(next) as i32;
            // (None is made for a frame farther off than that: it is one of a
            // count that began again.)
            let own = if (1..=4 * MOST as i32).contains(&later) { named } else { next };
            let at = plan.frame_for(own, share);
            // What runs next in any case is left as it is. The pump may be
            // about to, for the frame just counted, and a first job that is put
            // off each time would never run.
            if later > 0 || at != next {
                // SAFETY: as above.
                unsafe { put(job + FRAME, at) }
            }
            // SAFETY: as above.
            job = unsafe { get::<usize>(job) };
        }
        plan
    }

    /// Whether any wish waits.
    ///
    /// # Safety
    /// Under the lock of the wishes.
    unsafe fn has_wishes(&self) -> bool {
        // SAFETY: the first item of each of the title's lists, 0 for none.
        TITLES.iter().any(|&list| unsafe { get::<u16>(self.lists + 4 * list as usize) } != 0)
    }

    /// The jobs under way: pending, reading or landed.
    ///
    /// # Safety
    /// Under the lock of the jobs.
    unsafe fn under_way(&self) -> usize {
        let mut n = 0;
        for list in self.jobs {
            // SAFETY: a list of the title's jobs, each with the next at +0.
            let mut job = unsafe { get::<usize>(list) };
            while job != 0 && n < BUSY {
                n += 1;
                // SAFETY: as above.
                job = unsafe { get::<usize>(job) };
            }
        }
        n
    }

    /// Lets the thread that draws at the jobs, if it waits for them: whoever
    /// waits for the title's lock gets it before one that comes again.
    ///
    /// # Safety
    /// This thread has the lock of the jobs, as the title's caller took it.
    unsafe fn let_in(&self) {
        // SAFETY: the lock's depth, which only its owner changes.
        if unsafe { get::<u32>(self.pump_lock + 0x10) } == 1 {
            (self.unlock)(self.pump_lock);
            (self.lock)(self.pump_lock);
        }
    }

    /// The items from the front of `list` on, `most` of them at most: each
    /// item's place in the title's array, and the address of it.
    ///
    /// # Safety
    /// Under the lock of the wishes, which this thread has.
    unsafe fn items(&self, list: u32, most: u32) -> impl Iterator<Item = (usize, usize)> + '_ {
        // SAFETY: the list's first item, 1 the first of the array.
        let mut next = unsafe { get::<u16>(self.lists + 4 * list as usize) };
        // SAFETY: the pointer to the items.
        let items = unsafe { get::<usize>(self.items) };
        // (A list has no more than there are items.)
        (0..most.min(u16::MAX.into())).map_while(move |_| {
            let place = usize::from(next).checked_sub(1)?;
            let item = items + 16 * place;
            // SAFETY: an item of the title's list, the next one at +2.
            next = unsafe { get::<u16>(item + 2) };
            Some((place, item))
        })
    }
}

/// Since when a wish waits (ms, [`now_ms`]), and the last round it waited in.
#[derive(Clone, Copy, Default)]
struct Wait {
    since: u32,
    round: u32,
}

/// The rounds of the title's streaming thread, as far as the next needs them.
struct Rounds {
    /// The title's frame of the last round, since when the rounds find its
    /// count there ([`now_ms`]), and the rounds so far.
    frame: u32,
    since: u32,
    round: u32,
    /// By the item's place in the title's array.
    waits: Vec<Wait>,
}

static ROUNDS: Mutex<Rounds> = Mutex::new(Rounds::NEW);

impl Rounds {
    const NEW: Self = Self { frame: 0, since: 0, round: 1, waits: Vec::new() };

    /// Notes since when each wish for levels waits, and how many there are.
    ///
    /// # Safety
    /// As [`Self::make`].
    unsafe fn look(&mut self, t: &Title, now: u32) -> u32 {
        self.round = self.round.wrapping_add(1).max(2);
        self.waits.resize(1 << 16, Wait::default());
        let (mut n, mut oldest) = (0, 0);
        for list in WANTING {
            // SAFETY: as the caller says.
            for (place, _) in unsafe { t.items(list, u32::MAX) } {
                let wait = &mut self.waits[place];
                // One that did not wait in the last round is a new wish.
                if wait.round != self.round - 1 {
                    wait.since = now;
                }
                wait.round = self.round;
                oldest = oldest.max(now.wrapping_sub(wait.since));
                n += 1;
            }
        }
        WAITING.fetch_add(n, Relaxed);
        WAITING_MOST.fetch_max(n, Relaxed);
        OLDEST_MS.fetch_max(oldest, Relaxed);
        n
    }

    /// In place of the title's function that makes a round's job, at `now`
    /// ([`now_ms`]). `card` as for [`Title::has_room`], None to let no load go
    /// first.
    ///
    /// # Safety
    /// As the title calls its own: on the thread that has the lock of the
    /// wishes and, once, the lock of the jobs.
    unsafe fn make(&mut self, t: &Title, force: u32, by: By, card: Option<u64>, now: u32) -> Sent {
        // SAFETY: the title's count of its frames.
        let frame = unsafe { get::<u32>(t.frame) };
        let passed = frame.wrapping_sub(self.frame);
        if by != By::Waiting && passed != 0 {
            (self.frame, self.since) = (frame, now);
        }
        let again = by != By::Waiting && passed == 0;
        let still = by == By::Ours && now.wrapping_sub(self.since) >= STILL;
        let passed = passed.clamp(1, MOST);
        // SAFETY: as the caller says.
        let waiting = unsafe { self.look(t, now) };
        // SAFETY: as the caller says.
        let mut plan = (by == By::Ours && !still).then(|| unsafe { t.planned(frame) });
        let mut sent = Sent { waiting, again, still, ..Sent::default() };
        let mut wanting = waiting;
        loop {
            // A frame that had its round gets no more than what the next two
            // have room for. The next round will sort the rest anew.
            if again && plan.is_some_and(|plan| !plan.has_room(frame)) {
                // SAFETY: as the caller says.
                sent.no_room = sent.jobs == 0 && unsafe { t.has_wishes() };
                break;
            }
            // (Nor do loads go further ahead than a round makes up for, while
            // the pump is stopped: they would only stand in line there.)
            let first = wanting > 0
                && sent.share < passed * SHARE
                && plan.is_some_and(|plan| plan.ahead(frame) <= MOST)
                // SAFETY: as the caller says.
                && unsafe { t.has_room(card, &sent) };
            // SAFETY: as the caller says, for each of the three.
            let ahead = if first { unsafe { self.job(t, &WANTING, force, plan.as_mut(), &mut sent) } } else { None };
            let is_ahead = ahead.is_some();
            // What only makes room is planned until the next round is likely
            // to come, going by the last one, and no further: what that one
            // finds to load waits behind it. (Two frames ahead is the first
            // the title lets it have.)
            if !is_ahead && !again && plan.is_some_and(|plan| plan.ahead(frame) >= passed.max(2)) {
                break;
            }
            let made = match ahead {
                Some(made) => made,
                None => match unsafe { self.job(t, &TITLES, force, plan.as_mut(), &mut sent) } {
                    Some(made) => made,
                    None => break,
                },
            };
            sent.jobs += 1;
            sent.full += u32::from(made.full);
            sent.ahead += u32::from(is_ahead);
            sent.wanting += made.wanting;
            // (Of a job that was not full, what is left may not go yet.)
            wanting = if is_ahead && !made.full { 0 } else { wanting.saturating_sub(made.wanting) };
            let more = made.full || is_ahead;
            // SAFETY: as the caller says.
            if plan.is_none() || !more || made.short || unsafe { t.under_way() } >= BUSY {
                break;
            }
            // SAFETY: as the caller says.
            unsafe { t.let_in() };
        }
        PLANNED.fetch_max(plan.map_or(0, |plan| plan.ahead(frame)), Relaxed);
        sent
    }

    /// One job from `lists` in their order, with the title's calls, and with a
    /// `plan` for a frame that has room for it. None if there was nothing to
    /// send.
    ///
    /// # Safety
    /// As [`Self::make`].
    unsafe fn job(
        &mut self,
        t: &Title,
        lists: &[u32],
        force: u32,
        plan: Option<&mut Plan>,
        sent: &mut Sent,
    ) -> Option<Made> {
        // SAFETY: the title's lists, pool and functions, called as its own
        // function calls them, and the job it gave us until we let go of its
        // lock.
        unsafe {
            if !t.has_wishes() {
                return None;
            }
            let job = (t.new_job)(get::<u64>(t.budget).wrapping_sub(get::<u64>(t.used)));
            if job == 0 {
                return None;
            }
            let mut taken = [0u32; 4];
            let mut short = false;
            for &list in lists {
                if (t.fill)(&mut taken[list as usize], job, list, force) & 0xFF == 0 {
                    short = true;
                    break;
                }
            }
            if (t.submit)(job) == -1 {
                (t.free_job)(job);
                return None;
            }
            let [fresh, entries, pages] = [FRESH, ENTRIES, PAGES].map(|at| get::<u32>(job + at));
            let [most_fresh, most, most_pages] = [0, 1, 2].map(|i| get::<u32>(t.limits + 4 * i));
            let share = work(job);
            if let Some(plan) = plan {
                // (Without a frame it runs in the next one. The title looks at
                // this one of a waiting job only: once what the job loads has
                // landed it names another.)
                let next = self.frame.wrapping_add(1);
                let own = match get::<u32>(job + FRAME) {
                    0 => next,
                    due => due,
                };
                let at = plan.frame_for(own, share);
                if at != own {
                    put(job + FRAME, at);
                }
            }
            sent.share += share;
            sent.loads += u64::from(pages) << 16;
            self.sent_off(t, &taken);
            for list in TITLES {
                (t.settle)(taken[list as usize], list);
            }
            Some(Made {
                full: fresh >= most_fresh || entries >= most || pages > most_pages,
                short,
                wanting: taken[0] + taken[1],
            })
        }
    }

    /// Notes for the wishes for levels a job just took (`taken` of each list),
    /// by the slot of their textures, since when they wait ([`usable`]).
    ///
    /// # Safety
    /// As [`Self::make`], the job submitted and its wishes not settled yet.
    unsafe fn sent_off(&mut self, t: &Title, taken: &[u32; 4]) {
        for list in WANTING {
            // SAFETY: as the caller says: those taken are the first ones.
            for (place, item) in unsafe { t.items(list, taken[list as usize]) } {
                // SAFETY: the item's texture, and the bands it wants and has.
                let what = unsafe { get::<u32>(item + 4) };
                let since = std::mem::take(&mut self.waits[place]).since;
                if (what >> 26) & 7 == (what >> 23) & 7 {
                    continue; // (It has them already, and is in no job.)
                }
                // SAFETY: the texture's record, whose slot the job gave it.
                let slot = unsafe {
                    let page = get::<usize>(t.pages + 8 * ((what >> 15) & 0xFF) as usize);
                    get::<u16>(page + 8 * (what & 0x7FFF) as usize + 6)
                };
                SINCE[usize::from(slot)].store(since, Relaxed);
            }
        }
    }
}

/// Milliseconds since the first call, never 0.
fn now_ms() -> u32 {
    static START: LazyLock<Instant> = LazyLock::new(Instant::now);
    (START.elapsed().as_millis() as u32).saturating_add(1)
}

/// Since the last line. Of the rounds: how many, the longest time between two
/// (us), the wishes for levels found waiting, in all and at most, and the
/// longest that one of them had waited; those left waiting after the rounds'
/// jobs, and how many rounds left some; the jobs, those of loads alone, those
/// that were full, and the wishes for levels they took; how many frames ahead
/// the jobs were planned at most; and the rounds that were not the first of
/// their frame, those of them that left what waited, the next frames having
/// their share, and those that went the title's way since no frame came.
static TURNS: AtomicU32 = AtomicU32::new(0);
static APART_US: AtomicU32 = AtomicU32::new(0);
static WAITING: AtomicU32 = AtomicU32::new(0);
static WAITING_MOST: AtomicU32 = AtomicU32::new(0);
static OLDEST_MS: AtomicU32 = AtomicU32::new(0);
static LEFT_ALL: AtomicU32 = AtomicU32::new(0);
static LEFT_ROUNDS: AtomicU32 = AtomicU32::new(0);
static JOBS: AtomicU32 = AtomicU32::new(0);
static AHEAD: AtomicU32 = AtomicU32::new(0);
static FULL: AtomicU32 = AtomicU32::new(0);
static TAKEN: AtomicU32 = AtomicU32::new(0);
static PLANNED: AtomicU32 = AtomicU32::new(0);
static AGAIN: AtomicU32 = AtomicU32::new(0);
static NO_ROOM: AtomicU32 = AtomicU32::new(0);
static STOOD: AtomicU32 = AtomicU32::new(0);

/// What the title's frames had to do for its jobs, whoever made them: the last
/// frame that ran one, and its work ([`work`]); since the last line the most of
/// any frame, how many frames ran some, and how many of them more than a share.
struct Ran {
    frame: AtomicU32,
    work: AtomicU32,
    most: AtomicU32,
    frames: AtomicU32,
    over: AtomicU32,
}

static RAN: Ran = Ran::new();

impl Ran {
    const fn new() -> Self {
        Self {
            frame: AtomicU32::new(0),
            work: AtomicU32::new(0),
            most: AtomicU32::new(0),
            frames: AtomicU32::new(0),
            over: AtomicU32::new(0),
        }
    }

    /// A job of `work` ran in the title's `frame`. (One comes after the other:
    /// the title has the lock of its jobs.)
    fn job(&self, frame: u32, work: u32) {
        let before = if self.frame.swap(frame, Relaxed) == frame { self.work.load(Relaxed) } else { 0 };
        let all = before.saturating_add(work);
        self.work.store(all, Relaxed);
        self.most.fetch_max(all, Relaxed);
        self.frames.fetch_add(u32::from(before == 0 && all > 0), Relaxed);
        self.over.fetch_add(u32::from(before <= SHARE && all > SHARE), Relaxed);
    }
}

/// The title's pump just ran the job at `job`, on the thread that draws.
///
/// # Safety
/// The title's job, which it has under way, under its lock.
pub(crate) unsafe fn ran(job: usize) {
    if let Some(t) = TITLE.get() {
        // SAFETY: the title's count of its frames, and the caller's job.
        unsafe { RAN.job(get(t.frame), work(job)) }
    }
}

/// The wishes for levels the last round left waiting, for want of a job.
static LEFT: AtomicU32 = AtomicU32::new(0);

/// Whether the wishes for levels back up behind the jobs: more than a job's
/// worth of them were left after the last round.
pub(super) fn backed_up() -> bool {
    LEFT.load(Relaxed) >= SHARE
}

/// By a texture's slot: since when the wish waits that its last job loads for,
/// 0 once it has what it asked for.
static SINCE: [AtomicU32; 1 << 16] = [const { AtomicU32::new(0) }; 1 << 16];

/// How long the wishes waited until their levels were there, a count for each
/// quarter of a doubling, and the longest.
static WAITED: [AtomicU32; 124] = [const { AtomicU32::new(0) }; 124];
static WAITED_MOST: AtomicU32 = AtomicU32::new(0);

/// Where a wait of `ms` is counted in [`WAITED`].
fn step(ms: u32) -> usize {
    if ms < 4 {
        return ms as usize;
    }
    let top = 31 - ms.leading_zeros();
    (4 * (top - 1) + ((ms >> (top - 2)) & 3)) as usize
}

/// The waits of a step end below this.
fn step_end(step: usize) -> u32 {
    if step < 4 {
        return step as u32 + 1;
    }
    let (top, quarter) = (step as u32 / 4 + 1, step as u32 % 4);
    (u64::from(5 + quarter) << (top - 2)).min(u32::MAX.into()) as u32
}

/// The wait that `part` of `counts` stay below, by the end of its step.
fn quantile(counts: &[u32], part: f64) -> Option<u32> {
    let all: u64 = counts.iter().map(|&n| u64::from(n)).sum();
    let mut left = (all as f64 * part).ceil().max(1.0) as u64;
    for (i, &n) in counts.iter().enumerate() {
        if u64::from(n) >= left {
            return Some(step_end(i));
        }
        left -= u64::from(n);
    }
    None
}

/// The levels a job loaded for the texture of the title at `texinfo` are what
/// it shows from now on.
pub(crate) fn usable(texinfo: usize) {
    if texinfo == 0 || TITLE.get().is_none() {
        return;
    }
    // SAFETY: the title's record of the texture, its slot at +6.
    let since = &SINCE[usize::from(unsafe { get::<u16>(texinfo + 6) })];
    if since.load(Relaxed) == 0 {
        return;
    }
    let since = since.swap(0, Relaxed);
    if since != 0 {
        let ms = now_ms().saturating_sub(since);
        WAITED[step(ms)].fetch_add(1, Relaxed);
        WAITED_MOST.fetch_max(ms, Relaxed);
    }
}

/// `tex_stream_round` as it was.
static ROUND: AtomicUsize = AtomicUsize::new(0);

/// The streaming thread's priority, what it has and its own, for the line.
static PRIORITY: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];

/// How often it was told to go ahead of the threads with the normal priority:
/// near the end of a round, and when it woke.
static WENT_FIRST: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];

thread_local! {
    /// Whether this is the streaming thread, in a round of its.
    static IN_ROUND: Cell<bool> = const { Cell::new(false) };
    /// The streaming thread's place among the others.
    static PLACE: RefCell<(Lift, Allowance)> =
        const { RefCell::new((Lift::new(), Allowance::new(FIRST))) };
}

/// Gives the streaming thread, which calls this, the place it may have from now
/// on. The priority it has then, and its own.
fn place() -> (i32, i32) {
    PLACE.with_borrow_mut(|(lift, allowance)| {
        let first = on(Live::StreamThread) && on(Live::StreamFirst);
        if !first {
            // (Else what it ran meanwhile, not ahead, would count once it is on.)
            *allowance = Allowance::new(FIRST);
        }
        lift.aim(first && allowance.ahead());
        lift.apply(on(Live::StreamThread))
    })
}

/// The streaming thread slept and goes on. What it left of its part meanwhile
/// is there for the round that begins.
pub(super) fn woken() {
    if on(Live::StreamFirst) {
        WENT_FIRST[1].fetch_add(u32::from(place().0 > 0), Relaxed);
    }
}

/// In place of `tex_stream_round()`, which only the streaming thread calls,
/// once a round.
extern "system" fn rounding() {
    thread_local! {
        static LAST: Cell<Option<Instant>> = const { Cell::new(None) };
    }
    let now = Instant::now();
    if let Some(last) = LAST.replace(Some(now)) {
        APART_US.fetch_max(u32::try_from((now - last).as_micros()).unwrap_or(u32::MAX), Relaxed);
    }
    TURNS.fetch_add(1, Relaxed);
    let (has, own) = place();
    WENT_FIRST[0].fetch_add(u32::from(has > 0), Relaxed);
    PRIORITY[0].store(has as u32, Relaxed);
    PRIORITY[1].store(own as u32, Relaxed);
    // SAFETY: the function as it was.
    let original: extern "system" fn() = unsafe { std::mem::transmute(ROUND.load(Ordering::Acquire)) };
    IN_ROUND.set(true);
    original();
    IN_ROUND.set(false);
}

/// In place of `tex_stream_make_job(force)`, `force` to have it run without
/// regard to frames.
extern "system" fn making(force: u32) {
    let Some(title) = TITLE.get() else { return };
    let by = match IN_ROUND.get() && force & 0xFF == 0 {
        true if on(Live::TextureJobs) => By::Ours,
        true => By::Titles,
        false => By::Waiting,
    };
    let card = (larp_hle::cardmem::pressure_level() == 0).then(larp_hle::cardmem::card_room);
    let mut rounds = ROUNDS.lock().unwrap_or_else(PoisonError::into_inner);
    // SAFETY: the title's call, on the thread and with the locks it has there.
    let sent = unsafe { rounds.make(title, force, by, card, now_ms()) };
    drop(rounds);
    AGAIN.fetch_add(sent.again.into(), Relaxed);
    NO_ROOM.fetch_add(sent.no_room.into(), Relaxed);
    STOOD.fetch_add(sent.still.into(), Relaxed);
    let left = sent.waiting - sent.wanting.min(sent.waiting);
    LEFT.store(left, Relaxed);
    LEFT_ALL.fetch_add(left, Relaxed);
    LEFT_ROUNDS.fetch_add(u32::from(left > 0), Relaxed);
    JOBS.fetch_add(sent.jobs, Relaxed);
    AHEAD.fetch_add(sent.ahead, Relaxed);
    FULL.fetch_add(sent.full, Relaxed);
    TAKEN.fetch_add(sent.wanting, Relaxed);
}

/// The camera's way since the last line.
struct Way {
    since: Option<Instant>,
    at: Option<[f32; 4]>,
    metres: f32,
    driving: u32,
    frames: u32,
}

static WAY: Mutex<Way> = Mutex::new(Way { since: None, at: None, metres: 0.0, driving: 0, frames: 0 });

/// Once a frame, on the thread that draws: where the camera is, and whether
/// the title takes the player for one who drives fast. Every 5 seconds the
/// line.
pub(super) fn frame(driving: bool, camera: Option<[f32; 4]>) {
    if TITLE.get().is_none() {
        return;
    }
    let Ok(mut way) = WAY.try_lock() else { return };
    let now = Instant::now();
    if let (Some(from), Some(to)) = (way.at, camera) {
        let step = (0..3).map(|i| (to[i] - from[i]).powi(2)).sum::<f32>().sqrt();
        // (A cut to another place is no way.)
        if step < 50.0 {
            way.metres += step;
        }
    }
    way.at = camera;
    way.frames += 1;
    way.driving += u32::from(driving);
    let since = *way.since.get_or_insert(now);
    let took = now - since;
    if took >= Duration::from_secs(5) {
        let (metres, driving, frames) = (way.metres, way.driving, way.frames);
        *way = Way { since: Some(now), at: camera, metres: 0.0, driving: 0, frames: 0 };
        drop(way);
        line(took.as_secs_f32(), metres, 100 * driving / frames.max(1));
    }
}

/// What a test compares: how long the wishes for textures waited until their
/// levels were there, how many waited for a job, and what the rounds did.
fn line(seconds: f32, metres: f32, driving_percent: u32) {
    let take = |n: &AtomicU32| n.swap(0, Relaxed);
    let turns = take(&TURNS);
    let waited: Vec<u32> = WAITED.iter().map(take).collect();
    let [waiting, left] = [&WAITING, &LEFT_ALL].map(|n| take(n) as f32 / turns.max(1) as f32);
    let (cut, spared) = super::stream_speed::take_cut();
    // Those whose job is under way. A wish that was taken back meanwhile, or
    // whose texture went, never comes: no job takes this long.
    let now = now_ms();
    let mut loading = 0;
    for since in &SINCE {
        match since.load(Relaxed) {
            0 => {}
            at if now.saturating_sub(at) > 20_000 => _ = since.compare_exchange(at, 0, Relaxed, Relaxed),
            _ => loading += 1,
        }
    }
    let ways = (super::stream_speed::rule_name(), on(Live::TextureJobs), on(Live::StreamThread), on(Live::AsDriven));
    let first = on(Live::StreamFirst);
    if turns == 0 && waited.iter().all(|&n| n == 0) {
        take(&WAITED_MOST);
        return;
    }
    tracing::info!(
        speed_rule = ways.0,
        texture_jobs = ways.1,
        stream_thread = ways.2,
        stream_first = first,
        as_driven = ways.3,
        metres = format_args!("{metres:.0}"),
        driving_percent,
        got_finer = waited.iter().sum::<u32>(),
        waited_ms_median = quantile(&waited, 0.5),
        waited_ms_90 = quantile(&waited, 0.9),
        waited_ms_most = take(&WAITED_MOST),
        below_wish_waiting = format_args!("{waiting:.0}"),
        below_wish_waiting_most = take(&WAITING_MOST),
        below_wish_loading = loading,
        longest_in_line_ms = take(&OLDEST_MS),
        put_off = format_args!("{left:.0}"),
        put_off_rounds = take(&LEFT_ROUNDS),
        cut_by_speed_rule = cut,
        spared_by_speed_rule = spared,
        rounds_a_second = format_args!("{:.1}", turns as f32 / seconds),
        rounds_apart_ms_most = take(&APART_US) / 1000,
        rounds_ahead = take(&WENT_FIRST[0]),
        woken_ahead = take(&WENT_FIRST[1]),
        jobs = take(&JOBS),
        jobs_of_loads = take(&AHEAD),
        jobs_full = take(&FULL),
        jobs_planned_ahead_most = take(&PLANNED),
        // (In shares, the title's largest job being one; how many frames ran
        // more than that, of those that ran a job; and the rounds that were not
        // the first of their frame, all and those that found no room.)
        frame_shares_most = format_args!("{:.1}", take(&RAN.most) as f32 / SHARE as f32),
        frames_over_share = format_args!("{}/{}", take(&RAN.over), take(&RAN.frames)),
        rounds_again = format_args!("{}/{}", take(&AGAIN), take(&NO_ROOM)),
        rounds_stood = take(&STOOD),
        taken = take(&TAKEN),
        priority = PRIORITY[0].load(Relaxed) as i32,
        priority_own = PRIORITY[1].load(Relaxed) as i32,
        card_room_mb = larp_hle::cardmem::card_room() >> 20,
        "Streamed textures in the last 5 seconds: from the wish to the finer levels, and who waited for a job"
    );
}

/// Puts both in place in the title's image at `base`, if it is a build we know
/// them of. Call before the title runs.
pub(super) fn install(hash: &str, base: usize) {
    let hooks = larp_game::hooks::hooks(hash);
    let Some((jobs, counts)) = hooks.and_then(|h| h.stream_jobs.zip(h.mip_counts)) else {
        tracing::warn!("texture jobs: not known of this build, they stay the title's");
        return;
    };
    let Some(frame) = larp_game::mips::mips(hash).map(|m| base + m.globals.frame) else { return };
    // SAFETY: the functions of this exact image (its hash) at `base`, with the
    // signatures read in its code (`StreamJobs`).
    let title = unsafe {
        use std::mem::transmute;
        Title {
            new_job: transmute::<usize, extern "system" fn(u64) -> usize>(base + jobs.new_job),
            fill: transmute::<usize, extern "system" fn(*mut u32, usize, u32, u32) -> u32>(base + jobs.fill),
            submit: transmute::<usize, extern "system" fn(usize) -> i32>(base + jobs.submit),
            free_job: transmute::<usize, extern "system" fn(usize)>(base + jobs.free_job),
            settle: transmute::<usize, extern "system" fn(u32, u32)>(base + jobs.settle),
            lock: transmute::<usize, extern "system" fn(usize)>(base + jobs.lock),
            unlock: transmute::<usize, extern "system" fn(usize)>(base + jobs.unlock),
            lists: base + jobs.lists,
            items: base + jobs.items,
            pages: base + jobs.pages,
            pump_lock: base + jobs.pump_lock,
            jobs: jobs.jobs.map(|list| base + list),
            limits: base + counts.limits,
            used: base + counts.used,
            budget: base + counts.budget,
            frame,
        }
    };
    let _ = TITLE.set(title);
    // SAFETY: the table is for this exact image, mapped at `base`, whose bytes
    // each call compares first; both replacements have the function's
    // signature, and no title code runs yet.
    let made = unsafe { larp_loader::replace(base + jobs.make.rva, jobs.make.entry, making as *const () as usize) };
    if let Err(e) = made {
        tracing::warn!("texture jobs: they stay the title's: {e}");
        return;
    }
    let (r, hook) = (&jobs.round, rounding as *const () as usize);
    // SAFETY: as above.
    if let Err(e) = unsafe { larp_loader::detour(base + r.rva, r.entry, r.rip_relative, hook, &ROUND) } {
        tracing::warn!("texture jobs: the streaming thread keeps its priority: {e}");
    }
    tracing::info!("texture jobs: made here, in the title's place");
}

#[cfg(test)]
mod tests;

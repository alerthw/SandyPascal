//! A stand-in for the title: its lists of wishes, its jobs, its functions as
//! far as a round calls them, and its frames with the pump that runs the jobs.

use super::*;

/// What it has of memory stays.
fn room<T: Copy + Default>(n: usize) -> usize {
    Box::leak(vec![T::default(); n].into_boxed_slice()).as_mut_ptr() as usize
}

#[derive(Default)]
struct Stand {
    lists: usize,
    items: usize,
    texinfos: usize,
    pending: usize,
    frame: usize,
    items_made: usize,
    /// The list whose fill finds the pool without room.
    no_room_at: Option<u32>,
    /// No wish may go now.
    refuses: bool,
    /// The pump stops at its first job: a texture of that is still being read.
    stops: bool,
    /// The clock ([`now_ms`]).
    ms: u32,
    /// The textures of all jobs that ran.
    done: u32,
    /// What was called.
    calls: Vec<String>,
}

thread_local! {
    static STAND: RefCell<Stand> = RefCell::default();
}

fn said(what: String) {
    STAND.with_borrow_mut(|s| s.calls.push(what));
}

extern "system" fn new_job(room_left: u64) -> usize {
    said(format!("new {room_left}"));
    room::<u64>(0x98 / 8)
}

/// Takes items until the job has 512 or 128 with nothing yet. (The title puts
/// those it leaves at the end of the list, in their order: no change.)
extern "system" fn fill(taken: *mut u32, job: usize, list: u32, force: u32) -> u32 {
    said(format!("fill {list} {force}"));
    STAND.with_borrow(|s| {
        let mut n = 0;
        // SAFETY: the stand-in's own memory, and the caller's count.
        unsafe {
            let mut at = get::<u16>(s.lists + 4 * list as usize);
            let may = |job| !s.refuses && get::<u32>(job + ENTRIES) < 512 && (list != 0 || get::<u32>(job + FRESH) < 128);
            while at != 0 && may(job) {
                put(job + ENTRIES, get::<u32>(job + ENTRIES) + 1);
                put(job + FRESH, get::<u32>(job + FRESH) + u32::from(list == 0));
                put(job + PAGES, get::<u32>(job + PAGES) + u32::from(list < 2));
                put(job + 0x10, get::<u32>(job + 0x10) | 1 << list);
                n += 1;
                at = get::<u16>(s.items + 16 * (usize::from(at) - 1) + 2);
            }
            *taken = n;
        }
        u32::from(s.no_room_at != Some(list)) | 0xABC0_0000
    })
}

extern "system" fn submit(job: usize) -> i32 {
    said("submit".into());
    STAND.with_borrow(|s| {
        // SAFETY: the stand-in's own memory.
        unsafe {
            if get::<u32>(job + ENTRIES) == 0 {
                return -1;
            }
            let takes_away = get::<u32>(job + 0x10) & 0b1100 != 0;
            let frame = get::<u32>(s.frame);
            put(job + FRAME, if takes_away { frame + 2 } else { 0 });
            put(job + 0x20, frame);
            let mut last = s.pending;
            while get::<usize>(last) != 0 {
                last = get(last);
            }
            put(last, job);
        }
        0
    })
}

extern "system" fn free_job(_: usize) {
    said("free".into());
}

extern "system" fn settle(taken: u32, list: u32) {
    said(format!("settle {list} {taken}"));
    STAND.with_borrow(|s| {
        for _ in 0..taken {
            // SAFETY: the stand-in's own memory.
            unsafe {
                let at = s.lists + 4 * list as usize;
                let item = s.items + 16 * (usize::from(get::<u16>(at)) - 1);
                put(at, get::<u16>(item + 2));
                put(item + 8, 0u32);
            }
        }
    });
}

extern "system" fn lock(at: usize) {
    said("lock".into());
    // SAFETY: the stand-in's own memory.
    unsafe { put(at + 0x10, get::<u32>(at + 0x10) + 1) }
}

extern "system" fn unlock(at: usize) {
    said("unlock".into());
    // SAFETY: as above.
    unsafe { put(at + 0x10, get::<u32>(at + 0x10) - 1) }
}

const MIB: u64 = 1 << 20;

fn title() -> Title {
    let lists = room::<u64>(4);
    let (items, texinfos, pages) = (room::<u64>(2 * 8192), room::<u64>(8192), room::<u64>(256));
    let (at_items, jobs, pump_lock) = (room::<u64>(1), room::<u64>(3), room::<u64>(4));
    let (limits, used, budget, frame) = (room::<u32>(3), room::<u64>(1), room::<u64>(1), room::<u32>(1));
    // SAFETY: the memory just made.
    unsafe {
        put(at_items, items);
        put(pages, texinfos);
        put(limits, [128u32, 512, 1024]);
        put(budget, 4000 * MIB);
        put(used, 2000 * MIB);
        put(frame, 100u32);
        put(pump_lock + 0x10, 1u32);
    }
    STAND.set(Stand { lists, items, texinfos, pending: jobs, frame, ..Stand::default() });
    Title {
        new_job,
        fill,
        submit,
        free_job,
        settle,
        lock,
        unlock,
        lists,
        items: at_items,
        pages,
        pump_lock,
        jobs: [jobs, jobs + 8, jobs + 16],
        limits,
        used,
        budget,
        frame,
    }
}

/// The title comes to `n` more wishes of `list`. The slot of each texture is
/// the place of its item. (Items are used again. Those from 8000 on are left
/// to the test that looks at their slots, which all tests share.)
fn wish(list: u32, n: u32) {
    STAND.with_borrow_mut(|s| {
        for _ in 0..n {
            s.items_made = if s.items_made == 7999 { 1 } else { s.items_made + 1 };
            let at = s.items_made;
            let (item, texture) = (s.items + 16 * (at - 1), at as u32);
            let (has, wants) = [(4, 0), (0, 1), (2, 0), (1, 4)][list as usize];
            // SAFETY: the stand-in's own memory.
            unsafe {
                assert_eq!(get::<u32>(item + 8), 0, "it waits still: too many wishes for the stand-in");
                put(item + 8, 1u32);
                put(item + 2, 0u16);
                put(item + 4, texture | wants << 23 | has << 26 | list << 29);
                put(s.texinfos + 8 * texture as usize + 6, at as u16);
                let head = s.lists + 4 * list as usize;
                let first = get::<u16>(head);
                let to = if first == 0 { head } else { s.items + 16 * (usize::from(get::<u16>(head + 2)) - 1) + 2 };
                put(to, at as u16);
                put(head + 2, at as u16);
            }
        }
    });
}

fn calls() -> Vec<String> {
    STAND.with_borrow_mut(|s| std::mem::take(&mut s.calls))
}

/// Each job that waits: its textures, whether it takes something away, and the
/// title's frame it waits for (0: none).
fn jobs(t: &Title) -> Vec<(u32, bool, u32)> {
    let mut out = Vec::new();
    // SAFETY: the stand-in's own memory.
    unsafe {
        let mut job = get::<usize>(t.jobs[0]);
        while job != 0 {
            out.push((get(job + ENTRIES), get::<u32>(job + 0x10) & 0b1100 != 0, get(job + FRAME)));
            job = get(job);
        }
    }
    out
}

/// The title's pump: the jobs in their order, up to the first whose frame has
/// not come, or all of them. The work of those that ran.
fn pump(t: &Title, all: bool) -> u32 {
    let mut done = 0;
    STAND.with_borrow_mut(|s| {
        // SAFETY: the stand-in's own memory.
        unsafe {
            let frame = get::<u32>(t.frame);
            while !s.stops {
                let job = get::<usize>(t.jobs[0]);
                if job == 0 || (!all && frame < get::<u32>(job + FRAME)) {
                    break;
                }
                let away = get::<u32>(job + 0x10) & 0b1100 != 0;
                let since = frame.wrapping_sub(get(job + 0x20));
                assert!(all || !away || since >= 2, "what goes may still be read");
                put(t.jobs[0], get::<usize>(job));
                done += work(job);
                s.done += get::<u32>(job + ENTRIES);
            }
        }
    });
    done
}

/// The title counts `n` frames.
fn count(t: &Title, n: u32) {
    // SAFETY: the stand-in's own memory.
    unsafe { put(t.frame, get::<u32>(t.frame).wrapping_add(n)) }
}

/// A frame of the title's: 40 ms, then its count, and right after it the pump.
fn next_frame(t: &Title) -> u32 {
    STAND.with_borrow_mut(|s| s.ms += 40);
    count(t, 1);
    pump(t, false)
}

const PLENTY: Option<u64> = Some(500 * MIB);
/// The title's frame when a stand-in begins.
const F: u32 = 100;

/// Rounds of which the last was in the frame [`F`].
fn rounds() -> Rounds {
    Rounds { frame: F, ..Rounds::NEW }
}

/// A round in this frame.
fn round(r: &mut Rounds, t: &Title, by: By, card: Option<u64>) -> Sent {
    let now = STAND.with_borrow(|s| s.ms);
    // SAFETY: the stand-in has the locks, as the title's caller has them.
    unsafe { r.make(t, 0, by, card, now) }
}

/// A round `passed` frames after the last one, none of which had more to do
/// than its share.
fn go(r: &mut Rounds, t: &Title, passed: u32, card: Option<u64>) -> Sent {
    for _ in 0..passed {
        let work = next_frame(t);
        assert!(work <= SHARE, "{work}");
    }
    round(r, t, By::Ours, card)
}

#[test]
fn without_the_switch_the_calls_are_the_titles_one_for_one() {
    let (t, mut r) = (title(), rounds());
    // SAFETY: as in `go`.
    let mut go = |force, by| unsafe { r.make(&t, force, by, PLENTY, 0) };
    go(0, By::Titles);
    assert_eq!(calls(), [""; 0], "nothing to do");
    wish(3, 600);
    wish(2, 7);
    wish(0, 5);
    wish(1, 20);
    let sent = go(0, By::Titles);
    let new = format!("new {}", 2000 * MIB);
    let filled = |force| {
        let fills = [3, 2, 0, 1].map(|list| format!("fill {list} {force}"));
        [&[new.clone()][..], &fills, &["submit".to_owned()]].concat()
    };
    let settled = |taken: [u32; 4]| [3, 2, 0, 1].map(|list| format!("settle {list} {}", taken[list])).to_vec();
    assert_eq!(calls(), [filled(0), settled([0, 0, 0, 512])].concat());
    assert_eq!((sent.jobs, sent.full, sent.ahead, sent.waiting, sent.wanting), (1, 1, 0, 25, 0));
    // Nor where the title waits, whatever the switch says.
    count(&t, 10);
    let sent = go(1, By::Waiting);
    assert_eq!(calls(), [filled(1), settled([5, 20, 7, 88])].concat());
    assert_eq!((sent.jobs, sent.full, sent.wanting), (1, 0, 25));
    // Each round of a frame makes one, for as long as the frame takes.
    wish(3, 1300);
    let made = [(); 4].map(|()| go(0, By::Titles));
    assert_eq!(made.each_ref().map(|sent| (sent.jobs, sent.again)), [(1, false), (1, true), (1, true), (0, true)]);
    assert!(!made.iter().any(|sent| sent.no_room || sent.still));
    // Each two frames after the one it was made in, as the title has it.
    let now = F + 10;
    let made = [512, 512, 276].map(|n| (n, true, now + 2));
    assert_eq!(jobs(&t), [&[(512, true, F + 2), (120, true, now + 2)][..], &made].concat());
}

#[test]
fn a_job_the_title_refuses_is_given_back_and_one_without_room_is_the_last() {
    let (t, mut r) = (title(), rounds());
    wish(1, 40);
    STAND.with_borrow_mut(|s| s.refuses = true);
    for (by, given_back) in [(By::Titles, 1), (By::Ours, 2)] {
        count(&t, 1);
        let sent = round(&mut r, &t, by, PLENTY);
        assert_eq!((sent.jobs, sent.waiting, sent.wanting), (0, 40, 0));
        let calls = calls();
        assert_eq!(calls.iter().filter(|c| *c == "free").count(), given_back, "{calls:?}");
        assert!(!calls.iter().any(|c| c.starts_with("settle")), "{calls:?}");
    }
    // The pool has no room for what list 3 is to give back: no second job.
    let (t, mut r) = (title(), rounds());
    wish(3, 2000);
    STAND.with_borrow_mut(|s| s.no_room_at = Some(3));
    let sent = go(&mut r, &t, 8, PLENTY);
    assert_eq!((sent.jobs, sent.full), (1, 1));
    assert_eq!(calls().iter().filter(|c| c.starts_with("fill")).collect::<Vec<_>>(), ["fill 3 0"]);
}

#[test]
fn what_wants_levels_goes_first_and_the_rest_a_jobs_worth_a_frame() {
    let (t, mut r) = (title(), rounds());
    wish(3, 1200);
    wish(1, 30);
    wish(0, 5);
    let sent = go(&mut r, &t, 4, PLENTY);
    assert_eq!((sent.jobs, sent.full, sent.ahead, sent.waiting, sent.wanting), (4, 2, 1, 35, 35));
    // The loads need no frame, and what goes comes one job a frame from the
    // first on that the title lets it.
    let now = F + 4;
    assert_eq!(jobs(&t), [(35, false, 0), (512, true, now + 2), (512, true, now + 3), (176, true, now + 4)]);
    let calls = calls();
    assert_eq!(calls[1..3], ["fill 0 0", "fill 1 0"]);
    // Between two jobs whoever waits for them is let in, and at the end the
    // lock is held as it was.
    let let_in = calls.windows(2).filter(|c| **c == ["unlock", "lock"]).count();
    assert_eq!((let_in, calls.iter().filter(|c| c.contains("lock")).count()), (3, 6));
    // Nothing is left: the next round makes no job.
    assert_eq!(go(&mut r, &t, 1, PLENTY).jobs, 0);
}

#[test]
fn more_loads_than_a_job_takes_come_frame_by_frame_before_what_goes() {
    let (t, mut r) = (title(), rounds());
    wish(3, 600);
    wish(1, 1200);
    let sent = go(&mut r, &t, 4, PLENTY);
    assert_eq!((sent.jobs, sent.full, sent.ahead), (4, 3, 3));
    let now = F + 4;
    // (The first runs in the next frame. By the fifth the next round is there.)
    let loads = [(512, false, 0), (512, false, now + 2), (176, false, now + 3)];
    assert_eq!(jobs(&t), [&loads[..], &[(512, true, now + 4)]].concat());
    // The first levels of a texture are four times the work, going by the
    // title's limits. The last job of before is for the next frame still.
    wish(0, 300);
    assert_eq!(go(&mut r, &t, 3, PLENTY).jobs, 3);
    let now = now + 3;
    let loads = [(128, false, now + 2), (128, false, now + 3), (44, false, now + 4)];
    assert_eq!(jobs(&t), [&[(512, true, now + 1)][..], &loads].concat());
    // And what was left of those that only go.
    assert_eq!(go(&mut r, &t, 4, PLENTY).jobs, 1);
    assert_eq!(jobs(&t), [(88, true, now + 4 + 2)]);
}

#[test]
fn a_round_makes_up_for_the_frames_since_the_last_and_no_more() {
    let (t, mut r) = (title(), rounds());
    wish(3, 7000);
    let mut now = F;
    // (The frame the last job is for, from this one on.)
    for (passed, made, last) in [(1, 1, 2), (0, 0, 2), (2, 1, 2), (20, MOST - 1, MOST), (3, 0, 5), (6, 5, 6)] {
        let sent = go(&mut r, &t, passed, PLENTY);
        now += passed;
        assert_eq!(sent.jobs, made, "after {passed} frames");
        assert_eq!(jobs(&t).last().map_or(0, |j| j.2 - now), last, "after {passed} frames");
    }
    assert_eq!(STAND.with_borrow(|s| s.done) + jobs(&t).iter().map(|j| j.0).sum::<u32>(), 7000);
    // With many jobs under way one more is made, and no second.
    wish(3, 2000);
    for _ in 0..BUSY {
        let job = new_job(0);
        // SAFETY: the stand-in's own memory: a job before the others.
        unsafe {
            put(job, get::<usize>(t.jobs[1]));
            put(t.jobs[1], job);
        }
    }
    assert_eq!(go(&mut r, &t, 8, PLENTY).jobs, 1);
}

#[test]
fn ten_rounds_in_a_frame_make_no_more_than_the_next_two_have_room_for() {
    let (t, mut r) = (title(), rounds());
    wish(3, 4000);
    for frame in 0..8 {
        // (Any frame's first round plans one job on. The others leave it.)
        assert_eq!(go(&mut r, &t, 1, PLENTY).jobs, 1, "{frame}");
        calls();
        for _ in 1..10 {
            let sent = round(&mut r, &t, By::Ours, PLENTY);
            assert_eq!((sent.jobs, sent.again, sent.no_room), (0, true, frame < 7), "{frame}");
        }
        assert_eq!(calls(), [""; 0], "the wishes stay in the lists");
    }
    // What comes little by little goes with every round, until two frames have
    // their share.
    let (t, mut r) = (title(), rounds());
    count(&t, 1);
    let made: Vec<u32> = (0..13)
        .map(|_| {
            wish(1, 100);
            round(&mut r, &t, By::Ours, PLENTY).jobs
        })
        .collect();
    assert_eq!(made, [1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0]);
    let named = [0, 0, 0, 0, 0, 3, 3, 3, 3, 3, 4].map(|at| (100, false, if at == 0 { 0 } else { F + at }));
    assert_eq!(jobs(&t), named);
    assert_eq!([(); 4].map(|()| next_frame(&t)), [500, 500, 100, 0]);
}

#[test]
fn while_no_frame_comes_a_round_makes_its_job_the_titles_way() {
    let (t, mut r) = (title(), rounds());
    let later = |ms| STAND.with_borrow_mut(|s| s.ms += ms);
    wish(3, 3000);
    wish(1, 600);
    assert_eq!(go(&mut r, &t, 1, PLENTY).jobs, 2);
    let now = F + 1;
    let planned = [(512, false, 0), (512, true, now + 2)];
    assert_eq!(jobs(&t), planned);
    calls();
    // A long frame, but no longer than some are.
    later(STILL - 1);
    let sent = round(&mut r, &t, By::Ours, PLENTY);
    assert_eq!((sent.jobs, sent.no_room, sent.still), (0, true, false));
    // Where the title itself waits it makes its job all the same.
    assert_eq!(round(&mut r, &t, By::Waiting, PLENTY).jobs, 1);
    calls();
    // From then on each round makes one of all the lists, for the title's frame.
    later(1);
    for _ in 0..2 {
        let sent = round(&mut r, &t, By::Ours, PLENTY);
        assert_eq!((sent.jobs, sent.no_room, sent.still), (1, false, true));
        assert_eq!(calls()[1..3], ["fill 3 0", "fill 2 0"]);
    }
    let titles = (512, true, now + 2);
    assert_eq!(jobs(&t), [&planned[..], &[titles; 3]].concat());
    // Whoever waits has all of them run. Nothing has to come first.
    assert_eq!(pump(&t, true), 5 * SHARE);
    for _ in 0..2 {
        assert_eq!(round(&mut r, &t, By::Ours, PLENTY).jobs, 1);
    }
    // The next frame's round plans again, with what is there in its order.
    let sent = go(&mut r, &t, 1, PLENTY);
    assert_eq!((sent.still, sent.jobs, sent.ahead), (false, 1, 1));
    let now = now + 1;
    assert_eq!(jobs(&t), [(512, true, now + 1), (512, true, now + 2), (16, false, now + 3)]);
}

#[test]
fn a_count_that_jumps_leaves_a_share_to_each_frame() {
    // Some frames at once without a picture between them, many, a few back, and
    // a count that begins again.
    let back = |by: u32| 0u32.wrapping_sub(by);
    for by in [3, 6, 40, 1000, back(5), back(F + 8), back(F + 7), back(F + 100)] {
        let (t, mut r) = (title(), rounds());
        wish(3, 3000);
        assert_eq!(go(&mut r, &t, 8, PLENTY).jobs, 6);
        assert_eq!(jobs(&t).iter().map(|j| j.2 - F - 8).collect::<Vec<_>>(), [2, 3, 4, 5, 6, 7]);
        count(&t, by);
        // (A round before the next picture. Its jobs are still to run.)
        round(&mut r, &t, By::Ours, PLENTY);
        for _ in 0..12 {
            go(&mut r, &t, 1, PLENTY);
        }
        assert_eq!((STAND.with_borrow(|s| s.done), jobs(&t)), (3000, vec![]), "{by}");
    }
}

#[test]
fn what_was_made_without_the_switch_is_spread_once_it_is_on() {
    let (t, mut r) = (title(), rounds());
    wish(3, 2500);
    assert_eq!(go(&mut r, &t, 1, PLENTY).jobs, 1);
    for _ in 0..3 {
        assert_eq!(round(&mut r, &t, By::Titles, PLENTY).jobs, 1);
    }
    let named = |t: &Title| jobs(t).iter().map(|j| j.2 - F - 1).collect::<Vec<_>>();
    assert_eq!(named(&t), [2, 2, 2, 2], "the title's own are all for one frame");
    // On again within the frame: it has more than its share.
    let sent = round(&mut r, &t, By::Ours, PLENTY);
    assert_eq!((sent.jobs, sent.no_room, named(&t)), (0, true, vec![2, 3, 4, 5]));
    // Off once more: the title's own way, and what is there stays as it is.
    assert_eq!((round(&mut r, &t, By::Titles, PLENTY).jobs, named(&t)), (1, vec![2, 3, 4, 5, 2]));
    // (The last would run with the one before it.)
    for _ in 0..7 {
        go(&mut r, &t, 1, PLENTY);
    }
    assert_eq!((STAND.with_borrow(|s| s.done), jobs(&t)), (2500, vec![]));
}

#[test]
fn what_stood_behind_a_read_does_not_come_at_once() {
    let (t, mut r) = (title(), rounds());
    STAND.with_borrow_mut(|s| s.stops = true);
    for _ in 0..30 {
        wish(3, 100);
        wish(1, 100);
        go(&mut r, &t, 1, PLENTY);
    }
    // The first is left as it is: it would never run if each round put it off.
    // Behind it stands what the frames ahead have room for.
    let (now, waiting) = (F + 30, jobs(&t));
    assert_eq!((waiting[0], waiting[1]), ((100, false, 0), (100, true, F + 3)));
    assert!(waiting.iter().all(|j| j.2 <= now + MOST + 1), "{waiting:?}");
    // And comes a share a frame, the pump once let go.
    STAND.with_borrow_mut(|s| s.stops = false);
    let ran: Vec<u32> = (0..13)
        .map(|_| {
            let work = next_frame(&t);
            round(&mut r, &t, By::Ours, PLENTY);
            work
        })
        .collect();
    assert_eq!(ran, [500, 500, 500, 500, 500, 500, 300, 512, 512, 512, 512, 512, 140]);
}

#[test]
fn a_round_between_the_count_and_the_pump_leaves_the_frame_what_is_due() {
    // The worst case: every round comes there, before the pump of its frame.
    let (t, mut r) = (title(), rounds());
    wish(3, 1600);
    let ran: Vec<u32> = (0..10)
        .map(|_| {
            STAND.with_borrow_mut(|s| s.ms += 40);
            count(&t, 1);
            round(&mut r, &t, By::Ours, PLENTY);
            pump(&t, false)
        })
        .collect();
    // What is due runs. What comes behind it is put off by a frame each time,
    // the round taking this frame's work for the next one's.
    assert_eq!(ran, [0, 0, 512, 0, 512, 0, 512, 0, 64, 0]);
    assert_eq!((STAND.with_borrow(|s| s.done), jobs(&t)), (1600, vec![]));
}

#[test]
fn no_frame_has_more_to_do_than_its_share_however_the_rounds_come() {
    let (t, mut r) = (title(), rounds());
    // Numbers that look like chance.
    let mut seed = 7u32;
    let mut some = |most: u32| {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (seed >> 16) % (most + 1)
    };
    let (mut asked, mut stops, mut long, mut since, mut stood) = (0, 0, 0, 0, false);
    for frame in 0..3000 {
        // The pump has to wait for a read now and then, for some frames.
        stops = if stops > 0 { stops - 1 } else { some(120).saturating_sub(113) };
        let stands = stops > 0 && frame < 2700;
        STAND.with_borrow_mut(|s| s.stops = stands);
        since += 1;
        stood |= stands;
        let work = next_frame(&t);
        calls();
        // (Without a round since then what stood has the frames it was for.)
        let most = if stood { since * SHARE } else { SHARE };
        assert!(work <= most, "{work} in the frame {frame}");
        // Long rounds, and then many short ones, up to five a frame.
        if long > 0 {
            long -= 1;
            continue;
        }
        long = some(80).saturating_sub(68);
        for _ in 0..=some(4) {
            // (The last ones find nothing new.)
            let new = if frame < 2600 { [some(100), some(10), some(6), some(40)] } else { [0; 4] };
            for (list, n) in [3, 2, 0, 1].into_iter().zip(new) {
                wish(list, n);
                asked += n;
            }
            round(&mut r, &t, By::Ours, PLENTY);
        }
        (since, stood) = (0, false);
        let now = F + 1 + frame;
        assert!(jobs(&t).iter().all(|j| j.2 <= now + MOST + 1), "{:?} in {now}", jobs(&t));
    }
    assert_eq!((STAND.with_borrow(|s| s.done), jobs(&t)), (asked, vec![]));
}

#[test]
fn a_job_runs_no_earlier_than_the_title_lets_it() {
    let mut plan = Plan::new(7);
    assert_eq!((plan.at, plan.has_room(7)), (8, true));
    assert_eq!([(8, 500), (8, 12), (8, 0), (8, 1)].map(|(own, share)| plan.frame_for(own, share)), [8, 8, 8, 9]);
    assert_eq!([(11, 5), (8, 507), (8, 507)].map(|(own, share)| plan.frame_for(own, share)), [11, 11, 12]);
    assert!(!plan.has_room(9) && plan.has_room(10) && plan.ahead(10) == 2);
    // (A job may be more than a share, by the title's limits. It has a frame of
    // its own then.)
    assert_eq!([(8, u32::MAX), (8, 1)].map(|(own, share)| plan.frame_for(own, share)), [13, 14]);
    let mut plan = Plan::new(u32::MAX - 1);
    assert_eq!((plan.at, plan.frame_for(1, 10), plan.ahead(1)), (u32::MAX, 1, 0));
}

#[test]
fn the_line_tells_what_the_frames_ran() {
    let ran = Ran::new();
    let told = || [&ran.most, &ran.frames, &ran.over].map(|n| n.load(Relaxed));
    ran.job(5, 0);
    assert_eq!(told(), [0, 0, 0], "a job without work");
    // (In which frame, how much, and what is told then.)
    let jobs = [
        (5, 300, [300, 1, 0]),
        (5, 212, [512, 1, 0]),
        (6, 512, [512, 2, 0]),
        (6, 1, [513, 2, 1]),
        (6, 512, [1025, 2, 1]),
        (7, 9, [1025, 3, 1]),
    ];
    for (frame, work, tells) in jobs {
        ran.job(frame, work);
        assert_eq!(told(), tells, "{work} in {frame}");
    }
    // Each of the title's limits is a share, and the last texture may go past
    // that of the pages.
    let job = new_job(0);
    let of = |has: [u32; 3]| {
        for (at, n) in [FRESH, ENTRIES, PAGES].into_iter().zip(has) {
            // SAFETY: the stand-in's own memory.
            unsafe { put(job + at, n) }
        }
        // SAFETY: as above.
        unsafe { work(job) }
    };
    let jobs = [[0, 512, 0], [128, 128, 128], [0, 40, 1024], [0, 40, 1300], [3, 40, 41], [0, 0, 0]];
    assert_eq!(jobs.map(of), [SHARE, SHARE, SHARE, SHARE, 40, 0]);
}

#[test]
fn without_room_what_goes_makes_it_first_as_in_the_title() {
    let first = |card, used: u64| {
        let (t, mut r) = (title(), rounds());
        // SAFETY: the stand-in's own memory.
        unsafe { put(t.used, used) }
        wish(3, 10);
        wish(1, 1000);
        calls();
        let sent = go(&mut r, &t, 8, card);
        (calls()[1].clone(), sent.ahead)
    };
    let (ours, titles) = ("fill 0 0".to_owned(), "fill 3 0".to_owned());
    assert_eq!(first(PLENTY, 2000 * MIB), (ours.clone(), 2));
    assert_eq!(first(None, 2000 * MIB), (titles.clone(), 0), "the card is over its target");
    assert_eq!(first(Some(CARD_ROOM - 1), 2000 * MIB), (titles.clone(), 0));
    assert_eq!(first(PLENTY, 4000 * MIB - POOL_ROOM + 1), (titles, 0), "the title's pool is nearly full");
    // The card has room for the 32 MiB of the first job and no more.
    assert_eq!(first(Some(CARD_ROOM + 31 * MIB), 2000 * MIB), (ours, 1));
}

#[test]
fn a_wish_waits_from_the_round_that_found_it_until_its_levels_are_there() {
    let (t, mut r) = (title(), rounds());
    STAND.with_borrow_mut(|s| s.items_made = 8000);
    wish(1, 1);
    // SAFETY: as in `go`, a round that only looks.
    let mut look = |now| unsafe { r.look(&t, now) };
    assert_eq!(look(50), 1);
    wish(1, 2);
    assert_eq!(look(70), 3);
    assert_eq!(look(90), 3);
    let since: Vec<u32> = r.waits[8000..8004].iter().map(|w| w.since).collect();
    assert_eq!(since, [50, 70, 70, 0]);
    // A job takes the first two.
    // SAFETY: as in `go`; the last of them has what it wants already.
    unsafe {
        let item = get::<usize>(t.items) + 16 * 8001;
        put(item + 4, 8002u32 | 2 << 23 | 2 << 26);
        r.sent_off(&t, &[0, 2, 0, 0]);
    }
    let slots = [8001, 8002, 8003].map(|slot: usize| SINCE[slot].load(Relaxed));
    assert_eq!(slots, [50, 0, 0]);
    // The third waits on, and the first item is a new wish when it comes again.
    // SAFETY: as in `go`.
    unsafe { r.look(&t, 200) };
    assert_eq!([r.waits[8000].since, r.waits[8002].since], [200, 70]);
}

#[test]
fn waits_are_told_within_a_quarter() {
    let mut last = 0;
    for ms in (0..5000).chain([100_000, u32::MAX]) {
        let i = step(ms);
        assert!(i == last || i == last + 1 || ms >= 100_000, "{ms}");
        let begins = if i == 0 { 0 } else { step_end(i - 1) };
        assert!(begins <= ms && (ms < step_end(i) || ms == u32::MAX), "{ms}: {begins} to {}", step_end(i));
        assert!(ms < 8 || f64::from(step_end(i)) <= f64::from(ms) * 1.25 + 1.0, "{ms}");
        last = i;
    }
    assert_eq!(step(u32::MAX), WAITED.len() - 1);
    let mut counts = [0; WAITED.len()];
    assert_eq!(quantile(&counts, 0.5), None);
    counts[step(100)] = 9;
    counts[step(900)] = 1;
    assert_eq!(quantile(&counts, 0.5), Some(step_end(step(100))));
    assert_eq!(quantile(&counts, 0.9), Some(step_end(step(100))));
    assert_eq!(quantile(&counts, 0.95), Some(step_end(step(900))));
}

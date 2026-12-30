//! What the title's three threads of a frame did while it was made: one line
//! for each long frame, with `LARP_LOG_HITCH_DETAIL=1`.
//!
//! One thread of the title builds the next frame, one hands out the drawing of
//! this one, and one submits its lists and presents ([`Ahead`]). The last waits
//! for the second, the second for the first and for the card. The timers of a
//! long frame run in the layer and mostly on the submitting thread. What none of
//! them covers is that thread waiting for work, and why it had to is only seen
//! on the other two.
//!
//! Clocks around the waits would not tell. A thread whose wait is over still
//! stands in it until it is given a processor, and on a full PC that can be the
//! longer part. So a thread of ours looks at the three about every millisecond:
//! whether each runs, could run but has no processor, or waits. What it is at it
//! says itself, where it comes into a place worth telling apart
//! ([`Place::here`]). A look that finds the submitting thread without work is put
//! down to what the drawing thread does just then, and where that one waits for
//! the next frame, to what the thread does that builds it ([`why`]).
//!
//! A look takes about a microsecond, and with its sleeps the looking thread takes
//! about 1 % of one processor. Nothing looks, and no thread says where it is,
//! while the lines are not written.

use std::cell::Cell;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicU8, AtomicU32, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard, PoisonError};

use crate::list::Ahead;

const THREADS: usize = Ahead::Presents as usize + 1;

/// Where one of the three is. Whatever has no name here counts as the title's
/// own code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Place {
    Title,
    /// The next frame is held back (`crate::reflex`).
    Held,
    /// The next frame is built, and this one is still being drawn.
    Spare,
    /// The drawing: the card is to end an earlier frame first.
    Card,
    /// The drawing: other threads of the title record its phases.
    Phases,
    /// The drawing: the levels of the title's textures change.
    Levels,
    /// The drawing: what the lists that are handed over read is taken.
    Lists,
    /// The drawing: the title has written a texture.
    Unlocks,
    /// The next frame: buffers are made and released.
    Buffers,
    /// The next frame: views are written and freed.
    Views,
    /// The next frame: loaded textures are placed and released.
    Textures,
    /// The next frame: streamed memory is placed and given back.
    Memory,
    /// The submitting thread is in the layer.
    Submits,
}

const PLACES: [Place; 13] = [
    Place::Title,
    Place::Held,
    Place::Spare,
    Place::Card,
    Place::Phases,
    Place::Levels,
    Place::Lists,
    Place::Unlocks,
    Place::Buffers,
    Place::Views,
    Place::Textures,
    Place::Memory,
    Place::Submits,
];

thread_local! {
    /// Where the calling thread is ([`Place`]), if it is or was one of the three.
    static MINE: Cell<Option<&'static AtomicU8>> = const { Cell::new(None) };
}

/// The calling thread leaves the place it came to when this is dropped, and is
/// where it was before.
#[must_use]
pub struct Here {
    before: Option<(&'static AtomicU8, u8)>,
    /// (Come to and left on one thread.)
    _thread: PhantomData<*const ()>,
}

impl Place {
    /// The calling thread is here until the guard is dropped. Any thread but the
    /// three only looks whether it is one of them.
    #[inline]
    pub fn here(self) -> Here {
        let before = MINE.get().map(|at| {
            let before = at.load(Relaxed);
            at.store(self as u8, Relaxed);
            (at, before)
        });
        Here { before, _thread: PhantomData }
    }
}

impl Drop for Here {
    #[inline]
    fn drop(&mut self) {
        if let Some((at, before)) = self.before {
            at.store(before, Relaxed);
        }
    }
}

/// The calling thread does `what` in every frame. It says so once a frame, as
/// another one can do it after a loading screen.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn does(what: Ahead) {
    static BY: [AtomicU32; THREADS] = [const { AtomicU32::new(0) }; THREADS];
    if !crate::host::hitch_details() {
        return;
    }
    let me = crate::host::thread_id();
    if BY[what as usize].swap(me, Relaxed) != me {
        // (A byte for each thread that ever does: it is read after it ended.)
        let at = MINE.get().unwrap_or_else(|| Box::leak(Box::new(AtomicU8::new(Place::Title as u8))));
        MINE.set(Some(at));
        #[cfg(windows)]
        looks::at_this_thread(what, at);
    }
}

/// What a thread does when it is looked at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Doing {
    /// It has a processor.
    Runs,
    /// It could run, and has none.
    Ready,
    /// It waits for an object of the system: an event, a semaphore, a timer.
    Object,
    /// It waits for anything else: a lock, a word in memory, a time, a page.
    Other,
}

impl Doing {
    /// From the system's numbers for a thread's state and what it waits for.
    #[cfg_attr(not(windows), allow(dead_code))]
    fn of(state: u32, reason: u32) -> Self {
        match (state, reason) {
            (2, _) => Self::Runs,
            // Ready, picked for a processor, and on its way into one's queue.
            (1 | 3 | 7, _) => Self::Ready,
            // What `WaitForSingleObject` and its like leave here.
            (_, 6 | 13) => Self::Object,
            _ => Self::Other,
        }
    }
}

/// `None`: there is no such thread yet, or the system did not tell.
type Look = Option<(Place, Doing)>;

/// Why the submitting thread had no work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Why {
    /// The drawing thread ran the title's code.
    Draw,
    DrawReady,
    /// It was in one of its places in the layer.
    DrawLayer,
    Card,
    Phases,
    DrawOther,
    /// The drawing thread waited for the next frame, and the thread that builds
    /// it ran the title's code.
    Next,
    NextReady,
    NextLayer,
    Held,
    /// That one waited for the title's job threads.
    Jobs,
    NextOther,
}

const WHYS: usize = Why::NextOther as usize + 1;

/// Why there was no work at a look that found the submitting thread waiting
/// for some.
fn why(next: Look, draws: Look) -> Why {
    use Doing::*;
    match draws {
        Some((_, Ready)) => Why::DrawReady,
        Some((Place::Card, _)) => Why::Card,
        Some((Place::Title | Place::Phases, Runs)) => Why::Draw,
        Some((Place::Phases, Object)) => Why::Phases,
        Some((Place::Title, Object)) => match next {
            Some((_, Ready)) => Why::NextReady,
            Some((Place::Held, _)) => Why::Held,
            // (With a frame to spare it is just handing it over.)
            Some((Place::Title | Place::Spare, Runs)) => Why::Next,
            Some((Place::Title, Object)) => Why::Jobs,
            Some((Place::Title | Place::Spare, _)) | None => Why::NextOther,
            Some(_) => Why::NextLayer,
        },
        Some((Place::Title | Place::Phases, Other)) | None => Why::DrawOther,
        Some(_) => Why::DrawLayer,
    }
}

/// What the looks saw since the last present, in microseconds: each look stands
/// for the time since the one before.
pub(crate) struct Seen {
    looks: u32,
    /// By thread, place and what it did there.
    spent: [[[u64; 4]; PLACES.len()]; THREADS],
    /// Of the time the submitting thread waited for work, by [`Why`].
    why: [u64; WHYS],
}

static SEEN: Mutex<Seen> = Mutex::new(Seen::NOTHING);

fn held<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What was seen since the last present, if anything looks.
pub(crate) fn take() -> Option<Seen> {
    let seen = std::mem::replace(&mut *held(&SEEN), Seen::NOTHING);
    (seen.looks != 0).then_some(seen)
}

impl Seen {
    const NOTHING: Self = Self { looks: 0, spent: [[[0; 4]; PLACES.len()]; THREADS], why: [0; WHYS] };

    /// One look at the three, `us` after the last.
    #[cfg_attr(not(windows), allow(dead_code))]
    fn add(&mut self, look: [Look; THREADS], us: u64) {
        self.looks += 1;
        for (spent, look) in self.spent.iter_mut().zip(look) {
            if let Some((place, doing)) = look {
                spent[place as usize][doing as usize] += us;
            }
        }
        let [next, draws, presents] = look;
        if presents == Some((Place::Title, Doing::Object)) {
            self.why[why(next, draws) as usize] += us;
        }
    }

    /// The time of `what`'s thread at `places` in which it did one of `doing`.
    fn of(&self, what: Ahead, places: &[Place], doing: &[Doing]) -> u64 {
        let at = |&place: &Place| doing.iter().map(|&d| self.spent[what as usize][place as usize][d as usize]).sum::<u64>();
        places.iter().map(at).sum()
    }

    /// The line, for a frame of `dt_us` microseconds. What was not seen is not
    /// in it. The parts of a thread add up to the frame, and those that begin
    /// with `why` to `work_wait_ms`, each to a millisecond or two.
    pub(crate) fn say(&self, dt_us: u32) {
        use Ahead::*;
        use Doing::*;
        use Place::*;
        let ms = |us: u64| (us >= 50).then(|| (us as f64 / 100.0).round() / 10.0);
        let part = |what, places: &[Place], doing| ms(self.of(what, places, &[doing]));
        let ready = |what| ms(self.of(what, &PLACES, &[Ready]));
        // In the layer: the thread works there, or waits for one of its locks.
        let there = |what, place| ms(self.of(what, &[place], &[Runs, Object, Other]));
        // Anywhere in it but at the places named in the thread's other parts.
        let layer = |what, named: &[Place]| {
            ms(PLACES.iter().filter(|p| !named.contains(p)).map(|&p| self.of(what, &[p], &[Runs, Object, Other])).sum())
        };
        let why = |why: Why| ms(self.why[why as usize]);
        tracing::warn!(
            dt_ms = format_args!("{:.1}", f64::from(dt_us) / 1e3),
            looks = self.looks,
            work_wait_ms = part(Presents, &[Title], Object),
            why_draw_ms = why(Why::Draw),
            why_draw_ready_ms = why(Why::DrawReady),
            why_draw_layer_ms = why(Why::DrawLayer),
            why_card_ms = why(Why::Card),
            why_phases_ms = why(Why::Phases),
            why_draw_other_ms = why(Why::DrawOther),
            why_next_ms = why(Why::Next),
            why_next_ready_ms = why(Why::NextReady),
            why_next_layer_ms = why(Why::NextLayer),
            why_held_ms = why(Why::Held),
            why_jobs_ms = why(Why::Jobs),
            why_next_other_ms = why(Why::NextOther),
            submit_title_ms = part(Presents, &[Title], Runs),
            submit_ready_ms = ready(Presents),
            submit_layer_ms = layer(Presents, &[Title]),
            submit_other_ms = part(Presents, &[Title], Other),
            draw_title_ms = part(Draws, &[Title, Phases], Runs),
            draw_ready_ms = ready(Draws),
            draw_card_ms = there(Draws, Card),
            draw_phases_ms = part(Draws, &[Phases], Object),
            draw_next_ms = part(Draws, &[Title], Object),
            draw_levels_ms = there(Draws, Levels),
            draw_lists_ms = there(Draws, Lists),
            draw_unlocks_ms = there(Draws, Unlocks),
            draw_layer_ms = layer(Draws, &[Title, Phases, Card, Levels, Lists, Unlocks]),
            draw_other_ms = part(Draws, &[Title, Phases], Other),
            next_title_ms = part(Updates, &[Title, Spare], Runs),
            next_ready_ms = ready(Updates),
            next_jobs_ms = part(Updates, &[Title], Object),
            next_spare_ms = part(Updates, &[Spare], Object),
            next_held_ms = there(Updates, Held),
            next_buffers_ms = there(Updates, Buffers),
            next_views_ms = there(Updates, Views),
            next_textures_ms = there(Updates, Textures),
            next_memory_ms = there(Updates, Memory),
            next_layer_ms = layer(Updates, &[Title, Spare, Held, Buffers, Views, Textures, Memory]),
            next_other_ms = part(Updates, &[Title, Spare], Other),
            "frame chain for long frame"
        );
    }
}

/// The thread that looks.
#[cfg(windows)]
mod looks {
    use std::ffi::c_void;
    use std::os::windows::io::{AsRawHandle, BorrowedHandle, OwnedHandle};
    use std::time::{Duration, Instant};

    use super::*;

    /// (The system's timer makes it 1 to 1.5 ms.)
    const EVERY: Duration = Duration::from_millis(1);

    /// Whom to look at, and where it says it is. With nobody the looks end.
    pub(super) static THREE: Mutex<[Option<(OwnedHandle, &AtomicU8)>; THREADS]> = Mutex::new([const { None }; THREADS]);

    /// A handle of our own to the calling thread.
    pub(super) fn this_thread() -> Option<OwnedHandle> {
        use windows_sys::Win32::System::Threading::GetCurrentThread;
        // SAFETY: stands for the calling thread, on it, until it is copied.
        unsafe { BorrowedHandle::borrow_raw(GetCurrentThread()) }.try_clone_to_owned().ok()
    }

    /// From now on the calling thread is looked at as the one that does `what`.
    pub(super) fn at_this_thread(what: Ahead, at: &'static AtomicU8) {
        static STARTED: std::sync::Once = std::sync::Once::new();
        held(&THREE)[what as usize] = this_thread().map(|thread| (thread, at));
        STARTED.call_once(|| {
            if let Err(e) = std::thread::Builder::new().name("larp-frame-chain".into()).spawn(run) {
                tracing::warn!(error = %e, "no thread to look at a long frame's threads");
            }
        });
    }

    fn run() {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL};
        // Else it would look when a processor is free, and find that nobody
        // stands waiting for one. SAFETY: a call on the calling thread.
        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL) };
        if look().iter().all(Option::is_none) {
            // (One of the three has just started this thread.)
            tracing::warn!("this system does not say what a thread does: no lines about a long frame's threads");
            return;
        }
        let mut last = Instant::now();
        loop {
            std::thread::sleep(EVERY);
            let (look, now) = (look(), Instant::now());
            if look.iter().all(Option::is_none) {
                return;
            }
            held(&SEEN).add(look, (now - last).as_micros() as u64);
            last = now;
        }
    }

    fn look() -> [Look; THREADS] {
        let three = held(&THREE);
        std::array::from_fn(|i| {
            let (thread, at) = three[i].as_ref()?;
            Some((PLACES[usize::from(at.load(Relaxed))], doing(thread)?))
        })
    }

    /// What the thread does just now.
    pub(super) fn doing(thread: &OwnedHandle) -> Option<Doing> {
        /// `SYSTEM_THREAD_INFORMATION`: times in units of 100 ns, then where it
        /// began, whose it is, its priorities, and what it does.
        #[repr(C)]
        #[derive(Default)]
        struct Thread {
            kernel_user_created: [i64; 3],
            wait_time: u32,
            start: usize,
            process_thread: [usize; 2],
            priority_base: [i32; 2],
            switches: u32,
            state: u32,
            reason: u32,
        }
        /// `ThreadSystemThreadInformation`.
        const ONE_THREAD: u32 = 40;
        #[link(name = "ntdll", kind = "raw-dylib")]
        unsafe extern "system" {
            fn NtQueryInformationThread(thread: *mut c_void, class: u32, info: *mut c_void, len: u32, ret_len: *mut u32) -> i32;
        }
        let mut told = Thread::default();
        // SAFETY: a handle that lives as long as the call, and a structure of
        // the size named.
        let status = unsafe {
            NtQueryInformationThread(
                thread.as_raw_handle(),
                ONE_THREAD,
                (&raw mut told).cast(),
                size_of::<Thread>() as u32,
                std::ptr::null_mut(),
            )
        };
        (status >= 0).then(|| Doing::of(told.state, told.reason))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Doing::*;

    #[test]
    fn each_place_stands_at_its_own_number() {
        for (i, place) in PLACES.iter().enumerate() {
            assert_eq!(*place as usize, i);
        }
    }

    #[test]
    fn a_place_left_leads_back_to_the_one_around_it() {
        static CELL: AtomicU8 = AtomicU8::new(0);
        let now = || PLACES[usize::from(CELL.load(Relaxed))];
        // A thread that is none of the three says nothing.
        drop(Place::Card.here());
        assert_eq!(now(), Place::Title);
        MINE.set(Some(&CELL));
        {
            let _phases = Place::Phases.here();
            {
                let _levels = Place::Levels.here();
                assert_eq!(now(), Place::Levels);
            }
            assert_eq!(now(), Place::Phases);
            let _card = Place::Card.here();
            assert_eq!(now(), Place::Card);
        }
        assert_eq!(now(), Place::Title);
    }

    #[test]
    fn a_wait_for_work_goes_to_whoever_holds_the_chain_up() {
        let title = |doing| Some((Place::Title, doing));
        // The drawing thread is at something: the next frame's does not matter.
        for next in [None, title(Ready), title(Object)] {
            assert_eq!(why(next, title(Runs)), Why::Draw);
            assert_eq!(why(next, Some((Place::Phases, Runs))), Why::Draw);
            assert_eq!(why(next, Some((Place::Phases, Object))), Why::Phases);
            assert_eq!(why(next, Some((Place::Card, Other))), Why::Card);
            assert_eq!(why(next, Some((Place::Levels, Runs))), Why::DrawLayer);
            assert_eq!(why(next, Some((Place::Levels, Other))), Why::DrawLayer);
            // It could run at any place, and has no processor.
            assert_eq!(why(next, Some((Place::Card, Ready))), Why::DrawReady);
            assert_eq!(why(next, title(Other)), Why::DrawOther);
            assert_eq!(why(next, None), Why::DrawOther);
        }
        // It waits for the next frame.
        let waits = title(Object);
        assert_eq!(why(title(Runs), waits), Why::Next);
        assert_eq!(why(title(Ready), waits), Why::NextReady);
        assert_eq!(why(Some((Place::Buffers, Ready)), waits), Why::NextReady);
        assert_eq!(why(Some((Place::Buffers, Runs)), waits), Why::NextLayer);
        assert_eq!(why(title(Object), waits), Why::Jobs);
        assert_eq!(why(Some((Place::Held, Object)), waits), Why::Held);
        assert_eq!(why(Some((Place::Spare, Object)), waits), Why::NextOther);
        assert_eq!(why(title(Other), waits), Why::NextOther);
        assert_eq!(why(None, waits), Why::NextOther);
    }

    /// The numbers in the line about `seen`.
    fn said(seen: &Seen) -> Vec<(&'static str, f64)> {
        #[derive(Clone, Default)]
        struct Numbers(std::sync::Arc<Mutex<Vec<(&'static str, f64)>>>);
        impl tracing::Subscriber for Numbers {
            fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
                true
            }
            fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
                tracing::span::Id::from_u64(1)
            }
            fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
            fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
            fn enter(&self, _: &tracing::span::Id) {}
            fn exit(&self, _: &tracing::span::Id) {}
            fn event(&self, event: &tracing::Event<'_>) {
                event.record(&mut |field: &tracing::field::Field, value: &dyn std::fmt::Debug| {
                    // (All but the message.)
                    if let Ok(number) = format!("{value:?}").parse() {
                        held(&self.0).push((field.name(), number));
                    }
                });
            }
        }
        let numbers = Numbers::default();
        tracing::subscriber::with_default(numbers.clone(), || seen.say(57_700));
        std::mem::take(&mut *held(&numbers.0))
    }

    #[test]
    fn the_parts_in_a_line_add_up_to_the_time_looked_at() {
        let anything: Vec<Look> =
            PLACES.iter().flat_map(|&place| [Runs, Ready, Object, Other].map(|doing| Some((place, doing)))).collect();
        let mut seen = Seen::NOTHING;
        // The submitting thread waits for work, whatever the others are at.
        let waits = Some((Place::Title, Object));
        for &next in &anything {
            for &draws in &anything {
                seen.add([next, draws, waits], 1_000);
            }
        }
        let waited = seen.looks;
        for &presents in &anything {
            seen.add([waits, waits, presents], 1_000);
        }
        let line = said(&seen);
        let sum = |begin: &str| line.iter().filter(|(name, _)| name.starts_with(begin)).map(|(_, ms)| ms).sum::<f64>();
        assert_eq!(line[..2], [("dt_ms", 57.7), ("looks", f64::from(seen.looks))]);
        // (One of the last looks found it waiting for work too.)
        let work_wait = f64::from(waited + 1);
        assert_eq!(sum("work_wait"), work_wait);
        assert_eq!(sum("why_"), work_wait);
        assert_eq!(sum("submit_") + work_wait, f64::from(seen.looks));
        assert_eq!(sum("draw_"), f64::from(seen.looks));
        assert_eq!(sum("next_"), f64::from(seen.looks));
    }

    #[test]
    fn what_was_not_seen_is_not_in_the_line() {
        let mut seen = Seen::NOTHING;
        // There is no thread that builds a next frame, in the title's menu.
        seen.add([None, Some((Place::Card, Other)), Some((Place::Title, Object))], 1_540);
        assert_eq!(said(&seen), [("dt_ms", 57.7), ("looks", 1.0), ("work_wait_ms", 1.5), ("why_card_ms", 1.5), ("draw_card_ms", 1.5)]);
    }

    #[cfg(windows)]
    #[test]
    fn the_looks_find_the_three_where_they_say_they_are() {
        use std::time::{Duration, Instant};
        // (Much longer than what is asked for below: on a full processor the
        // three do not start together.)
        let long = Duration::from_millis(400);
        let comes = |what| {
            let at = Box::leak(Box::new(AtomicU8::new(Place::Title as u8)));
            MINE.set(Some(at));
            looks::at_this_thread(what, at);
        };
        std::thread::scope(|s| {
            s.spawn(|| {
                comes(Ahead::Updates);
                let _here = Place::Buffers.here();
                let since = Instant::now();
                while since.elapsed() < long {
                    std::hint::spin_loop();
                }
            });
            s.spawn(|| {
                comes(Ahead::Draws);
                let _here = Place::Card.here();
                std::thread::sleep(long);
            });
            s.spawn(|| {
                comes(Ahead::Presents);
                // (A timer: an object of the system, as the title's events are.)
                std::thread::sleep(long);
            });
        });
        let seen = take().unwrap();
        *held(&looks::THREE) = [const { None }; THREADS];
        let least = 100_000;
        assert!(seen.of(Ahead::Updates, &[Place::Buffers], &[Runs, Ready]) > least);
        assert!(seen.of(Ahead::Draws, &[Place::Card], &[Object]) > least);
        assert!(seen.of(Ahead::Presents, &[Place::Title], &[Object]) > least);
        assert!(seen.why[Why::Card as usize] > least);
        // (One each 1.5 ms or so.)
        assert!(seen.looks > 20, "{} looks", seen.looks);
    }

    #[cfg(windows)]
    #[test]
    fn a_thread_is_seen_to_run_and_what_it_waits_for() {
        use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
        use std::sync::atomic::AtomicBool;
        use std::time::{Duration, Instant};
        use windows_sys::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject};
        // The thread that asks runs.
        assert_eq!(looks::doing(&looks::this_thread().unwrap()), Some(Runs));
        // SAFETY: an event of ours, unnamed and reset by the wait.
        let event = unsafe { OwnedHandle::from_raw_handle(CreateEventW(std::ptr::null(), 0, 0, std::ptr::null())) };
        let lock = Mutex::new(());
        let waited = AtomicBool::new(false);
        let (tell, told) = std::sync::mpsc::channel();
        std::thread::scope(|s| {
            let hold = lock.lock().unwrap();
            s.spawn(|| {
                tell.send(looks::this_thread().unwrap()).unwrap();
                // SAFETY: the event lives until this thread has ended.
                unsafe { WaitForSingleObject(event.as_raw_handle(), 60_000) };
                waited.store(true, Relaxed);
                drop(lock.lock());
            });
            let other = told.recv().unwrap();
            let comes_to = |doing| {
                let since = Instant::now();
                while looks::doing(&other) != Some(doing) {
                    assert!(since.elapsed() < Duration::from_secs(20), "{doing:?} not seen");
                    std::thread::sleep(Duration::from_millis(1));
                }
            };
            comes_to(Object);
            assert!(!waited.load(Relaxed));
            // SAFETY: as above.
            unsafe { SetEvent(event.as_raw_handle()) };
            while !waited.load(Relaxed) {
                std::thread::yield_now();
            }
            // For the lock, which is a word in memory.
            comes_to(Other);
            drop(hold);
        });
    }
}

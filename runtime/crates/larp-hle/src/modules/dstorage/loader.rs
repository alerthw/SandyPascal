//! The title's thread that sends what the world is made of, but for finer
//! levels of textures (the thread a frame begins on sends those): it collects
//! what the others ask for and sends it in batches, eight at most under way at
//! a time. While it has no processor nothing of that is sent, however idle the
//! disk is.
//!
//! On the console the title's own table says which of its threads goes first,
//! and nothing else is there. On a PC with every processor busy a thread far
//! down in that table stands ready and is not run, until Windows takes pity
//! on it after four seconds or so (see [`super::loan`], where it was a helper
//! of ours). groster17800 names `THREAD_PRIORITY_IDLE` for this one, in pull
//! request 260 to VODKA, which gives every such thread of the title's a place
//! just below normal, after marquezinii's 1588. (The title's code asks for the
//! normal one; the table, which is in its data, has the last word.) Here it is
//! this one alone, and it stands where a helper stands that the title waits for,
//! from the normal one too: in the fullest seconds of a recorded drive it had
//! about a sixth of the time it wanted. If the normal one is its own, that one
//! was not enough.
//!
//! With nothing to send it sleeps, a millisecond at a time. But with more to
//! send and all of its batches under way it goes round without a pause and
//! looks whether one of them is complete. Far down that takes only what nobody
//! else wants; here it would take a processor from a frame. So once it has gone
//! round [`ROUNDS`] times in less than such a millisecond, and sent nothing, it
//! sleeps for one.
//!
//! Not where it looks, in `is_complete` (the pull request has it wait there,
//! after 32 looks at one and the same entry): there it holds the lock without
//! which nobody sends a read. The others that send only try that lock, and if
//! somebody has it they leave what they have to their next round: the thread a
//! frame begins on its textures to a later frame. So it sleeps after its
//! looks, with the lock given back ([`looked`]). That is also what it is known
//! by: whoever else sends keeps his place, and in a build where the looks are
//! not known everybody does.
//!
//! The line says what priority it had, how long it sent nothing, and how
//! often and how long it was made to sleep. `LARP_SMOOTH_LOADER=0` leaves it
//! where the title put it, and as it was.

use super::loan;
use crate::modules::placement::Lift;
use larp_gpu::live::{Live, on};
use std::cell::RefCell;
use std::sync::atomic::{AtomicI32, AtomicU32, AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;

/// As many threads of the title's as are told apart. Five were seen to send:
/// its main thread, two that read first, the one its frames begin on, and this
/// one, which comes last.
const KNOWN: usize = 8;

/// With a pause of its own in each round it needs far longer than [`PAUSE`] for
/// so many.
const ROUNDS: u32 = 8;

/// The title's own pause, and how long it is made to sleep.
const PAUSE: Duration = Duration::from_millis(1);

/// What one of them did since the last line.
struct Sender {
    thread: AtomicU32,
    sends: AtomicU32,
    /// The longest from one Submit to the next, in microseconds.
    apart_us: AtomicU32,
    /// How often it was made to sleep, and for how many microseconds.
    slept: [AtomicU32; 2],
    /// The priority it has, and its own.
    priority: [AtomicI32; 2],
}

struct Senders {
    known: [Sender; KNOWN],
    count: AtomicUsize,
}

impl Senders {
    const fn new() -> Self {
        let known = [const {
            Sender {
                thread: AtomicU32::new(0),
                sends: AtomicU32::new(0),
                apart_us: AtomicU32::new(0),
                slept: [const { AtomicU32::new(0) }; 2],
                priority: [const { AtomicI32::new(0) }; 2],
            }
        }; KNOWN];
        Self { known, count: AtomicUsize::new(0) }
    }
}

static SENDERS: Senders = Senders::new();

/// What a thread that sends keeps of its own.
struct Own {
    lift: Lift,
    /// Whether it is the one that is made to sleep ([`looked`]).
    loader: bool,
    /// Its place among the [`KNOWN`], and when it sent last.
    place: Option<usize>,
    last: Option<Instant>,
    /// Its rounds since it last sent or slept, and when the first was over.
    rounds: u32,
    since: Option<Instant>,
}

impl Own {
    const fn new() -> Self {
        Self { lift: Lift::to(loan::PRIORITY), loader: false, place: None, last: None, rounds: 0, since: None }
    }

    fn sends(&mut self, senders: &Senders, lifted: bool, now: Instant) {
        let (has, own) = self.lift.apply(lifted && self.loader);
        let place = *self.place.get_or_insert_with(|| senders.count.fetch_add(1, Relaxed));
        let last = self.last.replace(now);
        self.rounds = 0;
        let Some(sender) = senders.known.get(place) else { return };
        // SAFETY: only asks which thread this is.
        sender.thread.store(unsafe { GetCurrentThreadId() }, Relaxed);
        sender.sends.fetch_add(1, Relaxed);
        if let Some(last) = last {
            let us = now.saturating_duration_since(last).as_micros();
            sender.apart_us.fetch_max(u32::try_from(us).unwrap_or(u32::MAX), Relaxed);
        }
        sender.priority[0].store(has, Relaxed);
        sender.priority[1].store(own, Relaxed);
    }

    /// A round is over. Returns whether it slept. Only a thread that is lifted is
    /// made to: far down it is in nobody's way.
    fn looked(&mut self, senders: &Senders, now: Instant) -> bool {
        self.loader = true;
        if !self.lift.lifted() {
            return false;
        }
        if self.rounds == 0 {
            self.since = Some(now);
        }
        self.rounds += 1;
        if self.rounds <= ROUNDS {
            return false;
        }
        self.rounds = 0;
        if self.since.is_none_or(|since| now.saturating_duration_since(since) >= PAUSE) {
            return false;
        }
        let start = Instant::now();
        std::thread::sleep(PAUSE);
        if let Some(sender) = self.place.and_then(|place| senders.known.get(place)) {
            sender.slept[0].fetch_add(1, Relaxed);
            sender.slept[1].fetch_add(u32::try_from(start.elapsed().as_micros()).unwrap_or(u32::MAX), Relaxed);
        }
        true
    }
}

thread_local! {
    static OWN: RefCell<Own> = const { RefCell::new(Own::new()) };
}

/// On the title's thread, at each Submit of its own.
pub(super) fn sends() {
    OWN.with_borrow_mut(|own| own.sends(&SENDERS, on(Live::Loader), Instant::now()));
}

/// On the title's thread, once a round, after it looked whether a batch of its
/// is complete. It must hold none of the title's locks: it may sleep here.
pub fn looked() {
    OWN.with_borrow_mut(|own| own.looked(&SENDERS, Instant::now()));
}

/// A line for each of them that sent since the last call, to go with the
/// workers'.
pub(super) fn tell(seconds: f64) {
    for sender in &SENDERS.known {
        let [slept, slept_us] = sender.slept.each_ref().map(|count| count.swap(0, Relaxed));
        let [sends, apart_us] = [&sender.sends, &sender.apart_us].map(|count| count.swap(0, Relaxed));
        if sends == 0 {
            continue;
        }
        let [priority, own_priority] = sender.priority.each_ref().map(|at| at.load(Relaxed));
        tracing::info!(
            loader = on(Live::Loader),
            seconds = format_args!("{seconds:.1}"),
            thread = sender.thread.load(Relaxed),
            sends,
            apart_max_ms = format_args!("{:.1}", f64::from(apart_us) / 1e3),
            priority,
            own_priority,
            slept,
            slept_ms = format_args!("{:.0}", f64::from(slept_us) / 1e3),
            "dstorage: a thread of the title's that sends reads"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadPriority, SetThreadPriority};

    /// What `what` returns on a thread that starts with this priority.
    fn at<T: Send + 'static>(priority: i32, what: impl FnOnce() -> T + Send + 'static) -> T {
        let thread = std::thread::spawn(move || {
            // SAFETY: the thread's own handle, used here only.
            assert_ne!(unsafe { SetThreadPriority(GetCurrentThread(), priority) }, 0);
            what()
        });
        thread.join().unwrap()
    }

    fn has() -> i32 {
        // SAFETY: as above.
        unsafe { GetThreadPriority(GetCurrentThread()) }
    }

    /// The one that is lifted.
    fn loader() -> Own {
        Own { loader: true, ..Own::new() }
    }

    #[test]
    fn who_sends_from_far_down_stands_among_the_titles_threads_while_the_switch_is_on() {
        for own in [-15, -2, -1, 0] {
            let seen = at(own, || {
                let (senders, mut this) = (Senders::new(), loader());
                [true, true, false, true].map(|lifted| {
                    this.sends(&senders, lifted, Instant::now());
                    let told = senders.known[0].priority.each_ref().map(|at| at.load(Relaxed));
                    (has(), told)
                })
            });
            let up = (loan::PRIORITY, [loan::PRIORITY, own]);
            assert_eq!(seen, [up, up, (own, [own, own]), up]);
        }
    }

    #[test]
    fn who_stands_there_already_or_higher_keeps_his_place() {
        for own in [loan::PRIORITY, 2] {
            let seen = at(own, || {
                let (senders, mut this) = (Senders::new(), loader());
                this.sends(&senders, true, Instant::now());
                (has(), senders.known[0].priority.each_ref().map(|at| at.load(Relaxed)))
            });
            assert_eq!(seen, (own, [own, own]));
        }
    }

    #[test]
    fn each_thread_is_told_apart_with_the_longest_it_sent_nothing() {
        let senders = Senders::new();
        let (start, ms) = (Instant::now(), Duration::from_millis);
        let mut threads: [Own; KNOWN + 1] = std::array::from_fn(|_| Own::new());
        let sent: [&[u64]; KNOWN + 1] = [&[0, 4, 9, 11], &[5], &[2, 4_002], &[1, 2], &[3], &[3], &[3], &[3], &[0, 90]];
        for (i, times) in sent.into_iter().enumerate() {
            for &time in times {
                threads[i].sends(&senders, false, start + ms(time));
            }
        }
        let told = senders.known.each_ref().map(|s| (s.sends.load(Relaxed), s.apart_us.load(Relaxed)));
        // (The last has no place, and is counted nowhere.)
        assert_eq!(told, [(4, 5_000), (1, 0), (2, 4_000_000), (2, 1_000), (1, 0), (1, 0), (1, 0), (1, 0)]);
        // SAFETY: only asks which thread this is.
        assert_eq!(senders.known[2].thread.load(Relaxed), unsafe { GetCurrentThreadId() });
    }

    /// How many of so many rounds, this far apart, end in a sleep, on a thread
    /// that sent once before them and again after each `sends_each`.
    fn slept(own: i32, lifted: bool, apart: Duration, sends_each: u32) -> (u32, u32) {
        at(own, move || {
            let (senders, mut this, start) = (Senders::new(), loader(), Instant::now());
            this.sends(&senders, lifted, start);
            let slept = (1..=ROUNDS * 10).filter(|&round| {
                let slept = this.looked(&senders, start + apart * round);
                if round % sends_each == 0 {
                    this.sends(&senders, lifted, start + apart * round);
                }
                slept
            });
            (slept.count() as u32, senders.known[0].slept[0].load(Relaxed))
        })
    }

    const AT_ONCE: Duration = Duration::from_micros(2);

    #[test]
    fn who_goes_round_without_a_pause_is_made_to_sleep() {
        // (One round more than that each time: the first only says since when.)
        let times = ROUNDS * 10 / (ROUNDS + 1);
        for own in [-15, 0] {
            let took = Instant::now();
            assert_eq!(slept(own, true, AT_ONCE, u32::MAX), (times, times));
            assert!(took.elapsed() >= PAUSE * times / 2);
        }
    }

    #[test]
    fn who_pauses_between_its_rounds_is_not() {
        assert_eq!(slept(-15, true, PAUSE, u32::MAX), (0, 0));
        assert_eq!(slept(-15, true, PAUSE / ROUNDS, u32::MAX), (0, 0));
    }

    #[test]
    fn nor_is_one_that_is_not_lifted_or_has_sent_in_between() {
        for (own, lifted, sends_each) in [(loan::PRIORITY, true, u32::MAX), (2, true, u32::MAX), (-15, false, u32::MAX), (-15, true, ROUNDS)] {
            assert_eq!(slept(own, lifted, AT_ONCE, sends_each), (0, 0), "{own} {lifted} {sends_each}");
        }
    }

    #[test]
    fn only_who_can_be_made_to_sleep_is_lifted() {
        let seen = at(-1, || {
            let (senders, mut this, start) = (Senders::new(), Own::new(), Instant::now());
            this.sends(&senders, true, start);
            let before = has();
            this.looked(&senders, start);
            this.sends(&senders, true, start);
            (before, has())
        });
        assert_eq!(seen, (-1, loan::PRIORITY));
    }
}

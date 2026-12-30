use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::System::Threading::{INFINITE, WaitForSingleObject};

use super::{FlightReport, Host, HostList, Names};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Off,
    Report,
    Watchdog,
}

pub(super) fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(
        || match std::env::var("LARP_CARD_WAIT").as_deref().map(str::trim) {
            Ok("0" | "off") => Mode::Off,
            Ok("report") => Mode::Report,
            _ => Mode::Watchdog,
        },
    )
}

/// The seconds a wait may stand (`LARP_CARD_WAIT_BOUND_S`, 30; 0: no end).
fn bound() -> Option<u64> {
    static SECONDS: OnceLock<u64> = OnceLock::new();
    let seconds = *SECONDS.get_or_init(|| {
        std::env::var("LARP_CARD_WAIT_BOUND_S")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(30)
    });
    (seconds != 0).then_some(seconds)
}

/// What a wait for the card waits for.
#[derive(Clone, Copy)]
pub(super) struct Awaited {
    pub(super) what: &'static str,
    /// The host queue the work is on.
    pub(super) queue: usize,
    /// The value of that queue's fence; `None`: a fence of the wait's own.
    pub(super) value: Option<u64>,
}

impl Awaited {
    /// Work of the layer's on the graphics queue, with a fence of its own.
    pub(super) const fn own_fence(what: &'static str) -> Self {
        Self {
            what,
            queue: crate::queues::GRAPHICS,
            value: None,
        }
    }
}

/// How many of the reports of a wait (at 5, 20 and 30 s) are due after `s`.
fn reports_due(s: u64) -> usize {
    [5, 20, 30].iter().filter(|&&at| s >= at).count()
}

/// Where a wait that does not end stands: what each queue's fence has
/// reached of what was sent, what each host queue was last told to wait for
/// on the other, and the pipelines of the oldest unfinished submission of
/// each. Two queues that stand behind each other and a shader that does not
/// end look the same without it. A thread that stands may hold any lock:
/// they are only tried, and what is locked is said to be.
fn report(host: &Host, awaited: Awaited, id: u64, s: u64, own: &[&HostList]) {
    let [graphics, compute] = &host.fences;
    // SAFETY: plain queries of our fences.
    let reached = [graphics, compute, &host.copy_fence].map(|f| unsafe { f.GetCompletedValue() });
    let [graphics, compute] = &host.signalled;
    let sent = [graphics, compute, &host.copy_sent].map(|v| v.load(Relaxed));
    let waited = super::try_snapshot(&host.waited, |w| *w);
    let mut lines = vec![describe(awaited, id, s, reached, sent, waited)];
    if !own.is_empty() {
        for (n, list) in own.iter().take(LISTS).enumerate() {
            let pipelines = names(list.record.try_pipelines().as_ref());
            lines.push(format!(
                "card wait: the submission waited for, list {} of {}: pipelines {pipelines}",
                n + 1,
                own.len()
            ));
        }
    } else if let Some(flights) = super::line_snapshot(0) {
        let oldest = oldest_unfinished(&flights, [reached[0], reached[1]]);
        if oldest.is_empty() {
            lines.push("card wait: no unfinished submission in the line".into());
        }
        for f in oldest {
            for list in f.lists.iter().take(LISTS) {
                lines.push(format!(
                    "card wait: oldest unfinished on the {} queue: submission {} (fence {}), list {} of {}: pipelines {}",
                    crate::queues::name(f.queue),
                    f.number,
                    f.fence,
                    list.order + 1,
                    f.total,
                    names(list.pipelines.as_ref()),
                ));
            }
        }
    } else {
        lines.push(
            "card wait: the unfinished submissions cannot be read (another thread holds their line)"
                .into(),
        );
    }
    crate::stall::later(move || {
        for line in lines {
            tracing::warn!("{line}");
        }
    });
}

/// Lists of a submission named at most.
const LISTS: usize = 16;

fn names(pipelines: Option<&Names>) -> String {
    let Some(Names { first, all }) = pipelines else {
        return "unavailable (locked)".into();
    };
    let mut text = first.join(", ");
    if *all > first.len() {
        text.push_str(&format!(" and {} more", all - first.len()));
    }
    if text.is_empty() { "none".into() } else { text }
}

/// The first flight of each host queue that its fence has not reached.
fn oldest_unfinished(flights: &[FlightReport], reached: [u64; 2]) -> Vec<&FlightReport> {
    (0..2)
        .filter_map(|queue| {
            flights
                .iter()
                .find(|f| f.queue == queue && f.fence > reached[queue])
        })
        .collect()
}

fn describe(
    awaited: Awaited,
    id: u64,
    s: u64,
    reached: [u64; 3],
    sent: [u64; 3],
    waited: Option<[u64; 2]>,
) -> String {
    use std::fmt::Write;
    let queue = crate::queues::name(awaited.queue);
    let mut text = format!(
        "card wait {id}: {} not finished after {s} s; it waits for the {queue} queue",
        awaited.what
    );
    match awaited.value {
        Some(value) => _ = write!(text, " to reach {value}"),
        None => text.push_str(" (a fence of its own)"),
    }
    for (name, (reached, sent)) in ["graphics", "compute", "copy"]
        .iter()
        .zip(reached.into_iter().zip(sent))
    {
        match reached {
            u64::MAX => _ = write!(text, "; {name} queue removed, {sent} wanted"),
            _ => _ = write!(text, "; {name} queue reached {reached} of {sent} wanted"),
        }
    }
    match waited {
        Some([graphics, compute]) => {
            _ = write!(
                text,
                "; last cross-queue waits: graphics for compute {graphics}, compute for graphics {compute}"
            );
        }
        None => text.push_str("; last cross-queue waits: cannot be read (locked)"),
    }
    _ = write!(
        text,
        "; submissions started {}, finished {}",
        super::started(),
        super::finished()
    );
    text
}

/// What the last look at a wait finds, its bound being reached.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Look {
    /// The time was not only waited, or the card went on: more of it is due.
    Moved,
    Finished,
    Stands,
}

/// The time a wait has stood, counted in slices waited in full: a PC that
/// slept or a process that was stopped does not use it up.
#[derive(Default)]
struct Stood {
    /// Slices in all, and those since a host queue last finished something.
    all: u64,
    still: u64,
    reached: Option<[u64; 2]>,
}

impl Stood {
    /// A slice of a second that took longer than this, with what was asked
    /// and said after it, was not only waited.
    const GAP: Duration = Duration::from_secs(3);

    /// Notes a slice: whether `bound` slices have passed with nothing done.
    fn slice(&mut self, took: Duration, reached: [u64; 2], bound: Option<u64>) -> bool {
        if self.moved(took, reached) {
            return false;
        }
        self.all += 1;
        self.still += 1;
        bound.is_some_and(|bound| self.still >= bound)
    }

    /// `finished` asks for the wait itself, and is asked last. A fence of the
    /// wait's own shows in no other.
    fn last_look(
        &mut self,
        took: Duration,
        reached: [u64; 2],
        finished: impl FnOnce() -> bool,
    ) -> Look {
        if self.moved(took, reached) {
            Look::Moved
        } else if finished() {
            Look::Finished
        } else {
            Look::Stands
        }
    }

    fn moved(&mut self, took: Duration, reached: [u64; 2]) -> bool {
        let went_on = self
            .reached
            .replace(reached)
            .is_some_and(|before| before != reached);
        let moved = went_on || took >= Self::GAP;
        if moved {
            self.still = 0;
        }
        moved
    }
}

/// The waits under way: the seconds each has stood with nothing done by the
/// card, and one more (0: a free place). Read by the crash report, which may
/// neither lock nor wait, and which must not take a wait for one under way
/// that ended: a line in the log can be lost, a place here cannot. A wait
/// that finds none free is left out, and counted ([`LEFT_OUT`]).
static STANDING: [AtomicU64; 16] = [const { AtomicU64::new(0) }; 16];

static LEFT_OUT: AtomicU64 = AtomicU64::new(0);

/// The place of one wait, free again when dropped.
struct Place<'a> {
    of: &'a [AtomicU64],
    at: Option<&'a AtomicU64>,
    left_out: bool,
}

impl Place<'_> {
    fn note(&mut self, s: u64) {
        match self.at {
            Some(at) => at.store(s + 1, Relaxed),
            None => {
                self.at = self
                    .of
                    .iter()
                    .find(|p| p.compare_exchange(0, s + 1, Relaxed, Relaxed).is_ok());
                if self.at.is_none() && !std::mem::replace(&mut self.left_out, true) {
                    let waits = LEFT_OUT.fetch_add(1, Relaxed) + 1;
                    crate::stall::later(move || tracing::warn!(waits, "card wait: left out of the crash report's table"));
                }
            }
        }
    }
}

impl Drop for Place<'_> {
    fn drop(&mut self) {
        if let Some(at) = self.at {
            at.store(0, Relaxed);
        }
    }
}

/// The most of [`STANDING`], from 5 s on.
fn standing(of: &[AtomicU64]) -> Option<u64> {
    let most = of.iter().map(|p| p.load(Relaxed)).max()?;
    most.checked_sub(1).filter(|&s| s >= 5)
}

pub(super) fn standing_now() -> Option<u64> {
    standing(&STANDING)
}

/// Whether `event` is set, or is within `ms`.
fn signalled(event: HANDLE, ms: u32, what: &str) -> bool {
    // SAFETY: the caller of [`wait`] owns this event for the duration of it.
    match unsafe { WaitForSingleObject(event, ms) } {
        WAIT_OBJECT_0 => true,
        WAIT_TIMEOUT => false,
        other => super::fail(format_args!("card wait for {what} failed ({:#x})", other.0)),
    }
}

/// Waits in one-second slices so removal and a stuck GPU are recognized
/// before the title's own watchdog times out. `own`: the lists waited for,
/// where the caller has them (else the line of flights does).
///
/// The run ends here only after [`bound`] seconds in which neither host queue
/// finished anything, and only if `event` is still not set when all else is
/// asked and said: from that look to the claim of the end there is no call to
/// the driver, no lock and no log, only the instructions between. A wait that
/// finishes in them, or after, is still ended.
pub(super) fn wait(event: HANDLE, awaited: Awaited, own: &[&HostList], on_slow: impl FnOnce()) {
    // Tells the launcher which wait has ended (0: this one was not said).
    static SAID: AtomicU64 = AtomicU64::new(0);
    let what = awaited.what;
    let (mut id, mut said) = (0, 0);
    let slice = match mode() {
        Mode::Watchdog => 1000,
        _ => INFINITE,
    };
    let start = Instant::now();
    let bound = bound();
    let mut on_slow = Some(on_slow);
    let mut stood = Stood::default();
    let mut place = Place { of: &STANDING, at: None, left_out: false };
    // All the time since the last look at the clock, so no gap goes unseen.
    let mut seen = start;
    let mut took = || {
        let now = Instant::now();
        now - std::mem::replace(&mut seen, now)
    };
    let look = |host: &Host| {
        super::fail_if_removed(host, own, || {
            format!("host GPU device removed while waiting for {what}")
        });
        // SAFETY: plain queries of our fences.
        host.fences.each_ref().map(|f| unsafe { f.GetCompletedValue() })
    };
    while !signalled(event, slice, what) {
        let Some(host) = super::host() else { continue };
        let reached = look(host);
        let stands = stood.slice(took(), reached, bound);
        place.note(stood.still);
        let due = reports_due(stood.all);
        if due > said || stands {
            said = due;
            if id == 0 {
                id = SAID.fetch_add(1, Relaxed) + 1;
            }
            report(host, awaited, id, stood.all, own);
        }
        if stood.all >= 5
            && let Some(on_slow) = on_slow.take()
        {
            on_slow();
        }
        if !stands {
            continue;
        }
        let text = format!(
            "card wait for {what} exceeded LARP_CARD_WAIT_BOUND_S after {} s, submissions started {}, finished {}",
            stood.all,
            super::started(),
            super::finished(),
        );
        crate::stall::say(&text);
        let reached = look(host);
        match stood.last_look(took(), reached, || signalled(event, 0, what)) {
            Look::Moved => place.note(0),
            Look::Finished => break,
            Look::Stands => super::fail_in_flight(super::ending::claim(&text), host, text, None, own),
        }
    }
    drop(place);
    let elapsed = start.elapsed();
    if elapsed >= Duration::from_secs(1) {
        // (Behind the lines that said this wait, by the same way.)
        let ms = elapsed.as_millis() as u64;
        crate::stall::later(move || tracing::warn!(what, wait = id, ms, "card wait ended"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::queues::{COMPUTE, GRAPHICS};

    #[test]
    fn a_wait_is_said_at_5_20_and_30_s() {
        let mut said = 0;
        let mut at = Vec::new();
        for s in 0..=40 {
            if reports_due(s) > said {
                said = reports_due(s);
                at.push(s);
            }
        }
        assert_eq!(at, [5, 20, 30]);
    }

    const SECOND: Duration = Duration::from_millis(1005);

    /// Slices until the bound is reached.
    fn stand(stood: &mut Stood, reached: [u64; 2]) -> usize {
        (1..=100)
            .find(|_| stood.slice(SECOND, reached, Some(30)))
            .unwrap()
    }

    #[test]
    fn a_wait_ends_the_run_only_after_a_last_look() {
        let now = Duration::from_millis(2);
        let mut stood = Stood::default();
        assert_eq!(stand(&mut stood, [7, 3]), 30);
        assert_eq!(stood.last_look(now, [7, 3], || false), Look::Stands);
        // A fence of the wait's own, that neither queue's shows.
        assert_eq!(stood.last_look(now, [7, 3], || true), Look::Finished);
        // The card finished something else, or the PC slept, while the lines
        // were made: the whole time again.
        for (took, reached) in [(now, [8, 3]), (Duration::from_secs(60), [7, 3])] {
            let mut stood = Stood::default();
            stand(&mut stood, [7, 3]);
            assert_eq!(stood.last_look(took, reached, || panic!("asked")), Look::Moved);
            assert_eq!(stand(&mut stood, reached), 30);
        }
        // No bound: waits for ever.
        let mut stood = Stood::default();
        assert!((0..100).all(|_| !stood.slice(SECOND, [7, 3], None)));
        assert_eq!(stood.all, 100);
    }

    #[test]
    fn sleep_and_progress_give_a_wait_its_whole_time_again() {
        for (took, reached) in [
            (Duration::from_secs(8 * 3600), [7, 3]),
            (SECOND, [7, 4]),
        ] {
            let mut stood = Stood::default();
            assert!((0..29).all(|_| !stood.slice(SECOND, [7, 3], Some(30))));
            assert!(!stood.slice(took, reached, Some(30)));
            assert_eq!(stand(&mut stood, reached), 30);
        }
    }

    #[test]
    fn only_a_wait_under_way_is_said_to_stand() {
        let of = [const { AtomicU64::new(0) }; 2];
        let place = || Place { of: &of, at: None, left_out: false };
        let (mut a, mut b, mut c) = (place(), place(), place());
        assert_eq!(standing(&of), None);
        a.note(0);
        a.note(27);
        b.note(4);
        assert_eq!(standing(&of), Some(27));
        // No room: left out, and never in another's place.
        c.note(90);
        assert_eq!(standing(&of), Some(27));
        assert!(c.left_out && !a.left_out && !b.left_out);
        drop(c);
        // The long one ended, the other is a short one so far.
        drop(a);
        assert_eq!(standing(&of), None);
        b.note(20);
        assert_eq!(standing(&of), Some(20));
        // The card went on.
        b.note(0);
        assert_eq!(standing(&of), None);
        drop(b);
        let mut d = place();
        d.note(8);
        assert_eq!(of[0].load(Relaxed), 9);
    }

    #[test]
    fn an_event_is_asked_for_without_waiting() {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Threading::{CreateEventW, SetEvent};
        // SAFETY: an event of the test's own, closed at its end.
        unsafe {
            let event = CreateEventW(None, false, false, None).unwrap();
            assert!(!signalled(event, 0, "a test"));
            SetEvent(event).unwrap();
            assert!(signalled(event, 0, "a test"));
            CloseHandle(event).unwrap();
        }
    }

    #[test]
    fn the_line_has_each_queue_reached_and_wanted() {
        let relay = Awaited {
            what: "the relay",
            queue: COMPUTE,
            value: Some(88),
        };
        let text = describe(relay, 3, 20, [120, 87, 9], [124, 90, 9], Some([88, 121]));
        for part in [
            "card wait 3: the relay not finished after 20 s; it waits for the compute queue to reach 88;",
            "graphics queue reached 120 of 124 wanted",
            "compute queue reached 87 of 90 wanted",
            "copy queue reached 9 of 9 wanted",
            "graphics for compute 88, compute for graphics 121",
            "submissions started ",
        ] {
            assert!(text.contains(part), "{part} in {text}");
        }
        let text = describe(
            Awaited::own_fence("card copies fetched"),
            4,
            5,
            [u64::MAX, 1, 2],
            [3, 1, 2],
            None,
        );
        assert!(
            text.contains("the graphics queue (a fence of its own)"),
            "{text}"
        );
        assert!(text.contains("graphics queue removed, 3 wanted"), "{text}");
        assert!(text.contains("cannot be read (locked)"), "{text}");
    }

    #[test]
    fn the_oldest_unfinished_submission_of_each_queue_is_named() {
        let flight = |number, queue, fence| FlightReport {
            number,
            queue,
            fence,
            total: 0,
            lists: Vec::new(),
        };
        let line = [
            flight(1, GRAPHICS, 10),
            flight(2, COMPUTE, 5),
            flight(3, GRAPHICS, 11),
            flight(4, COMPUTE, 6),
        ];
        let numbers = |reached| {
            oldest_unfinished(&line, reached)
                .iter()
                .map(|f| f.number)
                .collect::<Vec<_>>()
        };
        assert_eq!(numbers([9, 4]), [1, 2]);
        assert_eq!(numbers([10, 5]), [3, 4]);
        assert_eq!(numbers([11, 5]), [4]);
        assert!(numbers([11, 6]).is_empty());
        assert!(numbers([u64::MAX, u64::MAX]).is_empty());
    }

    #[test]
    fn long_pipeline_lists_are_cut_and_locked_ones_are_said() {
        let some = |n: usize, all| Names { first: (0..n).map(|i| i.to_string().into()).collect(), all };
        assert_eq!(names(Some(&some(2, 5))), "0, 1 and 3 more");
        assert_eq!(names(Some(&some(2, 2))), "0, 1");
        assert_eq!(names(Some(&some(0, 0))), "none");
        assert_eq!(names(None), "unavailable (locked)");
    }
}

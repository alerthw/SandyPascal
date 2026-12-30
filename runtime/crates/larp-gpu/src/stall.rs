//! What our threads are waiting for when the title stops making frames.
//!
//! Each thread that waits at one of our locks or conditions notes what it
//! waits for in a slot of its own ([`doing`]: a word, an address or number,
//! and since when), and puts back what it noted before when the wait ends.
//! The noting is a few atomic stores, made only where a thread is about to
//! block (a lock found held, a condition waited on), so it costs nothing
//! on the paths that do not wait.
//!
//! A thread of ours ([`start`]) looks at the frame count once a second.
//! When no frame has begun for `LARP_STALL_S` seconds (20 by default; 0
//! turns it off) it says, once per stall, every slot that is not idle: the
//! thread (its id and name), what it waits for, where, and for how long;
//! and the state of the locks it can look at without waiting (the guards'
//! and the journal's: held or free, and the thread that last took each).
//! One run stopped for 4 min 30 s with nothing said; this says who waits for
//! whom. A shorter one gets a single line ([`freeze`]).

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};

mod freeze;
pub use freeze::{disk_read, settings_applied};
#[cfg(feature = "diagnostics")]
pub mod ticks;

/// What a thread is doing, as noted in its slot.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u32)]
pub(crate) enum Doing {
    /// Nothing noted (running, or never waited).
    Nothing = 0,
    /// A kept thread with nothing to do (`crate::shadow`'s wide refresh).
    Idle,
    /// Waiting for the guards' lock (`crate::watch`).
    GuardsLock,
    /// Waiting for the write-watch journal's lock.
    JournalLock,
    /// Waiting to read title memory in place while the runtime changes its
    /// mapping (argument: the address).
    ReadingWait,
    /// The runtime waiting to change title memory's mapping until reads in
    /// place end (argument: the address).
    ChangeWait,
    /// Our handler of a write to a guarded block (argument: the address).
    Handler,
    /// Waiting for the card (a fence).
    CardWait,
    /// Waiting for the line of submissions sent ahead to move (a flight
    /// landed, joined, or the relay moved).
    LineWait,
    /// Waiting for the other threads' jobs of a wide refresh.
    WideWait,
    /// Waiting for a pipeline another thread makes.
    PipelineWait,
    /// Making a pipeline on this thread (a draw or dispatch waits for it).
    PipelineMake,
    /// Waiting for textures or buffers to be resident on the card (argument:
    /// the fence's value).
    PagingWait,
    /// Reading a file for a storage request (argument: the bytes).
    DiskRead,
    /// A submission getting its lists translated: waiting for the threads that
    /// do, and doing some itself (argument: how many were not when it came).
    ListsLeft,
}

impl Doing {
    fn from(n: u32) -> Doing {
        const ALL: [Doing; 15] = [
            Doing::Nothing,
            Doing::Idle,
            Doing::GuardsLock,
            Doing::JournalLock,
            Doing::ReadingWait,
            Doing::ChangeWait,
            Doing::Handler,
            Doing::CardWait,
            Doing::LineWait,
            Doing::WideWait,
            Doing::PipelineWait,
            Doing::PipelineMake,
            Doing::PagingWait,
            Doing::DiskRead,
            Doing::ListsLeft,
        ];
        ALL.get(n as usize).copied().unwrap_or(Doing::Nothing)
    }
}

/// Threads with a slot at most; later ones note nothing.
const SLOTS: usize = 256;

/// A cache line of its own: only its thread writes it, and a slot shared
/// a line with two others before (each store of one thread took the line
/// from the others).
#[repr(align(64))]
struct Slot {
    /// The thread's id (0: free).
    thread: AtomicU32,
    what: AtomicU32,
    arg: AtomicU64,
    /// Milliseconds since the process's clock began, as [`COARSE`] had it.
    since: AtomicU64,
    /// Notes made ([`doing`]) and locks taken ([`took`]) by the thread
    /// (diagnostics; only the thread itself counts, with a plain store).
    #[cfg(feature = "diagnostics")]
    counts: [AtomicU64; 2],
}

impl Slot {
    const fn free() -> Slot {
        Slot {
            thread: AtomicU32::new(0),
            what: AtomicU32::new(0),
            arg: AtomicU64::new(0),
            since: AtomicU64::new(0),
            #[cfg(feature = "diagnostics")]
            counts: [const { AtomicU64::new(0) }; 2],
        }
    }
}

static SLOT: [Slot; SLOTS] = [const { Slot::free() }; SLOTS];

/// The process's clock in milliseconds ([`now_ms`]) as the thread that
/// watches for stalls last read it (every 100 ms): what a note stores,
/// with no clock read of its own. One run: 8,346 notes and 26,239 locks
/// taken a frame, each with a read of the clock.
static COARSE: AtomicU64 = AtomicU64::new(0);

/// [`COARSE`], or the clock itself while nothing keeps it (the watching
/// thread not started, or `LARP_STALL_S=0`).
fn coarse() -> u64 {
    match COARSE.load(Relaxed) {
        0 => now_ms(),
        at => at,
    }
}
static TAKEN: AtomicU32 = AtomicU32::new(0);

thread_local! {
    /// This thread's slot (`u32::MAX`: none yet; `SLOTS`: none left).
    static MINE: std::cell::Cell<u32> = const { std::cell::Cell::new(u32::MAX) };
}

fn now_ms() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64
}

fn thread_id() -> u32 {
    // SAFETY: a plain query.
    unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() }
}

fn slot() -> Option<&'static Slot> {
    let i = MINE.try_with(|m| {
        if m.get() == u32::MAX {
            let i = TAKEN.fetch_add(1, Relaxed).min(SLOTS as u32);
            if (i as usize) < SLOTS {
                SLOT[i as usize].thread.store(thread_id(), Relaxed);
            }
            m.set(i);
        }
        m.get()
    });
    i.ok().and_then(|i| SLOT.get(i as usize))
}

/// What [`doing`] returns: puts the slot back as it was when dropped.
pub(crate) struct Noted {
    before: Option<(u32, u64, u64)>,
    /// The profiler's zone of it (`larp_tracy`).
    #[allow(dead_code)]
    zone: larp_tracy::Zone,
}

/// The profiler's zone of `what`.
fn zone(what: Doing) -> larp_tracy::Zone {
    use larp_tracy::location as at;
    if !larp_tracy::connected() {
        return larp_tracy::Zone::off();
    }
    larp_tracy::Zone::at(match what {
        Doing::Nothing => return larp_tracy::Zone::off(),
        Doing::Idle => at!("idle"),
        Doing::GuardsLock => at!("wait: the guards' lock"),
        Doing::JournalLock => at!("wait: the write-watch journal's lock"),
        Doing::ReadingWait => at!("wait: reading in place while the mapping changes"),
        Doing::ChangeWait => at!("wait: a mapping change until reads in place end"),
        Doing::Handler => at!("guard fault: a write to a guarded block"),
        Doing::CardWait => at!("wait: the card (a fence)"),
        Doing::LineWait => at!("wait: the line of flights"),
        Doing::WideWait => at!("wait: the other threads' refresh jobs"),
        Doing::PipelineWait => at!("pipeline: wait for another thread's"),
        Doing::PipelineMake => at!("pipeline: make here"),
        Doing::PagingWait => at!("wait: residency on the card"),
        Doing::DiskRead => at!("a file read for a storage request"),
        Doing::ListsLeft => at!("a submission's lists being translated"),
    })
}

impl Drop for Noted {
    fn drop(&mut self) {
        if let (Some((what, arg, since)), Some(s)) = (self.before, slot()) {
            s.what.store(what, Relaxed);
            s.arg.store(arg, Relaxed);
            s.since.store(since, Relaxed);
        }
    }
}

/// Notes in this thread's slot that it is doing `what` (at `arg`) until
/// what this returns is dropped: plain stores into the thread's own cache
/// line, the time from [`COARSE`].
pub(crate) fn doing(what: Doing, arg: u64) -> Noted {
    let zone = zone(what);
    let Some(s) = slot() else {
        return Noted { before: None, zone };
    };
    #[cfg(feature = "diagnostics")]
    s.counts[0].store(s.counts[0].load(Relaxed) + 1, Relaxed);
    let before = (s.what.load(Relaxed), s.arg.load(Relaxed), s.since.load(Relaxed));
    s.arg.store(arg, Relaxed);
    s.since.store(coarse(), Relaxed);
    s.what.store(what as u32, Relaxed);
    Noted { before: Some(before), zone }
}

/// Diagnostics: notes made ([`doing`]) and locks taken ([`took`]) since
/// the last call, all threads: summed from the slots.
#[cfg(feature = "diagnostics")]
pub(crate) fn notes() -> [u64; 2] {
    static LAST: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
    let taken = (TAKEN.load(Relaxed) as usize).min(SLOTS);
    std::array::from_fn(|i| {
        let all: u64 = SLOT[..taken].iter().map(|s| s.counts[i].load(Relaxed)).sum();
        all.saturating_sub(LAST[i].swap(all, Relaxed))
    })
}

/// The thread that last took a lock of [`crate::watch`] (0 the guards', 1
/// the journal's), and when ([`COARSE`]).
pub(crate) static TAKER: [[AtomicU64; 2]; 2] = [const { [const { AtomicU64::new(0) }; 2] }; 2];

/// This thread took lock `which` of [`TAKER`]. Stored only where it
/// changes: a thread that takes the lock again and again within the same
/// tenth of a second reads the line and leaves it shared.
pub(crate) fn took(which: usize) {
    #[cfg(feature = "diagnostics")]
    if let Some(s) = slot() {
        s.counts[1].store(s.counts[1].load(Relaxed) + 1, Relaxed);
    }
    let (thread, at) = (u64::from(thread_id()), coarse());
    if TAKER[which][0].load(Relaxed) != thread {
        TAKER[which][0].store(thread, Relaxed);
    }
    if TAKER[which][1].load(Relaxed) != at {
        TAKER[which][1].store(at, Relaxed);
    }
}

/// The seconds without a new frame after which the stall is said
/// (`LARP_STALL_S`, 20 by default; 0: never).
fn after_s() -> u64 {
    static S: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *S.get_or_init(|| std::env::var("LARP_STALL_S").ok().and_then(|v| v.parse().ok()).unwrap_or(20))
}

/// How many planned waits are under way ([`planned_wait`]).
static PLANNED: AtomicU32 = AtomicU32::new(0);

/// A wait of ours under way that is meant to take long.
#[must_use = "the wait is planned while this lives"]
pub(crate) struct PlannedWait(&'static AtomicU32);

impl Drop for PlannedWait {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Relaxed);
    }
}

/// Marks a wait that holds the frames for long on purpose (a check of the
/// driver's cache) while what this returns lives: the frame's time stands
/// still meanwhile, so it is no stall and no freeze, and the one dump of the
/// stacks is kept for a real one. Hold it only while the wait itself stands,
/// not over a log line or a lock. It does not feed the title's watchdog, and a
/// wait for the card keeps its own bound. Past [`PLANNED_MOST`] it counts no
/// more.
pub(crate) fn planned_wait() -> PlannedWait {
    planned_in(&PLANNED)
}

fn planned_in(count: &'static AtomicU32) -> PlannedWait {
    count.fetch_add(1, Relaxed);
    PlannedWait(count)
}

/// The longest that planned waits on end keep the stalls quiet: a little more
/// than the longest there is (600 s, `drivercache`'s), which ends the run
/// itself when it is over.
const PLANNED_MOST: std::time::Duration = std::time::Duration::from_secs(610);

/// Since when a planned wait has been seen at every look.
#[derive(Default)]
struct PlannedSince(Option<std::time::Instant>);

impl PlannedSince {
    /// Whether the `marks` of now still hold. One that is never dropped holds
    /// no more until there is none.
    fn holds(&mut self, marks: u32, now: std::time::Instant) -> bool {
        if marks == 0 {
            self.0 = None;
            return false;
        }
        now.duration_since(*self.0.get_or_insert(now)) < PLANNED_MOST
    }
}

/// Starts the thread that watches for stalls, once.
pub(crate) fn start() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    if after_s() == 0 {
        return;
    }
    ONCE.call_once(|| {
        COARSE.store(now_ms(), Relaxed);
        let _ = std::thread::Builder::new().name("larp-stall".into()).spawn(|| {
            let mut frame = crate::frame::current();
            let mut since = std::time::Instant::now();
            #[cfg(feature = "diagnostics")]
            let mut last_tick_report = since;
            // Said at the time, and once more at three times it (what
            // moved between the two tells a slow wait from a stuck one).
            let mut said: u32 = 0;
            // The last stall second the device was queried for a removal.
            let mut checked_s = 0;
            let mut freeze = freeze::Freeze::default();
            let mut planned = PlannedSince::default();
            loop {
                std::thread::sleep(std::time::Duration::from_millis(100));
                COARSE.store(now_ms(), Relaxed);
                crate::host::tick();
                if let Some(text) = NOTICES.get().and_then(|take| take()) {
                    later(move || tracing::warn!("{text}"));
                }
                let now = crate::frame::current();
                #[cfg(feature = "diagnostics")]
                ticks::report(&mut last_tick_report, now);
                if planned.holds(PLANNED.load(Relaxed), std::time::Instant::now()) {
                    // As if the frame began anew when the wait is over.
                    freeze = Default::default();
                    (frame, since, said, checked_s) = (now, std::time::Instant::now(), 0, 0);
                    continue;
                }
                let ms = since.elapsed().as_millis() as u64;
                if now != frame {
                    freeze.ended(frame, ms);
                    (frame, since, said, checked_s) = (now, std::time::Instant::now(), 0, 0);
                    continue;
                }
                freeze.look(ms);
                let s = ms / 1000;
                let report = (said == 0 && s >= after_s()) || (said == 1 && s >= 3 * after_s());
                said += u32::from(report);
                if removal_check_due(said, s, checked_s) {
                    checked_s = s;
                    // A removal that no other thread reports (the relay
                    // blocked in the D3D12 runtime) ends the run here, as
                    // a GPU failure, before the title's watchdog does. Before
                    // the report: that may stand at a log nobody reads.
                    crate::host::fail_if_removed_in_stall(s, frame);
                }
                if report {
                    say(&format!("no frame begun for {s} s (frame {frame})"));
                    freeze.lasts(frame, ms);
                    if said == 1 {
                        // Dump stacks at the first stall report (20 s default) so we
                        // capture deadlocks before the title's 30 s watchdog kills the
                        // process (#122).
                        stacks("no frame begun");
                    }
                }
            }
        });
    });
}

/// Whether the stall thread queries the device for a removal now: once a
/// second from the first stall report on, until a frame begins again. A
/// removal can show only seconds after that report (a fence reading
/// UINT64_MAX 28 s into a stall in #4124), and the title's watchdog ends
/// the run at 30 s, so checking only at the reports would miss it.
fn removal_check_due(said: u32, s: u64, checked_s: u64) -> bool {
    said > 0 && s > checked_s
}

/// What prints every thread's stack (`larp_loader::dump_stacks`,
/// [`stacks_with`]).
static STACKS: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();

/// What has something to log now and then ([`notices_from`]).
static NOTICES: std::sync::OnceLock<fn() -> Option<String>> = std::sync::OnceLock::new();

/// Has the stall thread ask `take` for something to log at each look, ten times a second: for code that runs
/// where it may not log itself.
pub fn notices_from(take: fn() -> Option<String>) {
    let _ = NOTICES.set(take);
}

/// Keeps `dump` for [`stacks`].
pub(crate) fn stacks_with(dump: fn()) {
    let _ = STACKS.set(dump);
}

/// Every thread's stack, once per run: where each thread waits during a
/// stall (at a lock of ours, the title's, or in the system). At the second
/// report of a stall, three times `LARP_STALL_S` without a frame: a
/// title that has stopped for good says nothing else, and no debugger
/// attaches from outside under Proton. `LARP_STACKS` (diagnostics
/// builds) prints them at set times instead. On a thread of its own: it
/// writes to stderr, and a pipe nobody reads must not stop the one that
/// watches.
fn stacks(why: &'static str) {
    static DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let Some(dump) = STACKS.get() else { return };
    if DONE.swap(true, Relaxed) {
        return;
    }
    let _ = std::thread::Builder::new().name("larp-stacks".into()).spawn(move || {
        tracing::warn!("stall: {why}; every thread's stack follows (said once)");
        dump();
    });
}

type Write = Box<dyn FnOnce() + Send>;

/// Runs `write`, which logs what a thread that watches or waits has to say,
/// on a thread of its own. The caller goes on at once: a disk or a reader of
/// the log that stands must not keep it from seeing that the card has gone on
/// or that the device is lost. Kept in order. With [`WRITES`] waiting the
/// writer stands itself, and more are dropped, as is what waits when the
/// process ends: nothing may depend on a line written here. Never starts the
/// writer ([`start_writer`]): without it the lines are dropped.
pub(crate) fn later(write: impl FnOnce() + Send + 'static) {
    if let Some(writer) = WRITER.get() {
        hand(writer, Box::new(write));
    }
}

const WRITES: usize = 64;
static WRITER: std::sync::OnceLock<std::sync::mpsc::SyncSender<Write>> = std::sync::OnceLock::new();

/// Starts the thread [`later`] writes on. Done once, before the host device
/// is made, as a waiting thread must not start or await another.
pub(crate) fn start_writer() {
    if WRITER.get().is_none()
        && let Some(writer) = writer_of(WRITES)
    {
        let _ = WRITER.set(writer);
    }
}

fn writer_of(most: usize) -> Option<std::sync::mpsc::SyncSender<Write>> {
    let (send, writes) = std::sync::mpsc::sync_channel::<Write>(most);
    std::thread::Builder::new()
        .name("larp-stall-log".into())
        .spawn(move || writes.into_iter().for_each(|write| write()))
        .ok()
        .map(|_| send)
}

/// Whether there was room.
fn hand(writer: &std::sync::mpsc::SyncSender<Write>, write: Write) -> bool {
    writer.try_send(write).is_ok()
}

/// The name a thread was given (`SetThreadDescription`), if any.
fn name_of(thread: u32) -> String {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{GetThreadDescription, OpenThread, THREAD_QUERY_LIMITED_INFORMATION};
    // SAFETY: a handle opened and closed here; the description is the
    // system's string, freed with `LocalFree`.
    unsafe {
        let handle = OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, thread);
        if handle.is_null() {
            return String::new();
        }
        let mut text: *mut u16 = std::ptr::null_mut();
        let ok = GetThreadDescription(handle, &mut text) >= 0 && !text.is_null();
        let mut name = String::new();
        if ok {
            let mut n = 0;
            while *text.add(n) != 0 && n < 256 {
                n += 1;
            }
            name = String::from_utf16_lossy(std::slice::from_raw_parts(text, n));
            windows_sys::Win32::Foundation::LocalFree(text.cast());
        }
        CloseHandle(handle);
        name
    }
}

fn report(why: &str, probing_driver_cache: bool) -> (String, Vec<String>) {
    let now = now_ms();
    let taken = (TAKEN.load(Relaxed) as usize).min(SLOTS);
    let mut lines = Vec::new();
    let mut idle = 0;
    for s in &SLOT[..taken] {
        let what = Doing::from(s.what.load(Relaxed));
        match what {
            Doing::Nothing => continue,
            Doing::Idle => {
                idle += 1;
                continue;
            }
            _ => {}
        }
        let thread = s.thread.load(Relaxed);
        let arg = s.arg.load(Relaxed);
        let at = format!("at {arg:#x}");
        lines.push(format!(
            "thread {thread} \"{}\": {what:?} {at} for {} ms",
            name_of(thread),
            now.saturating_sub(s.since.load(Relaxed))
        ));
    }
    // What waiting queues hold: a title thread may wait for a fence whose
    // signal a queue holds behind a wait (`crate::queue::held_report`).
    let queues = crate::queue::held_report();
    let locks = crate::watch::locks_state();
    let taker = |w: usize| {
        let (t, at) = (TAKER[w][0].load(Relaxed), TAKER[w][1].load(Relaxed));
        format!("last taken by thread {t} \"{}\" {} ms ago", name_of(t as u32), now.saturating_sub(at))
    };
    let head = format!(
        "stall: {why}; probing_driver_cache={probing_driver_cache}; {}; {} threads of ours noted a wait ({idle} more idle); guards' lock {} ({}), journal's {} ({}); {}",
        crate::host::submitting_now(),
        lines.len(),
        if locks.0 { "held" } else { "free" },
        taker(0),
        if locks.1 { "held" } else { "free" },
        taker(1),
        locks.2
    );
    lines.extend(queues);
    (head, lines)
}

/// Says what every thread with a slot is waiting for, and the locks'
/// state, under `why`: looked at now, written [`later`].
pub(crate) fn say(why: &str) {
    let (head, lines) = report(why, crate::drivercache::is_probing());
    later(move || write(&head, &lines));
}

fn write(head: &str, lines: &[String]) {
    // Into a file of its own first (`stalls.log` in `LARP_DATA_DIR`):
    // if what stopped the title is the log itself (a writer that no
    // longer reads the output), the lines below never come out.
    if let Some(dir) = std::env::var_os("LARP_DATA_DIR") {
        use std::io::Write;
        if let Ok(mut file) =
            std::fs::OpenOptions::new().create(true).append(true).open(std::path::Path::new(&dir).join("stalls.log"))
        {
            let _ = writeln!(file, "{head}");
            for line in lines {
                let _ = writeln!(file, "  {line}");
            }
        }
    }
    tracing::warn!("{head}");
    for line in lines {
        tracing::warn!("  stall: {line}");
    }
}

#[test]
fn a_wait_is_planned_until_the_last_mark_is_dropped() {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let one = planned_in(&COUNT);
    let two = planned_in(&COUNT);
    drop(one);
    assert_eq!(COUNT.load(Relaxed), 1);
    let _ = std::panic::catch_unwind(move || {
        let _two = two;
        panic!("a planned wait that failed");
    });
    assert_eq!(COUNT.load(Relaxed), 0);
}

#[test]
fn a_planned_wait_that_never_ends_does_not_hide_stalls_for_good() {
    let start = std::time::Instant::now();
    let at = |s| start + std::time::Duration::from_secs(s);
    let mut planned = PlannedSince::default();
    assert!(!planned.holds(0, at(0)));
    assert!(planned.holds(1, at(5)));
    assert!(planned.holds(2, at(614)));
    // One after the other without a gap counts as one.
    assert!(!planned.holds(1, at(615)));
    assert!(!planned.holds(1, at(5000)));
    assert!(!planned.holds(0, at(5001)));
    assert!(planned.holds(1, at(5002)));
}

#[test]
fn a_log_that_stands_never_holds_the_thread_that_watches() {
    use std::sync::mpsc::{channel, sync_channel};
    let writer = writer_of(2).unwrap();
    let (began, begun) = channel();
    let (release, held) = channel::<()>();
    let (done, ended) = channel();
    let (send, taken) = sync_channel(1);
    std::thread::spawn(move || {
        assert!(hand(&writer, Box::new(move || {
            began.send(()).unwrap();
            let _ = held.recv();
        })));
        begun.recv().unwrap();
        // The writer stands. What finds room waits, the rest is dropped.
        let room: Vec<bool> = (0..5)
            .map(|n| {
                let done = done.clone();
                hand(&writer, Box::new(move || done.send(n).unwrap()))
            })
            .collect();
        send.send(room).unwrap();
    });
    let room = taken.recv_timeout(std::time::Duration::from_secs(5)).expect("the caller stood");
    assert_eq!(room, [true, true, false, false, false]);
    release.send(()).unwrap();
    assert_eq!(ended.iter().collect::<Vec<_>>(), [0, 1]);
}

#[test]
fn stall_report_identifies_a_live_driver_cache_probe() {
    let (head, _) = report("no frames", true);
    assert!(head.starts_with("stall: no frames; probing_driver_cache=true;"));
    let (head, _) = report("no frames", false);
    assert!(head.starts_with("stall: no frames; probing_driver_cache=false;"));
}

#[cfg(test)]
mod removal_check_tests {
    use super::removal_check_due;

    #[test]
    fn no_removal_check_before_the_stall_is_said() {
        assert!(!removal_check_due(0, 19, 0));
        assert!(!removal_check_due(0, 25, 0));
    }

    #[test]
    fn removal_is_checked_every_second_between_the_reports() {
        // The stall thread's 100 ms ticks from the first report (20 s) to
        // the title's watchdog (30 s): the removal in #4124 showed at 28 s.
        let (mut said, mut checked_s, mut checked) = (0, 0, Vec::new());
        for tick in 0..=300u64 {
            let s = tick / 10;
            if said == 0 && s >= 20 {
                said = 1;
            }
            if removal_check_due(said, s, checked_s) {
                checked_s = s;
                checked.push(s);
            }
        }
        assert_eq!(checked, (20..=30).collect::<Vec<_>>());
    }
}

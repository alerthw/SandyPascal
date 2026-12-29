//! Opt-in `LARP_SUBMIT_AHEAD=1`: offloads the title's queue submissions and
//! subsequent queue `Signal`/`Wait` calls onto a dedicated layer thread
//! (`larp-submit-ahead`), preserving strict call order while letting the
//! title's `ExecuteCommandLists` return as soon as host-side command lists are
//! detached.
//!
//! Ported from LarpCity PR #5706 (`LARP_SUBMIT_AHEAD`, GPL-3.0-or-later) and
//! adapted to VODKA's queue (`VecDeque<Held>`, `WAITING_LEN` mirror,
//! `Releaser::Queue` pass accounting).
//!
//! What runs where:
//! - On the title's thread, at `ExecuteCommandLists`: what touches the title's
//!   lists (`crate::list::detach`, `detach_parts` from the first list cut at a
//!   memory-value wait, and frame-generation's note of an upscaler dispatch).
//!   The title may reset its lists immediately once the call returns: the
//!   detached host sides (`crate::list::Detached`: its `HostList`, upload
//!   memory and draw state) are owned by the queued call, exactly as with a
//!   submission a waiting queue holds (`Held::Run`, "the title may reset the
//!   list meanwhile").
//! - On `larp-submit-ahead`, in the order of the title's calls across all
//!   queues: submission preparation and host `ExecuteCommandLists`
//!   (`crate::queue::Ahead::run`), plus any queue `Signal` or `Wait` made while
//!   queued calls are still pending.
//!
//! Drain points ([`drain`]) where the title thread waits until every call
//! queued so far has executed: `PresentX`, final queue `Release`, blocking
//! `SetEventOnCompletion` with no event handle, and a null-queue
//! `ExecuteCommandLists`. (Upstream also drains on queue `Suspend`; this tree
//! has no queue suspend method, so there is no such drain point here.)
//! Fences still signal when their flights land after the worker submits them,
//! so title fence waits remain ordered.
//!
//! Lease lifetimes are thread-independent: [`keep_small`](crate::host)'s
//! `(lease, list)` holds and `Deferred::copies_held` travel with the
//! detached lists and are kept until the flight the worker's `execute_late`
//! starts lands, whichever thread started it. `cardzones::frame()` runs on
//! the title's present after the present drain, so no detached list can race
//! it.
//!
//! Disabled automatically when `LARP_GPU_TIMING` is enabled (no late flights).
//! Logs a periodic summary line alongside the frame line ([`line`]).

use std::cell::Cell;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering::Acquire, Ordering::Relaxed, Ordering::SeqCst};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Maximum queued calls before the title thread waits for room (counted).
const MOST_QUEUED: usize = 128;
/// Active burst window: if work arrived within this span, the worker lingers
/// briefly before parking on `GIVEN` to avoid kernel Condvar wake-up latency.
const LINGER_ACTIVE_WINDOW: Duration = Duration::from_millis(1);
/// Maximum adaptive spin-linger duration while waiting for the next queued call.
const LINGER_MAX: Duration = Duration::from_micros(150);
/// Spin iterations between atomic checks during linger.
const LINGER_SPIN_ITERS: u32 = 32;

/// Whether an opt-in switch value enables the feature (`1`, `on`, `true`).
fn opted_value(v: &str) -> bool {
    let v = v.trim();
    v == "1" || v.eq_ignore_ascii_case("on") || v.eq_ignore_ascii_case("true")
}

/// Whether `LARP_SUBMIT_AHEAD=1` is active (opt-in, default off).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        if !std::env::var("LARP_SUBMIT_AHEAD").is_ok_and(|v| opted_value(&v)) {
            return false;
        }
        if !crate::host::late() {
            tracing::warn!("submit ahead (LARP_SUBMIT_AHEAD): requires late submission, and LARP_GPU_TIMING is set; off");
            return false;
        }
        tracing::info!(
            "submit ahead (LARP_SUBMIT_AHEAD=1): title queue calls run in order on larp-submit-ahead; \
             ExecuteCommandLists returns once host lists are detached"
        );
        true
    })
}

/// Whether `LARP_ASYNC_PRESENT=1` is active (opt-in, default off): pipelines
/// `PresentX` onto `larp-submit-ahead` in strict FIFO order with a hard 1-frame
/// in-flight bound so the title thread does not stall on `Drain::Present`.
pub(crate) fn async_present_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        if cfg!(feature = "diagnostics") || !on() || !crate::host::late() {
            return false;
        }
        let enabled = std::env::var("LARP_ASYNC_PRESENT").is_ok_and(|v| opted_value(&v));
        if enabled {
            tracing::info!(
                "submit ahead (LARP_ASYNC_PRESENT=1): PresentX pipelined onto larp-submit-ahead (max depth 1 frame)"
            );
        }
        enabled
    })
}

/// Whether `LARP_DEDICATED_PRESENT` is active (default ON when `LARP_ASYNC_PRESENT=1`,
/// opt-out `=0`): offloads blocking `SwapChain::Present` (and MVFG `Generated(0)` display)
/// off `larp-submit-ahead` onto the dedicated present/pacer thread (strict max depth 1).
pub(crate) fn dedicated_present_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        if !async_present_on() {
            return false;
        }
        let disabled = std::env::var("LARP_DEDICATED_PRESENT")
            .ok()
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"));
        if !disabled {
            tracing::info!(
                "submit ahead (LARP_DEDICATED_PRESENT=1): SwapChain::Present / MVFG Generated(0) decoupled from larp-submit-ahead"
            );
        }
        !disabled
    })
}

/// A call queued for `larp-submit-ahead`.
enum Work {
    /// A detached title submission.
    Lists(crate::queue::Ahead),
    /// A queue `Signal` that may ride immediately behind a coalesced `Lists` batch.
    Signal { queue: usize, fence: crate::fence::FenceRef, value: u64 },
    /// A pipelined `PresentX` barrier (never coalesced across frames).
    Present(Box<dyn FnOnce() + Send>),
    /// A queue `Wait` (or test closure).
    Call(Box<dyn FnOnce() + Send>),
}

/// Pending calls in FIFO order, plus monotonic pushed/done counters.
struct Line {
    queue: VecDeque<(Work, Instant)>,
    pushed: u64,
    done: u64,
    sleeping: bool,
    waiters: u32,
}

static LINE: Mutex<Line> = Mutex::new(Line {
    queue: VecDeque::new(),
    pushed: 0,
    done: 0,
    sleeping: false,
    waiters: 0,
});
/// Signalled when work is pushed to [`LINE`].
static GIVEN: Condvar = Condvar::new();
/// Signalled when the worker completes work (wakes drains and full-queue waiters).
static RAN: Condvar = Condvar::new();
/// Lock-free mirror of [`Line::pushed`] and [`Line::done`] for [`busy`] (updated under [`LINE`]).
static PUSHED: AtomicU64 = AtomicU64::new(0);
static DONE: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// True on the `larp-submit-ahead` worker thread.
    static WORKER: Cell<bool> = const { Cell::new(false) };
}

fn lock() -> std::sync::MutexGuard<'static, Line> {
    LINE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether any queued calls have not yet finished running. False when off.
pub(crate) fn busy() -> bool {
    on() && PUSHED.load(SeqCst) != DONE.load(SeqCst)
}

/// Whether at least one additional call is already waiting behind the call
/// currently executing on `larp-submit-ahead`.
pub(crate) fn has_more_queued() -> bool {
    on() && PUSHED.load(Relaxed) > DONE.load(Relaxed).saturating_add(1)
}

/// Reason the title thread drained the worker ([`drain`]).
#[derive(Clone, Copy)]
pub(crate) enum Drain {
    Present = 0,
    Fence = 1,
    Release = 2,
    Other = 3,
}

// Per-interval telemetry counters.
const CALLS: usize = 0;
const LISTS: usize = 1;
const OTHER: usize = 2;
const TAKE_US: usize = 3;
const RUN_US: usize = 4;
const DELAY_US: usize = 5;
const DELAY_MOST_US: usize = 6;
const QUEUED_MOST: usize = 7;
const FULL: usize = 8;
const FULL_US: usize = 9;
const RUNS: usize = 10;
/// Drains that waited, and their microseconds, by [`Drain`] (2 slots each).
const DRAINS: usize = 11;
/// Runs begun more than [`LATE_US`] after enqueue.
const LATE: usize = DRAINS + 8;
/// Micro-breakdown of `RUN_US` on `larp-submit-ahead`: waiting for `larp-list`
/// translation (`batch.detach`), preparing/submitting to D3D12 (`execute_ahead`),
/// and draining held queues (`release_held`).
const WAIT_THIN_US: usize = LATE + 1;
const SUBMIT_US: usize = LATE + 2;
const RELEASE_US: usize = LATE + 3;
/// Additional `Work::Lists` submissions coalesced into an earlier `Ahead`.
const COALESCED: usize = RELEASE_US + 1;
/// Trailing `Work::Signal` calls executed as riders behind a `Lists` batch.
const RODE_SIGNALS: usize = COALESCED + 1;
/// Time spent executing pipelined `Work::Present` calls on `larp-submit-ahead`.
const PRESENT_RUN_US: usize = RODE_SIGNALS + 1;
const N: usize = PRESENT_RUN_US + 1;

/// Threshold (8 ms, half a 60 FPS frame) past which a queued run is counted late ([`LATE`]).
const LATE_US: u64 = 8_000;

static STATS: [AtomicU64; N] = [const { AtomicU64::new(0) }; N];

fn add(i: usize, n: u64) {
    STATS[i].fetch_add(n, Relaxed);
}

/// Spawns `larp-submit-ahead` once; returns false if spawning failed (calls run inline).
fn started() -> bool {
    static STARTED: OnceLock<bool> = OnceLock::new();
    *STARTED.get_or_init(|| match std::thread::Builder::new().name("larp-submit-ahead".into()).spawn(worker) {
        Ok(_) => true,
        Err(e) => {
            tracing::warn!(error = %e, "submit ahead (LARP_SUBMIT_AHEAD): failed to spawn worker thread; running inline");
            false
        }
    })
}

/// Enqueues `work` in FIFO order behind previously queued calls and returns its
/// monotonic completion ticket (`0` if run inline without a worker).
fn push(work: Work) -> u64 {
    if !started() {
        run(work);
        return 0;
    }
    let mut line = lock();
    if line.queue.len() >= MOST_QUEUED {
        let began = Instant::now();
        line.waiters += 1;
        while line.queue.len() >= MOST_QUEUED {
            line = RAN.wait(line).unwrap_or_else(|e| e.into_inner());
        }
        line.waiters -= 1;
        add(FULL, 1);
        add(FULL_US, began.elapsed().as_micros() as u64);
    }
    line.queue.push_back((work, Instant::now()));
    line.pushed += 1;
    let ticket = line.pushed;
    PUSHED.store(ticket, SeqCst);
    STATS[QUEUED_MOST].fetch_max(line.queue.len() as u64, Relaxed);
    let wake = line.sleeping;
    drop(line);
    if wake {
        GIVEN.notify_one();
    }
    ticket
}

/// Enqueues a detached title submission (taken starting at `began`).
pub(crate) fn push_lists(ahead: crate::queue::Ahead, began: Instant) {
    add(CALLS, 1);
    add(LISTS, ahead.lists() as u64);
    let _ = push(Work::Lists(ahead));
    add(TAKE_US, began.elapsed().as_micros() as u64);
}

/// Enqueues a queue `Signal` behind pending calls ([`busy`]).
pub(crate) fn push_signal(queue: usize, fence: crate::fence::FenceRef, value: u64) {
    add(OTHER, 1);
    let _ = push(Work::Signal { queue, fence, value });
}

/// Enqueues a pipelined `PresentX` in strict FIFO order and returns its ticket.
pub(crate) fn push_present(call: impl FnOnce() + Send + 'static) -> u64 {
    push(Work::Present(Box::new(call)))
}

/// Enqueues a queue `Wait` behind pending calls ([`busy`]).
pub(crate) fn push_call(call: impl FnOnce() + Send + 'static) {
    add(OTHER, 1);
    let _ = push(Work::Call(Box::new(call)));
}

/// Waits until `target` (a ticket returned by [`push_present`]) has finished.
/// Fast-paths without locking when the worker has already passed `target`.
pub(crate) fn wait_ticket(target: u64, why: Drain) {
    if target == 0 || !on() || WORKER.get() {
        return;
    }
    wait_ticket_inner(target, why);
}

fn wait_ticket_inner(target: u64, why: Drain) {
    if target == 0 || DONE.load(Acquire) >= target {
        return;
    }
    let began = Instant::now();
    let mut line = lock();
    if line.done >= target {
        return;
    }
    line.waiters += 1;
    while line.done < target {
        line = RAN.wait(line).unwrap_or_else(|e| e.into_inner());
    }
    line.waiters -= 1;
    drop(line);
    add(DRAINS + 2 * why as usize, 1);
    add(DRAINS + 2 * why as usize + 1, began.elapsed().as_micros() as u64);
}

/// Waits until every call enqueued before this point has run.
/// No-op on the worker thread itself or when the switch is off.
pub(crate) fn drain(why: Drain) {
    if !busy() || WORKER.get() {
        return;
    }
    wait_all(why);
}

fn wait_all(why: Drain) {
    let began = Instant::now();
    let mut line = lock();
    let target = line.pushed;
    if line.done >= target {
        return;
    }
    line.waiters += 1;
    while line.done < target {
        line = RAN.wait(line).unwrap_or_else(|e| e.into_inner());
    }
    line.waiters -= 1;
    drop(line);
    add(DRAINS + 2 * why as usize, 1);
    add(DRAINS + 2 * why as usize + 1, began.elapsed().as_micros() as u64);
}

fn run(work: Work) {
    match work {
        Work::Lists(ahead) => ahead.run(),
        Work::Signal { queue, fence, value } => crate::queue::run_queued_signal(queue, fence, value),
        Work::Present(call) => {
            let t = Instant::now();
            call();
            add(PRESENT_RUN_US, t.elapsed().as_micros() as u64);
        }
        Work::Call(call) => call(),
    }
}

struct Batch {
    first_at: Instant,
    items: u64,
    coalesced_lists: u64,
    rode_signals: u64,
    kind: BatchKind,
}

enum BatchKind {
    Lists {
        ahead: crate::queue::Ahead,
        signals: Vec<(usize, crate::fence::FenceRef, u64)>,
    },
    Signal {
        queue: usize,
        fence: crate::fence::FenceRef,
        value: u64,
    },
    Present(Box<dyn FnOnce() + Send>),
    Call(Box<dyn FnOnce() + Send>),
}

/// Hybrid 28 (`LARP_SUBMIT_COALESCE_SIGNALS`, default ON): allows `pop_batch` to
/// coalesce adjacent same-queue `Work::Lists` submissions across non-blocking
/// same-queue `Work::Signal` riders when no queue is waiting on a fence, executing
/// all signals in strict FIFO order right after the combined `execute_late`.
fn submit_coalesce_signals_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !cfg!(feature = "diagnostics")
            && !std::env::var("LARP_SUBMIT_COALESCE_SIGNALS")
                .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
    })
}

/// Pops the next batch in strict FIFO order, coalescing consecutive compatible
/// `Lists` on the same queue (including across same-queue `Signal` riders when safe)
/// and folding immediately trailing `Signal`s as riders.
fn pop_batch(queue: &mut VecDeque<(Work, Instant)>) -> Option<Batch> {
    let (first, first_at) = queue.pop_front()?;
    match first {
        Work::Lists(mut ahead) => {
            let mut items = 1u64;
            let mut coalesced_lists = 0u64;
            let mut signals = Vec::new();
            let coalesce_across_signals =
                submit_coalesce_signals_on() && !crate::queue::has_waiting_queues();
            loop {
                while let Some((Work::Lists(next), _)) = queue.front() {
                    if !ahead.can_coalesce(next) {
                        break;
                    }
                    let Some((Work::Lists(next), _)) = queue.pop_front() else {
                        unreachable!()
                    };
                    ahead.coalesce(next);
                    items += 1;
                    coalesced_lists += 1;
                }
                if !coalesce_across_signals {
                    break;
                }
                // Look ahead past same-queue `Signal` riders to see if another compatible
                // same-queue `Lists` submission is already waiting right behind them.
                let q_addr = ahead.queue_addr();
                let mut sig_count = 0usize;
                while let Some((Work::Signal { queue: sq, .. }, _)) = queue.get(sig_count) {
                    if *sq != q_addr {
                        break;
                    }
                    sig_count += 1;
                }
                if sig_count > 0
                    && let Some((Work::Lists(next), _)) = queue.get(sig_count)
                    && ahead.can_coalesce(next)
                {
                    for _ in 0..sig_count {
                        let Some((Work::Signal { queue: q, fence, value }, _)) = queue.pop_front() else {
                            unreachable!()
                        };
                        signals.push((q, fence, value));
                        items += 1;
                    }
                    let Some((Work::Lists(next), _)) = queue.pop_front() else {
                        unreachable!()
                    };
                    ahead.coalesce(next);
                    items += 1;
                    coalesced_lists += 1;
                    continue;
                }
                break;
            }
            while matches!(queue.front(), Some((Work::Signal { .. }, _))) {
                let Some((Work::Signal { queue: q, fence, value }, _)) = queue.pop_front() else {
                    unreachable!()
                };
                signals.push((q, fence, value));
                items += 1;
            }
            let rode_signals = signals.len() as u64;
            Some(Batch {
                first_at,
                items,
                coalesced_lists,
                rode_signals,
                kind: BatchKind::Lists { ahead, signals },
            })
        }
        Work::Signal { queue, fence, value } => Some(Batch {
            first_at,
            items: 1,
            coalesced_lists: 0,
            rode_signals: 0,
            kind: BatchKind::Signal { queue, fence, value },
        }),
        Work::Present(call) => Some(Batch {
            first_at,
            items: 1,
            coalesced_lists: 0,
            rode_signals: 0,
            kind: BatchKind::Present(call),
        }),
        Work::Call(call) => Some(Batch {
            first_at,
            items: 1,
            coalesced_lists: 0,
            rode_signals: 0,
            kind: BatchKind::Call(call),
        }),
    }
}

fn run_batch(kind: BatchKind) {
    match kind {
        BatchKind::Lists { ahead, signals } => {
            ahead.run();
            for (queue, fence, value) in signals {
                crate::queue::run_queued_signal(queue, fence, value);
            }
        }
        BatchKind::Signal { queue, fence, value } => {
            crate::queue::run_queued_signal(queue, fence, value);
        }
        BatchKind::Present(call) => {
            let t = Instant::now();
            call();
            add(PRESENT_RUN_US, t.elapsed().as_micros() as u64);
        }
        BatchKind::Call(call) => call(),
    }
}

fn linger_for_work(last_done: u64, last_active: Option<Instant>) {
    if PUSHED.load(Acquire) != last_done {
        return;
    }
    let Some(at) = last_active else {
        return;
    };
    if at.elapsed() >= LINGER_ACTIVE_WINDOW {
        return;
    }
    let until = Instant::now() + LINGER_MAX;
    let mut rounds = 0u32;
    while PUSHED.load(Acquire) == last_done {
        if Instant::now() >= until {
            break;
        }
        for _ in 0..LINGER_SPIN_ITERS {
            std::hint::spin_loop();
        }
        rounds += 1;
        if rounds.is_multiple_of(8) {
            std::thread::yield_now();
        }
    }
}

/// Worker loop for `larp-submit-ahead`: executes queued calls in strict FIFO order.
fn worker() {
    WORKER.set(true);
    crate::host::frame_thread();
    crate::host::disable_thread_power_throttling();
    // Stay strictly above capped title threads (NORMAL=0) without ever
    // preempting XMA/APU/pacer (HIGHEST=2) or DSP (TIME_CRITICAL=15).
    // SAFETY: GetCurrentThread returns a valid pseudo-handle for this thread.
    unsafe {
        use windows::Win32::System::Threading::*;
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);
    }
    let mut last_done = 0u64;
    let mut last_active: Option<Instant> = None;
    loop {
        linger_for_work(last_done, last_active);
        let batch = {
            let mut line = lock();
            while line.queue.is_empty() {
                line.sleeping = true;
                line = GIVEN.wait(line).unwrap_or_else(|e| e.into_inner());
                line.sleeping = false;
            }
            let Some(batch) = pop_batch(&mut line.queue) else { continue };
            batch
        };
        let delay = batch.first_at.elapsed().as_micros() as u64;
        add(RUNS, 1);
        add(DELAY_US, delay);
        if batch.coalesced_lists > 0 {
            add(COALESCED, batch.coalesced_lists);
        }
        if batch.rode_signals > 0 {
            add(RODE_SIGNALS, batch.rode_signals);
        }
        STATS[DELAY_MOST_US].fetch_max(delay, Relaxed);
        if delay > LATE_US {
            add(LATE, 1);
        }
        let items = batch.items;
        let began = Instant::now();
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_batch(batch.kind))).is_err() {
            // Mirror the title-thread FFI boundary where unwinding is impossible.
            tracing::error!("submit ahead (LARP_SUBMIT_AHEAD): a queued title call panicked on larp-submit-ahead; aborting");
            std::process::abort();
        }
        add(RUN_US, began.elapsed().as_micros() as u64);
        let wake_waiters = {
            let mut line = lock();
            line.done += items;
            last_done = line.done;
            DONE.store(line.done, SeqCst);
            line.waiters > 0
        };
        last_active = Some(Instant::now());
        if wake_waiters {
            RAN.notify_all();
        }
    }
}

pub(crate) fn add_breakdown(wait_thin_us: u64, submit_us: u64, release_us: u64) {
    add(WAIT_THIN_US, wait_thin_us);
    add(SUBMIT_US, submit_us);
    add(RELEASE_US, release_us);
}

/// Logs per-frame `LARP_SUBMIT_AHEAD` telemetry alongside the periodic frame line.
pub(crate) fn line(frames: f64) {
    if frames > 0.0 {
        crate::draw::report_dead_compute(frames);
        crate::submitzones::line(frames);
    }
    if !on() || frames <= 0.0 {
        return;
    }
    let s: [u64; N] = std::array::from_fn(|i| STATS[i].swap(0, Relaxed));
    let per = |v: u64| v as f64 / frames;
    let ms = |us: u64| us as f64 / 1e3 / frames;
    let runs = s[RUNS].max(1);
    let drain = |d: Drain| (per(s[DRAINS + 2 * d as usize]), ms(s[DRAINS + 2 * d as usize + 1]));
    let (present, fence, release, other) =
        (drain(Drain::Present), drain(Drain::Fence), drain(Drain::Release), drain(Drain::Other));
    tracing::info!(
        "submit ahead (LARP_SUBMIT_AHEAD), a frame over {frames:.0} frames: {:.1} title submissions ({:.1} lists, \
         {:.1} coalesced) and {:.1} signals and waits behind them ({:.1} riding); on the title's threads {:.3} ms \
         taking the lists, {:.3} ms waiting at present ({:.1}), {:.3} at a fence ({:.1}), {:.3} at queue release \
         ({:.1}), {:.3} elsewhere ({:.1}), {:.3} for room in a full line ({:.1}); on larp-submit-ahead {:.3} ms \
         running them (wait_thin {:.3} ms, submit {:.3} ms, release {:.3} ms, present {:.3} ms), begun {:.3} ms after \
         enqueue on average and {:.3} at most, {} runs over 8 ms late; at most {} calls waiting",
        per(s[CALLS]),
        per(s[LISTS]),
        per(s[COALESCED]),
        per(s[OTHER]),
        per(s[RODE_SIGNALS]),
        ms(s[TAKE_US]),
        present.1,
        present.0,
        fence.1,
        fence.0,
        release.1,
        release.0,
        other.1,
        other.0,
        ms(s[FULL_US]),
        per(s[FULL]),
        ms(s[RUN_US]),
        ms(s[WAIT_THIN_US]),
        ms(s[SUBMIT_US]),
        ms(s[RELEASE_US]),
        ms(s[PRESENT_RUN_US]),
        s[DELAY_US] as f64 / 1e3 / runs as f64,
        s[DELAY_MOST_US] as f64 / 1e3,
        s[LATE],
        s[QUEUED_MOST],
    );
}

#[cfg(test)]
mod tests {
    use super::{Drain, Work, opted_value, push, wait_all};
    use std::sync::{Arc, Mutex};

    #[test]
    fn opt_in_parsing_accepts_expected_values() {
        assert!(opted_value("1"));
        assert!(opted_value(" 1 "));
        assert!(opted_value("on"));
        assert!(opted_value("ON"));
        assert!(opted_value("true"));
        assert!(!opted_value("0"));
        assert!(!opted_value("off"));
        assert!(!opted_value("false"));
        assert!(!opted_value(""));
        assert!(!opted_value("2"));
    }

    /// Calls run in strict FIFO order even past a full line, and `wait_all` waits for completion.
    #[test]
    fn calls_run_in_order_and_a_drain_waits_for_them() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        for i in 0..200u32 {
            let seen = Arc::clone(&seen);
            push(Work::Call(Box::new(move || {
                if i % 50 == 0 {
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
                seen.lock().unwrap().push(i);
            })));
        }
        wait_all(Drain::Other);
        assert_eq!(*seen.lock().unwrap(), (0..200).collect::<Vec<_>>());
    }

    #[test]
    fn async_present_tickets_preserve_fifo_order_and_bound_depth() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut prev_ticket = 0u64;
        for frame in 1..=12u32 {
            let l1 = Arc::clone(&log);
            let _ = push(Work::Call(Box::new(move || {
                l1.lock().unwrap().push(frame * 10 + 1);
            })));
            // Bound depth to 1 frame: wait for previous frame's present ticket via real wait_ticket_inner.
            super::wait_ticket_inner(prev_ticket, Drain::Present);
            let l2 = Arc::clone(&log);
            prev_ticket = super::push_present(move || {
                if frame % 4 == 0 {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                l2.lock().unwrap().push(frame * 10 + 2);
            });
        }
        wait_all(Drain::Present);
        let expected: Vec<u32> = (1..=12).flat_map(|f| [f * 10 + 1, f * 10 + 2]).collect();
        assert_eq!(*log.lock().unwrap(), expected);
    }
}

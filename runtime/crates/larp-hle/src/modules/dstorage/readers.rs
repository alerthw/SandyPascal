//! What the workers take from the processors, and which way the decoded
//! blocks go: a line for every five seconds in which they had requests, and
//! one where `LARP_SMOOTH_READERS` or `LARP_SMOOTH_LOADING` changed, so that
//! a line tells of one way only. The processors are full while the world
//! streams in, so what these threads use is missing elsewhere. How long the
//! title waited for them ([`super::waits`]) is told at the same times.

use super::{loader, waits};
use crate::modules::placement::cycles;
use std::cell::Cell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// How a plain zlib block of up to 4 MB was served
/// ([`super::inflate_cache`]).
#[derive(Clone, Copy)]
pub(super) enum Way {
    /// Decoded right into a texture's buffer.
    InPlace,
    /// Decoded in the worker's own buffer and copied, not kept.
    Passed,
    /// Decoded into a block that the set keeps, and copied.
    Kept,
    /// Copied from the set.
    Found,
}

/// How long a line's time lasts.
const EVERY: Duration = Duration::from_secs(5);

/// Since the last line: the blocks and their bytes by [`Way`], the bytes read
/// from files, the requests, the cycles the workers ran, and the reads of
/// helpers that were lent a priority ([`super::loan`]).
static BLOCKS: [[AtomicU64; 2]; 4] = [const { [const { AtomicU64::new(0) }; 2] }; 4];
static READ: AtomicU64 = AtomicU64::new(0);
static REQUESTS: AtomicU64 = AtomicU64::new(0);
static RAN: AtomicU64 = AtomicU64::new(0);
static LENT: AtomicU64 = AtomicU64::new(0);

/// The time the next line is about: when it began, by the clock and by the
/// processors' counter, and with which of the two ways each.
#[derive(Clone, Copy)]
struct Span {
    since: Instant,
    clock: u64,
    ways: [bool; 2],
}

static SPAN: Mutex<Option<Span>> = Mutex::new(None);

impl Span {
    fn over(&self, now: Instant, ways: [bool; 2]) -> bool {
        self.ways != ways || now.saturating_duration_since(self.since) >= EVERY
    }

    /// Cycles of threads as milliseconds of a processor: `clock` counts them
    /// at the same pace.
    fn ms(&self, ran: u64, now: Instant, clock: u64) -> f64 {
        let passed = clock.saturating_sub(self.clock).max(1) as f64;
        ran as f64 / passed * now.saturating_duration_since(self.since).as_secs_f64() * 1e3
    }
}

/// Milliseconds of a processor for each MB of zlib blocks the title asked
/// for, whichever way they went. Not for each MB decoded: one way decodes a
/// block again that the other finds in the set, and that work would then make
/// its own figure smaller.
fn per_served_mb(ms: f64, ways: &[[u64; 2]; 4]) -> f64 {
    let bytes: u64 = ways.iter().map(|way| way[1]).sum();
    if bytes == 0 { 0.0 } else { ms / (bytes as f64 / 1e6) }
}

/// A block of `bytes` went `way`.
pub(super) fn went(way: Way, bytes: usize) {
    let [blocks, all] = &BLOCKS[way as usize];
    blocks.fetch_add(1, Relaxed);
    all.fetch_add(bytes as u64, Relaxed);
}

/// `bytes` are read from a file.
pub(super) fn read(bytes: usize) {
    READ.fetch_add(bytes as u64, Relaxed);
}

/// A helper's read was lent a priority.
pub(super) fn lent() {
    LENT.fetch_add(1, Relaxed);
}

/// This worker is at its next request, `ways` being those of now: whether a
/// new block passes the set, and whether helpers are lent a priority. What it
/// ran since the one before is counted, its search for work included.
pub(super) fn next(ways: [bool; 2]) {
    thread_local! {
        static BEFORE: Cell<Option<u64>> = const { Cell::new(None) };
    }
    let Some([ran, clock]) = cycles() else { return };
    if let Some(before) = BEFORE.replace(Some(ran)) {
        RAN.fetch_add(ran.saturating_sub(before), Relaxed);
    }
    REQUESTS.fetch_add(1, Relaxed);
    let now = Instant::now();
    // (Another worker at it does what there is to do.)
    let Ok(mut span) = SPAN.try_lock() else { return };
    if span.is_some_and(|span| !span.over(now, ways)) {
        return;
    }
    let ended = span.replace(Span { since: now, clock, ways });
    let [requests, ran, read, lent] = [&REQUESTS, &RAN, &READ, &LENT].map(|count| count.swap(0, Relaxed));
    let blocks = BLOCKS.each_ref().map(|way| way.each_ref().map(|count| count.swap(0, Relaxed)));
    let waits = waits::COUNTS.take();
    drop(span);
    let Some(ended) = ended else { return };
    let mb = |bytes: u64| bytes as f64 / 1e6;
    let [in_place, passed, kept, found] = blocks;
    let [readers, loading] = ended.ways;
    let ms = ended.ms(ran, now, clock);
    let seconds = now.saturating_duration_since(ended.since).as_secs_f64();
    let [queue, open, helpers_only] = waits.spent.map(|ns| ns as f64 / 1e6);
    let [worker, helper] = waits.ran;
    tracing::info!(
        readers,
        loading,
        seconds = format_args!("{seconds:.1}"),
        requests,
        read_mb = format_args!("{:.1}", mb(read)),
        in_place = in_place[0],
        in_place_mb = format_args!("{:.1}", mb(in_place[1])),
        passed = passed[0],
        passed_mb = format_args!("{:.1}", mb(passed[1])),
        kept = kept[0],
        kept_mb = format_args!("{:.1}", mb(kept[1])),
        found = found[0],
        found_mb = format_args!("{:.1}", mb(found[1])),
        cpu_ms = format_args!("{ms:.0}"),
        cpu_ms_per_served_mb = format_args!("{:.2}", per_served_mb(ms, &blocks)),
        // (Of these seconds: with any read not complete, with one that no
        // worker had, and with none but helpers still at one. Then the
        // longest queue, and how long a worker and a helper took for a read.)
        open_ms = format_args!("{open:.0}"),
        queue_ms = format_args!("{queue:.0}"),
        helpers_only_ms = format_args!("{helpers_only:.0}"),
        queue_most = waits.most[0],
        queue_most_mb = format_args!("{:.1}", mb(waits.most[1])),
        ran_p50_ms = format_args!("{:.2}", worker.p50),
        ran_p95_ms = format_args!("{:.2}", worker.p95),
        ran_max_ms = format_args!("{:.2}", worker.max),
        helped = helper.count,
        helped_p50_ms = format_args!("{:.2}", helper.p50),
        helped_p95_ms = format_args!("{:.2}", helper.p95),
        helped_max_ms = format_args!("{:.2}", helper.max),
        lent,
        "dstorage: what the workers did"
    );
    waits.tell(loading, seconds);
    loader::tell(seconds);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_ends_after_five_seconds_or_where_the_way_changes() {
        let since = Instant::now();
        let span = Span { since, clock: 1000, ways: [true, true] };
        let at = |ms: u64| since + Duration::from_millis(ms);
        assert!(!span.over(at(0), [true, true]));
        assert!(!span.over(at(4999), [true, true]));
        assert!(span.over(at(5000), [true, true]));
        assert!(span.over(at(1), [false, true]));
        assert!(span.over(at(1), [true, false]));
        // Two workers that ran for a quarter of two seconds each.
        assert_eq!(span.ms(4000, at(2000), 9000), 1000.0);
        // A counter that stood still divides nothing by zero.
        assert!(span.ms(1, at(2000), 1000).is_finite());
    }

    /// The same ten requests of 1 MB: one block found in the set, or decoded
    /// again. The second costs more, and has to read so.
    #[test]
    fn a_block_decoded_again_does_not_flatter_the_way_that_does_it() {
        let found = per_served_mb(9.0 * 2.0, &[[0; 2], [0; 2], [9, 9_000_000], [1, 1_000_000]]);
        let again = per_served_mb(10.0 * 2.0, &[[4, 4_000_000], [5, 5_000_000], [1, 1_000_000], [0; 2]]);
        assert_eq!((found, again), (1.8, 2.0));
        assert_eq!(per_served_mb(3.0, &[[0; 2]; 4]), 0.0);
    }

    #[test]
    fn a_thread_s_own_cycles_only_grow() {
        let [ran, clock] = cycles().unwrap();
        std::hint::black_box((0..100_000u64).sum::<u64>());
        let [later, later_clock] = cycles().unwrap();
        assert!(later > ran && later_clock > clock);
    }
}

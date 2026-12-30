//! Opt-in streaming measurements. No diagnostics feature or reporting thread.
//! A sharpening step may fan out into many concurrent reads. Attribute its
//! latency to the last landing, so overlapping work is never added twice.

use super::{Instance, File, Request};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

static SCORE: OnceLock<Mutex<Score>> = OnceLock::new();
static HELD: AtomicU64 = AtomicU64::new(0);
static DROPPED: AtomicU64 = AtomicU64::new(0);
static BARRIER_OVERRIDES: AtomicU64 = AtomicU64::new(0);
static SYNC_OVERRIDES: AtomicU64 = AtomicU64::new(0);
static OLDEST: AtomicU64 = AtomicU64::new(0);
static CLOCK: OnceLock<Instant> = OnceLock::new();

pub fn enable() {
    observe_queue();
    SCORE.get_or_init(|| Mutex::new(Score::new(Instant::now())));
}

pub fn observe_queue() {
    CLOCK.get_or_init(Instant::now);
}

pub(super) fn publish(oldest: Option<Instant>) {
    if let Some(start) = CLOCK.get() {
        OLDEST.store(oldest.map_or(0, |at| 1 + at.duration_since(*start).as_micros() as u64), Relaxed);
    }
}

pub fn oldest_us() -> u64 {
    match (OLDEST.load(Relaxed), CLOCK.get()) {
        (0, _) | (_, None) => 0,
        (stamp, Some(start)) => (start.elapsed().as_micros() as u64).saturating_sub(stamp - 1),
    }
}

#[inline]
pub fn enabled() -> bool {
    SCORE.get().is_some()
}

pub fn held(levels: u8) {
    if levels != 0 && enabled() {
        HELD.fetch_add(u64::from(levels), Relaxed);
    }
}

pub fn dropped(levels: u32) {
    if levels != 0 && enabled() {
        DROPPED.fetch_add(u64::from(levels), Relaxed);
    }
}

pub(super) fn barrier_override(lane: u64) {
    if enabled() {
        BARRIER_OVERRIDES.fetch_add(1, Relaxed);
        if lane == 16 {
            SYNC_OVERRIDES.fetch_add(1, Relaxed);
        }
    }
}

pub(super) fn sync_status(us: u64) {
    if let Some(score) = SCORE.get() {
        score.lock().unwrap_or_else(|e| e.into_inner()).interval.sync_status.push(us);
    }
}

const STEP_TIMEOUT: Duration = Duration::from_secs(30);

struct Step {
    since: Instant,
    levels: u32,
    ranges: Vec<usize>,
    last: Option<Landing>,
}

struct Landing {
    class: usize,
    started: Instant,
    decoded: Instant,
    landed: Instant,
}

impl Landing {
    fn phases(&self, request: Instant, swap: Instant) -> [u64; 5] {
        [self.started - request, self.decoded - self.started, self.landed - self.decoded,
            swap - self.landed, swap - request].map(|d| d.as_micros() as u64)
    }
}

#[derive(Default)]
struct Shield {
    raises: u64,
    charged: Duration,
    wall: Duration,
    expiries: u64,
    refusals: u64,
}

impl Shield {
    fn record(&mut self, step: Option<(Duration, Duration, bool)>) {
        if let Some((charged, wall, expired)) = step {
            self.raises += 1;
            self.charged += charged;
            self.wall += wall;
            self.expiries += u64::from(expired);
        } else {
            self.refusals += 1;
        }
    }
}

// Only after restoration. None means admission at +2 was refused for budget.
pub(super) fn shield(step: Option<(Duration, Duration, bool)>) {
    if let Some(score) = SCORE.get() {
        score.lock().unwrap_or_else(|e| e.into_inner()).interval.shield.record(step);
    }
}

#[derive(Default)]
struct Interval {
    shield: Shield,
    // Indexed by whether any query returned pending before first success.
    notices: [Vec<[u64; 2]>; 2],
    // Submit-to-status-write durations (us) for lane 16 (packfile sync read).
    sync_status: Vec<u64>,
    samples: [Vec<[u64; 5]>; 4],
    cached: u64,
    unmatched: u64,
    open: usize,
    read: u64,
    unpacked: u64,
    repeated: u64,
    oldest: u64,
    driving: f64,
    moving: f64,
    metres: f64,
    late: f64,
    held: f64,
    dropped: f64,
}

struct Score {
    start: Instant,
    frame: Instant,
    position: Option<[f32; 4]>,
    steps: HashMap<usize, Step>,
    // Buffer start -> (end, texture). Addresses can be recycled before swap.
    ranges: BTreeMap<usize, (usize, usize)>,
    seen: HashSet<(u64, u64, u32, u32, u64)>,
    interval: Interval,
}

impl Score {
    fn new(now: Instant) -> Self {
        Self {
            start: now, frame: now, position: None, steps: HashMap::new(),
            ranges: BTreeMap::new(), seen: HashSet::new(), interval: Interval::default(),
        }
    }

    fn finish(&mut self, key: usize, now: Instant, swapped: bool) {
        let Some(step) = self.steps.remove(&key) else { return };
        let deadline = step.since + STEP_TIMEOUT;
        let end = now.min(deadline);
        self.interval.late += end.saturating_duration_since(step.since.max(self.start)).as_secs_f64()
            * f64::from(step.levels);
        for base in &step.ranges {
            if self.ranges.get(base).is_some_and(|&(_, owner)| owner == key) {
                self.ranges.remove(base);
            }
        }
        if !swapped || now >= deadline {
            self.interval.unmatched += 1;
        } else if let Some(last) = step.last {
            self.interval.samples[last.class].push(last.phases(step.since, now));
        } else if step.ranges.is_empty() {
            self.interval.cached += 1;
        } else {
            self.interval.unmatched += 1;
        }
    }

    fn tick(&mut self, now: Instant, driving: bool, moving: bool, pos: Option<[f32; 4]>) -> Option<(Interval, f64)> {
        let dt = (now - self.frame).as_secs_f64();
        self.frame = now;
        let i = &mut self.interval;
        if driving { i.driving += dt; }
        if moving { i.moving += dt; }
        if let (Some(a), Some(b)) = (self.position, pos) {
            let distance = (0..3).map(|j| f64::from(a[j] - b[j]).powi(2)).sum::<f64>().sqrt();
            if distance < 100.0 { i.metres += distance; }
        }
        self.position = pos;
        // The band functions have no texture key. Integrate their observed
        // deficits per frame separately from actual outstanding mip levels.
        i.held += dt * HELD.swap(0, Relaxed) as f64;
        i.dropped += dt * DROPPED.swap(0, Relaxed) as f64;
        i.oldest = i.oldest.max(oldest_us());
        let span = now - self.start;
        if span < Duration::from_secs(10) { return None; }
        // Sweep only at report boundaries. A delayed frame cannot charge a
        // missing swap past its deadline. Use finish to release ranges too.
        let expired: Vec<_> = self.steps.iter()
            .filter_map(|(&key, step)| (now - step.since >= STEP_TIMEOUT).then_some(key))
            .collect();
        for key in expired {
            self.finish(key, now, false);
        }
        self.interval.open = self.steps.len();
        for step in self.steps.values() {
            self.interval.late += (now - step.since.max(self.start)).as_secs_f64() * f64::from(step.levels);
        }
        self.start = now;
        Some((std::mem::take(&mut self.interval), span.as_secs_f64()))
    }
}

pub fn request(key: usize, levels: u32) {
    let Some(score) = SCORE.get() else { return };
    let mut s = score.lock().unwrap_or_else(|e| e.into_inner());
    let since = Instant::now();
    s.finish(key, since, false);
    s.steps.insert(key, Step { since, levels, ranges: Vec::new(), last: None });
}

pub fn buffer(key: usize, base: usize, size: u32) {
    let Some(score) = SCORE.get() else { return };
    let mut s = score.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(step) = s.steps.get_mut(&key) {
        step.ranges.push(base);
        s.ranges.insert(base, (base.saturating_add(size as usize), key));
    }
}

pub fn swapped(key: usize) {
    if let Some(score) = SCORE.get() {
        score.lock().unwrap_or_else(|e| e.into_inner()).finish(key, Instant::now(), true);
    }
}

pub(super) fn observed(pending: bool, sample: [u64; 2]) {
    if let Some(score) = SCORE.get() {
        let mut s = score.lock().unwrap_or_else(|e| e.into_inner());
        s.interval.notices[usize::from(pending)].push(sample);
    }
}

pub(super) struct Read {
    started: Instant,
    owner: Option<(usize, Instant)>,
}

pub(super) fn begin(at: usize) -> Option<Read> {
    let s = SCORE.get()?.lock().unwrap_or_else(|e| e.into_inner());
    let owner = s.ranges.range(..=at).next_back().and_then(|(_, &(end, key))| {
        (at < end).then(|| (key, s.steps[&key].since))
    });
    Some(Read { started: Instant::now(), owner })
}

pub(super) fn landed(read: Read, class: usize, decoded: Instant, protection: &mut Option<super::shield::Guard>) {
    let landed = Instant::now();
    let Some((key, since)) = read.owner else { return };
    let mut s = super::shield::lock(SCORE.get().unwrap(), protection);
    if let Some(step) = s.steps.get_mut(&key)
        && step.since == since && step.last.as_ref().is_none_or(|last| last.landed < landed)
    {
        step.last = Some(Landing { class, started: read.started, decoded, landed });
    }
}

pub(super) fn read(bytes: usize) {
    if let Some(score) = SCORE.get() {
        score.lock().unwrap_or_else(|e| e.into_inner()).interval.read += bytes as u64;
    }
}

pub(super) fn unpacked(request: &Request, n: usize) {
    let Some(score) = SCORE.get() else { return };
    let mut s = score.lock().unwrap_or_else(|e| e.into_inner());
    s.interval.unpacked += n as u64;
    if let Some(source) = request.file_source() {
        // SAFETY: the worker still holds the queued file reference.
        let file: &Instance<File> = unsafe { &*source };
        let key = (file.state.generation, request.offset, request.source_size, request.destination_size, request.options);
        if !s.seen.insert(key) { s.interval.repeated += 1; }
        // Bound memory even during extended driving sessions.
        if s.seen.len() >= 262_144 { s.seen.clear(); }
    }
}

// Disjoint buckets, upper edge in microseconds. Sixteen subdivisions per
// octave, so adding windows preserves the distribution with bounded error.
// Emit only occupied buckets and keep the exact per-window percentiles.
fn histogram(rows: &[[u64; 5]]) -> BTreeMap<u64, u64> {
    buckets(rows.iter().map(|r| r[4]))
}

fn buckets(values: impl Iterator<Item = u64>) -> BTreeMap<u64, u64> {
    let mut counts = BTreeMap::new();
    for us in values {
        let width = 1u64 << us.max(1).ilog2().saturating_sub(4);
        let upper = us.div_ceil(width).saturating_mul(width);
        *counts.entry(upper).or_default() += 1;
    }
    counts
}

fn percentiles<const N: usize>(rows: &mut [[u64; N]], column: usize) -> [u64; 3] {
    if rows.is_empty() { return [0; 3]; }
    rows.sort_unstable_by_key(|r| r[column]);
    [50, 95, 100].map(|p| rows[(rows.len() * p).div_ceil(100) - 1][column])
}

// Preserve a single stream score line per interval and the existing
// total_us_hist/classes suffix. Both notice groups have the same shape:
// count, done-to-publication and publication-to-observation [p50,p95,max]
// in us, then the two disjoint histograms in that order.
type NoticeSummary = (usize, [u64; 3], [u64; 3], [BTreeMap<u64, u64>; 2]);

fn notice_summary(rows: &mut [[u64; 2]]) -> NoticeSummary {
    let hist = [0, 1].map(|col| buckets(rows.iter().map(|r| r[col])));
    (rows.len(), percentiles(rows, 0), percentiles(rows, 1), hist)
}

fn scalar_summary(values: &mut [u64]) -> (usize, [u64; 3], BTreeMap<u64, u64>) {
    let hist = buckets(values.iter().copied());
    let pct = if values.is_empty() {
        [0; 3]
    } else {
        values.sort_unstable();
        [50, 95, 100].map(|p| values[(values.len() * p).div_ceil(100) - 1])
    };
    (values.len(), pct, hist)
}

pub fn frame(driving: bool, moving: bool, position: Option<[f32; 4]>) {
    let Some(score) = SCORE.get() else { return };
    let sample = score.lock().unwrap_or_else(|e| e.into_inner()).tick(Instant::now(), driving, moving, position);
    let Some((mut i, seconds)) = sample else { return };
    let [never_polled, recycled, errors, empty] = super::notice::counts();
    let [first_ready, pending] = i.notices.each_mut().map(|rows| notice_summary(rows));
    let sync_status = scalar_summary(&mut i.sync_status);
    let barrier_overrides = BARRIER_OVERRIDES.swap(0, Relaxed);
    let sync_overrides = SYNC_OVERRIDES.swap(0, Relaxed);
    let total_us_hist = i.samples.each_ref().map(|rows| histogram(rows));
    let classes = i.samples.each_mut().map(|rows| {
        (rows.len(), [0, 1, 2, 3, 4].map(|column| percentiles(rows, column)))
    });
    let per_km = (i.metres > 0.0).then(|| [i.late, i.held, i.dropped].map(|v| v * 1000.0 / i.metres));
    tracing::info!(
        seconds, driving_s = i.driving, speed_rule_s = i.moving, metres = i.metres,
        late_level_s = i.late, held_band_s = i.held, pressure_band_s = i.dropped, per_km = ?per_km,
        read_Bps = (i.read as f64 / seconds) as u64, unpack_Bps = (i.unpacked as f64 / seconds) as u64,
        redecoded = i.repeated, oldest_us = i.oldest, cached = i.cached, unmatched = i.unmatched, open_steps = i.open,
        shield_raises = i.shield.raises, shield_charged_us = i.shield.charged.as_micros() as u64,
        shield_wall_us = i.shield.wall.as_micros() as u64, shield_expiries = i.shield.expiries,
        shield_refusals = i.shield.refusals,
        notice_pending = ?pending, notice_first_ready = ?first_ready,
        notice_never_polled = never_polled, notice_recycled = recycled,
        notice_errors = errors, notice_empty = empty,
        sync_status = ?sync_status, barrier_overrides, sync_overrides,
        total_us_hist = ?total_us_hist, classes = ?classes, "stream score: classes 0..3 (count, queue/read+unpack/land/swap/total us [p50,p95,max])"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parallel_reads_charge_only_the_last_path_and_split_cross_window_debt() {
        let t = Instant::now();
        let at = |s| t + Duration::from_secs(s);
        let mut s = Score::new(t);
        s.steps.insert(1, Step { since: at(8), levels: 2, ranges: vec![12],
            last: Some(Landing { class: 3, started: at(9), decoded: at(11), landed: at(12) }) });
        s.ranges.insert(12, (16, 2));
        assert_eq!(s.tick(at(10), true, false, None).unwrap().0.late, 4.);
        s.finish(1, at(15), true);
        assert_eq!(s.interval.late, 10.);
        assert_eq!(s.interval.samples[3][0], [1, 2, 1, 3, 7].map(|n| n * 1_000_000u64));
        assert_eq!(s.ranges[&12], (16, 2));
    }

    #[test]
    fn missing_swaps_expire_once_and_stop_charging_at_the_deadline() {
        let t = Instant::now();
        let at = |s| t + Duration::from_secs(s);
        let mut s = Score::new(t);
        s.steps.insert(1, Step { since: at(2), levels: 2, ranges: vec![12, 20], last: None });
        s.ranges.insert(12, (16, 1));
        s.ranges.insert(20, (24, 2));
        let first = s.tick(at(20), false, false, None).unwrap().0;
        assert_eq!((first.open, first.unmatched, first.late), (1, 0, 36.));
        let second = s.tick(at(37), false, false, None).unwrap().0;
        assert_eq!((second.open, second.unmatched, second.late), (0, 1, 24.));
        assert!(!s.ranges.contains_key(&12));
        assert_eq!(s.ranges[&20], (24, 2));
        s.finish(1, at(38), true);
        let last = s.tick(at(47), false, false, None).unwrap().0;
        assert_eq!((last.open, last.unmatched, last.late), (0, 0, 0.));
    }

    #[test]
    fn a_swap_past_the_deadline_before_the_next_sweep_is_unmatched() {
        let t = Instant::now();
        let mut s = Score::new(t);
        s.steps.insert(1, Step { since: t, levels: 1, ranges: vec![], last: None });
        s.finish(1, t + STEP_TIMEOUT + Duration::from_secs(1), true);
        assert_eq!((s.interval.cached, s.interval.unmatched, s.interval.late), (0, 1, 30.));
    }

    #[test]
    fn shield_reports_only_high_time_and_separates_expiry_from_refusal() {
        let ms = Duration::from_millis;
        let mut s = Shield::default();
        s.record(Some((ms(5), ms(12), false)));
        s.record(Some((ms(25), ms(28), true)));
        s.record(None);
        assert_eq!((s.raises, s.charged, s.wall), (2, ms(30), ms(40)));
        assert_eq!((s.expiries, s.refusals), (1, 1));
    }

    #[test]
    fn total_latency_buckets_merge_across_windows_and_preserve_the_tail() {
        let rows = [0, 1, 1023, 1024, 1025, 1200, 1280, 1281, 30_000_000].map(|us| [0, 0, 0, 0, us]);
        let mut merged = histogram(&rows[..5]);
        for (upper, count) in histogram(&rows[5..]) {
            *merged.entry(upper).or_default() += count;
        }
        assert_eq!(merged, histogram(&rows));
        assert_eq!(merged[&1024], 2);
        assert_eq!(merged[&1088], 1);
        assert_eq!(merged[&1216], 1);
        assert_eq!(merged[&1280], 1);
        assert_eq!(merged[&1344], 1);
        assert_eq!(merged.values().sum::<u64>(), rows.len() as u64);
        assert!(merged.last_key_value().unwrap().0 >= &30_000_000);
    }

    #[test]
    fn notice_percentiles_and_histograms_are_per_group_and_per_window() {
        let t = Instant::now();
        let mut s = Score::new(t);
        s.interval.notices[0].push([0, 100]);
        s.interval.notices[1].extend((1..=20).map(|us| [us, 42 - 2 * us]));
        let mut first = s.tick(t + Duration::from_secs(10), false, false, None).unwrap().0;
        let (n, done, seen, hist) = notice_summary(&mut first.notices[1]);
        assert_eq!((n, done, seen), (20, [10, 19, 20], [20, 38, 40]));
        assert_eq!(hist[0].values().sum::<u64>(), 20);
        assert_eq!(hist[1].values().sum::<u64>(), 20);
        let (n, done, seen, _) = notice_summary(&mut first.notices[0]);
        assert_eq!((n, done, seen), (1, [0; 3], [100; 3]));
        let mut next = s.tick(t + Duration::from_secs(20), false, false, None).unwrap().0;
        for rows in &mut next.notices {
            assert_eq!(notice_summary(rows), (0, [0; 3], [0; 3], Default::default()));
        }
    }

    #[test]
    fn nearest_rank_includes_the_tail() {
        let mut samples: Vec<_> = (1..=20).rev().map(|n| [n; 5]).collect();
        assert_eq!(percentiles(&mut samples, 2), [10, 19, 20]);
        assert_eq!(percentiles::<5>(&mut [], 0), [0; 3]);
    }

    #[test]
    fn scalar_summary_reports_percentiles_and_buckets() {
        let mut values: Vec<u64> = (1..=20).rev().collect();
        let (n, pct, hist) = scalar_summary(&mut values);
        assert_eq!((n, pct), (20, [10, 19, 20]));
        assert_eq!(hist.values().sum::<u64>(), 20);
        assert_eq!(scalar_summary(&mut []), (0, [0; 3], Default::default()));
    }
}

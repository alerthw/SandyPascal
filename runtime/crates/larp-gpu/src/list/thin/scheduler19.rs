//! CPU-side scheduling of command translations. Each recording has at most one
//! queue entry. The inner recording lock owns scheduling, READY owns membership.
//! No method here takes the inner lock, translates commands or touches the GPU.

use super::Recording;
use std::cmp::Reverse;
use std::collections::VecDeque;
use std::sync::atomic::{
    AtomicUsize,
    Ordering::{Acquire, Relaxed, Release},
};
use std::sync::{Arc, OnceLock};

/// A hint when read outside READY, authoritative only while holding READY.
/// Zero means absent. No references or raw pointers are stored in this field.
#[derive(Default)]
pub(super) struct Position(AtomicUsize);

impl Position {
    pub(super) fn queued(&self) -> bool {
        self.0.load(Acquire) != 0
    }

    fn get(&self) -> Option<usize> {
        self.0.load(Relaxed).checked_sub(1)
    }

    fn set(&self, index: usize) {
        self.0.store(index + 1, Release);
    }

    fn clear(&self) {
        self.0.store(0, Release);
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Mode {
    Legacy,
    Indexed,
    Adaptive,
    /// Hybrid 28: full unthrottled Thin workers while audio is clean (`late=0, over=0`);
    /// immediately drops to `reduction = 2` on real audio pressure or emergency >98.5% stall.
    Audio,
}

impl Mode {
    fn parse(value: Option<&str>, urgent: bool, diagnostics: bool, audio_dedicated: bool) -> Self {
        if !urgent || diagnostics {
            return Self::Legacy;
        }
        match value.map(str::trim) {
            Some("0" | "off" | "legacy") => Self::Legacy,
            Some("index" | "indexed") => Self::Indexed,
            Some("adaptive" | "cpu") => Self::Adaptive,
            Some("audio") => Self::Audio,
            _ if audio_dedicated => Self::Audio,
            _ => Self::Adaptive,
        }
    }
}

pub(super) fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let audio_dedicated = std::env::var("LARP_AUDIO_DEDICATED_CORE")
            .ok()
            .is_some_and(|v| matches!(v.trim(), "1" | "on" | "true"));
        Mode::parse(
            std::env::var("SP_H19").ok().as_deref(),
            super::urgent_lpt_on(),
            cfg!(feature = "diagnostics"),
            audio_dedicated,
        )
    })
}

#[inline]
pub(super) fn enabled() -> bool {
    mode() != Mode::Legacy
}

/// Earliest submit first. The sentinel for speculative work sorts after
/// every real deadline. Age breaks ties exactly like a stable queue scan.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
struct Priority {
    urgent: bool,
    deadline: Reverse<u64>,
    words: usize,
    age: Reverse<u64>,
}

impl Priority {
    fn read(r: &Recording, age: u64) -> Self {
        Self {
            urgent: r.urgent.load(Acquire),
            deadline: Reverse(r.submit_seq.load(Acquire)),
            words: r.queued_words.load(Relaxed),
            age: Reverse(age),
        }
    }

    fn speculative(self) -> bool {
        !self.urgent && self.deadline.0 == u64::MAX
    }
}

struct Node {
    recording: Arc<Recording>,
    key: Priority,
}

/// Hold a cached immutable key at each node. Comparisons never read
/// changing atomics while sifting. A changed weight or deadline repairs
/// just one path through the heap.
#[derive(Default)]
struct Index {
    nodes: Vec<Node>,
    ticket: u64,
}

impl Index {
    const fn new() -> Self {
        Self {
            nodes: Vec::new(),
            ticket: 0,
        }
    }

    fn position(&self, recording: &Arc<Recording>) -> Option<usize> {
        let index = recording.ready_position.get()?;
        let entry = self.nodes.get(index)?;
        Arc::ptr_eq(&entry.recording, recording).then_some(index)
    }

    fn swap(&mut self, a: usize, b: usize) {
        self.nodes.swap(a, b);
        self.nodes[a].recording.ready_position.set(a);
        self.nodes[b].recording.ready_position.set(b);
    }

    fn up(&mut self, mut i: usize) {
        while i > 0 {
            let parent = (i - 1) / 2;
            if self.nodes[parent].key >= self.nodes[i].key {
                return;
            }
            self.swap(i, parent);
            i = parent;
        }
    }

    fn down(&mut self, mut i: usize) {
        let len = self.nodes.len();
        while i < len / 2 {
            let left = i * 2 + 1;
            let right = left + 1;
            let child = if right < len && self.nodes[right].key > self.nodes[left].key {
                right
            } else {
                left
            };
            if self.nodes[child].key <= self.nodes[i].key {
                return;
            }
            self.swap(i, child);
            i = child;
        }
    }

    fn repair(&mut self, index: usize) {
        if index != 0 && self.nodes[index].key > self.nodes[(index - 1) / 2].key {
            self.up(index);
        } else {
            self.down(index);
        }
    }

    fn enqueue(&mut self, recording: Arc<Recording>) {
        debug_assert!(self.position(&recording).is_none());
        let index = self.nodes.len();
        if index == 0 {
            self.ticket = 0;
        }
        let age = self.ticket;
        self.ticket = self.ticket.wrapping_add(1);
        recording.ready_position.set(index);
        let key = Priority::read(&recording, age);
        self.nodes.push(Node { recording, key });
        self.up(index);
    }

    fn refresh(&mut self, recording: &Arc<Recording>) -> bool {
        let Some(index) = self.position(recording) else {
            return false;
        };
        let old = self.nodes[index].key;
        let new = Priority::read(recording, old.age.0);
        if new == old {
            return false;
        }
        self.nodes[index].key = new;
        if new > old {
            self.up(index);
        } else {
            self.down(index);
        }
        true
    }

    fn take(&mut self, index: usize) -> Arc<Recording> {
        let node = self.nodes.swap_remove(index);
        node.recording.ready_position.clear();
        if index < self.nodes.len() {
            self.nodes[index].recording.ready_position.set(index);
            self.repair(index);
        }
        node.recording
    }

    /// The submitter may only work on its own batch. Do not let a later
    /// heavy list block the thread that has to hand an older one to D3D.
    fn claim_batch(&mut self, pending: &[Arc<Recording>]) -> Option<Arc<Recording>> {
        if self.nodes.is_empty() {
            return None;
        }
        let mut best = None;
        for r in pending {
            let Some(index) = self.position(r) else {
                continue;
            };
            let key = self.nodes[index].key;
            if !key.urgent {
                continue;
            }
            let rank = (key.words, key.age);
            if best.is_none_or(|(prev, _)| rank > prev) {
                best = Some((rank, index));
            }
        }
        best.map(|(_, index)| self.take(index))
    }
}

/// Limit only work which has not been submitted. A blocking submitter,
/// a rewrite and all earlier deadlines always bypass the cap.
#[derive(Default)]
struct Pressure {
    reduction: usize,
    cool: u8,
    warm: u8,
    audio_hold: u8,
}

impl Pressure {
    const fn new() -> Self {
        Self {
            reduction: 0,
            cool: 0,
            warm: 0,
            audio_hold: 0,
        }
    }

    #[cfg(test)]
    fn update(&mut self, process: f64, system: f64, audio: bool) {
        self.update_mode(process, system, audio, false);
    }

    fn update_mode(&mut self, process: f64, system: f64, audio: bool, audio_only: bool) {
        if audio {
            self.audio_hold = 4;
        }
        if self.audio_hold > 0 {
            self.audio_hold -= 1;
            self.reduction = 2;
            self.cool = 0;
            self.warm = 0;
            return;
        }
        if !process.is_finite() || !system.is_finite() || process < 0.0 || system < 0.0 {
            self.cool = 0;
            self.warm = 0;
            return;
        }
        let peak = process.max(system);
        if audio_only {
            // Dedicated audio core active and audio is healthy: never starve Thin workers
            // at 89-97% CPU; only apply a gentle single-worker back-off on sustained >=98.5% lockup.
            if peak >= 98.5 {
                self.cool = 0;
                self.warm = self.warm.saturating_add(1);
                if self.warm >= 2 {
                    self.reduction = 1;
                    self.warm = 0;
                }
            } else if peak < 96.0 {
                self.warm = 0;
                self.cool = 0;
                self.reduction = 0;
            }
            return;
        }
        if peak >= 95.0 {
            // Step smoothly on non-audio CPU spikes instead of slamming 0 -> 2
            // and spiking `parked_ms` from 16 -> 29 ms; real audio overruns still
            // jump straight to `reduction = 2` above.
            self.reduction = (self.reduction + 1).min(2);
            self.cool = 0;
            self.warm = 0;
        } else if peak >= 89.0 {
            self.cool = 0;
            self.warm = self.warm.saturating_add(1);
            if self.warm >= 2 {
                self.reduction = (self.reduction + 1).min(2);
                self.warm = 0;
            }
        } else if peak < 84.0 {
            self.warm = 0;
            self.cool = self.cool.saturating_add(1);
            if self.cool >= 3 {
                self.reduction = self.reduction.saturating_sub(1);
                self.cool = 0;
            }
        } else {
            self.warm = 0;
            self.cool = 0;
        }
    }

    fn limit(&self, workers: usize) -> usize {
        workers.saturating_sub(self.reduction).max(1)
    }
}

#[derive(Default, Debug)]
pub(super) struct Stats {
    pub submitted: u64,
    pub urgent: u64,
    pub speculative: u64,
    pub stolen: u64,
    pub probes: u64,
    pub updated: u64,
    pub throttled: u64,
    pub high_water: usize,
}

pub(super) struct Ready {
    pub old: VecDeque<Arc<Recording>>,
    index: Index,
    pressure: Pressure,
    running_speculative: usize,
    stats: Stats,
}

impl Ready {
    pub(super) const fn new() -> Self {
        Self {
            old: VecDeque::new(),
            index: Index::new(),
            pressure: Pressure::new(),
            running_speculative: 0,
            stats: Stats {
                submitted: 0,
                urgent: 0,
                speculative: 0,
                stolen: 0,
                probes: 0,
                updated: 0,
                throttled: 0,
                high_water: 0,
            },
        }
    }

    pub(super) fn enqueue(&mut self, r: Arc<Recording>) {
        if enabled() {
            self.index.enqueue(r);
            self.stats.high_water = self.stats.high_water.max(self.index.nodes.len());
        } else {
            self.old.push_back(r);
        }
    }

    pub(super) fn refresh(&mut self, r: &Arc<Recording>) {
        if self.index.refresh(r) {
            self.stats.updated += 1;
        }
    }

    pub(super) fn claim(&mut self, r: &Arc<Recording>) -> bool {
        if enabled() {
            if let Some(i) = self.index.position(r) {
                self.index.take(i);
                self.stats.stolen += 1;
                return true;
            }
        } else if let Some(i) = self.old.iter().position(|item| Arc::ptr_eq(item, r)) {
            self.old.remove(i);
            return true;
        }
        false
    }

    pub(super) fn absorb(&mut self, r: &Arc<Recording>) -> bool {
        if let Some(i) = self.index.position(r) {
            let _ = self.index.take(i);
            return true;
        }
        false
    }

    pub(super) fn batch(
        &mut self,
        pending: &[Arc<Recording>],
        promote: bool,
    ) -> Option<Arc<Recording>> {
        if promote {
            for r in pending {
                if !r.done() {
                    r.urgent.store(true, Release);
                    self.refresh(r);
                }
            }
        }
        if !self.index.nodes.is_empty() {
            self.stats.probes += pending.len() as u64;
        }
        let result = self.index.claim_batch(pending);
        if result.is_some() {
            self.stats.stolen += 1;
        }
        result
    }

    pub(super) fn finish(&mut self, was_speculative: bool) {
        if was_speculative {
            debug_assert!(self.running_speculative > 0);
            self.running_speculative -= 1;
        }
    }

    /// Worker completion and the next reservation share one lock acquisition.
    /// The finishing worker itself can immediately consume any available slot.
    pub(super) fn next(&mut self, workers: usize) -> Option<(Arc<Recording>, bool, bool)> {
        let key = self.index.nodes.first()?.key;
        let speculative = key.speculative();
        let backlog = self.index.nodes.len() > 1 || key.words >= 256;
        if speculative {
            if self.running_speculative >= self.pressure.limit(workers) {
                self.stats.throttled += 1;
                return None;
            }
            self.running_speculative += 1;
            self.stats.speculative += 1;
        } else if key.urgent {
            self.stats.urgent += 1;
        } else {
            self.stats.submitted += 1;
        }
        Some((self.index.take(0), backlog, speculative))
    }

    pub(super) fn sample(&mut self, process: f64, system: f64, audio: bool, audio_only: bool) -> bool {
        let old = self.pressure.reduction;
        self.pressure.update_mode(process, system, audio, audio_only);
        old > self.pressure.reduction && !self.index.nodes.is_empty()
    }

    pub(super) fn report(&mut self) -> (Stats, usize) {
        (std::mem::take(&mut self.stats), self.pressure.reduction)
    }
}

// Separate time spent translating on the submitting thread from the time
// spent parked. The parent wait_thin counter also includes list detachment.
// Use wall time here, never infer CPU utilization by adding parallel spans.
use std::sync::atomic::AtomicU64;
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct Breakdown {
    pub help: Duration,
    pub sleep: Duration,
    pub claims: u64,
    pub waits: u64,
    pub timeouts: u64,
}

static HELP_US: AtomicU64 = AtomicU64::new(0);
static SLEEP_US: AtomicU64 = AtomicU64::new(0);
static CLAIMS: AtomicU64 = AtomicU64::new(0);
static WAITS: AtomicU64 = AtomicU64::new(0);
static TIMEOUTS: AtomicU64 = AtomicU64::new(0);
static TAKE_US: AtomicU64 = AtomicU64::new(0);

impl Breakdown {
    pub(super) fn translate(&mut self, recording: Arc<Recording>) {
        let start = Instant::now();
        recording.run_guarded();
        self.claims += 1;
        self.help += start.elapsed();
    }

    pub(super) fn publish(self, take: Duration) {
        if self.claims > 0 {
            HELP_US.fetch_add(self.help.as_micros() as u64, Relaxed);
            CLAIMS.fetch_add(self.claims, Relaxed);
        }
        if self.waits > 0 {
            SLEEP_US.fetch_add(self.sleep.as_micros() as u64, Relaxed);
            WAITS.fetch_add(self.waits, Relaxed);
            TIMEOUTS.fetch_add(self.timeouts, Relaxed);
        }
        TAKE_US.fetch_add(take.as_micros() as u64, Relaxed);
    }
}

pub(super) fn report_detach(frames: u64) {
    let divisor = 1000.0 * frames.max(1) as f64;
    let ms = |value: &AtomicU64| value.swap(0, Relaxed) as f64 / divisor;
    tracing::info!(
        help_ms = ms(&HELP_US),
        parked_ms = ms(&SLEEP_US),
        detach_ms = ms(&TAKE_US),
        claims = CLAIMS.swap(0, Relaxed),
        waits = WAITS.swap(0, Relaxed),
        timeouts = TIMEOUTS.swap(0, Relaxed),
        frames,
        "Hybrid19 FIFO per frame"
    );
}

// One scratch pair per thread. Taking ownership across the callback
// permits nested submissions without borrowing thread-local state twice.
#[derive(Default)]
pub(super) struct Scratch {
    pub pending: Vec<Arc<Recording>>,
    pub backs: Vec<super::This>,
}

thread_local! {
    static BUFFERS: std::cell::Cell<Scratch> = std::cell::Cell::new(Scratch::default());
}

impl Scratch {
    const MAX_RETAINED: usize = 1024;

    pub(super) fn get() -> Self {
        BUFFERS.try_with(|slot| slot.take()).unwrap_or_default()
    }

    pub(super) fn recycle(mut self) {
        self.pending.clear();
        self.backs.clear();
        if self.pending.capacity() <= Self::MAX_RETAINED
            && self.backs.capacity() <= Self::MAX_RETAINED
        {
            let _ = BUFFERS.try_with(|slot| slot.set(self));
        }
    }
}

// Only AheadRecordings owns a sealed batch. All producers have handed
// over CLOSE before defer_submission, so after a failed batch claim every
// outstanding list has a translator. No future chunk can become claimable.
// Keep the timed path below for other callers (including rewrites).
pub(super) fn finish_sealed(pending: &mut Vec<Arc<Recording>>, stats: &mut Breakdown) {
    use super::{READY, WORK, held};
    let mut promote = true;
    while !pending.is_empty() {
        let claimed = held(&READY).batch(pending, promote);
        let Some(recording) = claimed else {
            // Wait for actual CLOSE, not for the completion of each chunk.
            // Do not take READY again while the workers are finishing.
            for r in pending.iter() {
                wait_closed(r, stats);
            }
            pending.clear();
            return;
        };
        if promote && pending.len() > 1 && pending.iter().any(|r| r.ready_position.queued()) {
            WORK.notify_all();
        }
        promote = false;
        stats.translate(recording);
        pending.retain(|r| !r.done());
    }
}

fn wait_closed(target: &Recording, stats: &mut Breakdown) {
    use std::sync::atomic::Ordering::AcqRel;
    if target.done() {
        return;
    }
    let inner = super::held(&target.inner);
    if target.done() {
        return;
    }
    // run() publishes done and reads waiters under this same mutex.
    // Register before the atomic unlock/park, including on a spurious wake.
    target.waiters.fetch_add(1, AcqRel);
    let start = Instant::now();
    let guard = target.moved.wait_while(inner, |_| !target.done())
        .unwrap_or_else(|e| e.into_inner());
    target.waiters.fetch_sub(1, Release);
    drop(guard);
    stats.sleep += start.elapsed();
    stats.waits += 1;
}

pub(super) fn finish_batch(pending: &mut Vec<Arc<Recording>>, stats: &mut Breakdown) {
    use super::{READY, WORK, held};
    use std::sync::atomic::Ordering::AcqRel;
    let mut promote = true;
    while !pending.is_empty() {
        // No second acquisition when the initial scan finds no work.
        let claimed = held(&READY).batch(pending, promote);
        if promote && pending.len() > 1 {
            WORK.notify_all();
        }
        promote = false;
        if let Some(r) = claimed {
            stats.translate(r);
        } else {
            let target = &pending[0];
            let inner = held(&target.inner);
            if !target.done() {
                target.waiters.fetch_add(1, AcqRel);
                let start = Instant::now();
                let (lock, result) = target
                    .moved
                    .wait_timeout(inner, Duration::from_millis(1))
                    .unwrap_or_else(|e| e.into_inner());
                target.waiters.fetch_sub(1, Release);
                drop(lock);
                stats.sleep += start.elapsed();
                stats.waits += 1;
                stats.timeouts += u64::from(result.timed_out());
            }
        }
        pending.retain(|r| !r.done());
    }
}

#[cfg(test)]
#[path = "scheduler19_tests.rs"]
mod tests;

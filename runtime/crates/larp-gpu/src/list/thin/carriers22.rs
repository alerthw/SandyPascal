//! Hybrid 22: SandyCarriers — chain contiguous, safe, unstarted title
//! recordings within a single `ExecuteCommandLists` submission onto one open
//! host `ID3D12GraphicsCommandList` ("carrier").
//!
//! Each title recording remains a segment of the carrier:
//! - Zero native `Reset()` / `Close()` between segments.
//! - Host-side caches (`memo`, `seen`, `transient_tables`, bound heaps, root
//!   signatures, pipelines, topology) stay hot across segments.
//! - Title-visible draw state resets completely at every segment boundary via
//!   `State::begin_segment(pipeline)`.
//! - Safety barriers (`HostList::prepare_close`), `budget_zeroed`, and
//!   `flush_kept()` (including expanded mesh batches) run between segments.
//! - Off in `diagnostics`, `LARP_GPU_TIMING`, `LARP_D3D12_DRED`, or when
//!   `LARP_CARRIERS=0`. All switches are `RUNTIME_ONLY` (0% shader rebuild).

use super::{Recording, scheduler19};
use std::ops::Range;
use std::sync::atomic::{
    AtomicU64,
    Ordering::{Acquire, Relaxed, Release},
};
use std::sync::{Arc, OnceLock};

const DEFAULT_MAX_SEGMENTS: usize = 12;
const DEFAULT_MAX_WORDS: usize = 49_152;
const HARD_MAX_SEGMENTS: usize = 32;
const HARD_MAX_WORDS: usize = 262_144;
pub(super) const MAX_CARRIER_CHUNKS: usize = 16;
const TARGET_WORKERS: usize = 7;

static TITLE_LISTS: AtomicU64 = AtomicU64::new(0);
static HOST_LISTS: AtomicU64 = AtomicU64::new(0);
static MERGED_SEGS: AtomicU64 = AtomicU64::new(0);
static RUNS: AtomicU64 = AtomicU64::new(0);
static SKIPPED_BUSY: AtomicU64 = AtomicU64::new(0);
static SKIPPED_VALUE: AtomicU64 = AtomicU64::new(0);
static SKIPPED_KIND: AtomicU64 = AtomicU64::new(0);
static SKIPPED_WORDS: AtomicU64 = AtomicU64::new(0);
static SKIPPED_MULTI_CHUNK: AtomicU64 = AtomicU64::new(0);
static NATIVE_RESETS: AtomicU64 = AtomicU64::new(0);
static HELD_ENQUEUED: AtomicU64 = AtomicU64::new(0);
static HELD_HITS: AtomicU64 = AtomicU64::new(0);
static MULTI_CHUNK_MERGED: AtomicU64 = AtomicU64::new(0);

#[inline]
pub(super) fn parse_hold_enabled(raw: Option<&str>, carriers_on: bool) -> bool {
    if !carriers_on {
        return false;
    }
    !matches!(
        raw.map(str::trim).map(str::to_ascii_lowercase).as_deref(),
        Some("0" | "off" | "false" | "no")
    )
}

pub(super) fn hold_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let carriers_on = enabled();
        let on = parse_hold_enabled(std::env::var("LARP_CARRIER_HOLD").ok().as_deref(), carriers_on);
        tracing::info!(on, "Hybrid24 SandyCarriers P2 hold initialized");
        on
    })
}

#[inline]
pub(super) fn note_held_enqueued() {
    HELD_ENQUEUED.fetch_add(1, Relaxed);
}

#[inline]
pub(super) fn parse_enabled(
    raw: Option<&str>,
    diagnostics: bool,
    gpu_timing: bool,
    dred: bool,
) -> bool {
    if diagnostics || gpu_timing || dred {
        return false;
    }
    !matches!(
        raw.map(str::trim).map(str::to_ascii_lowercase).as_deref(),
        Some("0" | "off" | "false" | "no")
    )
}

pub(super) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let raw = std::env::var("LARP_CARRIERS").ok();
        let gpu_timing = matches!(
            std::env::var("LARP_GPU_TIMING").ok().as_deref().map(str::trim),
            Some("1" | "on" | "true" | "ON" | "TRUE")
        );
        let dred = matches!(
            std::env::var("LARP_D3D12_DRED").ok().as_deref().map(str::trim),
            Some("1" | "on" | "true" | "ON" | "TRUE")
        );
        let on = parse_enabled(raw.as_deref(), cfg!(feature = "diagnostics"), gpu_timing, dred);
        tracing::info!(
            on,
            max_segments_env = ?std::env::var("LARP_CARRIER_MAX_SEGMENTS").ok(),
            max_words = max_words(),
            "Hybrid22 SandyCarriers initialized"
        );
        on
    })
}

pub(super) fn max_segments_for(eligible_count: usize) -> usize {
    static EXPLICIT: OnceLock<Option<usize>> = OnceLock::new();
    if let Some(n) = *EXPLICIT.get_or_init(|| {
        std::env::var("LARP_CARRIER_MAX_SEGMENTS")
            .ok()
            .and_then(|s| s.trim().parse::<usize>().ok())
            .map(|n| n.clamp(1, HARD_MAX_SEGMENTS))
    }) {
        return n;
    }
    // Keep all 6 Thin workers fed while merging up to 8 lists per carrier.
    eligible_count.div_ceil(TARGET_WORKERS).clamp(2, DEFAULT_MAX_SEGMENTS)
}

pub(super) fn max_words() -> usize {
    static WORDS: OnceLock<usize> = OnceLock::new();
    *WORDS.get_or_init(|| {
        std::env::var("LARP_CARRIER_MAX_WORDS")
            .ok()
            .and_then(|s| s.trim().parse::<usize>().ok())
            .map(|n| n.clamp(64, HARD_MAX_WORDS))
            .unwrap_or(DEFAULT_MAX_WORDS)
    })
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Candidate {
    pub kind: u32,
    pub words: usize,
    pub value_order: bool,
    pub eligible: bool,
}

/// Deterministic, lock-free run planner. Returns only runs of length >= 2.
/// Never crosses an ineligible recording, a `value_order` barrier, a queue
/// `kind` boundary, or the segment/word caps.
pub(super) fn plan_runs(
    items: &[Candidate],
    max_segs: usize,
    max_words: usize,
) -> Vec<Range<usize>> {
    let mut runs = Vec::new();
    if max_segs < 2 || items.len() < 2 {
        return runs;
    }
    let mut i = 0usize;
    while i < items.len() {
        let first = items[i];
        if !first.eligible || first.value_order || first.words > max_words {
            i += 1;
            continue;
        }
        let mut end = i + 1;
        let mut words = first.words;
        while end < items.len() && end - i < max_segs {
            let next = items[end];
            if !next.eligible || next.value_order || next.kind != first.kind {
                break;
            }
            let Some(sum) = words.checked_add(next.words) else {
                break;
            };
            if sum > max_words {
                break;
            }
            words = sum;
            end += 1;
        }
        if end - i >= 2 {
            runs.push(i..end);
        }
        i = end;
    }
    runs
}

#[inline]
pub(super) fn note_native_reset() {
    NATIVE_RESETS.fetch_add(1, Relaxed);
}

/// Called inside `defer_submission` AFTER all early-return checks succeed
/// and BEFORE `reserve_back()` / `dlssfg::submitted()`.
///
/// Lock order is strictly `READY` -> `Recording::inner` (never reversed).
/// Both head and every absorbed tail MUST be sitting inside `READY` with a
/// single sealed chunk, zero translation progress, and no backing list yet,
/// guaranteeing zero race with any Thin worker thread.
pub(super) fn absorb_runs(
    queue: &mut scheduler19::Ready,
    recs: &[Arc<Recording>],
    meta: &[Candidate],
) {
    debug_assert_eq!(recs.len(), meta.len());
    let total = recs.len();
    TITLE_LISTS.fetch_add(total as u64, Relaxed);
    if total < 2 {
        HOST_LISTS.fetch_add(total as u64, Relaxed);
        return;
    }

    // First lock-free pass: inspect only flags & queued/held hints to build runs.
    let mut candidates = Vec::with_capacity(total);
    let mut eligible_count = 0usize;
    for (r, m) in recs.iter().zip(meta.iter()) {
        let avail = r.ready_position.queued() || r.held_atomic.load(Acquire);
        let ok = if m.value_order {
            SKIPPED_VALUE.fetch_add(1, Relaxed);
            false
        } else if !m.eligible || r.done() || !avail || r.carried.load(Acquire) {
            SKIPPED_BUSY.fetch_add(1, Relaxed);
            false
        } else {
            true
        };
        if ok {
            eligible_count += 1;
        }
        candidates.push(Candidate { eligible: ok, ..*m });
    }

    let max_segs = max_segments_for(eligible_count);
    let max_w = max_words();
    let runs = plan_runs(&candidates, max_segs, max_w);
    if runs.is_empty() {
        HOST_LISTS.fetch_add(total as u64, Relaxed);
        return;
    }

    let mut absorbed_total = 0u64;
    for run in runs {
        let head = &recs[run.start];
        // Verify head is still untouched and either queued in READY or held for carrier.
        let head_queued = head.ready_position.queued();
        let head_held = head.held_atomic.load(Acquire);
        if (!head_queued && !head_held) || head.done() || head.carried.load(Acquire) {
            SKIPPED_BUSY.fetch_add(1, Relaxed);
            continue;
        }
        let head_chunks = {
            let inner = super::held(&head.inner);
            let avail_inner = if inner.held_for_carrier {
                !inner.scheduled
            } else {
                head_queued
            };
            if !avail_inner
                || inner.back != 0
                || inner.running
                || inner.closed
                || inner.chunks.is_empty()
                || inner.chunks.len() > MAX_CARRIER_CHUNKS
                || !inner.carrier_tail.is_empty()
                || head.translated.load(Acquire) != 0
            {
                if inner.chunks.len() > MAX_CARRIER_CHUNKS {
                    SKIPPED_MULTI_CHUNK.fetch_add(1, Relaxed);
                } else {
                    SKIPPED_BUSY.fetch_add(1, Relaxed);
                }
                continue;
            }
            inner.chunks.len()
        };

        let mut taken_tails: Vec<Arc<Recording>> = Vec::with_capacity(run.len() - 1);
        let mut added_words = 0usize;
        let mut multi_merged = (head_chunks > 1) as u64;
        let mut held_hit = head_held as u64;
        let head_kind = meta[run.start].kind;
        for idx in (run.start + 1)..run.end {
            let tail = &recs[idx];
            if meta[idx].kind != head_kind {
                SKIPPED_KIND.fetch_add(1, Relaxed);
                break;
            }
            let tail_queued = tail.ready_position.queued();
            let tail_held = tail.held_atomic.load(Acquire);
            if (!tail_queued && !tail_held) || tail.done() || tail.carried.load(Acquire) {
                SKIPPED_BUSY.fetch_add(1, Relaxed);
                break;
            }
            let (tail_words, tail_chunks, was_held) = {
                let mut inner = super::held(&tail.inner);
                let is_held = inner.held_for_carrier && !inner.scheduled;
                if (!is_held && !tail_queued)
                    || inner.back != 0
                    || inner.running
                    || inner.closed
                    || inner.chunks.is_empty()
                    || inner.chunks.len() > MAX_CARRIER_CHUNKS
                    || !inner.carrier_tail.is_empty()
                    || tail.translated.load(Acquire) != 0
                {
                    if inner.chunks.len() > MAX_CARRIER_CHUNKS {
                        SKIPPED_MULTI_CHUNK.fetch_add(1, Relaxed);
                    } else {
                        SKIPPED_BUSY.fetch_add(1, Relaxed);
                    }
                    break;
                }
                if is_held {
                    inner.held_for_carrier = false;
                    tail.held_atomic.store(false, Release);
                } else if !queue.absorb(tail) {
                    SKIPPED_BUSY.fetch_add(1, Relaxed);
                    break;
                }
                inner.scheduled = false;
                let w: usize = inner.chunks.iter().map(Vec::len).sum();
                let c = inner.chunks.len();
                tail.carried.store(true, Release);
                (w, c, is_held)
            };
            if tail_chunks > 1 {
                multi_merged += 1;
            }
            if was_held {
                held_hit += 1;
            }
            added_words += tail_words;
            taken_tails.push(tail.clone());
        }

        if taken_tails.is_empty() {
            continue;
        }
        let n_tails = taken_tails.len() as u64;
        let enqueue_head = {
            let mut inner = super::held(&head.inner);
            inner.carrier_tail.extend(taken_tails);
            if inner.held_for_carrier {
                inner.held_for_carrier = false;
                head.held_atomic.store(false, Release);
                inner.scheduled = true;
                true
            } else {
                false
            }
        };
        if added_words > 0 {
            head.queued_words.fetch_add(added_words, Relaxed);
        }
        if enqueue_head {
            queue.enqueue(head.clone());
        } else if added_words > 0 {
            queue.refresh(head);
        }
        if multi_merged > 0 {
            MULTI_CHUNK_MERGED.fetch_add(multi_merged, Relaxed);
        }
        if held_hit > 0 {
            HELD_HITS.fetch_add(held_hit, Relaxed);
        }
        absorbed_total += n_tails;
        MERGED_SEGS.fetch_add(n_tails, Relaxed);
        RUNS.fetch_add(1, Relaxed);
    }

    HOST_LISTS.fetch_add((total as u64).saturating_sub(absorbed_total), Relaxed);
}

pub(super) fn note_passthrough(count: usize) {
    let n = count as u64;
    TITLE_LISTS.fetch_add(n, Relaxed);
    HOST_LISTS.fetch_add(n, Relaxed);
}

pub(super) fn report(frames: u64) {
    if !enabled() {
        return;
    }
    let title_lists = TITLE_LISTS.swap(0, Relaxed);
    let host_lists = HOST_LISTS.swap(0, Relaxed);
    let merged = MERGED_SEGS.swap(0, Relaxed);
    let runs = RUNS.swap(0, Relaxed);
    if title_lists == 0 {
        return;
    }
    let ratio = title_lists as f64 / host_lists.max(1) as f64;
    let f = frames.max(1) as f64;
    tracing::info!(
        title_per_frame = title_lists as f64 / f,
        host_per_frame = host_lists as f64 / f,
        ratio,
        merged,
        runs,
        held_enqueued = HELD_ENQUEUED.swap(0, Relaxed),
        held_hits = HELD_HITS.swap(0, Relaxed),
        multi_chunk_merged = MULTI_CHUNK_MERGED.swap(0, Relaxed),
        skipped_busy = SKIPPED_BUSY.swap(0, Relaxed),
        skipped_value = SKIPPED_VALUE.swap(0, Relaxed),
        skipped_kind = SKIPPED_KIND.swap(0, Relaxed),
        skipped_words = SKIPPED_WORDS.swap(0, Relaxed),
        skipped_multi_chunk = SKIPPED_MULTI_CHUNK.swap(0, Relaxed),
        native_resets = NATIVE_RESETS.swap(0, Relaxed),
        "Hybrid24 carriers per frame"
    );
}

#[cfg(test)]
#[path = "carriers22_tests.rs"]
mod tests;

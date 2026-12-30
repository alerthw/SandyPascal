//! 5-tier VRAM usage controller for constrained GPUs (ported from recompdev/tequila
//! `882d21a1` / Prosecco v6.5 `stream6.rs`, GPL-3.0-or-later).
//!
//! Optional work (speculative heap growth, spare pools, bulk uploads) yields smoothly
//! as VRAM approaches the budget, without altering title LODs or fences directly.
use std::sync::{
    LazyLock,
    atomic::{AtomicU32, AtomicU64, Ordering::Relaxed},
};

const M: u64 = 1 << 20;
// Auto-enable 5-tier stream6 guard on 6 GB / 4 GB cards (< 7 GiB dedicated VRAM),
// where tight-VRAM OOM occurs; 8 GB+ cards keep full headroom (LARP_VRAM_GUARD=1 opts in).
const TIGHT_CARD: u64 = 7 << 30;

static ENABLED: LazyLock<bool> = LazyLock::new(|| {
    for key in ["LARP_VRAM_GUARD", "PROSECCO_STREAM6"] {
        if let Ok(v) = std::env::var(key) {
            match v.trim().to_ascii_lowercase().as_str() {
                "0" | "off" | "false" | "no" => return false,
                "1" | "on" | "true" | "yes" => return true,
                _ => {}
            }
        }
    }
    let dedicated = crate::cardmem::dedicated_bytes();
    dedicated != 0 && dedicated < TIGHT_CARD
});

static TIER: AtomicU32 = AtomicU32::new(0);
static COOL: AtomicU32 = AtomicU32::new(0);
static PENDING: AtomicU64 = AtomicU64::new(0);

pub(crate) fn enabled() -> bool {
    *ENABLED
}

#[allow(dead_code)]
pub(crate) struct Claim<'a>(&'a AtomicU64, u64);

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        if self.1 != 0 {
            self.0.fetch_sub(self.1, Relaxed);
        }
    }
}

fn acquire(counter: &AtomicU64, n: u64) -> Claim<'_> {
    if n != 0 {
        counter.fetch_add(n, Relaxed);
    }
    Claim(counter, n)
}

#[allow(dead_code)]
pub(crate) fn claim(n: u64) -> Claim<'static> {
    acquire(&PENDING, if enabled() { n } else { 0 })
}

pub(crate) fn pending() -> u64 {
    PENDING.load(Relaxed)
}

fn tier(used: u64, budget: u64) -> u32 {
    if budget == 0 {
        return 0;
    }
    match u128::from(used) * 100 / u128::from(budget) {
        0..=74 => 0,
        75..=84 => 1,
        85..=91 => 2,
        92..=95 => 3,
        _ => 4,
    }
}

fn step(old: u32, cool: u32, now: u32) -> (u32, u32) {
    if now >= old {
        (now, if now > 0 { 30 } else { 0 })
    } else if cool > 0 {
        (old, cool - 1)
    } else {
        (old - 1, 10)
    }
}

pub(crate) fn observe(f: Option<crate::cardmem::Figures>, extra: u64) {
    if !enabled() {
        return;
    }
    let Some(f) = f.filter(|f| f.budget != 0) else {
        TIER.store(0, Relaxed);
        return;
    };
    let projected = f.used.saturating_add(extra).saturating_add(pending());
    let (t, c) = step(
        TIER.load(Relaxed),
        COOL.load(Relaxed),
        tier(projected, f.budget),
    );
    TIER.store(t, Relaxed);
    COOL.store(c, Relaxed);
}

fn margin(budget: u64, t: u32) -> u64 {
    match t {
        0 | 1 => 0,
        2 => (budget / 64).min(160 * M),
        3 => (budget / 48).min(224 * M),
        _ => (budget / 32).min(320 * M),
    }
}

pub(crate) fn growth_margin(budget: u64) -> u64 {
    if enabled() { margin(budget, TIER.load(Relaxed)) } else { 0 }
}

#[allow(dead_code)]
pub(crate) fn spare(bytes: u64) -> u64 {
    if !enabled() {
        return bytes;
    }
    let t = TIER.load(Relaxed);
    if t >= 2 {
        0
    } else {
        bytes
            .saturating_sub(pending())
            .saturating_sub(u64::from(t) * 64 * M)
    }
}

fn cap(bound: u64, t: u32) -> u64 {
    bound.min([256, 224, 160, 96, 64][t as usize] * M)
}

#[allow(dead_code)]
pub(crate) fn upload(bound: u64) -> u64 {
    if enabled() { cap(bound, TIER.load(Relaxed)) } else { bound }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream6_tiers_and_budget_drop() {
        for (v, t) in [
            (74, 0),
            (75, 1),
            (84, 1),
            (85, 2),
            (91, 2),
            (92, 3),
            (95, 3),
            (96, 4),
            (120, 4),
        ] {
            assert_eq!(tier(v, 100), t);
        }
        assert_eq!(tier(80, 85), 3);
        assert_eq!(tier(u64::MAX, 1), 4);
        assert_eq!(tier(1, 0), 0);
    }

    #[test]
    fn stream6_recovery_is_gradual() {
        let mut x = step(0, 0, 4);
        for _ in 0..30 {
            x = step(x.0, x.1, 0);
        }
        assert_eq!(x, (4, 0));
        assert_eq!(step(4, 0, 0), (3, 10));
        assert_eq!(step(2, 10, 4), (4, 30));
    }

    #[test]
    fn stream6_no_increase_in_existing_bound() {
        for b in [6144, 8192, 12288] {
            for t in 1..=4 {
                assert!(margin(b * M, t) >= margin(b * M, t - 1));
                assert!(cap(256 * M, t) <= cap(256 * M, t - 1));
                assert_eq!(cap(32 * M, t), 32 * M);
            }
        }
    }

    #[test]
    fn stream6_overlapping_claims_refund() {
        let a = AtomicU64::new(0);
        let c = acquire(&a, 64 * M);
        std::thread::scope(|s| {
            s.spawn(|| {
                let _other = acquire(&a, 128 * M);
                assert_eq!(a.load(Relaxed), 192 * M);
            });
        });
        assert_eq!(a.load(Relaxed), 64 * M);
        drop(c);
        assert_eq!(a.load(Relaxed), 0);
    }
}

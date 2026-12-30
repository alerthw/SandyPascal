//! `LARP_MESH_DRAIN=<16-digit program hashes, comma-separated|all>[:n]`
//! (off by default): the graphics pipe is drained between the
//! direct mesh dispatches of the programs named (`crate::draw`'s
//! `State::dispatch_mesh`), so that at most `n` of them ([`EVERY`] if not
//! given) are in flight at once. What is drawn stays the same.
//!
//! Their indirect executions (`State::execute_indirect`'s) are drained before
//! too, each counted as the most records it may run. Inside one execution no
//! barrier can go: its records are in flight together, whatever `n` says
//! ([`before_indirect`] says how many that may be).
//!
//! A drain is one enhanced barrier ([`BARRIER`]), a global one: no texture
//! changes its layout, no target is touched. It is recorded right before a
//! dispatch, with everything for that one set. The layer records no D3D12
//! render pass and no bundle, the two places where it would not be allowed,
//! and does not start on a host without enhanced barriers.
//!
//! The dispatches are counted by host list, in the list's own state, and the
//! first one of a list is drained too: how many the list before it left in
//! flight is not known while lists are recorded side by side. Nothing but
//! these dispatches is counted: other draws may be in flight between.

use std::sync::LazyLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;

use crate::host::HostList;

/// The dispatches to a drain where the switch does not say: the value most of
/// the hang tests ran with.
const EVERY: u32 = 1;

/// The stages the barrier waits for, and those it holds back: both are the
/// ones before the rasterizer (the mesh stage is of these) and the pixel
/// stage. With the pixel stage alone after it a driver may let the next mesh
/// waves start and hold only their pixels back, which drains nothing.
const STAGES: D3D12_BARRIER_SYNC =
    D3D12_BARRIER_SYNC(D3D12_BARRIER_SYNC_VERTEX_SHADING.0 | D3D12_BARRIER_SYNC_PIXEL_SHADING.0);

/// Unordered access on both sides: a write after a write, which has to wait
/// whatever a driver makes of reads; and no target's access, whose caches
/// would be written back each time.
static BARRIER: D3D12_GLOBAL_BARRIER = D3D12_GLOBAL_BARRIER {
    SyncBefore: STAGES,
    SyncAfter: STAGES,
    AccessBefore: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
    AccessAfter: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
};

#[derive(Debug, PartialEq, Eq)]
struct Drain {
    programs: Vec<String>,
    every: u32,
}

impl Drain {
    /// The switch's value, and what of it is neither a hash nor a count.
    fn read(value: &str) -> (Option<Drain>, Vec<String>) {
        if matches!(value.trim().to_ascii_lowercase().as_str(), "0" | "off") {
            return (None, Vec::new());
        }
        let (list, count) = value
            .split_once(':')
            .map_or((value, None), |(list, n)| (list, Some(n.trim())));
        let words = list
            .split(',')
            .map(|w| w.trim().to_ascii_lowercase())
            .filter(|w| !w.is_empty());
        let (programs, mut other): (Vec<_>, Vec<_>) = words
            .partition(|w| w == "all" || w.len() == 16 && w.bytes().all(|b| b.is_ascii_hexdigit()));
        let every = count.map_or(EVERY, |n| {
            n.parse().ok().filter(|&n| n != 0).unwrap_or_else(|| {
                other.push(format!(":{n}"));
                EVERY
            })
        });
        (
            (!programs.is_empty()).then_some(Drain { programs, every }),
            other,
        )
    }

    fn has(&self, program: &str) -> bool {
        self.programs.iter().any(|p| p == "all" || p == program)
    }
}

static DRAIN: LazyLock<Option<Drain>> = LazyLock::new(|| {
    let (drain, other) = Drain::read(&std::env::var("LARP_MESH_DRAIN").ok()?);
    if !other.is_empty() {
        tracing::warn!(
            ?other,
            "mesh drain (LARP_MESH_DRAIN): neither a 16-digit hash nor a count from 1; left out"
        );
    }
    if let Some(d) = &drain {
        tracing::info!(
            programs = ?d.programs,
            most_in_flight = d.every,
            "mesh drain (LARP_MESH_DRAIN): these programs' mesh dispatches have the graphics pipe drained between them"
        );
    }
    drain
});

/// Whether the switch is set (one load of a set-once value); at the first
/// call, at the start, it is said.
#[inline]
pub(crate) fn on() -> bool {
    DRAIN.is_some()
}

/// Since the start: dispatches of the programs named, and drains.
static DISPATCHES: AtomicU64 = AtomicU64::new(0);
static DRAINS: AtomicU64 = AtomicU64::new(0);

/// Whether `records` dispatches of list `list` are drained before, and what
/// is to be kept for the next: `last` is the list of the dispatch before them
/// and the dispatches of it since its last drain.
fn step(last: (u64, u32), list: u64, every: u32, records: u32) -> (bool, (u64, u32)) {
    let out = last.1.saturating_add(records);
    if last.0 != list || out > every {
        (true, (list, records))
    } else {
        (false, (list, out))
    }
}

/// Right before a direct mesh dispatch of the programs `hashes` on `list`:
/// the drain if one is due. `last` goes with the list ([`step`]'s), so that
/// it stays right when another thread goes on recording it.
pub(crate) fn before<'a>(
    list: &HostList,
    last: &mut (u64, u32),
    hashes: impl Iterator<Item = &'a str>,
) {
    drain_before(list, last, hashes, 1);
}

/// Right before an indirect execution of at most `most` mesh dispatches: the
/// drain if one is due. They count as that many, whatever the count buffer
/// holds. No barrier goes between the records of one execution: with more
/// than one of them, that many may be in flight at once, whatever the switch
/// says. The number of the first execution is said once for each program (the
/// first 16).
pub(crate) fn before_indirect<'a>(
    list: &HostList,
    last: &mut (u64, u32),
    hashes: impl Iterator<Item = &'a str>,
    most: u32,
) {
    let Some(program) = drain_before(list, last, hashes, most.max(1)) else {
        return;
    };
    static SAID: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
    let Ok(mut said) = SAID.lock() else { return };
    if said.len() < 16 && !said.iter().any(|s| s == program) {
        said.push(program.to_owned());
        tracing::info!(
            program,
            most_in_one_execution = most,
            "mesh drain (LARP_MESH_DRAIN): this program's indirect executions are drained between them, not the records of one"
        );
    }
}

/// The drain before `records` dispatches if one is due, and the program named
/// that they are of. Said (INFO) at the first drain and at each tenfold.
fn drain_before<'a>(
    list: &HostList,
    last: &mut (u64, u32),
    mut hashes: impl Iterator<Item = &'a str>,
    records: u32,
) -> Option<&'a str> {
    let asked = DRAIN.as_ref()?;
    let program = hashes.find(|h| asked.has(h))?;
    let dispatches = DISPATCHES.fetch_add(1, Relaxed) + 1;
    let (due, kept) = step(*last, list.id(), asked.every, records);
    *last = kept;
    if !due {
        return Some(program);
    }
    drain(&list.list7);
    let drains = DRAINS.fetch_add(1, Relaxed) + 1;
    if tenfold(drains) {
        tracing::info!(
            drains,
            dispatches,
            program,
            "mesh drain (LARP_MESH_DRAIN): drained (said at the first and at each tenfold)"
        );
    }
    Some(program)
}

/// One drain, on an open graphics list outside any render pass.
fn drain(list: &ID3D12GraphicsCommandList7) {
    let group = D3D12_BARRIER_GROUP {
        Type: D3D12_BARRIER_TYPE_GLOBAL,
        NumBarriers: 1,
        Anonymous: D3D12_BARRIER_GROUP_0 {
            pGlobalBarriers: &raw const BARRIER,
        },
    };
    // SAFETY: the list is open (above); the barrier the group points at is
    // there for good.
    unsafe { list.Barrier(&[group]) };
}

fn tenfold(n: u64) -> bool {
    n.checked_ilog10().is_some_and(|p| n == 10u64.pow(p))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_is_a_list_and_a_count() {
        let asked = |programs: &[&str], every| {
            Some(Drain {
                programs: programs.iter().map(|p| p.to_string()).collect(),
                every,
            })
        };
        assert_eq!(Drain::read(""), (None, vec![]));
        assert_eq!(
            Drain::read("38AD582F523FD7CF"),
            (asked(&["38ad582f523fd7cf"], EVERY), vec![])
        );
        assert_eq!(
            Drain::read("38ad582f523fd7cf, 0123456789abcdef:1"),
            (asked(&["38ad582f523fd7cf", "0123456789abcdef"], 1), vec![])
        );
        assert_eq!(Drain::read("all : 32 "), (asked(&["all"], 32), vec![]));
        // Off is said by nobody.
        assert_eq!(Drain::read("0"), (None, vec![]));
        assert_eq!(Drain::read(" Off "), (None, vec![]));
        // What is neither is said; with no program left there is no drain.
        assert_eq!(
            Drain::read("38ad582f523fd7cf,on:0"),
            (
                asked(&["38ad582f523fd7cf"], EVERY),
                vec!["on".to_string(), ":0".to_string()]
            )
        );
        assert_eq!(Drain::read("on:4"), (None, vec!["on".to_string()]));
        let (some, _) = Drain::read("38ad582f523fd7cf");
        assert!(
            some.as_ref()
                .is_some_and(|d| d.has("38ad582f523fd7cf") && !d.has("0123456789abcdef"))
        );
    }

    #[test]
    fn no_more_than_n_dispatches_go_without_a_drain() {
        for every in [1, 3, 8] {
            let (mut last, mut since) = ((0, 0), 0);
            // Lists of every length, one after the other.
            for list in 1..=20u64 {
                for _ in 0..list {
                    let (due, kept) = step(last, list, every, 1);
                    (last, since) = (kept, if due { 1 } else { since + 1 });
                    assert!(since <= every);
                }
            }
        }
        // Drained before the first, then before each n-th after it.
        let mut last = (0, 0);
        let drained: Vec<bool> = (0..7)
            .map(|_| {
                let (due, kept) = step(last, 5, 3, 1);
                last = kept;
                due
            })
            .collect();
        assert_eq!(drained, [true, false, false, true, false, false, true]);
    }

    /// An indirect execution counts as the most records it may run: more than
    /// `n` are drained before, and so is whatever follows them.
    #[test]
    fn an_indirect_execution_counts_as_its_records() {
        let drained = |every: u32, records: &[u32]| -> Vec<bool> {
            let mut last = (0, 0);
            let one = |&r: &u32| {
                let (due, kept) = step(last, 7, every, r);
                last = kept;
                due
            };
            records.iter().map(one).collect()
        };
        assert_eq!(drained(1, &[1, 64, 1, 1]), [true, true, true, true]);
        assert_eq!(
            drained(8, &[5, 3, 1, 64, 1, 7, 1]),
            [true, false, true, true, true, false, true]
        );
        assert_eq!(drained(8, &[u32::MAX, u32::MAX, 1]), [true, true, true]);
    }

    #[test]
    fn the_barrier_waits_for_pixels_and_holds_the_mesh_stage() {
        for sync in [BARRIER.SyncBefore.0, BARRIER.SyncAfter.0] {
            assert_eq!(
                sync,
                D3D12_BARRIER_SYNC_VERTEX_SHADING.0 | D3D12_BARRIER_SYNC_PIXEL_SHADING.0
            );
        }
        assert_eq!(BARRIER.AccessBefore, D3D12_BARRIER_ACCESS_UNORDERED_ACCESS);
        assert_eq!(BARRIER.AccessAfter, D3D12_BARRIER_ACCESS_UNORDERED_ACCESS);
    }

    #[test]
    fn the_first_and_each_tenfold_are_said() {
        assert_eq!(
            (0..=1000).filter(|&n| tenfold(n)).collect::<Vec<_>>(),
            [1, 10, 100, 1000]
        );
    }
}

//! Helpers for the heap buffer views pass (`crate::draw`'s `heap_buffers`).
//!
//! The pass runs once a frame under one lock, and every other thread that
//! records a draw with a shader that picks buffers from the heap by index
//! waits for it. When the title writes thousands of buffer views at once
//! (a weapon raised: its model and the arms'), the pass makes each of them
//! in turn, about 0.35 ms apiece: 2,522 of them held every translating
//! thread for a second in one capture.
//!
//! [`premake`] makes the named slots ahead of the pass's own loop on a few
//! threads of ours that stay (a thread that makes views keeps state of its
//! own that is never let go, `crate::descriptor::stage`'s `MINE`, so the
//! threads are made once), with the pass's thread taking its share. The
//! pass's loop then finds them made. It changes nothing the pass decides:
//! the same slots are made the same way, before the loop rather than in
//! it, and the pass still publishes its frame only after its own loop.
//!
//! `LARP_HEAP_PASS_HELPERS=0` turns it off; a number sets the threads.
//!
//! VODKA pull request #4651 by VGLALALA (GPL-3.0-or-later); here a quarter of
//! the processor's threads help, not half.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

/// Below this many named slots the pass makes them itself.
pub(crate) const MIN_SLOTS: usize = 64;
/// Slots a thread takes at a time.
const CHUNK: usize = 8;

/// One pass's slots to make, for the helpers and the pass's thread.
struct Job {
    /// `*const crate::descriptor::Heap`, live until [`premake`] returns.
    heap: usize,
    /// `*const crate::descriptor::host::HostHeap`, as long.
    host: usize,
    slots: Box<[u32]>,
    /// The next slot not yet taken.
    next: AtomicUsize,
    /// Slots made (or passed over): the job is over at `slots.len()`.
    done: AtomicUsize,
}

/// Ensures `done` is credited even if a chunk unwinds, so [`premake`] cannot
/// deadlock waiting for a panicked helper.
struct ChunkDone<'a> {
    job: &'a Job,
    count: usize,
}

impl Drop for ChunkDone<'_> {
    fn drop(&mut self) {
        if self.job.done.fetch_add(self.count, Ordering::AcqRel) + self.count
            == self.job.slots.len()
        {
            let pool = pool();
            let _g = pool.lock.lock().unwrap_or_else(|e| e.into_inner());
            pool.finished.notify_all();
        }
    }
}

impl Job {
    /// Takes chunks and makes their slots until none is left.
    fn work(&self) {
        loop {
            let start = self.next.fetch_add(CHUNK, Ordering::AcqRel);
            if start >= self.slots.len() {
                return;
            }
            let end = (start + CHUNK).min(self.slots.len());
            let _done = ChunkDone { job: self, count: end - start };
            // SAFETY: `premake` keeps both alive until `done` reaches the
            // slots' count, and this chunk, taken below it, is not counted
            // in `done` until `_done` drops.
            let (heap, host) = unsafe {
                (
                    &*(self.heap as *const crate::descriptor::Heap),
                    &*(self.host as *const crate::descriptor::host::HostHeap),
                )
            };
            for &index in &self.slots[start..end] {
                // Made as the pass's loop would make it; the loop asks
                // again and takes what is made (a held slot is held then
                // too).
                if let Some(handle) = heap.handle(index) {
                    let _ = host.mirror_for_heap_pass_entry(index, handle);
                }
            }
        }
    }
}

struct Pool {
    lock: Mutex<Option<Arc<Job>>>,
    /// A job was put up.
    posted: Condvar,
    /// A job's last slot was made.
    finished: Condvar,
    threads: usize,
}

fn parse_helpers(asked: Option<&str>, cpus: usize) -> usize {
    match asked.map(str::trim) {
        Some(v)
            if v == "0"
                || v.eq_ignore_ascii_case("off")
                || v.eq_ignore_ascii_case("false")
                || v.eq_ignore_ascii_case("no") =>
        {
            0
        }
        Some(n) if n.parse::<usize>().is_ok() => n.parse::<usize>().unwrap_or(0).min(16),
        // A quarter of the threads: while driving, six cores are full already.
        _ => (cpus / 4).clamp(2, 6),
    }
}

fn helpers() -> usize {
    static N: OnceLock<usize> = OnceLock::new();
    *N.get_or_init(|| {
        let asked = std::env::var("LARP_HEAP_PASS_HELPERS").ok();
        let cpus = std::thread::available_parallelism().map_or(8, |n| n.get());
        parse_helpers(asked.as_deref(), cpus)
    })
}

fn pool() -> &'static Pool {
    static POOL: OnceLock<Pool> = OnceLock::new();
    POOL.get_or_init(|| {
        let threads = helpers();
        tracing::info!(
            threads,
            "heap buffer views pass: helper threads (LARP_HEAP_PASS_HELPERS)"
        );
        Pool {
            lock: Mutex::new(None),
            posted: Condvar::new(),
            finished: Condvar::new(),
            threads,
        }
    })
}

fn start_helpers() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        for n in 0..pool().threads {
            let spawned =
                std::thread::Builder::new().name(format!("heap pass helper {n}")).spawn(|| {
                    larp_tracy::thread_name("heap pass helper");
                    crate::host::disable_thread_power_throttling();
                    let pool = pool();
                    let mut raised = false;
                    loop {
                        let job = {
                            let mut g = pool.lock.lock().unwrap_or_else(|e| e.into_inner());
                            loop {
                                if let Some(job) = g.as_ref()
                                    && job.next.load(Ordering::Acquire) < job.slots.len()
                                {
                                    break job.clone();
                                }
                                g = pool.posted.wait(g).unwrap_or_else(|e| e.into_inner());
                            }
                        };
                        let _zone = larp_tracy::zone!("heap pass helper: make slots");
                        // The pass ends with the last slot: one taken by a
                        // thread that then loses its processor holds up all.
                        crate::list::helps_awaited(&mut raised);
                        job.work();
                    }
                });
            if let Err(e) = spawned {
                tracing::warn!(
                    error = %e,
                    "heap buffer views pass: a helper thread could not start"
                );
            }
        }
    });
}

/// Makes the buffer views of `slots` of `host` (the host side of `heap`)
/// on the helpers and this thread, and returns once all are made.
pub(crate) fn premake(
    heap: &crate::descriptor::Heap,
    host: &crate::descriptor::host::HostHeap,
    slots: &[u32],
) {
    if slots.len() < MIN_SLOTS || helpers() == 0 {
        return;
    }
    let _zone = larp_tracy::zone!("draw: heap pass premake", "{} slots", slots.len());
    start_helpers();
    let pool = pool();
    let job = Arc::new(Job {
        heap: std::ptr::from_ref(heap) as usize,
        host: std::ptr::from_ref(host) as usize,
        slots: slots.into(),
        next: AtomicUsize::new(0),
        done: AtomicUsize::new(0),
    });
    {
        let mut g = pool.lock.lock().unwrap_or_else(|e| e.into_inner());
        *g = Some(job.clone());
        pool.posted.notify_all();
    }
    job.work();
    let mut g = pool.lock.lock().unwrap_or_else(|e| e.into_inner());
    while job.done.load(Ordering::Acquire) < job.slots.len() {
        g = pool
            .finished
            .wait_timeout(g, std::time::Duration::from_millis(2))
            .unwrap_or_else(|e| e.into_inner())
            .0;
    }
    // Taken down under the lock: a helper looking for work sees none.
    *g = None;
}

#[cfg(test)]
mod tests {
    use super::parse_helpers;

    #[test]
    fn parse_helpers_defaults_and_overrides() {
        assert_eq!(parse_helpers(None, 2), 2);
        assert_eq!(parse_helpers(None, 4), 2);
        assert_eq!(parse_helpers(None, 8), 2);
        assert_eq!(parse_helpers(None, 12), 3);
        assert_eq!(parse_helpers(None, 32), 6);

        assert_eq!(parse_helpers(Some("0"), 16), 0);
        assert_eq!(parse_helpers(Some(" 0 "), 16), 0);
        assert_eq!(parse_helpers(Some("off"), 16), 0);
        assert_eq!(parse_helpers(Some("OFF"), 16), 0);
        assert_eq!(parse_helpers(Some("false"), 16), 0);
        assert_eq!(parse_helpers(Some("no"), 16), 0);

        assert_eq!(parse_helpers(Some("1"), 16), 1);
        assert_eq!(parse_helpers(Some("8"), 16), 8);
        assert_eq!(parse_helpers(Some("99"), 16), 16);
        assert_eq!(parse_helpers(Some("auto"), 8), 2);
    }
}

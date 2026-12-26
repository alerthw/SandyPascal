//! A/B control is local to the CPU runtime. Never set shader environment keys.
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

static ACTIVE: AtomicBool = AtomicBool::new(true);

pub(crate) static CLAIMS: AtomicU64 = AtomicU64::new(0);
pub(crate) static SCANNED: AtomicU64 = AtomicU64::new(0);
pub(crate) static MESH_FLUSH: AtomicU64 = AtomicU64::new(0);
pub(crate) static MESH_CAPACITY: AtomicU64 = AtomicU64::new(0);
pub(crate) static BINDS: AtomicU64 = AtomicU64::new(0);
pub(crate) static BIND_US: AtomicU64 = AtomicU64::new(0);
pub(crate) static BIND_PRE_US: AtomicU64 = AtomicU64::new(0);
pub(crate) static BIND_TABLES_US: AtomicU64 = AtomicU64::new(0);
pub(crate) static BIND_UD_US: AtomicU64 = AtomicU64::new(0);
pub(crate) static BIND_VIEWS_US: AtomicU64 = AtomicU64::new(0);
pub(crate) static BIND_SAMPLES: AtomicU64 = AtomicU64::new(0);
pub(crate) static TILE_SPARSE_US: AtomicU64 = AtomicU64::new(0);
pub(crate) static TILE_POOL_US: AtomicU64 = AtomicU64::new(0);
pub(crate) static TILE_SIG_US: AtomicU64 = AtomicU64::new(0);
pub(crate) static TBL_FAST: AtomicU64 = AtomicU64::new(0);
pub(crate) static TBL_OWN_HIT: AtomicU64 = AtomicU64::new(0);
pub(crate) static TBL_STAND: AtomicU64 = AtomicU64::new(0);
pub(crate) static TBL_BUILT: AtomicU64 = AtomicU64::new(0);
/// 1-in-16 stream-sampled Thin CPU breakdown (microseconds across sampled streams):
/// [0]=draw/dispatch/indirect, [1]=dispatch_mesh, [2]=barriers/sync,
/// [3]=roots/pipeline/state, [4]=reset/close/upload, [5]=copies/clears/other.
pub(crate) static THIN_PROF_US: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
/// 1-in-16 sampled `flush_mesh_batch` CPU microseconds.
pub(crate) static MESH_FLUSH_US: AtomicU64 = AtomicU64::new(0);
pub static DSP: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

#[inline]
pub fn active() -> bool { ACTIVE.load(Relaxed) }

// Four blocks of four full reports. Discard the first interval after a change.
#[cfg(test)]
fn phase(step: usize) -> bool { matches!(step, 4..=11 | 16..) }

pub static XMA_READS: AtomicU64 = AtomicU64::new(0);
pub static XMA_DRAINED: AtomicU64 = AtomicU64::new(0);
pub static XMA_BUSY: AtomicU64 = AtomicU64::new(0);

pub(crate) fn process_us() -> Option<u64> {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetCurrentProcess() -> *mut std::ffi::c_void;
            fn GetProcessTimes(p: *mut std::ffi::c_void, a: *mut u64, b: *mut u64, k: *mut u64, u: *mut u64) -> i32;
        }
        let (mut a, mut b, mut k, mut u) = (0, 0, 0, 0);
        // SAFETY: pseudo-handle for this process, four disjoint 8-byte FILETIME outputs.
        (unsafe { GetProcessTimes(GetCurrentProcess(), &mut a, &mut b, &mut k, &mut u) } != 0)
            .then_some((k + u) / 10)
    }

fn process_percent() -> f64 {
    static PREV: std::sync::Mutex<Option<(std::time::Instant, u64)>> = std::sync::Mutex::new(None);
    let Some(us) = process_us() else { return -1.0; };
    let now = std::time::Instant::now();
    let Some((at, last)) = PREV.lock().unwrap_or_else(|e| e.into_inner()).replace((now, us)) else { return -1.0; };
    let Ok(n) = std::thread::available_parallelism() else { return -1.0; };
    us.saturating_sub(last) as f64 / (now.duration_since(at).as_secs_f64().max(0.001) * n.get() as f64 * 10000.0)
}

#[cfg(test)]
fn overloaded(previous: bool, cpu: f64) -> bool {
    previous && cpu >= 94.0
}

#[test]
fn hybrid16_guard_requires_two_full_hot_intervals() {
    assert!(!overloaded(false, 99.0));
    assert!(!overloaded(true, -1.0));
    assert!(!overloaded(true, 93.0));
    assert!(overloaded(true, 94.0));
}

pub(crate) fn report(draws: f64, frames: f64, ms: f64) {
    let cpu = process_percent();
    let active = active();
    let eligible = draws >= 2200.;
    let step = 17usize;
    let [jobs, late, over, queue_us, lock_us, run_us, chained, delayed] =
        std::array::from_fn(|i| DSP[i].swap(0, Relaxed));
    let take = |v: &AtomicU64| v.swap(0, Relaxed);
    let xma_reads = take(&XMA_READS);
    let xma_drained = take(&XMA_DRAINED);
    let bind_samples = take(&BIND_SAMPLES);
    let tp: [u64; 6] = std::array::from_fn(|i| take(&THIN_PROF_US[i]));
    let mf_us = take(&MESH_FLUSH_US);
    let f = frames.max(1.0);
    let thin_ms = |us: u64| us as f64 * 16.0 / 1000.0 / f;
    tracing::info!(active, step, eligible, draws, frames, last_second_ms = ms, cpu,
        xma_reads, xma_drained, xma_busy = take(&XMA_BUSY), jobs, late, over, queue_us, lock_us,
        run_us, chained, delayed, claims = take(&CLAIMS), scanned = take(&SCANNED),
        mesh_flush = take(&MESH_FLUSH), mesh_capacity = take(&MESH_CAPACITY),
        spans = take(&SPANS), binds_approx = take(&BINDS), bind_us = take(&BIND_US), bind_samples,
        bind_pre_us = take(&BIND_PRE_US), bind_tables_us = take(&BIND_TABLES_US),
        bind_ud_us = take(&BIND_UD_US), bind_views_us = take(&BIND_VIEWS_US),
        tile_sig_us = take(&TILE_SIG_US), tile_sparse_us = take(&TILE_SPARSE_US),
        tile_pool_us = take(&TILE_POOL_US),
        tbl_fast = take(&TBL_FAST), tbl_own_hit = take(&TBL_OWN_HIT),
        tbl_stand = take(&TBL_STAND), tbl_built = take(&TBL_BUILT),
        thin_draw_ms = thin_ms(tp[0]), thin_mesh_ms = thin_ms(tp[1]), thin_bar_ms = thin_ms(tp[2]),
        thin_state_ms = thin_ms(tp[3]), thin_rc_ms = thin_ms(tp[4]), thin_other_ms = thin_ms(tp[5]),
        mesh_flush_ms = thin_ms(mf_us),
        "Hybrid16 window");
    crate::hybrid18::report(draws, cpu, jobs, over, xma_reads, xma_drained);
}

#[test]
fn hybrid16_schedule_returns_to_optimized() {
    assert_eq!((0..16).map(|i| if phase(i) { 'B' } else { 'A' }).collect::<String>(),
        "AAAABBBBBBBBAAAA");
    assert!(phase(16) && phase(usize::MAX));
}

pub(crate) static SPANS: AtomicU64 = AtomicU64::new(0);

pub(crate) struct BindSample {
    phase_at: std::time::Instant,
    phase: usize,
    buckets: [u64; 4],
}
impl BindSample {
    #[inline]
    pub(crate) fn mark(&mut self, next: usize) {
        let now = std::time::Instant::now();
        self.buckets[self.phase] += now.duration_since(self.phase_at).as_nanos() as u64;
        self.phase_at = now;
        self.phase = next.min(3);
    }
}
impl Drop for BindSample {
    fn drop(&mut self) {
        self.buckets[self.phase] += self.phase_at.elapsed().as_nanos() as u64;
        let [pre, tables, ud, views] = self.buckets;
        let total = pre + tables + ud + views;
        BIND_PRE_US.fetch_add(pre / 1000, Relaxed);
        BIND_TABLES_US.fetch_add(tables / 1000, Relaxed);
        BIND_UD_US.fetch_add(ud / 1000, Relaxed);
        BIND_VIEWS_US.fetch_add(views / 1000, Relaxed);
        BIND_US.fetch_add(total / 1000, Relaxed);
        BIND_SAMPLES.fetch_add(1, Relaxed);
    }
}

#[inline]
pub(crate) fn sample_bind() -> Option<BindSample> {
    thread_local! { static N: std::cell::Cell<u8> = const { std::cell::Cell::new(0) }; }
    let n = N.get().wrapping_add(1);
    N.set(n);
    if n != 0 { return None; }
    BINDS.fetch_add(256, Relaxed);
    Some(BindSample { phase_at: std::time::Instant::now(), phase: 0, buckets: [0; 4] })
}

#[inline]
pub(crate) fn sample_thin_stream() -> bool {
    thread_local! { static S: std::cell::Cell<u8> = const { std::cell::Cell::new(0) }; }
    let n = S.get().wrapping_add(1);
    S.set(n);
    (n & 0x0F) == 0
}

#[inline]
pub(crate) fn add_thin_prof(ns: [u64; 6]) {
    for i in 0..6 {
        let us = ns[i] / 1000;
        if us != 0 {
            THIN_PROF_US[i].fetch_add(us, Relaxed);
        }
    }
}

#[inline]
pub(crate) fn sample_mesh_flush() -> Option<std::time::Instant> {
    thread_local! { static M: std::cell::Cell<u8> = const { std::cell::Cell::new(0) }; }
    let n = M.get().wrapping_add(1);
    M.set(n);
    ((n & 0x0F) == 0).then(std::time::Instant::now)
}

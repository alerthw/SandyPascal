//! B changes scheduling and CPU work only. All modes preserve resource lifetimes.
use std::sync::{
    LazyLock, Mutex, OnceLock,
    atomic::{AtomicU64, Ordering::Relaxed},
};
use std::time::Instant;
static EXPLICIT_ON: OnceLock<bool> = OnceLock::new();
pub(crate) fn on() -> bool {
    *EXPLICIT_ON.get_or_init(|| {
        matches!(std::env::var("SP_H18").as_deref().map(str::trim), Ok("1" | "on" | "true"))
    })
}
pub(crate) static COPY_WAIT: AtomicU64 = AtomicU64::new(0);
pub(crate) static COPY_MAX: AtomicU64 = AtomicU64::new(0);
pub(crate) static FG_US: AtomicU64 = AtomicU64::new(0);
pub(crate) static FG_N: AtomicU64 = AtomicU64::new(0);
pub(crate) static RASTER: AtomicU64 = AtomicU64::new(0);
pub(crate) static MESH: AtomicU64 = AtomicU64::new(0);
pub(crate) static EARLY: AtomicU64 = AtomicU64::new(0);
pub(crate) static SAVED: AtomicU64 = AtomicU64::new(0);
pub(crate) static LATE: AtomicU64 = AtomicU64::new(0);
pub(crate) static DROPS: AtomicU64 = AtomicU64::new(0);
pub(crate) static TARDY: AtomicU64 = AtomicU64::new(0);
pub(crate) static HEAP: AtomicU64 = AtomicU64::new(0);
const ORDER: [bool; 8] = [false, true, true, false, true, false, false, true];
fn candidate(i: usize) -> bool {
    ORDER[i / 4 % 8]
}
#[derive(Default, Clone, Copy)]
struct Row {
    draws: f64,
    mesh: f64,
    ms: f64,
    cpu: f64,
    p95: u32,
    p99: u32,
    frames: u64,
    slow: u64,
    severe: u64,
    jobs: u64,
    over: u64,
    reads: u64,
    drained: u64,
    late: u64,
    drops: u64,
}
#[derive(Default)]
struct Trial {
    rows: Vec<Row>,
    times: Vec<u32>,
    start: Option<Instant>,
    warm: usize,
    halted: bool,
    accepted: bool,
    cpu: Option<(Instant, u64)>,
    system: Option<(u64, u64)>,
    peak: f64,
    last_os: f64,
    last_proc: f64,
    hot: bool,
    mixed: bool,
}
static STATE: LazyLock<Mutex<Trial>> = LazyLock::new(Default::default);
fn system_time() -> Option<(u64, u64)> {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetSystemTimes(i: *mut u64, k: *mut u64, u: *mut u64) -> i32;
        }
        let (mut i, mut k, mut u) = (0, 0, 0);
        // SAFETY: FILETIME contains two DWORDs. These aligned buffers live for the call.
        if unsafe { GetSystemTimes(&mut i, &mut k, &mut u) } != 0 {
            return Some((i, k + u));
        }
    }
    None
}
impl Trial {
    fn stop(&mut self, reason: &str) {
        if !self.halted {
            tracing::warn!(reason, peak = self.peak, "Hybrid18 guard");
        }
        self.halted = true;
        self.accepted = false;
    }
}
fn too_hot(peak: f64, hot: bool) -> bool {
    peak >= 95. || (hot && peak >= 92.)
}
pub(crate) fn frame(dt: u32, now: Instant) {
    let mut t = STATE.lock().unwrap_or_else(|e| e.into_inner());
    t.times.push(dt);
    if t.cpu
        .is_some_and(|(at, _)| now.saturating_duration_since(at).as_secs_f64() < 1.)
    {
        return;
    }
    let (Some(us), Some(sys), Ok(n)) = (
        super::hybrid16::process_us(),
        system_time(),
        std::thread::available_parallelism(),
    ) else {
        t.stop("CPU counters unavailable");
        return;
    };
    let last = t.system.replace(sys);
    if let (Some((at, old)), Some((idle, total))) = (t.cpu.replace((now, us)), last) {
        let proc = us.saturating_sub(old) as f64
            / (now.saturating_duration_since(at).as_secs_f64().max(0.001)
                * n.get() as f64
                * 10000.);
        let os = 100.
            * (1. - sys.0.saturating_sub(idle) as f64 / sys.1.saturating_sub(total).max(1) as f64);
        let peak = proc.max(os);
        crate::list::sample_pressure(proc, os, false);
        t.last_proc = proc;
        t.last_os = os;
        t.peak = t.peak.max(peak);
        t.hot = peak >= 92.;
    }
}
fn med(mut v: Vec<f64>) -> f64 {
    v.sort_unstable_by(f64::total_cmp);
    if v.is_empty() {
        return 0.;
    }
    (v[(v.len() - 1) / 2] + v[v.len() / 2]) * 0.5
}
// Maximum-cardinality matching, preferring close scenes. Each row used at most once.
fn pairs(r: &[Row]) -> Vec<(usize, usize)> {
    fn visit(
        i: usize,
        adj: &[Vec<usize>],
        matched: &mut [Option<usize>],
        seen: &mut [bool],
    ) -> bool {
        for &j in &adj[i] {
            if std::mem::replace(&mut seen[j], true) {
                continue;
            }
            if matched[j].is_none_or(|old| visit(old, adj, matched, seen)) {
                matched[j] = Some(i);
                return true;
            }
        }
        false
    }
    let mut adj = vec![vec![]; r.len()];
    let mut matched = vec![None; r.len()];
    for (i, a) in r.iter().enumerate() {
        if i % 4 == 0 || candidate(i) || a.mesh <= 0. {
            continue;
        }
        let mut options = vec![];
        for (j, b) in r.iter().enumerate() {
            if j % 4 == 0
                || !candidate(j)
                || j / 32 != i / 32
                || b.mesh <= 0.
                || (a.draws >= 5000.) != (b.draws >= 5000.)
            {
                continue;
            }
            let delta = (a.draws / b.draws - 1.)
                .abs()
                .max((a.mesh / b.mesh - 1.).abs());
            if delta <= 0.05 {
                options.push((delta, i.abs_diff(j), j))
            }
        }
        options.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        adj[i] = options.iter().map(|x| x.2).collect();
        visit(i, &adj, &mut matched, &mut vec![false; r.len()]);
    }
    matched
        .into_iter()
        .enumerate()
        .filter_map(|(j, i)| i.map(|i| (i, j)))
        .collect()
}
fn verdict(rows: &[Row]) -> bool {
    let p = pairs(rows);
    let mid = |f: fn(Row, Row) -> f64| med(p.iter().map(|&(i, j)| f(rows[i], rows[j])).collect());
    let gain = mid(|a, b| 1000. / b.ms - 1000. / a.ms);
    let cpu = mid(|_, b| b.cpu);
    let delta = mid(|a, b| b.cpu - a.cpu);
    let tail = mid(|a, b| b.p99 as f64 / a.p99.max(1) as f64);
    let p95 = mid(|a, b| b.p95 as f64 / a.p95.max(1) as f64);
    let mut totals = [[0u64; 9]; 2];
    let mut groups = std::collections::BTreeMap::<usize, Vec<f64>>::new();
    let mut heavy = vec![];
    let mut tail_blocks = std::collections::BTreeMap::<usize, Vec<f64>>::new();
    let mut dense_tails = vec![];
    for &(i, j) in &p {
        let (a, b) = (rows[i], rows[j]);
        let g = 1000. / b.ms - 1000. / a.ms;
        let tail_ratio = b.p99 as f64 / a.p99.max(1) as f64;
        tail_blocks.entry(j / 4).or_default().push(tail_ratio);
        if a.draws >= 5000. {
            dense_tails.push(tail_ratio);
            heavy.push(g)
        }
        groups.entry(j / 4).or_default().push(g);
        for (t, s) in totals.iter_mut().zip([a, b]) {
            for (v, n) in t.iter_mut().zip([
                s.frames, s.slow, s.severe, s.jobs, s.over, s.reads, s.drained, s.late, s.drops,
            ]) {
                *v += n
            }
        }
    }
    let [a, b] = totals;
    let wins = groups.values().filter(|g| med(g.to_vec()) > 0.).count();
    let blocks = groups.len();
    let dense = heavy.len();
    let dense_gain = med(heavy);
    let steady = groups.keys().all(|k| {
        med(p
            .iter()
            .filter(|(_, j)| j / 4 != *k)
            .map(|&(i, j)| 1000. / rows[j].ms - 1000. / rows[i].ms)
            .collect())
            > 0.
    });
    let smooth = [1, 2, 7, 8].into_iter().all(|k| b[k] * a[0] <= a[k] * b[0]);
    let audio = a[3] > 0
        && b[3] > 0
        && b[4] == 0
        && a[5] >= 10000
        && b[5] >= 10000
        && b[6] as f64 / b[5] as f64 <= a[6] as f64 / a[5] as f64 + 0.002;
    // A separate win for driving: substantially tighter tails at no loss
    // of base FPS. Require the improvement in at least 3/4 of matched blocks.
    let smoother = tail_blocks
        .values()
        .filter(|g| med(g.to_vec()) <= 0.95)
        .count();
    let smooth_win = gain >= 0.
        && dense_gain >= 0.
        && tail <= 0.90
        && p95 <= 0.95
        && med(dense_tails) <= 0.95
        && smoother * 4 >= blocks * 3
        && groups.keys().all(|k| {
            med(p
                .iter()
                .filter(|(_, j)| j / 4 != *k)
                .map(|&(i, j)| 1000. / rows[j].ms - 1000. / rows[i].ms)
                .collect())
                >= 0.
        });
    let speed_win = wins * 4 >= blocks * 3 && steady && gain >= 5. && dense_gain >= 5.;
    let accept = p.len() >= 12
        && dense >= 6
        && blocks >= 4
        && (speed_win || smooth_win)
        && cpu <= 85.
        && delta <= 2.
        && p95 <= 1.
        && tail <= 1.
        && smooth
        && audio;
    tracing::info!(
        accept,
        pairs = p.len(),
        dense,
        blocks,
        wins,
        smoother,
        smooth_win,
        speed_win,
        gain,
        dense_gain,
        cpu,
        delta,
        p95,
        tail,
        smooth,
        audio,
        "Hybrid18 decision"
    );
    accept
}

pub(crate) fn report(draws: f64, cpu: f64, jobs: u64, over: u64, reads: u64, drained: u64) {
    let mut t = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let mode = on();
    let step = t.rows.len();
    let mixed = std::mem::take(&mut t.mixed);
    let peak = std::mem::take(&mut t.peak);
    t.times.sort_unstable();
    let frames = t.times.len() as u64;
    let total = t.times.iter().map(|&v| u64::from(v)).sum::<u64>();
    let ms = total as f64 / 1000. / frames.max(1) as f64;
    let pct = |p: usize| {
        t.times
            .get((t.times.len() * p).div_ceil(100).saturating_sub(1))
            .copied()
            .unwrap_or(0)
    };
    let (p95, p99) = (pct(95), pct(99));
    let slow = t.times.iter().filter(|&&v| v > 100000).count() as u64;
    let severe = t.times.iter().filter(|&&v| v > 150000).count() as u64;
    t.times.clear();
    let mesh = MESH.load(Relaxed) as f64 / 1000.;
    let late = LATE.swap(0, Relaxed);
    let drops = DROPS.swap(0, Relaxed);
    let eligible = draws >= 3000.
        && mesh > 0.
        && cpu >= 0.
        && !mixed
        && (4500000..=7000000).contains(&total)
        && !crate::pipeline::startup_active();
    let os_cpu = t.last_os;
    let os_gap = (t.last_os - t.last_proc).max(0.0);
    let warm = t.warm;
    tracing::info!(
        mode,
        step,
        warm,
        mixed,
        eligible,
        frames,
        draws,
        mesh,
        ms,
        p95,
        p99,
        slow,
        severe,
        cpu,
        os_cpu,
        os_gap,
        peak,
        jobs,
        over,
        reads,
        drained,
        late,
        drops,
        tardy = TARDY.swap(0, Relaxed),
        early = EARLY.swap(0, Relaxed),
        saved = SAVED.swap(0, Relaxed),
        heap = HEAP.swap(0, Relaxed),
        writer_us = COPY_WAIT.swap(0, Relaxed),
        writer_max = COPY_MAX.swap(0, Relaxed),
        raster = RASTER.swap(0, Relaxed),
        fg_us = FG_US.swap(0, Relaxed),
        fg_samples = FG_N.swap(0, Relaxed),
        "Hybrid18 window"
    );
    if over > 0 {
        crate::list::sample_pressure(cpu, peak, true);
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn guards() {
        assert!(too_hot(95., false) && too_hot(92., true));
        assert!(!too_hot(91., true) && !too_hot(92., false));
    }
    #[test]
    fn gates() {
        let r: Vec<_> = (0..32)
            .map(|i| Row {
                draws: 5500.,
                mesh: 3000.,
                ms: if candidate(i) { 48. } else { 70. },
                frames: 80,
                cpu: 80.,
                jobs: 1200,
                reads: 3000,
                p95: 80000,
                p99: 95000,
                ..Default::default()
            })
            .collect();
        assert!(verdict(&r));
        for k in 0..9 {
            let mut bad = r.clone();
            for (i, s) in bad.iter_mut().enumerate().filter(|(i, _)| candidate(*i)) {
                match k {
                    0 => s.cpu = 83.,
                    1 => s.over = 1,
                    2 => s.p99 += 5000,
                    3 => s.mesh = 2000.,
                    4 => s.ms = 69.,
                    5 => s.drops = 1,
                    6 => s.drained = 100,
                    7 => s.slow = 1,
                    _ => s.draws += i as f64 + 1000.,
                }
            }
            assert!(!verdict(&bad));
        }
        assert!(!verdict(&r[..16]));
        let mut even = r.clone();
        for (i, s) in even.iter_mut().enumerate() {
            s.ms = 70.;
            if candidate(i) {
                s.p95 = 74000;
                s.p99 = 80000;
            }
        }
        assert!(verdict(&even));
        for (i, s) in even.iter_mut().enumerate() {
            if candidate(i) {
                s.ms = 71.;
            }
        }
        assert!(!verdict(&even));
    }
}

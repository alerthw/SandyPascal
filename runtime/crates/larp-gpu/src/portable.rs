//! Optional process-local counters. No file access or allocation on the frame path.
use std::{
    path::PathBuf,
    sync::{
        OnceLock,
        atomic::{
            AtomicU64 as A,
            Ordering::{Acquire, Relaxed, Release},
        },
    },
    time::{Duration, Instant},
};
static START: OnceLock<Instant> = OnceLock::new();
static FRAMES: A = A::new(0);
static OUTPUT: A = A::new(0);
static TIMES: [A; 512] = [const { A::new(0) }; 512];
static MENU: A = A::new(0);
static MISSION: A = A::new(0);
pub fn mission(active: bool) {
    MISSION.store(now() << 1 | u64::from(active), Relaxed);
}
static TICK: A = A::new(0);
static BUSY: A = A::new(u64::MAX);
static WORK: A = A::new(0);
fn now() -> u64 {
    START
        .get()
        .map_or(0, |t| t.elapsed().as_micros() as u64 + 1)
}
pub fn world_tick() {
    TICK.store(now(), Relaxed);
}
pub fn menu(reason: Option<&str>) {
    let code = match reason {
        Some("frontend") => 1,
        Some("map") => 2,
        Some("shop_menu") => 5,
        Some("modal") => 6,
        Some("extra_pause") => 3,
        Some("menu_pause" | "user_pause" | "sys_pause" | "pause_menu") => 3,
        Some("no_local_player") => 4,
        _ => 0,
    };
    MENU.store(now() << 8 | code, Relaxed);
}
pub(crate) fn frame() {
    let t = now();
    if t == 0 {
        return;
    }
    let i = FRAMES.load(Relaxed);
    TIMES[i as usize % 512].store(t, Relaxed);
    FRAMES.store(i + 1, Release);
}
pub(crate) fn shown(n: u64) {
    OUTPUT.fetch_add(n, Relaxed);
}
pub(crate) fn busy(value: f64) {
    if value.is_finite() {
        BUSY.store(value.to_bits(), Relaxed);
    }
}
pub(crate) fn progress(done: u64, total: u64) {
    WORK.store(done << 32 | total, Relaxed);
}
fn low(samples: &mut [u64]) -> Option<f64> {
    if samples.len() < 100 {
        return None;
    }
    samples.sort_unstable();
    let n = samples.len().div_ceil(100);
    let sum: u64 = samples.iter().rev().take(n).sum();
    (sum > 0).then(|| 1e6 * n as f64 / sum as f64)
}
fn usage() -> (u64, u64) {
    use windows_sys::Win32::{
        Foundation::FILETIME,
        System::{
            ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
            Threading::{GetCurrentProcess, GetProcessTimes},
        },
    };
    // SAFETY: the kernel fills local structures with their declared sizes.
    unsafe {
        let mut f = [FILETIME::default(); 4];
        let [a, b, c, d] = &mut f;
        GetProcessTimes(GetCurrentProcess(), a, b, c, d);
        let ticks = |v: &FILETIME| (u64::from(v.dwHighDateTime) << 32) | u64::from(v.dwLowDateTime);
        let mut m = PROCESS_MEMORY_COUNTERS::default();
        K32GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut m,
            std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        );
        ((ticks(c) + ticks(d)) / 10, (m.WorkingSetSize >> 20) as u64)
    }
}
fn num(v: Option<f64>) -> String {
    v.filter(|x| x.is_finite())
        .map_or_else(|| "null".into(), |n| format!("{n:.2}"))
}
pub fn start() {
    let Some(path) = std::env::var_os("SP_TELEMETRY").map(PathBuf::from) else {
        return;
    };
    if START.set(Instant::now()).is_err() {
        return;
    }
    let _=std::thread::Builder::new().name("sp-status".into()).spawn(move||{
        let pid=std::process::id();let engines=GpuUsage::new(pid);
        let threads=std::thread::available_parallelism().map_or(1,usize::from) as f64;
        let tmp=path.with_extension(format!("{pid}.tmp"));
        let(mut last,mut base,mut shown,mut cpu)=(now(),0,0,usage().0);
        let mut pdh_tick: u32 = 0;
        let mut last_engine = String::from("null");
        loop {
            std::thread::sleep(Duration::from_secs(2));
            let t=now();let dt=(t-last) as f64;
            let n=FRAMES.load(Acquire);let o=OUTPUT.load(Relaxed);
            let mut spans:Vec<_>=(n.saturating_sub(512)+1..n).filter_map(|i|{
                let a=TIMES[(i-1)as usize%512].load(Relaxed);
                let b=TIMES[i as usize%512].load(Relaxed);
                b.checked_sub(a).filter(|&x|x>0)
            }).collect();
            let p=WORK.load(Relaxed);let (done,total)=(p>>32,p&0xffff_ffff);
            let m=MENU.load(Relaxed);let tick=TICK.load(Relaxed);
            let flag=MISSION.load(Relaxed);
            let active=flag>0 && t.saturating_sub(flag>>1)<3_000_000;
            let mission=if !active{"null"}else if flag&1==1{"true"}else{"false"};
            let stage=match if t.saturating_sub(m>>8)<3_000_000 {m&255}else{0}{
                1=>"Меню",2=>"Карта",3=>"Пауза",4=>"Нет игрока",5=>"Магазин",6=>"Диалог",
                _ if done<total && tick==0=>"Компиляция PSO",
                _ if active && flag&1==1=>"Миссия",
                _ if tick!=0 && t.saturating_sub(tick)<3_000_000=>"В игре",
                _ if n==0=>"Запуск",_=>"Активно"
            };
            let (used,ram)=usage();
            let cpu_pct=(100.0*used.saturating_sub(cpu) as f64/dt/threads).min(100.0);
            if pdh_tick.is_multiple_of(4) {
                last_engine = num(engines.as_ref().and_then(GpuUsage::read));
            }
            pdh_tick = pdh_tick.wrapping_add(1);
            let engine = last_engine.as_str();
            let gpu=num(Some(f64::from_bits(BUSY.swap(u64::MAX,Relaxed))));
            let vram=num(crate::host::host().and_then(|h|h.video_memory()).map(|m|(m[1]>>20)as f64));
            let fps=num((n>base).then(||(n-base)as f64*1e6/dt));
            let display=num((o>shown).then(||(o-shown)as f64*1e6/dt));
            let ms=num((n>base).then(||dt/1000.0/(n-base)as f64));
            let lows=num(if n>base{low(&mut spans)}else{None});
            let data=format!(r#"{{"schema":1,"pid":{pid},"stage":"{stage}","on_mission":{mission},"native_fps":{fps},"display_fps":{display},"ms":{ms},"low":{lows},"cpu":{cpu_pct:.1},"gpu":{engine},"queue":{gpu},"ram":{ram},"vram":{vram},"done":{done},"total":{total}}}"#);
            if std::fs::write(&tmp,data).is_ok(){let _=std::fs::rename(&tmp,&path);}
            (last,base,shown,cpu)=(t,n,o,used);
        }
    });
}
#[test]
fn tail_is_slowest_one_percent() {
    let mut s = [10000; 200];
    s[0] = 40000;
    s[1] = 60000;
    assert_eq!(low(&mut s), Some(20.0));
    assert_eq!(low(&mut s[..99]), None);
}

use windows_sys::Win32::System::Performance::*;
struct GpuUsage(PDH_HQUERY, PDH_HCOUNTER, String);
impl Drop for GpuUsage {
    fn drop(&mut self) {
        // SAFETY: one owned query on the sampling thread, counter closed with it.
        unsafe {
            PdhCloseQuery(self.0);
        }
    }
}
impl GpuUsage {
    fn new(pid: u32) -> Option<Self> {
        let luid = std::env::var("SP_LUID").ok()?;
        let (a, b) = luid.split_once(',')?;
        let hi = a.parse::<i32>().ok()? as u32;
        let lo = b.parse::<u32>().ok()?;
        let prefix = format!("pid_{pid}_luid_0x{hi:08x}_0x{lo:08x}_");
        let path: Vec<u16> = r"\GPU Engine(*)\Utilization Percentage"
            .encode_utf16()
            .chain([0])
            .collect();
        // SAFETY: null-terminated path and valid out handles for a process-local query.
        unsafe {
            let mut q = std::mem::zeroed();
            if PdhOpenQueryW(std::ptr::null(), 0, &mut q) != 0 {
                return None;
            }
            let mut usage = Self(q, std::mem::zeroed(), prefix);
            if PdhAddEnglishCounterW(q, path.as_ptr(), 0, &mut usage.1) != 0 {
                return None;
            }
            PdhCollectQueryData(q);
            Some(usage)
        }
    }
    fn read(&self) -> Option<f64> {
        let (mut bytes, mut count) = (0, 0);
        // SAFETY: storage rounded up to PDH item alignment, and names are read only
        // while PDH's output buffer lives. Ignore samples resized between calls.
        unsafe {
            if PdhCollectQueryData(self.0) != 0
                || PdhGetFormattedCounterArrayW(
                    self.1,
                    PDH_FMT_DOUBLE,
                    &mut bytes,
                    &mut count,
                    std::ptr::null_mut(),
                ) != PDH_MORE_DATA
                || bytes > 4194304
            {
                return None;
            }
            let mut buf = vec![
                PDH_FMT_COUNTERVALUE_ITEM_W::default();
                (bytes as usize)
                    .div_ceil(std::mem::size_of::<PDH_FMT_COUNTERVALUE_ITEM_W>())
            ];
            if PdhGetFormattedCounterArrayW(
                self.1,
                PDH_FMT_DOUBLE,
                &mut bytes,
                &mut count,
                buf.as_mut_ptr(),
            ) != 0
            {
                return None;
            }
            let mut best: Option<f64> = None;
            for item in buf.iter().take(count as usize) {
                if item.szName.is_null() || item.FmtValue.CStatus > 1 {
                    continue;
                }
                let mut len = 0;
                while *item.szName.add(len) != 0 {
                    len += 1
                }
                let name = String::from_utf16_lossy(std::slice::from_raw_parts(item.szName, len));
                if name.to_ascii_lowercase().starts_with(&self.2) {
                    let n = item.FmtValue.Anonymous.doubleValue;
                    if n.is_finite() {
                        best = Some(best.unwrap_or(0.).max(n));
                    }
                }
            }
            best
        }
    }
}

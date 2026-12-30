//! What reaches the screen, and when (`LARP_LOG_SCREEN=1`).
//!
//! The frame times that are counted here and in every overlay are those at
//! which frames are handed to the window. Whether the screen showed a
//! picture, and from when, only the system knows: it counts the presents it
//! has shown. A thread asks it more often than the screen is refreshed, and
//! each second the log has a line of what was handed over:
//!
//! `screen: g@81234.5 r-3.1 d+0.2 s81250.3 | o@81262.0 r-30.6 d+0.1 s81283.7 t81170.2 | ...`
//!
//! `g` a generated picture, `o` a frame's own with frame generation, `p`
//! one presented as it is; `@` when its present was called, in milliseconds
//! since the start of the log's clock; `r` when the card was done with it
//! and `d` when it was due, both from there; `s` the refresh that showed it,
//! `s-` where none did; `t` when the game tick it shows began.

use std::collections::VecDeque;
use std::fmt::Write;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Dxgi::{DXGI_FRAME_STATISTICS, IDXGISwapChain3};
use windows_sys::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Generated,
    Own,
    Plain,
}

/// A picture that was handed to the window.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Picture {
    pub kind: Kind,
    /// When its present was called.
    pub entered: Instant,
    /// When the card was done with it and when it was due, where known.
    pub ready: Option<Instant>,
    pub due: Option<Instant>,
    /// When the game tick it shows began.
    pub tick: Option<Instant>,
}

pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_LOG_SCREEN").is_ok_and(|v| !matches!(v.trim(), "" | "0")))
}

/// Pictures wait this long for the word that they were shown.
const WAITS: f64 = 700.0;

/// A picture by the swap chain's count of its present; when it was shown.
struct Entry {
    count: u32,
    picture: Picture,
    shown: Option<f64>,
}

static BOOK: Mutex<VecDeque<Entry>> = Mutex::new(VecDeque::new());

fn book() -> std::sync::MutexGuard<'static, VecDeque<Entry>> {
    BOOK.lock().unwrap_or_else(|e| e.into_inner())
}

/// The present of `picture` was called and accepted.
pub(crate) fn handed(swap_chain: &IDXGISwapChain3, picture: Picture) {
    if !on() {
        return;
    }
    // SAFETY: a live swap chain.
    let Ok(count) = (unsafe { swap_chain.GetLastPresentCount() }) else { return };
    book().push_back(Entry { count, picture, shown: None });
    static WATCHER: OnceLock<()> = OnceLock::new();
    WATCHER.get_or_init(|| {
        let chain = Chain(swap_chain.clone());
        let watcher = std::thread::Builder::new().name("larp-screen".into()).spawn(move || watch(&chain));
        if let Err(e) = watcher {
            tracing::warn!(error = %e, "no thread for LARP_LOG_SCREEN");
        }
    });
}

/// For a test: the pictures written down since this was last called, each
/// with when it was shown.
#[cfg(test)]
pub(crate) fn told() -> Vec<(Picture, Option<Instant>)> {
    std::mem::take(&mut TOLD.lock().unwrap())
}

#[cfg(test)]
static TOLD: Mutex<Vec<(Picture, Option<Instant>)>> = Mutex::new(Vec::new());

struct Chain(IDXGISwapChain3);
// SAFETY: only used with the host's present lock held.
unsafe impl Send for Chain {}

/// The two clocks at one moment.
struct Clock {
    start: Instant,
    counter: i64,
    per_ms: f64,
}

impl Clock {
    fn now() -> Clock {
        let (mut counter, mut frequency) = (0, 0);
        // SAFETY: plain queries into two values (which always succeed).
        unsafe {
            QueryPerformanceFrequency(&mut frequency);
            QueryPerformanceCounter(&mut counter);
        }
        Clock { start: Instant::now(), counter, per_ms: frequency.max(1) as f64 / 1000.0 }
    }

    /// Milliseconds since the start; before it below 0.
    fn of(&self, at: Instant) -> f64 {
        match at.checked_duration_since(self.start) {
            Some(since) => since.as_secs_f64() * 1000.0,
            None => (self.start - at).as_secs_f64() * -1000.0,
        }
    }

    fn of_counter(&self, counter: i64) -> f64 {
        (counter - self.counter) as f64 / self.per_ms
    }
}

fn watch(chain: &Chain) {
    let Some(host) = crate::host::host() else { return };
    let clock = Clock::now();
    let (mut last, mut said) = (None, Instant::now());
    // The refresh's length in ms, from the system's own counts.
    let mut refresh = Refresh::default();
    tracing::info!(clock_ms = clock.of(Instant::now()), "screen: what is shown is written down (LARP_LOG_SCREEN)");
    loop {
        let mut stats = DXGI_FRAME_STATISTICS::default();
        let asked = {
            let _guard = host.present_lock.lock().unwrap_or_else(|e| e.into_inner());
            // SAFETY: a live swap chain and a struct to fill.
            unsafe { chain.0.GetFrameStatistics(&mut stats) }
        };
        if asked.is_ok() && stats.SyncQPCTime != 0 {
            let at = clock.of_counter(stats.SyncQPCTime);
            refresh.saw(stats.SyncRefreshCount, at);
            if last != Some(stats.PresentCount) {
                last = Some(stats.PresentCount);
                let behind = stats.PresentRefreshCount.wrapping_sub(stats.SyncRefreshCount) as i32;
                let shown = at + f64::from(behind) * refresh.ms;
                if let Some(entry) = book().iter_mut().find(|e| e.count == stats.PresentCount) {
                    entry.shown = Some(shown);
                }
            }
        }
        if said.elapsed() >= Duration::from_secs(1) {
            said = Instant::now();
            let old = clock.of(said) - WAITS;
            let mut line = String::new();
            let mut book = book();
            while let Some(entry) = book.pop_front_if(|e| clock.of(e.picture.entered) < old) {
                write(&mut line, &entry, |at| clock.of(at));
                #[cfg(test)]
                TOLD.lock().unwrap().push((
                    entry.picture,
                    entry.shown.map(|ms| clock.start + Duration::from_secs_f64(ms.max(0.0) / 1000.0)),
                ));
            }
            drop(book);
            if !line.is_empty() {
                tracing::info!("screen: {line}");
            }
        }
        std::thread::sleep(Duration::from_millis(3));
    }
}

/// How long a refresh of the screen is.
struct Refresh {
    ms: f64,
    first: Option<(u32, f64)>,
}

impl Default for Refresh {
    fn default() -> Self {
        Refresh { ms: 1000.0 / 60.0, first: None }
    }
}

impl Refresh {
    fn saw(&mut self, count: u32, at: f64) {
        let Some((first, from)) = self.first else {
            self.first = Some((count, at));
            return;
        };
        let counts = count.wrapping_sub(first);
        if counts > 1 << 24 || at < from {
            self.first = Some((count, at));
        } else if counts >= 30 {
            let ms = (at - from) / f64::from(counts);
            if (1.0..100.0).contains(&ms) {
                self.ms = ms;
            }
        }
    }
}

fn write(line: &mut String, entry: &Entry, of: impl Fn(Instant) -> f64) {
    let picture = &entry.picture;
    let entered = of(picture.entered);
    let kind = match picture.kind {
        Kind::Generated => 'g',
        Kind::Own => 'o',
        Kind::Plain => 'p',
    };
    if !line.is_empty() {
        line.push_str(" | ");
    }
    let _ = write!(line, "{kind}@{entered:.1}");
    if let Some(ready) = picture.ready {
        let _ = write!(line, " r{:+.1}", of(ready) - entered);
    }
    if let Some(due) = picture.due {
        let _ = write!(line, " d{:+.1}", of(due) - entered);
    }
    match entry.shown {
        Some(at) => {
            let _ = write!(line, " s{at:.1}");
        }
        None => line.push_str(" s-"),
    }
    if let Some(tick) = picture.tick {
        let _ = write!(line, " t{:.1}", of(tick));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_is_written_with_what_is_known_of_it() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let of = |i: Instant| (i - start).as_secs_f64() * 1000.0;
        let mut line = String::new();
        let picture = Picture { kind: Kind::Generated, entered: at(100), ready: Some(at(96)), due: Some(at(101)), tick: None };
        write(&mut line, &Entry { count: 1, picture, shown: Some(116.7) }, of);
        let picture = Picture { kind: Kind::Plain, entered: at(150), ready: None, due: None, tick: Some(at(20)) };
        write(&mut line, &Entry { count: 2, picture, shown: None }, of);
        assert_eq!(line, "g@100.0 r-4.0 d+1.0 s116.7 | p@150.0 s- t20.0");
    }

    #[test]
    fn a_refresh_is_measured_over_many() {
        let mut refresh = Refresh::default();
        refresh.saw(1000, 5.0);
        refresh.saw(1010, 172.0);
        assert_eq!(refresh.ms, 1000.0 / 60.0);
        refresh.saw(1100, 5.0 + 100.0 * 16.683);
        assert!((refresh.ms - 16.683).abs() < 1e-9);
        // A count that starts anew (another screen).
        refresh.saw(3, 2000.0);
        assert_eq!(refresh.first, Some((3, 2000.0)));
        assert!((refresh.ms - 16.683).abs() < 1e-9);
    }
}

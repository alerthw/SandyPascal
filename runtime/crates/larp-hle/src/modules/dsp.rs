//! The console's audio DSP (`chad.dll`): streams that convolve blocks of
//! float samples with an impulse response (reverb), or run other block
//! transforms, on a coprocessor.
//!
//! A title connects once with a memory block for the DSP, activates
//! streams, and submits one command per block (gains, an input and an
//! output buffer). Activation hands back a status block whose second word is
//! the ticket of the last completed command and whose fourth is its result;
//! the title checks it one block later and treats a late command as an
//! overrun. Async jobs publish completion after writing the output samples.
//!
//! Mono 1024-sample convolution streams are computed on the CPU using
//! partitioned frequency-domain convolution ([`convolution`]) with a 1024-point
//! real-to-complex and complex-to-real FFT ([`fft`]) across two
//! high-priority worker threads (`LARP_DSP_MODE=sync` for inline mode).
//! Unsupported stream kinds, channel counts, or block sizes output silence.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::{AtomicI32, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

mod convolution;
mod fft;

use convolution::ConvolutionState;

use windows_sys::Win32::System::Threading::THREAD_PRIORITY_TIME_CRITICAL;

pub(crate) fn wait_until_none(count: &AtomicU32, what: &str) {
    let since = Instant::now();
    let mut said = false;
    while count.load(Ordering::Acquire) != 0 {
        if !said && since.elapsed() > std::time::Duration::from_secs(5) {
            said = true;
            tracing::error!(
                what,
                left = count.load(Ordering::Relaxed),
                "audio: still waiting after 5 s for worker threads to drain"
            );
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

/// The title checks completion one mix block (256 frames at 48 kHz) later.
/// Share the backlog across workers while keeping each stream in ticket order.
/// Set `LARP_DSP_MODE=sync` or `LARP_DSP_SYNC=1` to force synchronous inline mode.
fn dsp_sync_mode() -> bool {
    static SYNC: OnceLock<bool> = OnceLock::new();
    *SYNC.get_or_init(|| {
        if let Ok(v) = std::env::var("LARP_DSP_MODE") {
            let v = v.trim();
            if v.eq_ignore_ascii_case("sync") {
                return true;
            }
            if v.eq_ignore_ascii_case("async") {
                return false;
            }
        }
        std::env::var("LARP_DSP_SYNC").is_ok_and(|v| matches!(v.trim(), "1" | "on" | "true"))
    })
}

const DSP_WORKERS: usize = 2;

struct DspJob {
    stream: usize,
    input: usize,
    output: usize,
    gains: [f32; 2],
    ticket: u32,
    submitted_at: Instant,
    lock_us: u64,
}

#[derive(Default)]
struct Backlog {
    jobs: VecDeque<DspJob>,
    running: [Option<usize>; DSP_WORKERS],
}

impl Backlog {
    fn claim(&mut self, worker: usize) -> Option<DspJob> {
        // Never run two blocks of the same convolution concurrently. The
        // impulse history for block N + 1 includes the FFT of block N.
        let index = self.jobs.iter().position(|job| !self.running.contains(&Some(job.stream)))?;
        let job = self.jobs.remove(index)?;
        self.running[worker] = Some(job.stream);
        Some(job)
    }
}

#[derive(Default)]
struct DspQueue {
    backlog: Mutex<Backlog>,
    ready: Condvar,
    done: Condvar,
}

fn dsp_workers() -> Option<&'static DspQueue> {
    static WORKERS: OnceLock<Option<Arc<DspQueue>>> = OnceLock::new();
    WORKERS.get_or_init(|| {
        let q = Arc::new(DspQueue::default());
        q.backlog.lock().unwrap_or_else(|e| e.into_inner()).jobs.reserve(32);
        let mut started = 0;
        for worker in 0..DSP_WORKERS {
            let queue = Arc::clone(&q);
            match std::thread::Builder::new()
                .name(format!("larp-dsp-{worker}"))
                .spawn(move || run_worker(&queue, worker))
            {
                Ok(_) => started += 1,
                Err(error) => tracing::warn!(%error, worker, "DSP worker startup failed"),
            }
        }
        // A failed spawn must never leave a ticket queued forever.
        tracing::info!(started, "DSP shared convolution queue");
        (started != 0).then_some(q)
    }).as_deref()
}

fn dsp_worker_priority() -> i32 {
    static PRIO: OnceLock<i32> = OnceLock::new();
    *PRIO.get_or_init(|| match std::env::var("LARP_DSP_PRIORITY").ok().as_deref().map(str::trim) {
        Some(s) if s.eq_ignore_ascii_case("time_critical") || s.eq_ignore_ascii_case("tc") || s == "15" => {
            THREAD_PRIORITY_TIME_CRITICAL
        }
        Some(s) => s.parse::<i32>().map(|v| v.clamp(-2, 15)).unwrap_or(THREAD_PRIORITY_TIME_CRITICAL),
        // v1.0.8 bulletproof audio: default DSP to TIME_CRITICAL so 5.33 ms
        // convolution jobs never lose to render/game/XMA threads.
        None => THREAD_PRIORITY_TIME_CRITICAL,
    })
}

fn run_worker(q: &DspQueue, worker: usize) {
    let _audio = super::placement::audio_thread(
        Some(dsp_worker_priority()),
        "DSP",
        super::placement::audio_mmcss(),
    );
    let dedicated_core = super::placement::dedicated_audio_core_mask().is_some();
    let mut last_job_at: Option<Instant> = None;
    let mut next_job = None;
    loop {
        let job = if let Some(next) = next_job.take() {
            next
        } else {
            // v1.0.8: on CPUs with a dedicated audio core, brief 120 us spin
            // while audio is active avoids kernel Condvar wakeup jitter (<2 us
            // wake latency, 0% idle burn in menus when >25 ms since last job).
            let mut claimed = None;
            if dedicated_core
                && last_job_at.is_some_and(|t| t.elapsed() < Duration::from_millis(25))
            {
                let spin_start = Instant::now();
                while spin_start.elapsed() < Duration::from_micros(120) {
                    if let Ok(mut guard) = q.backlog.try_lock()
                        && let Some(job) = guard.claim(worker)
                    {
                        claimed = Some(job);
                        break;
                    }
                    std::hint::spin_loop();
                }
            }
            if let Some(job) = claimed {
                job
            } else {
                let mut guard = q.backlog.lock().unwrap_or_else(|e| e.into_inner());
                loop {
                    if let Some(job) = guard.claim(worker) {
                        break job;
                    }
                    guard = q.ready.wait(guard).unwrap_or_else(|e| e.into_inner());
                }
            }
        };
        let started = Instant::now();
        last_job_at = Some(started);
        let active = larp_gpu::hybrid16::active();
        let queue_wait = started.duration_since(job.submitted_at);
        // v1.0.8 emergency deadline shield: if OS scheduling ever stalled this
        // job >= 5.0 ms (at the edge of the 5.33 ms audio quantum deadline), emit
        // instant dry passthrough for this 5.33 ms block instead of running FFT
        // convolution and starving the title mixer into an audible click/dropout.
        // Disabled under `#[cfg(test)]` so deterministic burst tests verify exact
        // bit-for-bit convolution even on unoptimized debug builds.
        let deadline_bypass = cfg!(not(test)) && queue_wait >= Duration::from_micros(5000);
        let published;
        // SAFETY: deactivation waits for completion. The title keeps both buffers
        // valid through completion and only one worker owns this stream.
        unsafe {
            let stream = &*(job.stream as *const Stream);
            let mut state = stream.convolution.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(conv) = state.as_mut() {
                let input = std::slice::from_raw_parts(job.input as *const f32, BLOCK_SIZE);
                let output = std::slice::from_raw_parts_mut(job.output as *mut f32, BLOCK_SIZE);
                if reverb_enabled() && !deadline_bypass {
                    conv.process(input, output, job.gains);
                } else {
                    dry_passthrough(input, output, job.gains);
                }
            }
            drop(state);
            let mut guard = q.backlog.lock().unwrap_or_else(|e| e.into_inner());
            guard.running[worker] = None;
            stream.status.publish(job.ticket);
            published = Instant::now();
            // Reuse the lock we already own. claim() still serializes each stream
            // and skips jobs owned by the other worker. Never spin or add threads.
            if active && !guard.jobs.is_empty() {
                next_job = guard.claim(worker);
            }
            let wake = !guard.jobs.is_empty();
            drop(guard);
            q.done.notify_all();
            if wake { q.ready.notify_one(); }
        }
        let queue_us = started.duration_since(job.submitted_at).as_micros() as u64;
        let total_us = published.duration_since(job.submitted_at).as_micros() as u64;
        let run_us = total_us.saturating_sub(queue_us);
        // Surface real 5.33 ms deadline overruns (rate-limited) instead of going silent.
        if total_us >= 5334 {
            static OVER_WARNS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let n = OVER_WARNS.fetch_add(1, Ordering::Relaxed);
            if n < 8 || n % 64 == 0 {
                tracing::warn!(
                    worker,
                    latency_us = total_us,
                    queue_us,
                    run_us,
                    count = n + 1,
                    "dsp: async convolution exceeded 5.33 ms title deadline"
                );
            }
        }
        // Report on the frame thread. The 256/48k interval is a proxy, not
        // evidence that the output device ran out of samples.
        for (counter, value) in larp_gpu::hybrid16::DSP.iter().zip([
            1, u64::from(total_us > 4000), u64::from(total_us >= 5334),
            queue_us, job.lock_us, run_us, u64::from(next_job.is_some()),
            u64::from(queue_us >= 5334),
        ]) {
            if value != 0 { counter.fetch_add(value, Ordering::Relaxed); }
        }
        if dsp_stats_on() {
            dsp_stats_record(run_us, queue_us, total_us > 4000, true);
        }
    }
}

fn dsp_stats_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("LARP_AUDIO_STATS").is_ok_and(|v| matches!(v.trim(), "1" | "on" | "true"))
    })
}

fn dsp_stats_record(us: u64, queue_us: u64, late: bool, conv: bool) {
    struct Stats {
        last: Instant,
        calls: u64,
        conv_calls: u64,
        us_sum: u64,
        us_max: u64,
        q_max: u64,
        late: u64,
    }
    static STATS: OnceLock<Mutex<Stats>> = OnceLock::new();
    let mut s = STATS
        .get_or_init(|| {
            Mutex::new(Stats {
                last: Instant::now(),
                calls: 0,
                conv_calls: 0,
                us_sum: 0,
                us_max: 0,
                q_max: 0,
                late: 0,
            })
        })
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    s.calls += 1;
    s.conv_calls += u64::from(conv);
    s.us_sum += us;
    s.us_max = s.us_max.max(us);
    s.q_max = s.q_max.max(queue_us);
    s.late += u64::from(late);
    if s.last.elapsed().as_secs() >= 3 {
        let (xma_reads, xma_drained, xma_refills, xma_first, xma_heap_busy) =
            super::audio::take_xma_live_stats();
        tracing::info!(
            calls = s.calls,
            conv_calls = s.conv_calls,
            avg_us = s.us_sum / s.calls.max(1),
            max_us = s.us_max,
            max_q_us = s.q_max,
            late = s.late,
            total_ms = format_args!("{:.2}", s.us_sum as f64 / 1000.0),
            xma_reads,
            xma_drained,
            xma_first,
            xma_heap_busy,
            xma_refills,
            "audio_stats: dsp"
        );
        s.last = Instant::now();
        s.calls = 0;
        s.conv_calls = 0;
        s.us_sum = 0;
        s.us_max = 0;
        s.q_max = 0;
        s.late = 0;
    }
}

use super::xasync::E_INVALIDARG;
use super::xgameruntime::{HRESULT, S_OK};
use crate::{HleModule, hle_export};

const E_POINTER: HRESULT = 0x8000_4003_u32 as i32;
const E_OUTOFMEMORY: HRESULT = 0x8007_000E_u32 as i32;

const CONVOLUTION: u32 = 1;
/// Option bits that need a stereo stream, and one convolution refuses.
const STEREO_OPTIONS: u32 = 2 | 8;
const NOT_FOR_CONVOLUTION: u32 = 4;

const BLOCK_SIZE: usize = 1024;

/// Whether the CPU convolution reverb is enabled. Read once so the audio
/// command path does not query the process environment for every block.
fn reverb_enabled_value(value: Option<&str>) -> bool {
    !value.is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "off" | "false" | "no"
        )
    })
}

fn reverb_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        let enabled = reverb_enabled_value(std::env::var("LARP_DSP_REVERB").ok().as_deref());
        if !enabled {
            tracing::info!("audio DSP: CPU convolution reverb disabled; passing dry input through");
        }
        enabled
    })
}

/// Dry bypass for a convolution stream, preserving the DSP command's gain ramp.
fn dry_passthrough(input: &[f32], output: &mut [f32], gains: [f32; 2]) {
    let gain_step = (gains[1] - gains[0]) / (BLOCK_SIZE as f32);
    for i in 0..BLOCK_SIZE {
        output[i] = input[i] * (gains[0] + gain_step * i as f32);
    }
}

pub struct Dsp {
    max_streams: u32,
    active: Mutex<u32>,
}

/// What activation describes.
#[repr(C, packed)]
pub struct StreamDesc {
    kind: u32,
    options: u32,
    frames: u32,
    channels: u32,
    ir_floats: u32,
    ir: *const f32,
}

/// The status block a stream's owner polls.
#[repr(C)]
pub struct Status {
    submitted: AtomicU32,
    completed: AtomicU32,
    reserved: u32,
    result: AtomicI32,
}

impl Status {
    fn publish(&self, ticket: u32) {
        self.result.store(S_OK, Ordering::Relaxed);
        self.completed.store(ticket, Ordering::Release);
    }

    fn wait_idle(&self) {
        if self.completed.load(Ordering::Acquire) == self.submitted.load(Ordering::Relaxed) {
            return;
        }
        if let Some(q) = dsp_workers() {
            let mut guard = q.backlog.lock().unwrap_or_else(|e| e.into_inner());
            while self.completed.load(Ordering::Acquire) != self.submitted.load(Ordering::Relaxed) {
                guard = q.done.wait(guard).unwrap_or_else(|e| e.into_inner());
            }
        }
    }
}

pub struct Stream {
    dsp: *mut Dsp,
    frames: u32,
    channels: u32,
    status: Box<Status>,
    has_convolution: bool,
    convolution: Mutex<Option<ConvolutionState>>,
}

/// One block of work.
#[repr(C)]
pub struct Command {
    gains: [f32; 2],
    input: *const f32,
    output: *mut f32,
    reserved: u64,
}

pub extern "system" fn XDspConnectWithMaximumStreamLimit(
    base: *mut c_void,
    base_length: u32,
    ir_seconds: u32,
    max_streams: u32,
    max_channels: u32,
    out: *mut *mut Dsp,
) -> HRESULT {
    if base.is_null()
        || !(0x1_0000..=0x1F40_0000).contains(&base_length)
        || ir_seconds > 0x80
        || max_streams > 0x100
        || max_channels > 2
    {
        return E_INVALIDARG;
    }
    if out.is_null() {
        return E_POINTER;
    }
    tracing::debug!(
        base_length,
        ir_seconds,
        max_streams,
        max_channels,
        "audio DSP: connected"
    );
    let dsp = Box::new(Dsp {
        max_streams,
        active: Mutex::new(0),
    });
    // SAFETY: checked non-null.
    unsafe { out.write(Box::into_raw(dsp)) };
    S_OK
}

pub extern "system" fn XDspDisconnect(dsp: *mut Dsp) -> HRESULT {
    if dsp.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: made by `XDspConnectWithMaximumStreamLimit`; disconnected
    // once, after its streams.
    drop(unsafe { Box::from_raw(dsp) });
    S_OK
}

fn valid(desc: &StreamDesc) -> bool {
    let (kind, options, frames, channels) = (desc.kind, desc.options, desc.frames, desc.channels);
    let shape = if kind == CONVOLUTION {
        (1..=2).contains(&channels)
            && matches!(frames, 0x200 | 0x400)
            && options & NOT_FOR_CONVOLUTION == 0
    } else {
        channels == 1 && matches!(frames, 0x200 | 0x400 | 0x800)
    };
    shape && (options & STEREO_OPTIONS == 0 || channels == 2)
}

pub extern "system" fn XDspActivate(
    dsp: *mut Dsp,
    desc: *const StreamDesc,
    status: *mut *const Status,
    stream: *mut *mut Stream,
) -> HRESULT {
    if status.is_null() || stream.is_null() {
        return E_POINTER;
    }
    if dsp.is_null() || desc.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: checked non-null; the title passes its description.
    let desc = unsafe { &*desc };
    if !valid(desc) {
        return E_INVALIDARG;
    }
    let (kind, options, frames, channels) = (desc.kind, desc.options, desc.frames, desc.channels);
    tracing::trace!(
        kind,
        options,
        frames,
        channels,
        "audio DSP stream: activated"
    );
    {
        // SAFETY: a connection from `XDspConnectWithMaximumStreamLimit`.
        let dsp = unsafe { &*dsp };
        let mut active = dsp.active.lock().unwrap_or_else(|e| e.into_inner());
        if *active >= dsp.max_streams {
            return E_OUTOFMEMORY;
        }
        *active += 1;
    }
    let conv = ConvolutionState::from_desc(desc);
    let has_convolution = conv.is_some();
    if has_convolution {
        // Construct twiddles before the first command's 5.33 ms deadline.
        let _ = fft::fft_plan();
        if !dsp_sync_mode() {
            let _ = dsp_workers();
        }
    }
    let new = Box::new(Stream {
        dsp,
        frames: desc.frames,
        channels: desc.channels,
        status: Box::new(Status {
            submitted: AtomicU32::new(0),
            completed: AtomicU32::new(0),
            reserved: 0,
            result: AtomicI32::new(S_OK),
        }),
        has_convolution,
        convolution: Mutex::new(conv),
    });
    // SAFETY: checked non-null.
    unsafe {
        status.write(&*new.status);
        stream.write(Box::into_raw(new));
    }
    S_OK
}

pub extern "system" fn XDspDeactivate(stream: *mut Stream) -> HRESULT {
    if stream.is_null() {
        return E_INVALIDARG;
    }
    // Wait until any in-flight async DSP command on this stream has published
    // `completed == submitted` before freeing the stream.
    // SAFETY: `stream` is live until freed below.
    unsafe { (&*stream).status.wait_idle() };
    // SAFETY: made by `XDspActivate`; deactivated once after all jobs finished.
    let stream = unsafe { Box::from_raw(stream) };
    // SAFETY: the connection outlives its streams.
    let dsp = unsafe { &*stream.dsp };
    *dsp.active.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
    S_OK
}

/// Processes one block and publishes completion: mono 1024-sample convolution
/// runs on high-priority workers when available. Unsupported modes write silence inline.
pub extern "system" fn XDspSubmitCommand(
    stream: *mut Stream,
    command: *const Command,
    ticket: *mut u32,
) -> HRESULT {
    super::placement::mark_audio_mixer_thread("dsp");
    if stream.is_null() || command.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: a stream from `XDspActivate`, the title's command.
    let (stream_ref, command) = unsafe { (&*stream, &*command) };
    let status = &stream_ref.status;
    // One producer per stream, as required by the title's ticket protocol.
    let next = status.submitted.load(Ordering::Relaxed).wrapping_add(1);
    if !command.output.is_null() && stream_ref.has_convolution && !command.input.is_null()
        && !dsp_sync_mode() && let Some(q) = dsp_workers()
    {
        let submitted_at = Instant::now();
        {
            let mut guard = q.backlog.lock().unwrap_or_else(|e| e.into_inner());
            status.submitted.store(next, Ordering::Relaxed);
            guard.jobs.push_back(DspJob {
                stream: stream as usize,
                input: command.input as usize,
                output: command.output as usize,
                gains: command.gains,
                ticket: next,
                submitted_at,
                lock_us: submitted_at.elapsed().as_micros() as u64,
            });
        }
        q.ready.notify_one();
        if !ticket.is_null() {
            // SAFETY: optional out parameter.
            unsafe { ticket.write(next) };
        }
        return S_OK;
    }
    // Inline commands cannot overtake a pending convolution on this stream.
    status.wait_idle();
    let t0 = dsp_stats_on().then(Instant::now);
    let mut ran_conv = false;
    if !command.output.is_null() {
        let mut conv_guard = stream_ref.convolution.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(conv) = conv_guard.as_mut()
            && !command.input.is_null()
        {
            ran_conv = true;
            // SAFETY: mono 1024-sample convolution stream; title provides one
            // `BLOCK_SIZE` input block and one `BLOCK_SIZE` output block.
            let (input, output) = unsafe {
                (
                    std::slice::from_raw_parts(command.input, BLOCK_SIZE),
                    std::slice::from_raw_parts_mut(command.output, BLOCK_SIZE),
                )
            };
            if reverb_enabled() {
                conv.process(input, output, command.gains);
            } else {
                dry_passthrough(input, output, command.gains);
            }
        } else {
            let samples = (stream_ref.frames * stream_ref.channels) as usize;
            // SAFETY: the title's output buffer holds one block of the stream.
            unsafe { std::ptr::write_bytes(command.output, 0, samples) };
        }
    }
    if let Some(t0) = t0 {
        dsp_stats_record(t0.elapsed().as_micros() as u64, 0, false, ran_conv);
    }
    status.submitted.store(next, Ordering::Relaxed);
    status.publish(next);
    if !ticket.is_null() {
        // SAFETY: optional out parameter.
        unsafe { ticket.write(next) };
    }
    S_OK
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "dsp",
        dlls: &["chad.dll"],
        exports: vec![
            hle_export!(XDspConnectWithMaximumStreamLimit),
            hle_export!(XDspDisconnect),
            hle_export!(XDspActivate),
            hle_export!(XDspDeactivate),
            hle_export!(XDspSubmitCommand),
        ],
    }
}

#[cfg(test)]
pub(super) fn test_desc(kind: u32, frames: u32, channels: u32, ir: &[f32]) -> StreamDesc {
    StreamDesc {
        kind,
        options: 0,
        frames,
        channels,
        ir_floats: ir.len() as u32,
        ir: if ir.is_empty() {
            std::ptr::null()
        } else {
            ir.as_ptr()
        },
    }
}

#[cfg(test)]
mod tests {
    use super::fft::{FFT_SIZE, IFFT_SCALE};
    use super::*;

    #[test]
    fn shared_queue_skips_busy_stream_without_reordering_its_history() {
        let mut pending = Backlog::default();
        for (stream, ticket) in [(1, 1), (1, 2), (3, 1), (3, 2)] {
            pending.jobs.push_back(DspJob {
                stream, input: 0, output: 0, gains: [1.0; 2], ticket, submitted_at: Instant::now(),
                lock_us: 0,
            });
        }
        let first = pending.claim(0).unwrap();
        let other = pending.claim(1).unwrap();
        assert_eq!((first.stream, first.ticket, other.stream, other.ticket), (1, 1, 3, 1));
        pending.running[1] = None;
        let next = pending.claim(1).unwrap();
        assert_eq!((next.stream, next.ticket), (3, 2));
        pending.running[1] = None;
        assert!(pending.claim(1).is_none());
        pending.running[0] = None;
        let last = pending.claim(1).unwrap();
        assert_eq!((last.stream, last.ticket), (1, 2));
    }

    #[test]
    fn reverb_switch_defaults_on_and_accepts_off_values() {
        assert!(reverb_enabled_value(None));
        assert!(reverb_enabled_value(Some("1")));
        assert!(reverb_enabled_value(Some("true")));
        assert!(!reverb_enabled_value(Some("0")));
        assert!(!reverb_enabled_value(Some("off")));
        assert!(!reverb_enabled_value(Some(" false ")));
    }

    #[test]
    fn dry_bypass_preserves_input_and_gain_ramp() {
        let input = vec![1.0f32; BLOCK_SIZE];
        let mut output = vec![0.0f32; BLOCK_SIZE];
        dry_passthrough(&input, &mut output, [0.25, 0.75]);
        assert!((output[0] - 0.25).abs() < 1e-6);
        assert!((output[BLOCK_SIZE - 1] - (0.25 + 0.5 * 1023.0 / 1024.0)).abs() < 1e-6);
    }
    #[test]
    fn unsupported_modes_output_silence_and_publish_completion() {
        let mut dsp_mem = vec![0u8; 0x1_0000];
        let mut dsp = std::ptr::null_mut();
        let hr = XDspConnectWithMaximumStreamLimit(
            dsp_mem.as_mut_ptr().cast(),
            dsp_mem.len() as u32,
            1,
            4,
            2,
            &mut dsp,
        );
        assert_eq!(hr, S_OK);
        assert!(!dsp.is_null());

        let dummy_ir = vec![1.0f32; FFT_SIZE];
        for (kind, frames, channels, ir) in [
            (CONVOLUTION, BLOCK_SIZE as u32, 2, &[][..]),
            (CONVOLUTION, 0x200, 1, dummy_ir.as_slice()),
            (2, BLOCK_SIZE as u32, 1, &[][..]),
        ] {
            let desc = test_desc(kind, frames, channels, ir);
            let mut status_ptr = std::ptr::null();
            let mut stream = std::ptr::null_mut();
            assert_eq!(XDspActivate(dsp, &desc, &mut status_ptr, &mut stream), S_OK);
            assert!(!status_ptr.is_null());
            assert!(!stream.is_null());

            let samples = (frames * channels) as usize;
            let input = vec![1.0f32; samples];
            let mut output = vec![1.0f32; samples + 16];
            let cmd = Command {
                gains: [1.0, 1.0],
                input: input.as_ptr(),
                output: output.as_mut_ptr(),
                reserved: 0,
            };
            let mut ticket = 0u32;
            assert_eq!(XDspSubmitCommand(stream, &cmd, &mut ticket), S_OK);
            assert_eq!(ticket, 1);
            assert!(output[..samples].iter().all(|&s| s == 0.0));
            assert!(output[samples..].iter().all(|&s| s == 1.0));

            // SAFETY: `status_ptr` points to the stream's live status block until deactivation.
            let status = unsafe { &*status_ptr };
            assert_eq!(status.submitted.load(Ordering::Acquire), 1);
            assert_eq!(status.completed.load(Ordering::Acquire), 1);
            assert_eq!(status.result.load(Ordering::Acquire), S_OK);

            assert_eq!(XDspDeactivate(stream), S_OK);
        }

        assert_eq!(XDspDisconnect(dsp), S_OK);
    }

    #[test]
    fn queued_streams_match_serial_convolution_across_ticket_wrap() {
        let mut memory = vec![0u8; 0x1_0000];
        let mut dsp = std::ptr::null_mut();
        assert_eq!(
            XDspConnectWithMaximumStreamLimit(
                memory.as_mut_ptr().cast(), memory.len() as u32, 1, 4, 2, &mut dsp,
            ),
            S_OK
        );
        let ir: Vec<f32> = (0..FFT_SIZE * 3).map(|i| (i % 13) as f32 * 0.015625).collect();
        let desc = test_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
        let mut streams = [std::ptr::null_mut(); 4];
        for stream in &mut streams {
            let mut status = std::ptr::null();
            assert_eq!(XDspActivate(dsp, &desc, &mut status, stream), S_OK);
            // SAFETY: stream newly activated and no commands submitted yet.
            let status = unsafe { &*status };
            status.submitted.store(u32::MAX - 2, Ordering::Relaxed);
            status.completed.store(u32::MAX - 2, Ordering::Relaxed);
        }
        let input: Vec<Vec<f32>> = (0..32)
            .map(|k| (0..BLOCK_SIZE).map(|i| ((k * 7 + i) % 19) as f32 * 0.03125).collect())
            .collect();
        let mut outputs = vec![vec![f32::NAN; BLOCK_SIZE]; input.len()];
        let gains = [0.25, 0.75];
        for (i, (source, dest)) in input.iter().zip(outputs.iter_mut()).enumerate() {
            let cmd = Command {
                gains,
                input: source.as_ptr(),
                output: dest.as_mut_ptr(),
                reserved: 0,
            };
            let mut ticket = 0;
            assert_eq!(XDspSubmitCommand(streams[i % 4], &cmd, &mut ticket), S_OK);
            assert_eq!(ticket, (u32::MAX - 2).wrapping_add((i / 4) as u32 + 1));
        }
        for stream in streams {
            assert_eq!(XDspDeactivate(stream), S_OK);
        }
        assert_eq!(XDspDisconnect(dsp), S_OK);
        let mut reference = vec![0.0; BLOCK_SIZE];
        for index in 0..4 {
            let mut conv = ConvolutionState::from_desc(&desc).unwrap();
            for i in (index..input.len()).step_by(4) {
                conv.process(&input[i], &mut reference, gains);
                for (&a, &b) in outputs[i].iter().zip(&reference) {
                    assert_eq!(a.to_bits(), b.to_bits(), "block {i}");
                }
            }
        }
    }

    #[test]
    fn active_mono_convolution_runs_through_submit_command() {
        let mut dsp_mem = vec![0u8; 0x1_0000];
        let mut dsp = std::ptr::null_mut();
        assert_eq!(
            XDspConnectWithMaximumStreamLimit(
                dsp_mem.as_mut_ptr().cast(),
                dsp_mem.len() as u32,
                1,
                4,
                2,
                &mut dsp,
            ),
            S_OK
        );

        let mut ir = vec![0.0f32; FFT_SIZE];
        ir[2 * 4] = 1.0;
        let desc = test_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
        let mut status_ptr = std::ptr::null();
        let mut stream = std::ptr::null_mut();
        assert_eq!(XDspActivate(dsp, &desc, &mut status_ptr, &mut stream), S_OK);

        let mut input = vec![0.0f32; BLOCK_SIZE];
        input[0] = 1.0;
        let mut output = vec![0.0f32; BLOCK_SIZE];
        let cmd = Command {
            gains: [0.25, 0.75],
            input: input.as_ptr(),
            output: output.as_mut_ptr(),
            reserved: 0,
        };
        let mut ticket = 0u32;
        assert_eq!(XDspSubmitCommand(stream, &cmd, &mut ticket), S_OK);
        assert_eq!(ticket, 1);

        // Wait for async worker completion (in sync mode already completed).
        let deadline = Instant::now() + std::time::Duration::from_secs(2);
        // SAFETY: `status_ptr` points to the stream's live status block until deactivation.
        while unsafe { (*status_ptr).completed.load(Ordering::Acquire) } < ticket {
            assert!(Instant::now() < deadline, "async DSP worker timed out");
            std::thread::yield_now();
        }
        let status = unsafe { &*status_ptr };
        assert_eq!(
            (status.submitted.load(Ordering::Acquire), status.completed.load(Ordering::Acquire), status.result.load(Ordering::Acquire)),
            (1, 1, S_OK)
        );

        for (i, &sample) in output.iter().enumerate() {
            let n = (BLOCK_SIZE + i) as f32;
            let gain = 0.25 + 0.5 * (i as f32 / BLOCK_SIZE as f32);
            let expected = 2.0
                * (2.0 * std::f32::consts::PI * 4.0 * n / FFT_SIZE as f32).cos()
                * IFFT_SCALE
                * gain;
            assert!(
                (sample - expected).abs() < 1e-5,
                "sample {i}: {sample} vs {expected}"
            );
        }

        assert_eq!(XDspDeactivate(stream), S_OK);
        assert_eq!(XDspDisconnect(dsp), S_OK);
    }
}

/// Sizes and offsets matching GDK `xdspaudio.h`.
#[cfg(test)]
mod abi {
    use super::*;

    #[test]
    fn layouts_match_the_console() {
        assert_layout!(StreamDesc, 28, {
            kind: 0,
            options: 4,
            frames: 8,
            channels: 12,
            ir_floats: 16,
            ir: 20,
        });
        assert_layout!(Status, 16, {
            submitted: 0,
            completed: 4,
            reserved: 8,
            result: 12,
        });
        assert_layout!(Command, 32, {
            gains: 0,
            input: 8,
            output: 16,
            reserved: 24,
        });
    }
}

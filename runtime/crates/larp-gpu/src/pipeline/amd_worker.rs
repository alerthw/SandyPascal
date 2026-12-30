//! Crash-isolated out-of-process D3D12 compute pipeline compiler for AMD Radeon.
//!
//! Certain AMD Windows drivers (e.g. `amdxc64.dll` 32.0.21045.35002 on RDNA 1/2)
//! hit deterministic access violations (`0xc0000005` at `+0xd5ae70`, `write 0x2000000c`)
//! inside `CreateComputePipelineState` while holding an internal driver mutex.
//! Catching that AV in-process and parking the thread leaks the driver mutex and
//! deadlocks every subsequent `CreatePipelineState` call at ~1% CPU.
//!
//! On AMD hosts (`host.is_amd()`), uncached compute pipelines compile in a small
//! pool of persistent child processes (`vodka.exe sp-amd-compile-worker <luid_low> <luid_high>`):
//! - Child compiles DXIL -> ISA and returns `GetCachedBlob()` over an anonymous pipe.
//! - Parent loads the pre-compiled ISA blob via `D3D12_CACHED_PIPELINE_STATE`,
//!   bypassing `amdxc64.dll`'s DXIL compiler inside the game process.
//! - If `amdxc64.dll` crashes inside the child, Windows terminates only the child
//!   (freeing 100% of driver locks immediately), parent records the pipeline key
//!   in `warm-bad.txt`, skips it without hanging, and respawns a clean child.
//! - Completely inactive on NVIDIA, Intel, and non-Windows hosts (`0` overhead).

use std::io::{self, BufReader, BufWriter, Read, Write};
#[cfg(windows)]
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};

use windows::Win32::Foundation::E_ABORT;
use windows::Win32::Graphics::Direct3D12::*;

const MAGIC: u32 = 0x5350_4357; // "SPCW"
const KIND_SHUTDOWN: u8 = 0;
const KIND_COMPUTE: u8 = 1;
const STATUS_OK: u8 = 0;
const STATUS_HRESULT: u8 = 1;

const MAX_ROOT_BYTES: usize = 16 << 20;
const MAX_CODE_BYTES: usize = 64 << 20;
const MAX_BLOB_BYTES: usize = 64 << 20;
const MAX_WORKERS: usize = 4;

static DISABLED_ON_SPAWN_ERROR: AtomicBool = AtomicBool::new(false);
static WARNED_BLOB_FALLBACK: AtomicBool = AtomicBool::new(false);
static CHILD_CRASHES: AtomicU64 = AtomicU64::new(0);
static CHILD_COMPILED: AtomicU64 = AtomicU64::new(0);

fn env_disabled(value: Option<&str>) -> bool {
    value.is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "off" | "false" | "no"
        )
    })
}

#[cfg(test)]
fn enabled_for(is_amd: bool, env: Option<&str>, spawn_failed: bool) -> bool {
    cfg!(windows) && is_amd && !env_disabled(env) && !spawn_failed
}

/// True when uncached compute pipeline creation should run in a crash-isolated
/// child process. Always `false` on NVIDIA, Intel, and non-Windows hosts.
pub(crate) fn enabled(host: &crate::host::Host) -> bool {
    static ENV_OFF: OnceLock<bool> = OnceLock::new();
    let off = *ENV_OFF.get_or_init(|| env_disabled(std::env::var("LARP_AMD_OUT_OF_PROCESS").ok().as_deref()));
    cfg!(windows)
        && host.is_amd()
        && !off
        && !DISABLED_ON_SPAWN_ERROR.load(Ordering::Relaxed)
}

#[derive(Debug, PartialEq, Eq)]
enum Request {
    Shutdown,
    Compute { root: Vec<u8>, code: Vec<u8> },
}

#[derive(Debug, PartialEq, Eq)]
enum Response {
    Ok(Vec<u8>),
    Hresult(i32),
}

fn write_request(w: &mut impl Write, kind: u8, root: &[u8], code: &[u8]) -> io::Result<()> {
    let mut hdr = [0u8; 13];
    hdr[0..4].copy_from_slice(&MAGIC.to_le_bytes());
    hdr[4] = kind;
    hdr[5..9].copy_from_slice(&(root.len() as u32).to_le_bytes());
    hdr[9..13].copy_from_slice(&(code.len() as u32).to_le_bytes());
    w.write_all(&hdr)?;
    if !root.is_empty() {
        w.write_all(root)?;
    }
    if !code.is_empty() {
        w.write_all(code)?;
    }
    w.flush()
}

fn read_request(r: &mut impl Read) -> io::Result<Option<Request>> {
    let mut hdr = [0u8; 13];
    match r.read_exact(&mut hdr) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let magic = u32::from_le_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
    if magic != MAGIC {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "bad worker magic"));
    }
    let kind = hdr[4];
    let root_len = u32::from_le_bytes([hdr[5], hdr[6], hdr[7], hdr[8]]) as usize;
    let code_len = u32::from_le_bytes([hdr[9], hdr[10], hdr[11], hdr[12]]) as usize;
    if kind == KIND_SHUTDOWN || (root_len == 0 && code_len == 0) {
        return Ok(Some(Request::Shutdown));
    }
    if kind != KIND_COMPUTE || root_len > MAX_ROOT_BYTES || code_len > MAX_CODE_BYTES {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid request bounds"));
    }
    let mut root = vec![0u8; root_len];
    r.read_exact(&mut root)?;
    let mut code = vec![0u8; code_len];
    r.read_exact(&mut code)?;
    Ok(Some(Request::Compute { root, code }))
}

fn write_response(w: &mut impl Write, resp: &Response) -> io::Result<()> {
    match resp {
        Response::Ok(blob) => {
            let mut hdr = [0u8; 5];
            hdr[0] = STATUS_OK;
            hdr[1..5].copy_from_slice(&(blob.len() as u32).to_le_bytes());
            w.write_all(&hdr)?;
            if !blob.is_empty() {
                w.write_all(blob)?;
            }
        }
        Response::Hresult(hr) => {
            let mut hdr = [0u8; 5];
            hdr[0] = STATUS_HRESULT;
            hdr[1..5].copy_from_slice(&hr.to_le_bytes());
            w.write_all(&hdr)?;
        }
    }
    w.flush()
}

fn read_response(r: &mut impl Read) -> io::Result<Response> {
    let mut hdr = [0u8; 5];
    r.read_exact(&mut hdr)?;
    match hdr[0] {
        STATUS_OK => {
            let len = u32::from_le_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]) as usize;
            if len > MAX_BLOB_BYTES {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "blob too large"));
            }
            let mut blob = vec![0u8; len];
            if len > 0 {
                r.read_exact(&mut blob)?;
            }
            Ok(Response::Ok(blob))
        }
        STATUS_HRESULT => {
            let hr = i32::from_le_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]);
            Ok(Response::Hresult(hr))
        }
        _ => Err(io::Error::new(io::ErrorKind::InvalidData, "bad response status")),
    }
}

#[cfg(windows)]
struct WorkerChild {
    child: Child,
    stdin: BufWriter<ChildStdin>,
    stdout: BufReader<ChildStdout>,
}

#[cfg(windows)]
impl WorkerChild {
    fn spawn(luid_low: u32, luid_high: i32) -> io::Result<Self> {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let exe = std::env::current_exe()?;
        let mut child = Command::new(exe)
            .arg("sp-amd-compile-worker")
            .arg(luid_low.to_string())
            .arg(luid_high.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| io::Error::other("child stdin unavailable"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("child stdout unavailable"))?;
        Ok(Self {
            child,
            stdin: BufWriter::new(stdin),
            stdout: BufReader::new(stdout),
        })
    }

    fn shutdown_quietly(mut self) {
        let _ = write_request(&mut self.stdin, KIND_SHUTDOWN, &[], &[]);
        drop(self.stdin);
        drop(self.stdout);
        for _ in 0..10 {
            if let Ok(Some(_)) = self.child.try_wait() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    fn wait_exit_code(&mut self) -> u32 {
        self.child
            .wait()
            .ok()
            .and_then(|s| s.code())
            .map(|c| c as u32)
            .unwrap_or(0xC000_0005)
    }
}

#[cfg(windows)]
#[derive(Default)]
struct PoolState {
    idle: Vec<WorkerChild>,
    active: usize,
    shutting_down: bool,
}

#[cfg(windows)]
static POOL: OnceLock<(Mutex<PoolState>, Condvar)> = OnceLock::new();

#[cfg(windows)]
fn pool() -> &'static (Mutex<PoolState>, Condvar) {
    POOL.get_or_init(|| (Mutex::new(PoolState::default()), Condvar::new()))
}

#[cfg(windows)]
enum ChildResult {
    Compiled(Vec<u8>),
    DriverError(windows::core::Error),
    Crashed(u32),
    SpawnFailed,
}

#[cfg(windows)]
fn compile_in_child(luid_low: u32, luid_high: i32, root_blob: &[u8], code: &[u8]) -> ChildResult {
    let (lock, cv) = pool();
    let mut worker = {
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        while !st.shutting_down && st.idle.is_empty() && st.active >= MAX_WORKERS {
            st = cv.wait(st).unwrap_or_else(|e| e.into_inner());
        }
        if st.shutting_down {
            return ChildResult::SpawnFailed;
        }
        st.active += 1;
        st.idle.pop()
    };

    if worker.is_none() {
        match WorkerChild::spawn(luid_low, luid_high) {
            Ok(w) => worker = Some(w),
            Err(e) => {
                let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
                st.active = st.active.saturating_sub(1);
                cv.notify_one();
                if !DISABLED_ON_SPAWN_ERROR.swap(true, Ordering::Relaxed) {
                    tracing::warn!(
                        error = %e,
                        "AMD out-of-process compiler worker could not start; falling back to in-process compilation"
                    );
                }
                return ChildResult::SpawnFailed;
            }
        }
    }

    let mut child = worker.expect("spawned");
    let io_res = write_request(&mut child.stdin, KIND_COMPUTE, root_blob, code)
        .and_then(|()| read_response(&mut child.stdout));

    match io_res {
        Ok(Response::Ok(blob)) => {
            CHILD_COMPILED.fetch_add(1, Ordering::Relaxed);
            let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
            st.active = st.active.saturating_sub(1);
            if st.shutting_down {
                drop(st);
                child.shutdown_quietly();
            } else {
                st.idle.push(child);
            }
            cv.notify_one();
            ChildResult::Compiled(blob)
        }
        Ok(Response::Hresult(hr)) => {
            let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
            st.active = st.active.saturating_sub(1);
            if st.shutting_down {
                drop(st);
                child.shutdown_quietly();
            } else {
                st.idle.push(child);
            }
            cv.notify_one();
            ChildResult::DriverError(windows::core::Error::from(windows::core::HRESULT(hr)))
        }
        Err(_) => {
            // Child died mid-compile (e.g. `amdxc64.dll` 0xc0000005). All driver locks
            // are immediately released by the OS when the child exits.
            let exit_code = child.wait_exit_code();
            CHILD_CRASHES.fetch_add(1, Ordering::Relaxed);
            let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
            st.active = st.active.saturating_sub(1);
            cv.notify_one();
            ChildResult::Crashed(exit_code)
        }
    }
}

/// Compiles an uncached compute PSO inside a crash-isolated AMD worker child,
/// then materializes it on `host.device` from the child's `GetCachedBlob()` so
/// `amdxc64.dll`'s DXIL compiler never crashes or deadlocks the game process.
#[cfg(windows)]
pub(crate) fn create_compute_isolated(
    host: &crate::host::Host,
    raw_root_blob: &[u8],
    code: &[u8],
    desc: &D3D12_COMPUTE_PIPELINE_STATE_DESC,
) -> windows::core::Result<ID3D12PipelineState> {
    // SAFETY: live device.
    let luid = unsafe { host.device.GetAdapterLuid() };
    match compile_in_child(luid.LowPart, luid.HighPart, raw_root_blob, code) {
        ChildResult::Compiled(blob) => {
            if !blob.is_empty() {
                // SAFETY: `desc` holds a borrowed non-owning `pRootSignature`; `ManuallyDrop`
                // ensures our temporary copy with `CachedPSO` set never releases it.
                let mut cached_desc = std::mem::ManuallyDrop::new(unsafe { std::ptr::read(desc) });
                cached_desc.CachedPSO = D3D12_CACHED_PIPELINE_STATE {
                    pCachedBlob: blob.as_ptr().cast(),
                    CachedBlobSizeInBytes: blob.len(),
                };
                // SAFETY: `cached_desc` and `blob` are live for the duration of the call.
                match unsafe { host.device.CreateComputePipelineState(&*cached_desc) } {
                    Ok(pso) => return Ok(pso),
                    Err(e) => {
                        if !WARNED_BLOB_FALLBACK.swap(true, Ordering::Relaxed) {
                            tracing::debug!(
                                error = %e,
                                "AMD out-of-process compiler blob was not accepted directly; compiling verified safe shader in-process"
                            );
                        }
                    }
                }
            }
            // Child already proved this DXIL compiles without crashing `amdxc64.dll`.
            // SAFETY: `desc` points at live root signature and bytecode.
            unsafe { host.device.CreateComputePipelineState(desc) }
        }
        ChildResult::DriverError(e) => Err(e),
        ChildResult::Crashed(exit_code) => {
            super::make::record_current_pipeline_bad(exit_code);
            Err(windows::core::Error::from(E_ABORT))
        }
        ChildResult::SpawnFailed => {
            // SAFETY: fallback if child executable could not be spawned.
            unsafe { host.device.CreateComputePipelineState(desc) }
        }
    }
}

#[cfg(not(windows))]
pub(crate) fn create_compute_isolated(
    host: &crate::host::Host,
    _raw_root_blob: &[u8],
    _code: &[u8],
    desc: &D3D12_COMPUTE_PIPELINE_STATE_DESC,
) -> windows::core::Result<ID3D12PipelineState> {
    unsafe { host.device.CreateComputePipelineState(desc) }
}

/// Cleanly stops any idle AMD out-of-process compiler children at exit.
pub(crate) fn shutdown() {
    #[cfg(windows)]
    if let Some((lock, cv)) = POOL.get() {
        let idle = {
            let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
            st.shutting_down = true;
            cv.notify_all();
            std::mem::take(&mut st.idle)
        };
        let compiled = CHILD_COMPILED.load(Ordering::Relaxed);
        let crashes = CHILD_CRASHES.load(Ordering::Relaxed);
        if compiled > 0 || crashes > 0 {
            tracing::info!(
                compiled,
                crashes_isolated = crashes,
                "AMD out-of-process compiler summary"
            );
        }
        for child in idle {
            child.shutdown_quietly();
        }
    }
}

/// Entry point for the `vodka.exe sp-amd-compile-worker <luid_low> <luid_high>` child.
/// Runs with silent error mode (no WER dialogs) and exits immediately on crash or stdin EOF.
#[cfg(windows)]
pub fn run_worker(luid_low: u32, luid_high: i32) -> i32 {
    use windows::Win32::Foundation::LUID;
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter1, IDXGIFactory4,
    };
    use windows_sys::Win32::System::Diagnostics::Debug::{
        SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX, SEM_NOOPENFILEERRORBOX, SetErrorMode,
    };

    // Suppress Windows crash dialogs / WER hangs if `amdxc64.dll` AVs inside this child.
    // SAFETY: process-wide error mode flag setup at child entry.
    unsafe {
        SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX | SEM_NOOPENFILEERRORBOX);
    }

    let adapter: Option<IDXGIAdapter1> = if luid_low != 0 || luid_high != 0 {
        let luid = LUID {
            LowPart: luid_low,
            HighPart: luid_high,
        };
        // SAFETY: standard DXGI factory & adapter enumeration by LUID.
        unsafe { CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0)) }
            .and_then(|f| unsafe { f.EnumAdapterByLuid::<IDXGIAdapter1>(luid) })
            .ok()
    } else {
        None
    };

    let mut device: Option<ID3D12Device> = None;
    // SAFETY: standard D3D12 device creation on the matched adapter (or default adapter).
    let created = unsafe {
        match adapter.as_ref() {
            Some(a) => D3D12CreateDevice(a, D3D_FEATURE_LEVEL_12_0, &mut device),
            None => D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device),
        }
    };
    if created.is_err() {
        return 2;
    }
    let Some(device) = device else {
        return 2;
    };

    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = BufReader::new(stdin.lock());
    let mut writer = BufWriter::new(stdout.lock());

    loop {
        let req = match read_request(&mut reader) {
            Ok(Some(Request::Shutdown)) | Ok(None) => return 0,
            Ok(Some(Request::Compute { root, code })) => (root, code),
            Err(_) => return 3,
        };
        let (root_bytes, code_bytes) = req;
        // SAFETY: serialized root signature bytes from parent.
        let resp = match unsafe { device.CreateRootSignature::<ID3D12RootSignature>(0, &root_bytes) } {
            Ok(root_sig) => {
                let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    // SAFETY: borrowed pointer live for `CreateComputePipelineState`.
                    pRootSignature: unsafe { std::mem::transmute_copy(&root_sig) },
                    CS: D3D12_SHADER_BYTECODE {
                        pShaderBytecode: code_bytes.as_ptr().cast(),
                        BytecodeLength: code_bytes.len(),
                    },
                    ..Default::default()
                };
                // SAFETY: `desc` points at live root signature and bytecode.
                match unsafe { device.CreateComputePipelineState::<ID3D12PipelineState>(&desc) } {
                    Ok(pso) => match unsafe { pso.GetCachedBlob() } {
                        Ok(blob) => {
                            // SAFETY: live ID3DBlob buffer for the scope of the copy.
                            let bytes = unsafe {
                                std::slice::from_raw_parts(
                                    blob.GetBufferPointer().cast::<u8>(),
                                    blob.GetBufferSize(),
                                )
                            };
                            Response::Ok(bytes.to_vec())
                        }
                        Err(_) => Response::Ok(Vec::new()),
                    },
                    Err(e) => Response::Hresult(e.code().0),
                }
            }
            Err(e) => Response::Hresult(e.code().0),
        };
        if write_response(&mut writer, &resp).is_err() {
            return 0;
        }
    }
}

#[cfg(not(windows))]
pub fn run_worker(_luid_low: u32, _luid_high: i32) -> i32 {
    1
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn amd_worker_gate_is_strictly_amd_only_and_respects_kill_switch() {
        assert!(!enabled_for(false, None, false));
        assert!(!enabled_for(false, Some("1"), false));
        assert_eq!(enabled_for(true, None, false), cfg!(windows));
        assert!(!enabled_for(true, Some("0"), false));
        assert!(!enabled_for(true, Some("off"), false));
        assert!(!enabled_for(true, None, true));
    }

    #[test]
    fn request_and_response_framing_roundtrips_cleanly() {
        let mut buf = Vec::new();
        write_request(&mut buf, KIND_COMPUTE, b"root-sig", b"dxil-bytes").unwrap();
        write_request(&mut buf, KIND_SHUTDOWN, &[], &[]).unwrap();

        let mut cursor = Cursor::new(buf);
        assert_eq!(
            read_request(&mut cursor).unwrap(),
            Some(Request::Compute {
                root: b"root-sig".to_vec(),
                code: b"dxil-bytes".to_vec(),
            })
        );
        assert_eq!(read_request(&mut cursor).unwrap(), Some(Request::Shutdown));
        assert_eq!(read_request(&mut cursor).unwrap(), None);

        let mut rbuf = Vec::new();
        write_response(&mut rbuf, &Response::Ok(vec![1, 2, 3, 4])).unwrap();
        write_response(&mut rbuf, &Response::Hresult(-2147024809)).unwrap();

        let mut rcur = Cursor::new(rbuf);
        assert_eq!(read_response(&mut rcur).unwrap(), Response::Ok(vec![1, 2, 3, 4]));
        assert_eq!(read_response(&mut rcur).unwrap(), Response::Hresult(-2147024809));
        // Abrupt EOF (simulating child crash) must fail cleanly without panicking.
        assert!(read_response(&mut rcur).is_err());
    }
}

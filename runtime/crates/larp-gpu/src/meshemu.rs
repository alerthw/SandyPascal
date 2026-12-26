//! Cards without mesh shaders (GTX 10 / Pascal, GTX 9 / Maxwell, Volta):
//! the mesh shader patch's `d3d12.dll` beside `vodka.exe` (ported from
//! `CheatoOfficial/PascalVODKA` / `pascal-gtx10` / `meshemu`).
//!
//! When `d3d12.dll` + `meshemu\` sit beside `vodka.exe` and `LARP_MESHEMU` is
//! not disabled (`0`/`off`), the delay-load hook pins `d3d12.dll` to the proxy.
//! The proxy reports native mesh shaders, converts each mesh pipeline via
//! `meshemu-conv.exe` into a single-step "corner" vertex shader (`DrawInstanced`),
//! and eliminates both CPU double-binding and the 256 MiB compute expansion scratch
//! pass. Set `LARP_MESHEMU=0` (or `SP_MESH=emulated`) to bypass the proxy cleanly
//! via `LOAD_LIBRARY_SEARCH_SYSTEM32` and fall back to built-in `draw/pascal.rs`.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::{Interface, s};

use crate::host::{HostList, host};

#[derive(Clone, Copy, PartialEq, Eq)]
enum MeshemuPolicy {
    ForceOn,
    ForceOff,
    Auto,
}

fn meshemu_policy() -> MeshemuPolicy {
    if let Ok(v) = std::env::var("LARP_MESHEMU") {
        match v.trim().to_ascii_lowercase().as_str() {
            "0" | "off" | "false" | "no" => return MeshemuPolicy::ForceOff,
            "1" | "on" | "true" | "yes" => return MeshemuPolicy::ForceOn,
            "auto" | "" => {}
            _ => {}
        }
    }
    if let Ok(v) = std::env::var("SP_MESH") {
        match v.trim().to_ascii_lowercase().as_str() {
            // Native hardware Mesh Shaders (RTX 20-50, GTX 16, RX 6000-9000, Intel Arc):
            // NEVER intercept d3d12.dll with the Pascal mesh-emulation proxy.
            "native" => return MeshemuPolicy::ForceOff,
            // Non-mesh GPU selected by universal launcher (GTX 10, RX 400/500, RX 5000):
            // use meshemu proxy automatically on native Windows (opt-in on Wine/Proton).
            "emulated" => {
                return if crate::host::on_wine() {
                    MeshemuPolicy::ForceOff
                } else {
                    MeshemuPolicy::ForceOn
                };
            }
            _ => {}
        }
    }
    MeshemuPolicy::Auto
}

/// Probes System32 `d3d12.dll` + DXGI to check whether the host GPU already has
/// native hardware Mesh Shaders (RTX 20-50, GTX 16, RX 6000-9000, Intel Arc).
/// Returns `Some(true)` if native Mesh Shaders are supported (bypass `meshemu`),
/// `Some(false)` if not supported (enable `meshemu`), or `None` if undetermined.
fn system_gpu_has_native_mesh_shaders(sys_d3d12: *mut std::ffi::c_void) -> Option<bool> {
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIFactory1};
    use windows_sys::Win32::System::LibraryLoader::GetProcAddress;

    if sys_d3d12.is_null() {
        return None;
    }
    type CreateDeviceFn = unsafe extern "system" fn(
        *mut std::ffi::c_void,
        windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL,
        *const windows::core::GUID,
        *mut *mut std::ffi::c_void,
    ) -> windows::core::HRESULT;

    // SAFETY: looking up standard D3D12CreateDevice export on loaded System32 d3d12.dll.
    let proc = unsafe { GetProcAddress(sys_d3d12, c"D3D12CreateDevice".as_ptr().cast()) }?;
    // SAFETY: exact Win32 signature of D3D12CreateDevice.
    let create_device: CreateDeviceFn = unsafe { std::mem::transmute(proc) };
    // SAFETY: standard DXGI factory creation.
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }.ok()?;
    let mut i = 0u32;
    let mut found_hw = false;
    while let Ok(adapter) = unsafe { factory.EnumAdapters1(i) } {
        i += 1;
        let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
            continue;
        };
        if (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0 {
            continue;
        }
        let mut raw_dev: *mut std::ffi::c_void = std::ptr::null_mut();
        // SAFETY: passing valid IDXGIAdapter1* and ID3D12Device IID.
        let hr = unsafe {
            create_device(
                adapter.as_raw(),
                D3D_FEATURE_LEVEL_12_0,
                &ID3D12Device::IID,
                &mut raw_dev,
            )
        };
        if hr.is_err() || raw_dev.is_null() {
            continue;
        }
        // SAFETY: `raw_dev` is a newly created owned ID3D12Device COM pointer.
        let dev = unsafe { ID3D12Device::from_raw(raw_dev) };
        found_hw = true;
        let mut opts7 = D3D12_FEATURE_DATA_D3D12_OPTIONS7::default();
        let supported = unsafe {
            dev.CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS7,
                (&raw mut opts7).cast(),
                size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS7>() as u32,
            )
        }
        .is_ok()
            && opts7.MeshShaderTier != D3D12_MESH_SHADER_TIER_NOT_SUPPORTED;
        if supported {
            return Some(true);
        }
    }
    found_hw.then_some(false)
}

/// The `d3d12.dll` module handle pinned by `apps/larp/src/delayload.rs`:
/// - `System32\d3d12.dll` (`LOAD_LIBRARY_SEARCH_SYSTEM32`) when `LARP_MESHEMU=0`,
///   `SP_MESH=native`, running under Wine/Proton (unless explicitly forced), or
///   when auto-probe detects native hardware Mesh Shaders (RTX 20-50, GTX 16,
///   RX 6000-9000, Intel Arc);
/// - `<exe folder>\d3d12.dll` when present and GPU lacks native Mesh Shaders
///   (GTX 10 Pascal, GTX 9, RX 400/500, RX 5000) or `LARP_MESHEMU=1`;
/// - `0` when no neighbouring proxy exists (default Windows resolution).
pub(crate) fn proxy_module() -> usize {
    static PROXY: OnceLock<usize> = OnceLock::new();
    *PROXY.get_or_init(|| {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::System::LibraryLoader::{
            GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW, LoadLibraryW,
        };
        let load_system32 = || {
            let sys_name: Vec<u16> = "d3d12.dll".encode_utf16().chain([0]).collect();
            // SAFETY: NUL-terminated system DLL name; stays loaded for process lifetime.
            unsafe { LoadLibraryExW(sys_name.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) }
        };
        let policy = meshemu_policy();
        if policy == MeshemuPolicy::ForceOff {
            let module = load_system32();
            tracing::info!(
                loaded_system32 = !module.is_null(),
                "mesh shaders: meshemu proxy disabled (native mesh GPU / LARP_MESHEMU=0 / Wine); using System32 d3d12.dll"
            );
            return module as usize;
        }
        let Ok(exe) = std::env::current_exe() else {
            return 0;
        };
        let beside = exe.with_file_name("d3d12.dll");
        if !beside.is_file() {
            return 0;
        }
        if policy == MeshemuPolicy::Auto {
            if crate::host::on_wine() {
                let module = load_system32();
                tracing::info!(
                    loaded_system32 = !module.is_null(),
                    "mesh shaders: Wine/Proton detected in auto mode; bypassing meshemu proxy (set LARP_MESHEMU=1 to force)"
                );
                return module as usize;
            }
            let sys = load_system32();
            if system_gpu_has_native_mesh_shaders(sys) == Some(true) {
                tracing::info!(
                    "mesh shaders: native hardware Mesh Shaders detected; bypassing meshemu proxy and using System32 d3d12.dll"
                );
                return sys as usize;
            }
        }
        let wide: Vec<u16> = beside.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: valid NUL-terminated path to a file beside the exe; stays loaded for process lifetime.
        let module = unsafe { LoadLibraryW(wide.as_ptr()) };
        if module.is_null() {
            tracing::warn!(
                path = %beside.display(),
                error = %std::io::Error::last_os_error(),
                "mesh shaders: could not load the d3d12.dll beside the exe"
            );
            return 0;
        }
        // SAFETY: plain export lookup on the loaded module.
        let patch = unsafe { GetProcAddress(module, c"MeshemuSkips".as_ptr().cast()) }.is_some();
        tracing::info!(
            path = %beside.display(),
            patch,
            "mesh shaders: loaded the d3d12.dll beside the exe"
        );
        module as usize
    })
}

fn export(name: &std::ffi::CStr) -> Option<usize> {
    use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
    let module = proxy_module();
    if module == 0 {
        return None;
    }
    // SAFETY: the module stays loaded for the life of the process.
    unsafe { GetProcAddress(module as *mut std::ffi::c_void, name.as_ptr().cast()).map(|f| f as usize) }
}

/// Loads the mesh shader patch's `d3d12.dll` (or System32 when disabled) as early
/// as possible, before mods and title startup.
pub(crate) fn preload() {
    let _ = proxy_module();
}

/// Whether the loaded `d3d12.dll` is the mesh shader patch (`MeshemuSkips` export).
pub(crate) fn patch() -> bool {
    static PATCH: OnceLock<bool> = OnceLock::new();
    *PATCH.get_or_init(|| {
        let found = export(c"MeshemuSkips").is_some();
        tracing::info!(
            patch = found,
            "mesh shaders: the mesh shader patch's d3d12.dll (cards without mesh shaders) is {}",
            if found { "loaded: mesh draws are emulated via meshemu" } else { "not loaded" }
        );
        found
    })
}

/// Compute programs that hung GTX 10 cards under `meshemu` ("Graphics TEX Exception:
/// TEX LAYOUT", nvlddmkm event 13, DEVICE_HUNG); `LARP_PASCAL_HANGS=1` keeps them.
const PASCAL_HANGS: [&str; 2] = ["0452fc2d2e2fc4c3", "fc5e66f8f873d3bb"];

pub(crate) fn pascal_left_out(hash: &str) -> bool {
    static KEEP: OnceLock<bool> = OnceLock::new();
    if *KEEP.get_or_init(|| std::env::var_os("LARP_PASCAL_HANGS").is_some_and(|v| v == "1")) {
        return false;
    }
    PASCAL_HANGS.iter().any(|h| h.eq_ignore_ascii_case(hash)) && patch()
}

type Ask = unsafe extern "C" fn(*mut std::ffi::c_void) -> u32;

fn ask() -> Option<Ask> {
    static FOUND: OnceLock<usize> = OnceLock::new();
    let found = *FOUND.get_or_init(|| {
        if std::env::var_os("LARP_MESH_CORNER").is_some_and(|v| v == "0") || !patch() {
            return 0;
        }
        let f = export(c"MeshemuCorner").unwrap_or(0);
        tracing::info!(
            found = f != 0,
            "indirect mesh draws in one step where the mesh shader patch has a corner conversion \
             (meshemu\\corner.txt; LARP_MESH_CORNER=0: not asked)"
        );
        f
    });
    // SAFETY: the address of the export, matching `Ask`.
    (found != 0).then(|| unsafe { std::mem::transmute::<usize, Ask>(found) })
}

/// Vertices per group for `pso`'s single-step corner draw, or `0` if unavailable.
pub(crate) fn corner(pso: &ID3D12PipelineState) -> u32 {
    match ask() {
        // SAFETY: `MeshemuCorner` accepts a pipeline created by the patch's device.
        Some(f) => unsafe { f(pso.as_raw()) },
        None => 0,
    }
}

pub(crate) static DRAWN: AtomicU64 = AtomicU64::new(0);
pub(crate) static PASSES: AtomicU64 = AtomicU64::new(0);

#[inline]
pub(crate) fn add_drawn(n: u64) {
    DRAWN.fetch_add(n, Ordering::Relaxed);
}

const JOBS: u32 = 256;
const TABLE: u64 = 16 + 16 * JOBS as u64;
pub(crate) const SLOT: u32 = 16;
const SOURCES: usize = 4;

const SOURCE: &str = r#"
StructuredBuffer<uint> src0 : register(t0);
StructuredBuffer<uint> src1 : register(t1);
StructuredBuffer<uint> src2 : register(t2);
StructuredBuffer<uint> src3 : register(t3);
StructuredBuffer<uint> jobs : register(t4);
RWStructuredBuffer<uint> dst : register(u0);
uint load(uint source, uint at) {
    if (source == 0) return src0[at];
    if (source == 1) return src1[at];
    if (source == 2) return src2[at];
    return src3[at];
}
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint count = jobs[0];
    if (id.x >= count) {
        return;
    }
    uint at = 4u + id.x * 4u;
    uint source = jobs[at];
    uint word = jobs[at + 1u];
    uint place = jobs[at + 2u];
    uint vertices = jobs[at + 3u];
    uint x = load(source, word);
    uint y = load(source, word + 1u);
    uint z = load(source, word + 2u);
    if (x > 65535u) {
        x = 0;
    }
    uint groups = x * min(y, 1u) * min(z, 1u);
    dst[place] = groups == 0 ? 0 : vertices;
    dst[place + 1u] = groups;
    dst[place + 2u] = 0;
    dst[place + 3u] = 0;
}
"#;

struct Pass {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

fn pass() -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    PASS.get_or_init(|| match make() {
        Ok(p) => Some(p),
        Err(e) => {
            tracing::warn!(error = %e, "corner draws: the conversion pass is not made; indirect mesh draws go the three-step way");
            None
        }
    })
    .as_ref()
}

fn make() -> windows::core::Result<Pass> {
    let device = &host().ok_or_else(windows::core::Error::empty)?.device;
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    // SAFETY: source and names live through the call; out pointers ours.
    let compiled = unsafe {
        D3DCompile(
            SOURCE.as_ptr().cast(),
            SOURCE.len(),
            s!("corner"),
            None,
            None,
            s!("main"),
            s!("cs_5_1"),
            0,
            0,
            &mut code,
            Some(&mut errors),
        )
    };
    if let Err(e) = compiled {
        if let Some(errors) = errors {
            // SAFETY: the blob's own bytes.
            let text = unsafe {
                std::slice::from_raw_parts(errors.GetBufferPointer().cast::<u8>(), errors.GetBufferSize())
            };
            tracing::warn!("corner draws: the pass did not compile: {}", String::from_utf8_lossy(text));
        }
        return Err(e);
    }
    let code = code.ok_or_else(windows::core::Error::empty)?;
    let srv = |register| crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV, register);
    let root = crate::host::root_signature_from_params(
        device,
        &[srv(0), srv(1), srv(2), srv(3), srv(4), crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 0)],
    )?;
    // SAFETY: the blob's own bytes.
    unsafe {
        let bytes = std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize());
        let pso = device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(&root),
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: bytes.as_ptr().cast(), BytecodeLength: bytes.len() },
            ..Default::default()
        })?;
        Ok(Pass { root, pso })
    }
}

static RECENT: std::sync::Mutex<Vec<std::sync::Weak<crate::shadow::Shadow>>> = std::sync::Mutex::new(Vec::new());

fn recent(first: &std::sync::Arc<crate::shadow::Shadow>) -> Vec<(u64, ID3D12Resource)> {
    let mut copies = RECENT.lock().unwrap_or_else(|e| e.into_inner());
    let live: Vec<_> =
        copies.iter().filter_map(std::sync::Weak::upgrade).filter(|c| c.id() != first.id()).collect();
    *copies = std::iter::once(first).chain(&live).take(SOURCES).map(std::sync::Arc::downgrade).collect();
    live.iter().map(|c| (c.id(), c.buffer.clone())).collect()
}

pub(crate) struct Batch {
    table: usize,
    pub(crate) scratch: ID3D12Resource,
    base: u64,
    sources: [u64; SOURCES],
    known: Vec<(u32, u32, u32)>,
}

// SAFETY: table is the list's own upload memory; D3D12 objects are free-threaded.
unsafe impl Send for Batch {}

impl Batch {
    pub(crate) fn open(list: &HostList, first: &std::sync::Arc<crate::shadow::Shadow>) -> Option<Batch> {
        let p = pass()?;
        let (jobs_gpu, jobs) = list.scratch(TABLE)?;
        let (scratch, base) = list.indirect_slot(u64::from(JOBS) * u64::from(SLOT))?;
        let gpu = |b: &ID3D12Resource| {
            // SAFETY: a live buffer.
            Some(unsafe { b.GetGPUVirtualAddress() }).filter(|at| at.is_multiple_of(4))
        };
        let mut ids = [0u64; SOURCES];
        let mut sources = [gpu(&first.buffer)?; SOURCES];
        ids[0] = first.id();
        for (i, (id, buffer)) in recent(first).iter().take(SOURCES - 1).enumerate() {
            if let Some(at) = gpu(buffer) {
                list.keep(buffer);
                (ids[i + 1], sources[i + 1]) = (*id, at);
            }
        }
        // SAFETY: the list's own upload memory, written before it runs.
        unsafe { jobs.cast::<u32>().write_volatile(0) };
        let out = gpu(&scratch)? + base;
        // SAFETY: an open list; our root signature and pipeline; live buffers.
        unsafe {
            let l = &list.list;
            l.SetComputeRootSignature(&p.root);
            l.SetPipelineState(&p.pso);
            for (i, source) in sources.into_iter().enumerate() {
                l.SetComputeRootShaderResourceView(i as u32, source);
            }
            l.SetComputeRootShaderResourceView(4, jobs_gpu);
            l.SetComputeRootUnorderedAccessView(5, out);
            l.Dispatch(JOBS / 64, 1, 1);
        }
        crate::barriers::clamp_after(list, &scratch);
        let passes = PASSES.fetch_add(1, Ordering::Relaxed) + 1;
        if passes.is_power_of_two() || passes.is_multiple_of(50_000) {
            let drawn = DRAWN.load(Ordering::Relaxed);
            tracing::info!(
                passes,
                drawn,
                per_pass = %format!("{:.1}", drawn as f64 / passes as f64),
                "corner draws: indirect mesh records converted on the card, one wait a pass"
            );
        }
        Some(Batch { table: jobs as usize, scratch, base, sources: ids, known: Vec::with_capacity(32) })
    }

    pub(crate) fn place(&mut self, id: u64, offset: u64, vertices: u32) -> Option<u64> {
        let source = self.sources.iter().position(|&s| s == id)? as u32;
        let word = u32::try_from(offset / 4).ok().filter(|_| offset.is_multiple_of(4))?;
        word.checked_add(3)?;
        let key = (source, word, vertices);
        let place = |i: usize| self.base + i as u64 * u64::from(SLOT);
        if let Some(i) = self.known.iter().position(|k| *k == key) {
            return Some(place(i));
        }
        let i = self.known.len();
        if i == JOBS as usize {
            return None;
        }
        let out_word = u32::try_from(i as u64 * u64::from(SLOT) / 4).ok()?;
        self.known.push(key);
        let table = self.table as *mut u32;
        // SAFETY: inside the table (`i < JOBS`).
        unsafe {
            let to = table.add(4 + 4 * i);
            to.write_volatile(source);
            to.add(1).write_volatile(word);
            to.add(2).write_volatile(out_word);
            to.add(3).write_volatile(vertices);
            table.write_volatile(i as u32 + 1);
        }
        Some(place(i))
    }
}

#[cfg(test)]
mod tests {
    use super::{JOBS, PASCAL_HANGS, SLOT, TABLE};

    #[test]
    fn the_hangs_are_shader_hashes() {
        for h in PASCAL_HANGS {
            assert_eq!(h.len(), 16);
            assert!(h.bytes().all(|b| b.is_ascii_hexdigit()));
        }
    }

    #[test]
    fn a_pass_covers_its_table() {
        assert_eq!(JOBS % 64, 0);
        assert_eq!(TABLE, 16 + 16 * u64::from(JOBS));
        assert_eq!(SLOT, 16);
    }
}

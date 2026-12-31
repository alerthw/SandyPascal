//! Cards without mesh shaders (GTX 10 / Pascal, GTX 9 / Maxwell, Volta):
//! the mesh shader patch's `d3d12.dll` beside `larp.exe`.
//!
//! The title draws its world with mesh shaders. A card without them has
//! every mesh pipeline refused (`crate::pipeline::host`), and nothing of
//! the world is drawn. The mesh shader patch (a GPL-3.0 build of
//! JimmyMcThiccus/ff7-rebirth-mesh-shaderless-patch, the one AMRIATO ships
//! beside its exe: `d3d12.dll` plus its `meshemu\` folder with
//! `tools\meshemu-conv.exe`) sits in front of Windows' `d3d12.dll`, reports
//! mesh shaders, and runs each mesh draw as a compute pass that writes an
//! index buffer, a barrier, and an indexed draw whose vertex shader is the
//! mesh program again: three steps that each wait for the one before, for
//! every mesh draw, thousands of times a frame. The patch is loaded before
//! ours by the usual DLL search (the exe's folder first) and keeps the
//! Agility SDK export of `larp.exe` working, since it forwards to the
//! system `d3d12.dll`.
//!
//! What this module adds:
//! * knowing that the patch is there: the log says so, a refused mesh
//!   pipeline says where to put the patch, and the GPU hangs measured on a
//!   GTX 1080 under that patch are avoided ([`pascal_left_out`]);
//! * the patch's "corner" draws for indirect mesh dispatches (ported from
//!   AMRIATO 0.8q, `victory-gpu` `meshemu.rs` and `indirect::batch`). For
//!   most programs the patch has a conversion to one vertex shader run per
//!   corner of each primitive slot, so a mesh dispatch becomes
//!   `DrawInstanced(vertices, groups)`, one step that waits for nothing. A
//!   direct dispatch the patch converts itself. An indirect one it cannot:
//!   the group count is in a buffer, and a draw record is four words where
//!   a mesh record is three. So [`Batch`] converts the records on the card,
//!   many executions per pass and one wait per pass, and the execution is
//!   recorded with a draw signature while the mesh pipeline is bound: the
//!   patch puts its corner pipeline there. `LARP_MESH_CORNER=0`: not asked,
//!   every mesh draw goes the patch's three-step way.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::{Interface, s};

use crate::barriers::{
    ACCESS_INDEX_BUFFER, ACCESS_INDIRECT_ARGUMENT, ACCESS_SHADER_RESOURCE, ACCESS_UNORDERED_ACCESS,
    SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT, SYNC_INDEX_INPUT, clamp_after, own_buffer,
};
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
            // never intercept d3d12.dll with the Pascal mesh-emulation proxy.
            "native" => return MeshemuPolicy::ForceOff,
            // Non-mesh GPU selected by universal launcher (GTX 10, RX 400/500, RX 5000):
            // use meshemu proxy automatically on native Windows (opt-in on Wine/Proton).
            "emulated" => {
                return if crate::vendor::runs_under_wine() {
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

/// The mesh shader patch's module: the `d3d12.dll` beside the exe, loaded by
/// full path once (or `System32\d3d12.dll` when bypassed via `LARP_MESHEMU=0`,
/// `SP_MESH=native`, Wine, or auto-detected native hardware Mesh Shaders).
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
            if crate::vendor::runs_under_wine() {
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
        // SAFETY: a valid NUL-terminated path to a file beside the exe; the
        // module stays loaded for the life of the process.
        let module = unsafe { LoadLibraryW(wide.as_ptr()) };
        if module.is_null() {
            tracing::warn!(
                path = %beside.display(),
                error = %std::io::Error::last_os_error(),
                "mesh shaders: could not load the d3d12.dll beside the exe"
            );
            return 0;
        }
        // SAFETY: a plain export lookup on the module just loaded.
        let patch = unsafe { GetProcAddress(module, c"MeshemuSkips".as_ptr().cast()) }.is_some();
        tracing::info!(
            path = %beside.display(),
            patch,
            "mesh shaders: loaded the d3d12.dll beside the exe"
        );
        module as usize
    })
}

/// The patch's module (see [`proxy_module`]): the one the delay-load hook
/// binds the layer's `d3d12.dll` imports to. Asked once after the device is
/// made, long after the first load.
fn export(name: &std::ffi::CStr) -> Option<usize> {
    use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
    let module = proxy_module();
    if module == 0 {
        return None;
    }
    // SAFETY: the proxy module stays loaded for the life of the process; a
    // plain export lookup.
    unsafe { GetProcAddress(module as *mut std::ffi::c_void, name.as_ptr().cast()).map(|f| f as usize) }
}

/// Loads the mesh shader patch's `d3d12.dll` from the exe's folder by full
/// path, as early as possible (before mods and the title). The delay-load
/// hook pins the layer's delay-loaded `d3d12.dll` imports to this module.
/// Called from `main` before `mods::load_mods`.
pub(crate) fn preload() {
    let _ = proxy_module();
}

/// Whether the loaded `d3d12.dll` is the mesh shader patch (it exports
/// `MeshemuSkips`). Asked once the device is made.
pub(crate) fn patch() -> bool {
    static PATCH: OnceLock<bool> = OnceLock::new();
    *PATCH.get_or_init(|| {
        let found = export(c"MeshemuSkips").is_some();
        tracing::info!(
            patch = found,
            "mesh shaders: the mesh shader patch's d3d12.dll (cards without mesh shaders) is {}",
            if found { "loaded: mesh draws are emulated" } else { "not loaded" }
        );
        found
    })
}

/// Compute programs that hung a GTX 1080 under the mesh shader patch at the
/// same points of the story in every run ("Graphics TEX Exception: TEX
/// LAYOUT", nvlddmkm event 13, DEVICE_HUNG): the prison cutscene about 70 s
/// in, and the robbery about 13 minutes in. Measured with AMRIATO 0.8q on
/// 2026-12-04; nothing was seen missing without them over 25 minutes.
/// Their neighbour `9146291b38ea9ce1` must stay: without it the characters'
/// bodies are not drawn.
const PASCAL_HANGS: [&str; 2] = ["0452fc2d2e2fc4c3", "fc5e66f8f873d3bb"];

/// Whether `hash` is one of [`PASCAL_HANGS`] and is left out: only with the
/// mesh shader patch loaded (the cards that need it are the cards these
/// hang), unless `LARP_PASCAL_HANGS=1` keeps them.
pub(crate) fn pascal_left_out(hash: &str) -> bool {
    static KEEP: OnceLock<bool> = OnceLock::new();
    if *KEEP.get_or_init(|| std::env::var_os("LARP_PASCAL_HANGS").is_some_and(|v| v == "1")) {
        return false;
    }
    PASCAL_HANGS.iter().any(|h| h.eq_ignore_ascii_case(hash)) && patch()
}

/// The root signature DWORDs the patch's three-step draw adds to a mesh
/// pipeline's: three root descriptors and three constants (`proxy.cpp`,
/// `cost + 3 * 2 + kEmuOffDwords <= 64`).
pub(crate) const STEP_DWORDS: u32 = 9;

/// The most DWORDs a mesh pipeline's own root signature may take with this
/// mesh program (its DXIL container) if the patch is to draw it.
///
/// A program with a corner conversion ([`corner`]) needs nothing more in the
/// root signature. One without (group memory, barriers, wave and quad
/// operations, writes) goes the three-step way, and with fewer than
/// [`STEP_DWORDS`] left the patch makes no pipeline at all: every draw is
/// dropped ("root signature too large for emulation params" and
/// "ExecuteIndirect(DispatchMesh) skipped (null pipeline)" in its log; pieces
/// of the ground missing, with the grass on them drawn). `None`: no patch, a
/// corner program, or `LARP_MESH_ROOM=0`.
pub(crate) fn root_room(dxil: &[u8]) -> Option<u32> {
    static ON: OnceLock<bool> = OnceLock::new();
    let on = *ON.get_or_init(|| !std::env::var_os("LARP_MESH_ROOM").is_some_and(|v| v == "0"));
    (on && patch() && three_steps(dxil)).then_some(larp_shader::emit::ROOT_SIGNATURE_DWORDS - STEP_DWORDS)
}

/// Whether the patch's converter finds no corner form for a mesh program our
/// translator wrote (`vs_mode_blocker` in its `ir.rs`), by the names the
/// bitcode declares. The translator writes each character of a name as two
/// 6-bit groups, at any bit of the stream (`emit::bitcode`, the value symbol
/// table): the names are found there without reading the module.
fn three_steps(dxil: &[u8]) -> bool {
    const PREFIX: &[u8] = b"dx.op";
    let code = |c: u8| u64::from((c & 31) | 32) | u64::from(c >> 5) << 6;
    let pattern = |name: &[u8]| name.iter().rev().fold(0u64, |p, &c| p << 12 | code(c));
    let (op, lds) = (pattern(PREFIX), pattern(b"lds"));
    let bits = dxil.len() * 8;
    // 12 bits at bit `at`, as a character.
    let letter = |at: usize| -> Option<u8> {
        let from = at / 8;
        let word = dxil.get(from..from + 3)?;
        let v = (u32::from(word[0]) | u32::from(word[1]) << 8 | u32::from(word[2]) << 16) >> (at % 8);
        (v & 0x20 != 0 && v & 0x800 == 0).then_some(((v & 31) | (v >> 6 & 31) << 5) as u8)
    };
    let mut window = 0u64;
    for at in 0..bits {
        // The last 60 bits, the newest on top.
        window = window >> 1 | u64::from(dxil[at / 8] >> (at % 8) & 1) << 59;
        // Group memory: the global `lds`, address space 3.
        if window >> 24 == lds {
            return true;
        }
        if window != op {
            continue;
        }
        let mut name = [0u8; 24];
        for (i, to) in name.iter_mut().enumerate() {
            *to = letter(at + 1 + i * 12).unwrap_or(0);
        }
        let name = &name[1..];
        let blocks = [&b"barrier"[..], b"quad", b"bufferStore", b"rawBufferStore", b"textureStore", b"atomic", b"bufferUpdateCounter"];
        if blocks.iter().any(|b| name.starts_with(b))
            || (name.starts_with(b"wave") && !name.starts_with(b"waveReadLaneFirst.i32"))
        {
            return true;
        }
    }
    false
}

type Ask = unsafe extern "C" fn(*mut std::ffi::c_void) -> u32;

/// The patch's `MeshemuCorner`, once its module is loaded; none without the
/// patch, with an older one, or with `LARP_MESH_CORNER=0`.
fn ask() -> Option<Ask> {
    static FOUND: OnceLock<usize> = OnceLock::new();
    let found = *FOUND.get_or_init(|| {
        if std::env::var_os("LARP_MESH_CORNER").is_some_and(|v| v == "0") || !patch() {
            return 0;
        }
        let f = export(c"MeshemuCorner").unwrap_or(0);
        tracing::info!(
            found = f != 0,
            "indirect mesh draws in one step where the mesh shader patch has a corner conversion (its \
             meshemu\\corner.txt; LARP_MESH_CORNER=0: not asked)"
        );
        f
    });
    // SAFETY: the address of the export, of that type.
    (found != 0).then(|| unsafe { std::mem::transmute::<usize, Ask>(found) })
}

/// The vertices a group of `pso`'s corner draw, 0 if the patch draws it the
/// three-step way (no patch, no conversion yet, or switched off).
pub(crate) fn corner(pso: &ID3D12PipelineState) -> u32 {
    match ask() {
        // SAFETY: the patch's function, with a pipeline it made.
        Some(f) => unsafe { f(pso.as_raw()) },
        None => 0,
    }
}

type Counts = unsafe extern "C" fn(*mut u64, u32) -> u32;

/// The patch's `MeshemuCounts` (its builds from 2026-12-22 on): mesh pipelines
/// made as corner draws, in three steps, empty until their model is converted,
/// and with the conversion made for another surface of their model; then the
/// mesh draws it dropped so far. None without the patch or with an older one.
fn counts() -> Option<[u64; 5]> {
    static FOUND: OnceLock<usize> = OnceLock::new();
    let found = *FOUND.get_or_init(|| export(c"MeshemuCounts").unwrap_or(0));
    if found == 0 {
        return None;
    }
    let mut out = [0; 5];
    // SAFETY: the address of the export, of that type; it writes no more than
    // the length it is given.
    let there = unsafe { std::mem::transmute::<usize, Counts>(found)(out.as_mut_ptr(), out.len() as u32) };
    (there as usize >= out.len()).then_some(out)
}

/// What the 5 s report says of the mesh draws the patch dropped since the last
/// one: `total` so far, `last` as of then.
fn dropped_line(total: u64, last: &AtomicU64, frames: f64, empty: u64) -> Option<String> {
    if frames <= 0.0 {
        return None;
    }
    let since = total.saturating_sub(last.swap(total, Ordering::Relaxed));
    (since != 0).then(|| {
        format!(
            "missing from the picture: {:.0} mesh draws a frame, whose models have no conversion for this card yet \
             ({empty} mesh pipelines made without one since the start; the mesh shader patch converts them now, see \
             meshemu\\convert.log)",
            (since as f64 / frames).ceil()
        )
    })
}

/// The mesh draws the patch dropped, in the 5 s report. Said as a warning:
/// floors, walls and roads are missing then, and the patch's own log, which
/// stops at so many lines of a kind, was the only place that told.
pub(crate) fn report(frames: f64) {
    static LAST: AtomicU64 = AtomicU64::new(0);
    if let Some([_, _, empty, _, dropped]) = counts()
        && let Some(line) = dropped_line(dropped, &LAST, frames, empty)
    {
        tracing::warn!("{line}");
    }
    if indexed() == Indexed::Turns
        && let Some(line) = TURNS.lock().unwrap_or_else(|e| e.into_inner()).line()
    {
        tracing::info!("{line}");
    }
}

/// Mesh draws recorded as corner draws; those of them drawn indexed; those
/// the title gave the groups of itself, and among these the ones left to the
/// patch as no batch was open. Since the start, as the passes.
static DRAWN: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static PASSES: AtomicU64 = AtomicU64::new(0);
/// Of the draws left to the patch ([`left`]): their groups, and how many of
/// them have up to 4, up to 32, up to 256 and more.
static LEFT: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// Whether the mesh draws are indexed where their program has a recipe
/// (`LARP_MESH_INDEXED`): `0`, no; `ab`, by turns for [`TURN`] frames each,
/// and the log says how long the frames of either take.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Indexed {
    Off,
    On,
    Turns,
}

impl Indexed {
    fn of(value: Option<&str>) -> Indexed {
        match value.map(str::trim) {
            Some("0" | "off") => Indexed::Off,
            Some("ab") => Indexed::Turns,
            _ => Indexed::On,
        }
    }
}

fn indexed() -> Indexed {
    static SET: OnceLock<Indexed> = OnceLock::new();
    *SET.get_or_init(|| Indexed::of(std::env::var("LARP_MESH_INDEXED").ok().as_deref()))
}

/// The frames of a turn of `LARP_MESH_INDEXED=ab`, and those at its start
/// that still hold work of the turn before and are not counted.
const TURN: u64 = 32;
const SETTLE: u64 = 6;

/// The frame times of the two turns: indexed, and not.
#[derive(Default)]
struct Turns {
    frame: u64,
    since: Option<std::time::Instant>,
    ms: [f64; 2],
    frames: [u32; 2],
}

impl Turns {
    fn indexed(frame: u64) -> bool {
        frame / TURN % 2 == 0
    }

    /// Frame `frame` is being recorded at `now`: the one before it is over.
    fn at(&mut self, frame: u64, now: std::time::Instant) {
        if self.frame == frame && self.since.is_some() {
            return;
        }
        let before = self.since.replace(now);
        if let Some(before) = before
            && self.frame + 1 == frame
            && self.frame % TURN >= SETTLE
        {
            let k = usize::from(!Turns::indexed(self.frame));
            self.ms[k] += (now - before).as_secs_f64() * 1e3;
            self.frames[k] += 1;
        }
        self.frame = frame;
    }

    /// What the report says of them, which begins anew.
    fn line(&mut self) -> Option<String> {
        let ([a, b], [n, m]) = (std::mem::take(&mut self.ms), std::mem::take(&mut self.frames));
        (n != 0 && m != 0).then(|| {
            let (a, b) = (a / f64::from(n), b / f64::from(m));
            format!(
                "mesh draws by turns: {a:.2} ms a frame indexed ({n} frames), {b:.2} ms corner by corner ({m} frames), \
                 {:+.1} %",
                (a / b - 1.0) * 100.0
            )
        })
    }
}

static TURNS: std::sync::Mutex<Turns> =
    std::sync::Mutex::new(Turns { frame: 0, since: None, ms: [0.0; 2], frames: [0; 2] });

/// Whether a mesh draw recorded now is indexed if it can be.
pub(crate) fn indexed_now() -> bool {
    match indexed() {
        Indexed::Off => false,
        Indexed::On => true,
        Indexed::Turns => {
            let frame = crate::frame::current();
            TURNS.lock().unwrap_or_else(|e| e.into_inner()).at(frame, std::time::Instant::now());
            Turns::indexed(frame)
        }
    }
}

/// The jobs of one batch.
const JOBS: u32 = 256;
/// The bytes of a converted record's place: one draw record; and an indexed
/// draw's, where a batch has those.
pub(crate) const SLOT: u32 = 16;
pub(crate) const INDEXED_SLOT: u32 = 4 * RECORD;
/// The host copies one pass can read.
const SOURCES: usize = 4;

/// The indices of a mesh group: three for each of the 128 triangles it can
/// have. The patch draws a program without them only corner by corner.
const CORNERS: u32 = 384;
/// The index buffer: room for the groups of one batch, [`MOST`]. Every batch
/// writes it again once the draws of the one before have read it.
const INDEX_BYTES: u32 = 32 << 20;
/// Its first indices, 0 to [`CORNERS`] less one, are nobody's own.
const FIRST: u32 = CORNERS;
const MOST: u32 = (INDEX_BYTES / 4 - FIRST) / CORNERS;
/// The words of a job in the table, of a record's place, and of what the
/// second pass reads of a job; where the parts of the plan begin
/// (`meshindex.hlsl`).
const JOB_WORDS: u32 = 12;
const RECORD: u32 = 5;
const READY_WORDS: u32 = 8;
const ENDS: u32 = JOBS * RECORD;
const ARGUMENTS: u32 = ENDS + JOBS;
const READY: u32 = ARGUMENTS + 4;
const PLAN: u64 = 4 * (READY + JOBS * READY_WORDS) as u64;

/// The conversion pass of a batch without indexed draws. Per job: the source
/// (0-3), the record's word in it, the word of its place in the pass's
/// output, the vertices a group. A record over the most a dispatch runs is a
/// slot the title has not filled (it leaves all ones there): it draws
/// nothing, as the argument clamp makes it (`crate::indirect`). Mesh
/// dispatches of the console's are one-dimensional. Written for both
/// compilers `D3DCompile` may be (no byte-address methods, no embedded root
/// signature).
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

/// The two passes of a batch with indexed draws (`meshindex.hlsl`), for a view
/// heap whose slot `memory` shows the title memory in place and whose last is
/// `last` (`larp_shader::emit`: the words of the table lists name them).
fn index_source(memory: u32, last: u32) -> String {
    let words = [
        ("JOBS", JOBS),
        ("JOB_WORDS", JOB_WORDS),
        ("RECORD", RECORD),
        ("ENDS", ENDS),
        ("ARGUMENTS", ARGUMENTS),
        ("READY", READY),
        ("READY_WORDS", READY_WORDS),
        ("CORNERS", CORNERS),
        ("FIRST", FIRST),
        ("MOST", MOST),
        ("MEMORY", memory),
        ("LAST", last),
    ];
    let mut source: String = words.iter().map(|(name, value)| format!("#define {name} {value}\n")).collect();
    source.push_str(include_str!("meshindex.hlsl"));
    source
}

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

/// The program at `entry` of `source`, compiled for cs_5_1.
fn compile(source: &str, entry: windows::core::PCSTR, flags: u32) -> windows::core::Result<ID3DBlob> {
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    // SAFETY: the source and names live through the call; out pointers ours.
    let compiled = unsafe {
        D3DCompile(
            source.as_ptr().cast(),
            source.len(),
            s!("corner"),
            None,
            None,
            entry,
            s!("cs_5_1"),
            flags,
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
            tracing::warn!("corner draws: a pass did not compile: {}", String::from_utf8_lossy(text));
        }
        return Err(e);
    }
    code.ok_or_else(windows::core::Error::empty)
}

fn compute_pipeline(root: &ID3D12RootSignature, code: &ID3DBlob) -> windows::core::Result<ID3D12PipelineState> {
    let device = &host().ok_or_else(windows::core::Error::empty)?.device;
    // SAFETY: the blob's own bytes, and a live root signature.
    unsafe {
        let bytes = std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize());
        device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(root),
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: bytes.as_ptr().cast(), BytecodeLength: bytes.len() },
            ..Default::default()
        })
    }
}

fn make() -> windows::core::Result<Pass> {
    let device = &host().ok_or_else(windows::core::Error::empty)?.device;
    let code = compile(SOURCE, s!("main"), 0)?;
    let srv = |register| crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV, register);
    let root = crate::host::root_signature_from_params(
        device,
        &[srv(0), srv(1), srv(2), srv(3), srv(4), crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 0)],
    )?;
    Ok(Pass { pso: compute_pipeline(&root, &code)?, root })
}

/// What a batch with indexed draws records and writes.
struct IndexPass {
    root: ID3D12RootSignature,
    lay: ID3D12PipelineState,
    fill: ID3D12PipelineState,
    dispatch: ID3D12CommandSignature,
    indices: ID3D12Resource,
    address: u64,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for IndexPass {}
// SAFETY: as above.
unsafe impl Sync for IndexPass {}

/// None where the mesh draws are not to be indexed, the patch does not tell
/// how its programs find their triangles, or the passes cannot be made.
fn index_pass() -> Option<&'static IndexPass> {
    static PASS: OnceLock<Option<IndexPass>> = OnceLock::new();
    PASS.get_or_init(|| {
        if !reads_for_vertices() {
            return None;
        }
        // (without a limit shaders are translated with none)
        let last = match larp_shader::emit::view_heap_limit() {
            0 => larp_shader::emit::TABLE_SLOT_MASK,
            last => last,
        };
        match make_index(larp_shader::emit::heap_view_slot(), last) {
            Ok(p) => {
                tracing::info!(
                    set = ?indexed(),
                    groups = MOST,
                    "mesh draws: indexed where the mesh shader patch knows how a program finds its triangles, their \
                     indices written on the card (LARP_MESH_INDEXED=0: corner by corner)"
                );
                Some(p)
            }
            Err(e) => {
                tracing::warn!(error = %e, "mesh draws: the index passes are not made; they are drawn corner by corner");
                None
            }
        }
    })
    .as_ref()
}

fn make_index(memory: u32, last: u32) -> windows::core::Result<IndexPass> {
    const UNBOUNDED: u32 = 1 << 20;
    const OPTIMIZE: u32 = 1 << 15;
    let none = windows::core::Error::empty;
    let host = host().ok_or_else(none)?;
    let source = index_source(memory, last);
    let (lay, fill) = (compile(&source, s!("lay"), UNBOUNDED | OPTIMIZE)?, compile(&source, s!("fill"), UNBOUNDED | OPTIMIZE)?);
    let heap = |space| D3D12_DESCRIPTOR_RANGE {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
        NumDescriptors: u32::MAX,
        BaseShaderRegister: 0,
        RegisterSpace: space,
        OffsetInDescriptorsFromTableStart: 0,
    };
    let (raw, typed) = (heap(1), heap(2));
    let table = |range: &D3D12_DESCRIPTOR_RANGE| D3D12_ROOT_PARAMETER {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
        Anonymous: D3D12_ROOT_PARAMETER_0 {
            DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE { NumDescriptorRanges: 1, pDescriptorRanges: range },
        },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    };
    let srv = |register| crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV, register);
    let uav = |register| crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, register);
    let root = crate::host::root_signature_from_params(
        &host.device,
        &[srv(0), srv(1), srv(2), srv(3), srv(4), uav(0), uav(1), srv(5), table(&raw), table(&typed)],
    )?;
    let size = u64::from(INDEX_BYTES);
    let indices = crate::heaps::buffer(
        &host.device,
        crate::heaps::Kind::Card,
        crate::hostmem::Pool::Bind,
        size,
        D3D12_RESOURCE_STATE_COMMON,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    )
    .or_else(|| host.uav_buffer(crate::hostmem::Pool::Bind, size))
    .ok_or_else(none)?;
    crate::host::name(&indices, || "indices of the mesh draws".to_owned());
    // SAFETY: a live buffer.
    let address = unsafe { indices.GetGPUVirtualAddress() };
    Ok(IndexPass {
        lay: compute_pipeline(&root, &lay)?,
        fill: compute_pipeline(&root, &fill)?,
        root,
        dispatch: crate::draw::dispatch_signature().ok_or_else(none)?,
        indices,
        address,
    })
}

/// Whether the index passes may run, which read what the mesh draws' vertex
/// shaders read, before them: the title's barriers that order those reads
/// order the passes' too (`crate::barriers`).
pub(crate) fn reads_for_vertices() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| indexed() != Indexed::Off && ask().is_some() && ask_indexed().is_some())
}

type AskIndexed = unsafe extern "C" fn(*mut std::ffi::c_void, *mut i32, u32) -> u32;

/// The patch's `MeshemuIndexed` (its builds from 2026-12-22 on).
fn ask_indexed() -> Option<AskIndexed> {
    static FOUND: OnceLock<usize> = OnceLock::new();
    let found = *FOUND.get_or_init(|| export(c"MeshemuIndexed").unwrap_or(0));
    // SAFETY: the address of the export, of that type.
    (found != 0).then(|| unsafe { std::mem::transmute::<usize, AskIndexed>(found) })
}

/// Where a buffer a mesh program finds its triangles in is bound.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    /// A raw view of its own, `t<t>` in `PROMOTED_TABLE_SRV_SPACE`; dword
    /// `shifts` of the stage's constants has the shifts of those views.
    View { t: u32, shifts: u32 },
    /// The stage's table lists (`SLOT_TABLES`), `at` bytes into the list
    /// whose start dword `list` of the constants has.
    Table { at: u32, list: u32 },
}

/// How a mesh program finds the triangles of a group: one of the few ways of
/// the title's programs, with where the buffers and the draw's word are. Found
/// and proven by the patch's converter (its `recipe.rs`, which describes them;
/// `meshindex.hlsl` does the same on the card).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Recipe {
    /// 1: a group past the last cluster draws the first; 2: the groups go
    /// round; 3: as 2, and a group can draw several small instances.
    order: u32,
    geometry: Place,
    /// The dword of the constants that says which clusters are visible.
    says: Option<u32>,
    /// The dword the program adds to its rows of constants. The layer gives
    /// it 0 (`USER_ZERO`).
    zero: Option<u32>,
    instances: Option<Place>,
    names: Option<Place>,
}

/// Words 2 to 9 of an indexed draw's job (`meshindex.hlsl`).
pub(crate) type Finds = [u32; 8];

impl Recipe {
    /// The patch's twelve numbers: the order, the geometry's place, the two
    /// dwords, the places of the instance records and of the lists' names. A
    /// place: 1, the register and the dword of the shifts; 2, the bytes and
    /// the dword of the list; -1 thrice, none.
    fn of(n: [i32; 12]) -> Option<Recipe> {
        let dword = |x: i32| u32::try_from(x).ok().filter(|&x| x < 64);
        let maybe = |x: i32| if x == -1 { Some(None) } else { dword(x).map(Some) };
        let place = |k: usize| {
            Some(match n[k] {
                -1 => None,
                1 => Some(Place::View { t: u32::try_from(n[k + 1]).ok().filter(|&t| t < 15)?, shifts: dword(n[k + 2])? }),
                2 => Some(Place::Table { at: u32::try_from(n[k + 1]).ok()?, list: dword(n[k + 2])? }),
                _ => return None,
            })
        };
        let recipe = Recipe {
            order: u32::try_from(n[0]).ok().filter(|o| (1..=3).contains(o))?,
            geometry: place(1)??,
            says: maybe(n[4])?,
            zero: maybe(n[5])?,
            instances: place(6)?,
            names: place(9)?,
        };
        (recipe.order != 3 || recipe.says.is_some() && recipe.instances.is_some()).then_some(recipe)
    }

    /// What the passes need for a draw with the root constants `constants`:
    /// `view` tells the heap slot of the raw view at a register, `tables` that
    /// of the view of the table lists. None if one of them is not known.
    pub(crate) fn finds(
        &self,
        constants: &[u32],
        view: impl Fn(u32) -> Option<u32>,
        tables: impl Fn() -> Option<u32>,
    ) -> Option<Finds> {
        let constant = |at: u32| constants.get(at as usize).copied();
        if let Some(zero) = self.zero
            && constant(zero)? != 0
        {
            return None;
        }
        let find = |p: Place| {
            Some(match p {
                Place::View { t, shifts } => [1, view(t)?, (constant(shifts)? >> (28 - 2 * t)) & 12],
                Place::Table { at, list } => [2, tables()?, ((constant(list)? >> 5) << 2).wrapping_add(at)],
            })
        };
        let maybe = |p: Option<Place>| p.map_or(Some([0; 3]), find);
        let (geometry, instances, names) = (find(self.geometry)?, maybe(self.instances)?, maybe(self.names)?);
        let says = self.says.map_or(Some(0), constant)?;
        let what = self.order | geometry[0] << 2 | instances[0] << 4 | names[0] << 6;
        Some([what, says, geometry[1], geometry[2], instances[1], instances[2], names[1], names[2]])
    }
}

/// How the patch draws a mesh pipeline in one step: the vertices a group is,
/// and the program's recipe if it has one and is drawn from an index buffer.
pub(crate) struct Way {
    pub(crate) vertices: u32,
    recipe: Option<Recipe>,
}

impl Way {
    /// The recipe, if the draw recorded now is to be indexed.
    pub(crate) fn recipe(&self) -> Option<&Recipe> {
        self.recipe.as_ref().filter(|_| indexed_now())
    }
}

/// The [`Way`] of `pso`, kept in `kept` from when there is one: none as yet or
/// at all, the patch draws it in three steps.
pub(crate) fn way<'a>(kept: &'a OnceLock<Way>, pso: &ID3D12PipelineState) -> Option<&'a Way> {
    if let Some(way) = kept.get() {
        return Some(way);
    }
    let vertices = corner(pso);
    (vertices != 0).then(|| {
        kept.get_or_init(|| {
            let recipe = ask_indexed().filter(|_| indexed() != Indexed::Off).and_then(|f| {
                let mut n = [0; 12];
                // SAFETY: the patch's function, with a pipeline it made and room for its numbers.
                let indices = unsafe { f(pso.as_raw(), n.as_mut_ptr(), n.len() as u32) };
                (indices == CORNERS).then(|| Recipe::of(n)).flatten()
            });
            Way { vertices, recipe }
        })
    })
}

/// The host copies indirect records were read from last: what a pass opens
/// with besides the one of the execution that opens it, as the executions
/// after it may read theirs from another one.
static RECENT: std::sync::Mutex<Vec<std::sync::Weak<crate::shadow::Shadow>>> = std::sync::Mutex::new(Vec::new());

/// [`RECENT`] that live, `first` put in front of them; the others.
fn recent(first: &std::sync::Arc<crate::shadow::Shadow>) -> Vec<(u64, ID3D12Resource)> {
    let mut copies = RECENT.lock().unwrap_or_else(|e| e.into_inner());
    let live: Vec<_> =
        copies.iter().filter_map(std::sync::Weak::upgrade).filter(|c| c.id() != first.id()).collect();
    *copies = std::iter::once(first).chain(&live).take(SOURCES).map(std::sync::Arc::downgrade).collect();
    live.iter().map(|c| (c.id(), c.buffer.clone())).collect()
}

/// The groups of a mesh draw: as many as the record at an offset of a host
/// copy says, or these.
#[derive(Clone, Copy)]
pub(crate) enum Groups<'a> {
    Record(&'a std::sync::Arc<crate::shadow::Shadow>, u64),
    Count(u32),
}

/// A job: (source, word, vertices), and an indexed draw's.
type Job = ((u32, u32, u32), Finds);

/// The jobs of a [`Batch`], in the order they came, each once.
struct Jobs {
    known: Vec<Job>,
    /// Where each is found again: at the place its hash names or the next
    /// free one after it, its number and one. (A mesh draw looked at the jobs
    /// one by one, a hundred of them on average, at every draw.)
    places: Box<[u16; Jobs::PLACES]>,
}

impl Jobs {
    /// Twice as many as there are jobs, so that a search ends.
    const PLACES: usize = 2 * JOBS as usize;

    fn new() -> Self {
        Self { known: Vec::with_capacity(32), places: Box::new([0; Jobs::PLACES]) }
    }

    fn hash(((source, word, vertices), finds): &Job) -> usize {
        const _: () = assert!(Jobs::PLACES.is_power_of_two());
        let mut h = u64::from(*word) | u64::from(source ^ vertices << 8) << 32;
        for pair in finds.chunks_exact(2) {
            h = (h ^ (u64::from(pair[0]) | u64::from(pair[1]) << 32)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
            h ^= h >> 29;
        }
        (h.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> (64 - Jobs::PLACES.trailing_zeros())) as usize
    }

    /// The number of `job`, and whether it is one of them only now. `None` if
    /// there is no room for it.
    fn put(&mut self, job: &Job) -> Option<(usize, bool)> {
        let mut at = Self::hash(job);
        loop {
            match usize::from(self.places[at]) {
                0 => break,
                n if self.known[n - 1] == *job => return Some((n - 1, false)),
                _ => at = (at + 1) % Jobs::PLACES,
            }
        }
        let i = self.known.len();
        if i == JOBS as usize {
            return None;
        }
        self.known.push(*job);
        self.places[at] = i as u16 + 1;
        Some((i, true))
    }
}

/// The records converted by one pass: its table in upload memory, which the
/// CPU goes on filling while the list is recorded (the pass is as wide as
/// the table, its threads past the count do nothing), and where the
/// converted records are.
pub(crate) struct Batch {
    /// The table (CPU address, alive until the list's reset).
    table: usize,
    /// The buffer and the offset of the first converted record.
    pub(crate) scratch: ID3D12Resource,
    base: u64,
    /// The host copies the pass reads, by number (0: none).
    sources: [u64; SOURCES],
    /// The jobs so far.
    jobs: Jobs,
    /// The first three of [`DRAWN`] from it, told when it ends: all threads
    /// that translate count there.
    drawn: [u32; 3],
    /// The start of the view heap whose slots the jobs of indexed draws name;
    /// none, the batch has no such draws.
    heap: Option<u64>,
}

// SAFETY: the table is the list's own upload memory; D3D12 objects are
// free-threaded. A batch lives in the draw state of one list.
unsafe impl Send for Batch {}

/// Where a buffer of words begins for the card.
fn gpu_address(buffer: &ID3D12Resource) -> Option<u64> {
    // SAFETY: a live buffer.
    Some(unsafe { buffer.GetGPUVirtualAddress() }).filter(|at| at.is_multiple_of(4))
}

impl Batch {
    /// Opens a batch in `list`: records the pass, which converts the
    /// records of the draws recorded after it, of `first`'s host copy and of
    /// the recent ones, and with a view heap (its start) the pass that writes
    /// the indices of those among them that are indexed. Replaces the list's
    /// compute root signature and its pipeline. `None` without the passes, or
    /// without room.
    pub(crate) fn open(
        list: &HostList,
        first: &std::sync::Arc<crate::shadow::Shadow>,
        heap: Option<D3D12_GPU_DESCRIPTOR_HANDLE>,
    ) -> Option<Batch> {
        // A source there is none of is the first again, which no job names.
        let mut sources = [(0, gpu_address(&first.buffer)?); SOURCES];
        sources[0].0 = first.id();
        for (source, (id, buffer)) in sources[1..].iter_mut().zip(recent(first)) {
            if let Some(at) = gpu_address(&buffer) {
                // Read only if a job names it; kept alive for the list.
                list.keep(&buffer);
                *source = (id, at);
            }
        }
        let batch = Batch::over(list, sources, heap.and_then(|heap| index_pass().map(|p| (p, heap))))?;
        let passes = PASSES.fetch_add(1, Ordering::Relaxed) + 1;
        if passes.is_power_of_two() || passes.is_multiple_of(50_000) {
            let [drawn, indexed, direct, left] = [0, 1, 2, 3].map(|i: usize| DRAWN[i].load(Ordering::Relaxed));
            let [left_groups, sizes @ ..] = [0, 1, 2, 3, 4].map(|i: usize| LEFT[i].load(Ordering::Relaxed));
            tracing::info!(
                passes,
                drawn,
                per_pass = %format!("{:.1}", drawn as f64 / passes as f64),
                indexed,
                direct,
                left_to_the_patch = left,
                left_groups,
                left_of_4_32_256_more = ?sizes,
                "corner draws: mesh records converted on the card, a batch a pass"
            );
        }
        Some(batch)
    }

    /// [`Batch::open`] with the buffers it reads records from, each by its
    /// number and address, and the index passes with the start of the view
    /// heap, if any.
    fn over(
        list: &HostList,
        sources: [(u64, u64); SOURCES],
        index: Option<(&IndexPass, D3D12_GPU_DESCRIPTOR_HANDLE)>,
    ) -> Option<Batch> {
        let plain = if index.is_none() { Some(pass()?) } else { None };
        let (words, plan) = if index.is_some() { (JOB_WORDS, PLAN) } else { (4, u64::from(JOBS * SLOT)) };
        let (jobs_gpu, jobs) = list.scratch(16 + 4 * u64::from(JOBS * words))?;
        let (scratch, base) = list.indirect_slot(plan)?;
        let out = gpu_address(&scratch)? + base;
        // SAFETY: the list's own upload memory, written before it runs.
        unsafe { jobs.cast::<u32>().write_volatile(0) };
        // The title's barriers the list still holds back (`HostList::queue_barriers`)
        // order what the passes read: before them, not with the draw after.
        list.flush_pending_barriers();
        if let Some((p, _)) = &index {
            // The draws of the batch before have read its indices.
            own_buffer(
                list,
                &p.indices,
                [SYNC_INDEX_INPUT | SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
                [ACCESS_INDEX_BUFFER | ACCESS_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS],
            );
        }
        crate::cardzones::own(list, "layer: mesh records and indices");
        let l = &list.list;
        // SAFETY: an open list; our root signatures and pipelines; live
        // buffers, and the view heap bound to the list. The sources and what
        // the views show are read in the common state, ordered after their
        // writers by the title's barriers (widened to compute reads,
        // `crate::barriers`); the plan is the list's indirect scratch, which
        // no earlier execution of the list fetches (`HostList::indirect_slot`).
        unsafe {
            l.SetComputeRootSignature(match (&index, plain) {
                (Some((p, _)), _) => &p.root,
                (None, plain) => &plain?.root,
            });
            for (i, (_, source)) in sources.into_iter().enumerate() {
                l.SetComputeRootShaderResourceView(i as u32, source);
            }
            l.SetComputeRootShaderResourceView(4, jobs_gpu);
            l.SetComputeRootUnorderedAccessView(5, out);
            if let Some((p, heap)) = &index {
                l.SetComputeRootUnorderedAccessView(6, p.address);
                l.SetComputeRootShaderResourceView(7, out);
                l.SetComputeRootDescriptorTable(8, *heap);
                l.SetComputeRootDescriptorTable(9, *heap);
                l.SetPipelineState(&p.lay);
                l.Dispatch(1, 1, 1);
                own_buffer(
                    list,
                    &scratch,
                    [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING | SYNC_EXECUTE_INDIRECT],
                    [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE | ACCESS_INDIRECT_ARGUMENT],
                );
                l.SetPipelineState(&p.fill);
                l.ExecuteIndirect(&p.dispatch, 1, &scratch, base + 4 * u64::from(ARGUMENTS), None, 0);
                own_buffer(
                    list,
                    &p.indices,
                    [SYNC_COMPUTE_SHADING, SYNC_INDEX_INPUT],
                    [ACCESS_UNORDERED_ACCESS, ACCESS_INDEX_BUFFER],
                );
            } else {
                l.SetPipelineState(&plain?.pso);
                l.Dispatch(JOBS / 64, 1, 1);
                clamp_after(list, &scratch);
            }
        }
        Some(Batch {
            table: jobs as usize,
            scratch,
            base,
            sources: sources.map(|(id, _)| id),
            jobs: Jobs::new(),
            drawn: [0; 3],
            heap: index.map(|(_, heap)| heap.ptr),
        })
    }

    /// Whether a draw with the view heap that starts at `heap` can be in it.
    pub(crate) fn takes(&self, heap: Option<D3D12_GPU_DESCRIPTOR_HANDLE>) -> bool {
        self.heap.is_none() || self.heap == heap.map(|h| h.ptr)
    }

    /// Where, in [`Batch::scratch`], the draw record of a mesh draw of
    /// `groups` is once the passes have run, drawn as `vertices` vertices an
    /// instance and an instance a group, or indexed if `finds` tells how its
    /// triangles are found; and whether it is an indexed draw's. A job is
    /// added if there is none. `None` if the pass cannot read that copy or has
    /// no room left.
    pub(crate) fn place(&mut self, groups: Groups<'_>, vertices: u32, finds: Option<Finds>) -> Option<(u64, bool)> {
        let (source, word) = match groups {
            Groups::Record(copy, offset) => {
                let word = u32::try_from(offset / 4).ok().filter(|_| offset.is_multiple_of(4))?;
                word.checked_add(3)?;
                (self.sources.iter().position(|&s| s == copy.id())? as u32, word)
            }
            // (only the passes of indexed draws know these)
            Groups::Count(n) => {
                self.heap?;
                (SOURCES as u32, n)
            }
        };
        self.put(source, word, vertices, finds)
    }

    /// [`Batch::place`] for the record at word `word` of source `source`, or
    /// for `word` groups with the source after the last.
    fn put(&mut self, source: u32, word: u32, vertices: u32, finds: Option<Finds>) -> Option<(u64, bool)> {
        let finds = finds.filter(|_| self.heap.is_some()).unwrap_or([0; 8]);
        let indexed = self.heap.is_some();
        let key = ((source, word, vertices), finds);
        let slot = if indexed { INDEXED_SLOT } else { SLOT };
        let place = |i: usize| (self.base + i as u64 * u64::from(slot), finds[0] != 0);
        let (i, new) = self.jobs.put(&key)?;
        let at = place(i);
        if !new {
            return Some(at);
        }
        let table = self.table as *mut u32;
        // SAFETY: inside the table: fewer than [`JOBS`] jobs before it
        // ([`Batch::open`]).
        unsafe {
            if indexed {
                let to = table.add(4 + JOB_WORDS as usize * i);
                to.write_volatile(source);
                to.add(1).write_volatile(word);
                for (k, x) in finds.into_iter().enumerate() {
                    to.add(2 + k).write_volatile(x);
                }
                to.add(10).write_volatile(vertices);
            } else {
                let to = table.add(4 + 4 * i);
                to.write_volatile(source);
                to.add(1).write_volatile(word);
                to.add(2).write_volatile(i as u32 * SLOT / 4);
                to.add(3).write_volatile(vertices);
            }
            table.write_volatile(i as u32 + 1);
        }
        Some(at)
    }

    /// A mesh draw was recorded from it, `indexed` or not, its groups the
    /// title's own number (`direct`) or a record's.
    pub(crate) fn drew(&mut self, indexed: bool, direct: bool) {
        self.drawn[0] += 1;
        self.drawn[1] += u32::from(indexed);
        self.drawn[2] += u32::from(direct);
    }
}

impl Drop for Batch {
    fn drop(&mut self) {
        for (all, n) in DRAWN.iter().zip(self.drawn) {
            if n != 0 {
                all.fetch_add(u64::from(n), Ordering::Relaxed);
            }
        }
    }
}

/// The index buffer of the mesh draws.
pub(crate) fn index_view() -> Option<D3D12_INDEX_BUFFER_VIEW> {
    index_pass().map(|p| D3D12_INDEX_BUFFER_VIEW {
        BufferLocation: p.address,
        SizeInBytes: INDEX_BYTES,
        Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32_UINT,
    })
}

/// A mesh draw of `groups` groups, a number the title gave, was left to the
/// patch.
pub(crate) fn left(groups: u32) {
    DRAWN[3].fetch_add(1, Ordering::Relaxed);
    LEFT[0].fetch_add(u64::from(groups), Ordering::Relaxed);
    let size = match groups {
        0..=4 => 1,
        5..=32 => 2,
        33..=256 => 3,
        _ => 4,
    };
    LEFT[size].fetch_add(1, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_job_is_found_again_where_a_look_at_all_of_them_finds_it() {
        let mut jobs = Jobs::new();
        let mut known: Vec<Job> = Vec::new();
        let mut n = 0x1234_5678_9ABC_DEF1u64;
        let mut next = |most: u32| {
            n ^= n << 13;
            n ^= n >> 7;
            n ^= n << 17;
            (n >> 32) as u32 % most
        };
        let mut found = [0u32; 2];
        for _ in 0..4000 {
            // As the title's: few records, each drawn with several constants.
            let job = ((next(4), 3 * next(60), 3), [next(2), 0, next(3), 0, 0, next(2), 0, 7]);
            let i = known.iter().position(|k| *k == job);
            let put = jobs.put(&job);
            match i {
                Some(i) => assert_eq!(put, Some((i, false))),
                None if known.len() == JOBS as usize => assert_eq!(put, None),
                None => {
                    assert_eq!(put, Some((known.len(), true)));
                    known.push(job);
                }
            }
            found[usize::from(i.is_some())] += 1;
        }
        assert_eq!(jobs.known, known);
        assert_eq!(known.len(), JOBS as usize);
        assert!(found[0] > JOBS && found[1] > 200, "{found:?}");
        // Each of them still, now that there is no room for another.
        for (i, job) in known.iter().enumerate() {
            assert_eq!(jobs.put(job), Some((i, false)));
        }
    }

    #[test]
    fn mesh_draws_the_patch_dropped_are_told_once_and_by_frame() {
        let last = AtomicU64::new(0);
        assert_eq!(dropped_line(0, &last, 90.0, 0), None);
        let line = dropped_line(900, &last, 90.0, 12).unwrap();
        assert!(line.contains("picture: 10 mesh draws a frame"), "{line}");
        assert!(line.contains("(12 mesh pipelines"), "{line}");
        // None since: nothing to say. A few in many frames are not said to be none.
        assert_eq!(dropped_line(900, &last, 90.0, 12), None);
        assert!(dropped_line(901, &last, 90.0, 12).unwrap().contains(": 1 mesh draws a frame"));
        // No frame shown since: said with the next report.
        assert_eq!(dropped_line(1081, &last, 0.0, 12), None);
        assert!(dropped_line(1081, &last, 90.0, 12).unwrap().contains(": 2 mesh draws a frame"));
    }

    /// A bit stream with `names` as the translator writes them, from bit `shift`.
    fn names(shift: usize, names: &[&str]) -> Vec<u8> {
        let mut bits = vec![false; shift];
        for name in names {
            for c in name.bytes() {
                let v = u32::from((c & 31) | 32) | u32::from(c >> 5) << 6;
                bits.extend((0..12).map(|b| v >> b & 1 != 0));
            }
            bits.extend([true, true, false, false, false, true]);
        }
        bits.resize(bits.len() + 64, false);
        bits.chunks(8).map(|c| c.iter().enumerate().fold(0, |v, (i, &b)| v | u8::from(b) << i)).collect()
    }

    /// The programs the patch draws in three steps are told apart by the
    /// names in their bitcode, wherever those begin.
    #[test]
    fn three_step_programs_are_found_by_their_names() {
        for shift in 0..13 {
            let steps = |list: &[&str]| three_steps(&names(shift, list));
            assert!(!steps(&["main", "dx.op.threadIdInGroup.i32", "dx.op.waveReadLaneFirst.i32"]));
            assert!(steps(&["main", "dx.op.threadIdInGroup.i32", "dx.op.barrier"]));
            assert!(steps(&["dx.op.waveReadLaneFirst.i32", "dx.op.waveActiveBallot"]));
            assert!(steps(&["dx.op.quadReadLaneAt.i32"]));
            assert!(steps(&["lds", "main"]));
        }
        assert!(!three_steps(&[]));
        assert!(!three_steps(&[0xFF; 40]));
    }

    #[test]
    fn the_hangs_are_shader_hashes() {
        for h in PASCAL_HANGS {
            assert_eq!(h.len(), 16);
            assert!(h.bytes().all(|b| b.is_ascii_hexdigit()));
        }
    }

    #[test]
    fn the_parts_of_a_batch_fit_and_do_not_meet() {
        assert!(JOBS.is_multiple_of(64) && JOBS.is_power_of_two() && JOBS <= 1024);
        assert_eq!((SLOT, INDEXED_SLOT), (16, 20));
        assert_eq!((ENDS, ARGUMENTS, READY), (JOBS * RECORD, JOBS * (RECORD + 1), JOBS * (RECORD + 1) + 4));
        assert_eq!(PLAN, 4 * u64::from(READY + JOBS * READY_WORDS));
        // The indices of the last group that fits end in the buffer, and a
        // group has a thread group of the second pass.
        assert!(4 * (FIRST + MOST * CORNERS) <= INDEX_BYTES && 4 * (FIRST + (MOST + 1) * CORNERS) > INDEX_BYTES);
        assert!(MOST <= 65_535 && FIRST >= CORNERS && CORNERS.is_multiple_of(3) && CORNERS / 3 <= 1024);
    }

    #[test]
    fn mesh_draws_are_indexed_unless_told_otherwise() {
        for (value, set) in [
            (None, Indexed::On),
            (Some("1"), Indexed::On),
            (Some(" 0 "), Indexed::Off),
            (Some("off"), Indexed::Off),
            (Some("ab"), Indexed::Turns),
        ] {
            assert_eq!(Indexed::of(value), set, "{value:?}");
        }
    }

    #[test]
    fn turns_are_timed_apart_and_without_their_first_frames() {
        let mut turns = Turns::default();
        let mut now = std::time::Instant::now();
        // Indexed frames take 50 ms, the others 60; the first of a turn more.
        for frame in 0..4 * TURN {
            for _ in 0..3 {
                turns.at(frame, now);
            }
            let settles = frame % TURN < SETTLE;
            now += std::time::Duration::from_millis(match (settles, Turns::indexed(frame)) {
                (true, _) => 400,
                (_, true) => 50,
                _ => 60,
            });
        }
        let (n, m) = (2 * (TURN - SETTLE), 2 * (TURN - SETTLE) - 1);
        let line = turns.line().unwrap();
        assert!(line.contains(&format!("50.00 ms a frame indexed ({n} frames), 60.00 ms corner by corner ({m} frames)")), "{line}");
        assert!(line.ends_with("-16.7 %"), "{line}");
        // It begins anew, and says nothing of one kind alone.
        assert_eq!(turns.line(), None);
        // A frame that was not seen is not counted into the one before it.
        turns.at(4 * TURN + SETTLE, now);
        turns.at(4 * TURN + SETTLE + 2, now + std::time::Duration::from_secs(9));
        assert_eq!(turns.frames, [0; 2]);
    }

    #[test]
    fn recipes_are_read_from_the_patch() {
        let table = Recipe::of([3, 2, 64, 5, 2, -1, 2, 72, 5, 2, 80, 6]).unwrap();
        assert_eq!((table.order, table.geometry, table.says), (3, Place::Table { at: 64, list: 5 }, Some(2)));
        assert_eq!((table.instances, table.names), (Some(Place::Table { at: 72, list: 5 }), Some(Place::Table { at: 80, list: 6 })));
        let view = Recipe::of([1, 1, 0, 7, -1, 4, -1, -1, -1, -1, -1, -1]).unwrap();
        assert_eq!((view.geometry, view.says, view.zero), (Place::View { t: 0, shifts: 7 }, None, Some(4)));
        for wrong in [
            // No order, no geometry, no such register or dword or kind of place.
            [0, 1, 0, 7, -1, -1, -1, -1, -1, -1, -1, -1],
            [4, 1, 0, 7, -1, -1, -1, -1, -1, -1, -1, -1],
            [1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1],
            [1, 1, 15, 7, -1, -1, -1, -1, -1, -1, -1, -1],
            [1, 1, 0, 64, -1, -1, -1, -1, -1, -1, -1, -1],
            [1, 3, 0, 7, -1, -1, -1, -1, -1, -1, -1, -1],
            [1, 1, 0, 7, -2, -1, -1, -1, -1, -1, -1, -1],
            // Several instances a group, and nothing that says how many.
            [3, 1, 0, 7, 2, -1, -1, -1, -1, -1, -1, -1],
            [3, 1, 0, 7, -1, -1, 1, 1, 7, -1, -1, -1],
        ] {
            assert_eq!(Recipe::of(wrong), None, "{wrong:?}");
        }
    }

    #[test]
    fn a_job_names_slots_and_shifts() {
        let recipe = Recipe::of([2, 1, 3, 7, 1, 6, 2, 12, 2, -1, -1, -1]).unwrap();
        let mut constants = [0u32; 8];
        (constants[1], constants[2], constants[7]) = (0x1234_5678, 0x40 << 5, 0b11 << 24);
        let view = |t: u32| (t == 3).then_some(500);
        let finds = recipe.finds(&constants, view, || Some(900));
        assert_eq!(finds, Some([2 | 1 << 2 | 2 << 4, 0x1234_5678, 500, 12, 900, (0x40 << 2) + 12, 0, 0]));
        // A view, the lists or a dword that is not there; a row that is not the first.
        assert_eq!(recipe.finds(&constants, |_| None, || Some(900)), None);
        assert_eq!(recipe.finds(&constants, view, || None), None);
        assert_eq!(recipe.finds(&constants[..7], view, || Some(900)), None);
        constants[6] = 1;
        assert_eq!(recipe.finds(&constants, view, || Some(900)), None);
    }

    /// Numbers that look like chance, the same each time.
    struct Chance(u64);

    impl Chance {
        fn next(&mut self) -> u32 {
            self.0 = self.0.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f);
            let x = self.0 ^ self.0 >> 29;
            (x.wrapping_mul(0x94d0_49bb_1331_11eb) >> 32) as u32
        }

        fn below(&mut self, n: u32) -> u32 {
            self.next() % n
        }

        fn one_in(&mut self, n: u32) -> bool {
            self.below(n) == 0
        }
    }

    /// What the views of a made-up heap show, by slot: the words of a raw
    /// view, or the elements of a typed one.
    struct Made {
        views: std::collections::HashMap<u32, Vec<u32>>,
        own: u32,
        tables: u32,
        registers: [u32; 15],
    }

    impl Made {
        fn word(&self, slot: u32, at: u32) -> u32 {
            self.views[&slot].get((at / 4) as usize).copied().unwrap_or(0)
        }

        fn typed(&self, slot: u32, at: u32) -> u32 {
            self.views[&slot].get(at as usize).copied().unwrap_or(0)
        }

        fn view(&self, constants: &[u32], p: Place) -> (u32, u32) {
            match p {
                Place::View { t, shifts } => {
                    (self.registers[t as usize], constants[shifts as usize] >> (28 - 2 * t) & 12)
                }
                Place::Table { at, list } => {
                    let d = self.word(self.tables, (constants[list as usize] >> 5 << 2) + at);
                    if d >> 31 != 0 {
                        (self.own, d << 4)
                    } else {
                        (d & larp_shader::emit::TABLE_SLOT_MASK, d >> 26 & 12)
                    }
                }
            }
        }

        /// The vertices of triangle slot `slot` of group `group`, none if it
        /// draws nothing: the converter's `Recipe::triangle`, which it has
        /// checked against the programs themselves, in its own words.
        fn triangle(&self, r: &Recipe, constants: &[u32], group: u32, slot: u32) -> Option<[u32; 3]> {
            let (geometry, shift) = self.view(constants, r.geometry);
            let word = |at: u32| self.word(geometry, shift.wrapping_add(at));
            let clusters = word(0) & 0x1_ffff;
            let says = r.says.map_or(0, |d| constants[d as usize]);
            let packed = if r.order == 3 { says >> 29 } else { 0 };
            let (first, this, copy) = if packed == 0 {
                (group, group, 0)
            } else {
                let head = word(12);
                let first = group << packed;
                (first, first + slot / ((head & 127) + 1), slot / ((head >> 7 & 127) + 1))
            };
            let (mut instances, mut listed) = (0, None);
            if r.order == 3 {
                let record = |p: Place| {
                    let (buffer, shift) = self.view(constants, p);
                    self.word(buffer, (says << 2 & 0x1fff_fffc) + shift)
                };
                let by_record = says & 0x0800_0000 != 0;
                match (r.instances, r.names) {
                    (Some(p), None) if by_record && packed != 0 => instances = record(p) >> 15,
                    (Some(p), Some(names)) if says & 0x1000_0000 != 0 => {
                        if !by_record {
                            listed = Some((says & 1023, (says >> 6 & 0x1f_fff0) + this));
                        } else {
                            let r = record(p);
                            let mut this = this;
                            if packed != 0 {
                                instances = r >> 15;
                                this = instances.wrapping_sub(1).min(this);
                            }
                            if r & 0x7fff != 0x7fff {
                                let (buffer, shift) = self.view(constants, names);
                                listed = Some((self.word(buffer, shift + 2040) & 0x7ff_ffff, ((r & 0x7fff) << 4) + this));
                            }
                        }
                    }
                    _ => {}
                }
            } else if says & 0x1000_0000 != 0 {
                listed = Some((says & 1023, group + (says >> 6 & 0x1f_fff0)));
            }
            let cluster = match listed.map(|(list, at)| self.typed(list, at)) {
                Some(c) if r.order != 3 || c >> 31 == 0 => c & 0xffff,
                _ if r.order == 1 => if group < clusters { group } else { 0 },
                _ => this % clusters,
            };
            let head = word(12 + cluster * 16);
            let start = word(16 + cluster * 16) >> 16 | head << 1 & 0x1_0000;
            let (vertices, triangles) = ((head & 127) + 1, (head >> 7 & 127) + 1);
            let copies = if packed == 0 { 1 } else { (first + (1 << packed)).min(instances).wrapping_sub(first) };
            let (all_vertices, all_triangles) = (copies.wrapping_mul(vertices), copies.wrapping_mul(triangles));
            if slot >= all_triangles || !(1..=128).contains(&all_vertices) || !(1..=128).contains(&all_triangles) {
                return None;
            }
            let t = word((12 + clusters * 16).wrapping_add(slot.wrapping_sub(triangles * copy).wrapping_add(start).wrapping_mul(4)));
            let v = [0, 7, 14].map(|k| (t >> k & 127) + vertices * copy);
            (v.iter().all(|&v| v < all_vertices) && v[0] != v[1] && v[1] != v[2] && v[0] != v[2]).then_some(v)
        }
    }

    /// The two passes on the card, over made-up models, lists, records and
    /// tables, for every order and both kinds of place: each index is the one
    /// the recipe says, and each draw record. The last batch asks for more
    /// groups than the index buffer has room for.
    #[test]
    #[ignore = "requires D3D12 to run the passes and read back what they wrote"]
    fn the_card_writes_the_indices_the_recipe_says() {
        use crate::hostmem::Pool;
        const REGION: u32 = 1 << 16;
        let host = host().expect("D3D12 host");
        // Slots 2 to 1023, the lists, are named by 10 bits of a draw's word.
        const MEMORY: u32 = 1100;
        let pass = make_index(MEMORY, MEMORY + 9).expect("the index passes");
        let mut chance = Chance(20_261_222);
        let mut draws = [0u64; 5];
        for round in 0..6 {
            let (own, size) = (MEMORY, MEMORY + 10);
            // SAFETY: a plain heap of its own.
            let heap: ID3D12DescriptorHeap = unsafe {
                host.device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                        NumDescriptors: size,
                        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                        NodeMask: 0,
                    })
                    .unwrap()
            };
            let mut made = Made { views: Default::default(), own, tables: 0, registers: [0; 15] };
            const REGIONS: u32 = 64;
            let (memory, data) = host.upload_buffer(Pool::Upload, u64::from(REGIONS * REGION)).unwrap();
            let words = |region: u32| {
                // SAFETY: inside the mapped buffer; one slice at a time is made of a region.
                unsafe {
                    std::slice::from_raw_parts_mut(data.add((region * REGION) as usize).cast::<u32>(), REGION as usize / 4)
                }
            };
            let mut regions = 0..REGIONS;
            let mut slots = 2..1024;
            // A view of a new region that `fill` has filled: raw, or of numbers.
            let mut view = |made: &mut Made, slot: Option<u32>, raw: bool, fill: &mut dyn FnMut(&mut [u32])| {
                let slot = slot.unwrap_or_else(|| slots.next().unwrap());
                let region = regions.next().unwrap();
                fill(words(region));
                made.views.insert(slot, words(region).to_vec());
                let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: if raw {
                        windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32_TYPELESS
                    } else {
                        windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32_UINT
                    },
                    ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                        Buffer: D3D12_BUFFER_SRV {
                            FirstElement: u64::from(region * REGION / 4),
                            NumElements: REGION / 4,
                            StructureByteStride: 0,
                            Flags: if raw { D3D12_BUFFER_SRV_FLAG_RAW } else { D3D12_BUFFER_SRV_FLAG_NONE },
                        },
                    },
                };
                // SAFETY: a slot of the heap, a live buffer.
                unsafe {
                    let step = host.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
                    let at = heap.GetCPUDescriptorHandleForHeapStart().ptr + slot as usize * step as usize;
                    host.device.CreateShaderResourceView(&memory, Some(&desc), D3D12_CPU_DESCRIPTOR_HANDLE { ptr: at });
                }
                slot
            };
            // Models, each at a shift into its view; those for groups of
            // several instances have few vertices and triangles.
            let mut models = vec![];
            for k in 0..20 {
                let small = k % 2 == 0;
                let shift = 4 * chance.below(4);
                let slot = if k == 7 { Some(own) } else { None };
                let slot = view(&mut made, slot, true, &mut |w| {
                    w.iter_mut().for_each(|x| *x = chance.next());
                    let clusters = if chance.one_in(3) { 1 } else { 1 + chance.below(60) };
                    let at = (shift / 4) as usize;
                    w[at] = clusters | chance.next() << 17;
                    for c in 0..clusters as usize {
                        let (v, t) = if small { (chance.below(16), chance.below(16)) } else { (chance.below(128), chance.below(128)) };
                        let start = chance.below(4000);
                        let head = at + 3 + 4 * c;
                        w[head] = v | t << 7 | chance.next() << 16;
                        w[head + 1] = start << 16 | chance.next() & 0xffff;
                        // Triangles of its vertices, some with one twice, some past them.
                        for i in 0..=t as usize {
                            let mut corner = || if chance.one_in(40) { chance.below(128) } else { chance.below(v + 1) };
                            let triangle = corner() | corner() << 7 | corner() << 14;
                            let place = at + 3 + 4 * clusters as usize + start as usize + i;
                            if place < w.len() && place >= at + 3 + 4 * clusters as usize {
                                w[place] = triangle | chance.next() << 21;
                            }
                        }
                    }
                });
                models.push((slot, shift));
            }
            // The lists of the visible clusters: some numbers past the model's
            // last, some with the bit that says there is none.
            let lists: Vec<u32> = (0..6)
                .map(|_| {
                    view(&mut made, None, false, &mut |w| {
                        for x in w {
                            *x = chance.below(64) | if chance.one_in(8) { chance.next() & 0xffff_0000 } else { 0 };
                        }
                    })
                })
                .collect();
            // The records of the instances, and the names of their lists.
            let records = view(&mut made, None, true, &mut |w| {
                for x in w {
                    let first = if chance.one_in(5) { 0x7fff } else { chance.below(900) };
                    *x = (if chance.one_in(9) { chance.next() >> 15 } else { chance.below(90) }) << 15 | first;
                }
            });
            let names = view(&mut made, None, true, &mut |w| {
                for x in w {
                    *x = lists[chance.below(6) as usize] | chance.below(32) << 27;
                }
            });
            // The table lists: a view's slot and shift, or its place in the heap's own view.
            let mut at_table = vec![];
            made.tables = view(&mut made, None, true, &mut |w| {
                for x in w.iter_mut() {
                    let k = chance.below(22);
                    let (slot, shift) = models.get(k as usize).copied().unwrap_or(if k == 20 { (records, 0) } else { (names, 0) });
                    *x = if slot == own { 1 << 31 | shift >> 4 } else { slot | shift << 26 };
                    at_table.push(k);
                }
            });
            // (its shift does not fit the dword of a place in the heap's view)
            let own_shift = models[7].1;
            // Draws: a recipe, its constants, its groups.
            let (source, given) = host.upload_buffer(Pool::Upload, 1 << 16).unwrap();
            let mut jobs = vec![];
            for i in 0..if round == 5 { 12 } else { 200 } {
                let mut constants: Vec<u32> = (0..24).map(|_| chance.next()).collect();
                constants[9] = 0;
                let order = 1 + chance.below(3);
                let place = |chance: &mut Chance, made: &mut Made, constants: &mut [u32], which: u32, d: u32| {
                    if chance.one_in(2) {
                        // A view at a register of its own, its shift with the others'.
                        let t = d;
                        let (slot, shift) = match which {
                            0 => models[(2 * chance.below(10) + u32::from(order != 3)) as usize],
                            1 => (records, 0),
                            _ => (names, 0),
                        };
                        made.registers[t as usize] = slot;
                        constants[10] = constants[10] & !(12 << (28 - 2 * t)) | shift << (28 - 2 * t);
                        [1, t as i32, 10]
                    } else {
                        let at = loop {
                            let at = chance.below(at_table.len() as u32 - 64);
                            let k = at_table[at as usize];
                            let fits = match which {
                                0 => k < 20 && (order != 3 || k % 2 == 0) && (k != 7 || own_shift == 0),
                                1 => k == 20,
                                _ => k == 21,
                            };
                            if fits { break at }
                        };
                        let list = 11 + d;
                        let before = chance.below(8).min(at);
                        constants[list as usize] = (at - before) << 5 | chance.below(32);
                        [2, 4 * before as i32, list as i32]
                    }
                };
                let geometry = place(&mut chance, &mut made, &mut constants, 0, 0);
                let with_names = chance.one_in(2);
                let none = [-1; 3];
                let instances = if order == 3 { place(&mut chance, &mut made, &mut constants, 1, 1) } else { none };
                let named = if order == 3 && with_names { place(&mut chance, &mut made, &mut constants, 2, 2) } else { none };
                // The word of the draw: a list of its own, an instance record, both or none; 1 to 8 instances a group.
                let shift = if order == 3 && !chance.one_in(3) { 1 + chance.below(3) } else { 0 };
                let flags = chance.below(4) << 27;
                constants[8] = if order == 3 && flags & 1 << 27 != 0 {
                    shift << 29 | flags | chance.below(1 << 13)
                } else {
                    (if order == 3 { shift << 29 } else { chance.next() & 7 << 29 })
                        | flags & !(u32::from(order == 3) << 27)
                        | lists[chance.below(6) as usize]
                        | chance.below(900) << 10
                };
                let says = if order != 3 && chance.one_in(6) { -1 } else { 8 };
                let zero = if chance.one_in(2) { 9 } else { -1 };
                let mut n = [order as i32, 0, 0, 0, says, zero, 0, 0, 0, 0, 0, 0];
                n[1..4].copy_from_slice(&geometry);
                n[6..9].copy_from_slice(&instances);
                n[9..].copy_from_slice(&named);
                let recipe = Recipe::of(n).unwrap();
                let registers = made.registers;
                let finds = recipe.finds(&constants, |t| Some(registers[t as usize]), || Some(made.tables)).unwrap();
                // The record: some not filled, some with nothing to draw.
                let x = match chance.below(12) {
                    0 => 0,
                    1 => u32::MAX,
                    _ if round == 5 => 4000 + chance.below(2000),
                    _ => 1 + chance.below(70),
                };
                let record = [x, u32::from(!chance.one_in(30)), 1 + chance.below(2)];
                // SAFETY: inside the mapped buffer.
                unsafe { given.cast::<[u32; 3]>().add(i as usize).write_unaligned(record) };
                let groups = if x > 65_535 { 0 } else { x * record[1] };
                // One in five is drawn corner by corner, one in seven has its groups from the CPU.
                let plain = chance.one_in(5);
                let direct = chance.one_in(7).then_some(x.min(65_535));
                jobs.push((recipe, constants, registers, if plain { None } else { Some(finds) }, direct.unwrap_or(groups), direct));
            }
            let list = host.new_list().unwrap();
            // SAFETY: an open list and a live heap.
            let start = unsafe {
                list.list.SetDescriptorHeaps(&[Some(heap.clone())]);
                heap.GetGPUDescriptorHandleForHeapStart()
            };
            // SAFETY: a live buffer.
            let from = unsafe { source.GetGPUVirtualAddress() };
            let mut batch = Batch::over(&list, [(7, from); SOURCES], Some((&pass, start))).unwrap();
            // Jobs are added once the passes are recorded, as in a frame.
            let mut places = vec![];
            for (i, job) in jobs.iter().enumerate() {
                let (from, word) = job.5.map_or((i as u32 % 4, 3 * i as u32), |n| (SOURCES as u32, n));
                places.push(batch.put(from, word, 384, job.3).unwrap());
                assert_eq!(batch.put(from, word, 384, job.3), places.last().copied(), "the same draw has the same place");
            }
            use crate::barriers::{ACCESS_COPY_SOURCE, SYNC_COPY};
            let (read, bytes) = ([SYNC_INDEX_INPUT, SYNC_COPY], u64::from(INDEX_BYTES));
            own_buffer(&list, &pass.indices, read, [ACCESS_INDEX_BUFFER, ACCESS_COPY_SOURCE]);
            own_buffer(
                &list,
                &batch.scratch,
                [SYNC_COMPUTE_SHADING | SYNC_EXECUTE_INDIRECT, SYNC_COPY],
                [ACCESS_SHADER_RESOURCE | ACCESS_INDIRECT_ARGUMENT, ACCESS_COPY_SOURCE],
            );
            let back = host.read_back_buffer(Pool::ReadBack, bytes + PLAN).unwrap();
            // SAFETY: an open list; both ranges are inside their buffers.
            unsafe {
                list.list.CopyBufferRegion(&back, 0, &pass.indices, 0, bytes);
                list.list.CopyBufferRegion(&back, bytes, &batch.scratch, batch.base, PLAN);
            }
            list.note_gpu_work();
            list.close();
            host.execute(&[&list]);
            // SAFETY: the copies are done; the buffer is that long.
            let (indices, plan) = unsafe {
                host.device.GetDeviceRemovedReason().unwrap();
                let mut mapped = std::ptr::null_mut();
                back.Map(0, None, Some(&mut mapped)).unwrap();
                let all = std::slice::from_raw_parts(mapped.cast::<u32>(), (bytes + PLAN) as usize / 4);
                all.split_at(bytes as usize / 4)
            };
            assert!((0..CORNERS).all(|i| indices[i as usize] == i), "the first indices");
            let (mut used, mut full, mut seen) = (0, false, 0);
            for (i, (recipe, constants, registers, finds, groups, _)) in jobs.iter().enumerate() {
                let (at, indexed) = places[i];
                assert_eq!(indexed, finds.is_some());
                // (as many groups, corner by corner, as a draw before it: the same draw)
                let place = ((at - batch.base) / u64::from(INDEXED_SLOT)) as usize;
                if place < seen {
                    assert!(finds.is_none(), "draw {i} of round {round}: not the same as draw {place}");
                    continue;
                }
                assert_eq!(place, seen);
                seen += 1;
                let record = &plan[RECORD as usize * place..][..RECORD as usize];
                // (a record of the CPU's own number has it whole)
                full |= finds.is_some() && used + groups > MOST;
                if *groups == 0 {
                    assert_eq!(record, [0; 5], "draw {i} of round {round}: nothing to draw");
                    continue;
                }
                if finds.is_none() || full {
                    draws[4] += u64::from(finds.is_some());
                    assert_eq!(record, [384, *groups, 0, 0, 0], "draw {i} of round {round}: corner by corner");
                    continue;
                }
                assert_eq!(record, [groups * CORNERS, 1, FIRST + used * CORNERS, 0, 0], "draw {i} of round {round}");
                made.registers = *registers;
                for group in 0..*groups {
                    for slot in 0..CORNERS / 3 {
                        let v = made.triangle(recipe, constants, group, slot);
                        let expected = v.unwrap_or([0; 3]).map(|v| 0x8000_0000 | group << 7 | v);
                        let found = &indices[(FIRST + (used + group) * CORNERS + slot * 3) as usize..][..3];
                        assert_eq!(found, expected, "round {round}, draw {i}, group {group}, slot {slot}: {recipe:?} {constants:x?}");
                        draws[recipe.order as usize] += u64::from(v.is_some());
                        draws[0] += 1;
                    }
                }
                used += groups;
            }
            // SAFETY: nothing reads the mapping from here on.
            unsafe { back.Unmap(0, Some(&D3D12_RANGE::default())) };
            assert_eq!(plan[ARGUMENTS as usize..][..3], [used, 1, 1], "the second pass's groups");
            list.release();
        }
        println!("triangle slots {}, drawn by order {:?}, draws without room {}", draws[0], &draws[1..4], draws[4]);
        assert!(draws.iter().all(|&n| n > 20) && draws[1..4].iter().all(|&n| n > 20_000), "{draws:?}");
    }
}

// Adapted from larp-more-better v0.6.3 (crates/larp-recomp/src/lib.rs), GPL-3.0-or-later.
//! Surgical recompilation of hot title functions in native Rust
//! (`LARP_RECOMP=1|2`, a module list such as `LARP_RECOMP=lookup,spatial`,
//! or per-subsystem overrides such as `LARP_RECOMP_SYNC=1`). Off by default.
//!
//! Instead of lifting the entire x86-64 PE image to C/IR (the binary is already
//! native x86-64), this module replaces selected hot graphics/allocator/sync
//! functions whole with clean-room Rust implementations. In Tequila the loader
//! owns this crate (`larp_loader::recomp`) and installs it through
//! `larp_loader::install_recomp` once every host hook is placed; the loader
//! publishes the title TLS slot here first ([`set_title_tls_index`]):
//!
//! - [`tables`] (5 functions): replaces `vic_FillGraphicsDescriptorTable`
//!   (`+0x4d9efd0`), `vic_FillComputeDescriptorTable` (`+0x4eec8e0`), and the
//!   three persistent descriptor-table record copiers (`+0x4fd2b50`,
//!   `+0x4fd2bf0`, `+0x4fd2c60`).
//! - [`ring`] (4 functions): replaces `vic_ConstantRingBumpAllocFast`
//!   (`+0x4d9d9a0`), `vic_ConstantRingIncPageUsers` (`+0x4d9f420`),
//!   `vic_ConstantRingAllocGraphics` (`+0x4d9f3e0`), and
//!   `vic_ConstantRingAllocCompute` (`+0x4e32420`).
//! - [`mem`] (2 functions): replaces `vic_AllocResourceMemoryFromHeap0or2`
//!   (`+0x2474690`) and `vic_FreeResourceMemoryFromHeap0or2` (`+0x1086b0`),
//!   forwarding exact per-allocation `cpu_access` flags (`0` = GPU-only,
//!   `1` = CPU-write, `2` = CPU-read, `3` = CPU-RW) into
//!   `larp-gpu::recomp_mem`.
//! - [`sync`] (4 functions): replaces `vic_CriticalSectionLock` (`+0x4b40`),
//!   `vic_MpmcPriorityPop` (`+0x4d9d9f0`), `vic_MarkStreamingBit`
//!   (`+0x4d9ed60`), and `vic_MarkStreamingBitRaw` (`+0x4d9edf0`).
//! - [`render`] (4 functions): replaces `vic_BindShaderMaterialParams`
//!   (`+0x4da8bd0`), `vic_ClearBoundDescriptorSlots` (`+0x4da9ec0`, AVX2),
//!   `vic_BindGraphicsDescriptorTables` (`+0x248c2a0`), and
//!   `vic_BindComputeDescriptorTables` (`+0x248c6b0`).
//! - [`lookup`] (2 functions): replaces `vic_LookupShaderParamSet`
//!   (`+0x1d7580`) and `vic_OpenHashLookupU32` (`+0x47dc0`).
//!
//! Every target verifies its expected prologue bytes before installing a
//! zero-clobber tail-jump detour (`jmp rel32` to a nearby `jmp qword [rip+0]`
//! stub). A build whose bytes differ is left untouched and reported so the
//! loader can fall back cleanly.

#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub mod alloc;
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub mod core_rt;
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub mod jobs;
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub mod lod;
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub mod lookup;
pub mod mem;
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub mod render;
pub mod ring;
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub mod spatial;
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub mod stream_gc;
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub mod sync;
pub mod tables;
#[cfg(windows)]
pub mod tupdate;

use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};

/// The title image's static TLS slot (`u32::MAX`: none).
///
/// Upstream reads `larp_loader::title_tls_index()` directly; here the loader
/// depends on this crate, so it publishes the slot instead, before
/// [`apply_asked`] builds its detour pool.
static TITLE_TLS_INDEX: AtomicU32 = AtomicU32::new(u32::MAX);

/// Publishes the title's static TLS slot (`larp_loader::title_tls_index()`)
/// for the replacements that read the title's thread-local block. Call it
/// before [`apply_asked`]; with `None` every TLS-dependent target fails
/// closed and is left untouched.
pub fn set_title_tls_index(index: Option<u32>) {
    TITLE_TLS_INDEX.store(index.unwrap_or(u32::MAX), Relaxed);
}

/// The slot published by [`set_title_tls_index`], if any.
#[inline(always)]
pub fn title_tls_index() -> Option<u32> {
    let index = TITLE_TLS_INDEX.load(Relaxed);
    (index != u32::MAX).then_some(index)
}

/// What became of replacing one title function.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecompStatus {
    /// Prologue matched and tail-jump detour installed.
    Done,
    /// The title's bytes at the target offset did not match (another build).
    Differs,
    /// Outside the image, out of reach, or Windows refused protection change.
    Failed(&'static str),
}

/// Which surgical recompilation subsystems are requested by environment
/// switches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Config {
    /// Replace graphics, compute, and persistent descriptor-table fillers.
    pub tables: bool,
    /// Replace constant-ring bump allocator, page refcounter, and CBV entries.
    pub ring: bool,
    /// Replace Heap 0/2 resource allocator & deallocator for explicit GPU-only
    /// vs. CPU-readback classification (`0` = off, `1` = conservative GPU-only,
    /// `2` = aggressive `cpu_access & 2 == 0`).
    pub readback: u8,
    /// Replace core concurrency & lock-free primitives (`sync` module).
    pub sync: bool,
    /// Replace hot render-thread material/descriptor binding & AVX2 slot clear (`render` module).
    pub render: bool,
    /// Replace hot compact lookup primitives (`lookup` module).
    pub lookup: bool,
    /// Replace LCM double-ended bump allocator & relative align helpers (`alloc` module).
    pub alloc: bool,
    /// Replace LOD scale & multiplier lookup functions (`lod` module).
    pub lod: bool,
    /// Replace SIMD spatial culling kernels (`spatial` module).
    pub spatial: bool,
    /// Replace core guest runtime helpers (`core_rt` module: 5-plane bitsets, task tree, anim clips, weak-ref pool).
    pub core_rt: bool,
    /// Replace hot job dependency ring & lock-free enqueue (`jobs` module).
    pub jobs: bool,
    /// Replace streaming slot cache & script GC handle release/flush (`stream_gc` module).
    pub stream_gc: bool,
    /// Inside recompiled table fillers, skip 32-byte stores and dirty marks
    /// when a previously-seen slot already holds identical bytes (default off:
    /// live telemetry measured ~0.5% elision on advancing ring tables).
    pub skip_same: bool,
}

impl Config {
    /// Whether any surgical recomp subsystem is enabled.
    pub fn any(self) -> bool {
        self.tables
            || self.ring
            || self.readback > 0
            || self.sync
            || self.render
            || self.lookup
            || self.alloc
            || self.lod
            || self.spatial
            || self.core_rt
            || self.jobs
            || self.stream_gc
    }

    /// Parse configuration from environment-style values.
    #[allow(clippy::too_many_arguments)]
    pub fn parse(
        master: Option<&str>,
        tables_env: Option<&str>,
        ring_env: Option<&str>,
        readback_env: Option<&str>,
        sync_env: Option<&str>,
        render_env: Option<&str>,
        lookup_env: Option<&str>,
        alloc_env: Option<&str>,
        lod_env: Option<&str>,
        spatial_env: Option<&str>,
        core_env: Option<&str>,
        jobs_env: Option<&str>,
        stream_env: Option<&str>,
        skip_same_env: Option<&str>,
    ) -> Self {
        let mut cfg = Self::default();
        // Strictly opt-in (default OFF): only enable when `LARP_RECOMP` or a
        // per-subsystem override is explicitly set.
        let effective_master = match master {
            Some(s) if !s.trim().is_empty() => Some(s),
            _ => None,
        };
        if let Some(spec) = effective_master {
            for part in spec.split([',', ';', ' ']).map(str::trim).filter(|s| !s.is_empty()) {
                match part.to_ascii_lowercase().as_str() {
                    "1" | "on" | "all" | "true" => {
                        // Pure-CPU subsystems only: `tables`, `ring`, `render`, and `readback`
                        // interact with `larp`'s own `subrender` array moves, `descriptor_tables`,
                        // and `constant_uploads` hooks (enabling `render` under 8 subrender workers
                        // triggers DXGI_ERROR_DEVICE_HUNG 0x887A0006 in open world) and stay off
                        // unless explicitly opted in via `LARP_RECOMP_RENDER=1`.
                        cfg.tables = false;
                        cfg.ring = false;
                        cfg.readback = 0;
                        cfg.sync = true;
                        cfg.render = false;
                        cfg.lookup = true;
                        cfg.alloc = true;
                        cfg.lod = true;
                        cfg.spatial = true;
                        cfg.core_rt = true;
                        cfg.jobs = true;
                        cfg.stream_gc = true;
                    }
                    "2" => {
                        cfg.tables = true;
                        cfg.ring = true;
                        cfg.readback = 2;
                        cfg.sync = true;
                        cfg.render = true;
                        cfg.lookup = true;
                        cfg.alloc = true;
                        cfg.lod = true;
                        cfg.spatial = true;
                        cfg.core_rt = true;
                        cfg.jobs = true;
                        cfg.stream_gc = true;
                    }
                    "0" | "off" | "false" | "none" => {
                        cfg.tables = false;
                        cfg.ring = false;
                        cfg.readback = 0;
                        cfg.sync = false;
                        cfg.render = false;
                        cfg.lookup = false;
                        cfg.alloc = false;
                        cfg.lod = false;
                        cfg.spatial = false;
                        cfg.core_rt = false;
                        cfg.jobs = false;
                        cfg.stream_gc = false;
                    }
                    "tables" | "descriptors" => cfg.tables = true,
                    "ring" | "constants" => cfg.ring = true,
                    "readback" | "mem" => cfg.readback = 1,
                    "sync" | "locks" => cfg.sync = true,
                    "render" | "bind" => cfg.render = true,
                    "lookup" | "hash" => cfg.lookup = true,
                    "alloc" | "lcm" => cfg.alloc = true,
                    "lod" => cfg.lod = true,
                    "spatial" | "cull" => cfg.spatial = true,
                    "core" | "core_rt" => cfg.core_rt = true,
                    "jobs" => cfg.jobs = true,
                    "stream" | "stream_gc" => cfg.stream_gc = true,
                    _ => {}
                }
            }
        }
        if let Some(v) = tables_env.and_then(parse_bool) {
            cfg.tables = v;
        }
        if let Some(v) = ring_env.and_then(parse_bool) {
            cfg.ring = v;
        }
        if let Some(v) = readback_env.and_then(parse_readback_mode) {
            cfg.readback = v;
        }
        if let Some(v) = sync_env.and_then(parse_bool) {
            cfg.sync = v;
        }
        if let Some(v) = render_env.and_then(parse_bool) {
            cfg.render = v;
        }
        if let Some(v) = lookup_env.and_then(parse_bool) {
            cfg.lookup = v;
        }
        if let Some(v) = alloc_env.and_then(parse_bool) {
            cfg.alloc = v;
        }
        if let Some(v) = lod_env.and_then(parse_bool) {
            cfg.lod = v;
        }
        if let Some(v) = spatial_env.and_then(parse_bool) {
            cfg.spatial = v;
        }
        if let Some(v) = core_env.and_then(parse_bool) {
            cfg.core_rt = v;
        }
        if let Some(v) = jobs_env.and_then(parse_bool) {
            cfg.jobs = v;
        }
        if let Some(v) = stream_env.and_then(parse_bool) {
            cfg.stream_gc = v;
        }
        if let Some(v) = skip_same_env.and_then(parse_bool) {
            cfg.skip_same = v;
        }
        cfg
    }

    /// Reads `LARP_RECOMP` and per-subsystem overrides (`LARP_RECOMP_TABLES`,
    /// `LARP_RECOMP_RING`, `LARP_RECOMP_READBACK`, `LARP_RECOMP_SYNC`,
    /// `LARP_RECOMP_RENDER`, `LARP_RECOMP_LOOKUP`, `LARP_RECOMP_ALLOC`,
    /// `LARP_RECOMP_LOD`, `LARP_RECOMP_SPATIAL`, `LARP_RECOMP_CORE`,
    /// `LARP_RECOMP_JOBS`, `LARP_RECOMP_STREAM`, `LARP_RECOMP_SKIP_SAME`) from
    /// the process environment. An unset master leaves all modules off unless
    /// a per-module override enables them.
    pub fn from_env() -> Self {
        Self::from_vars(|k| std::env::var(k).ok())
    }

    pub fn from_vars(get: impl Fn(&str) -> Option<String>) -> Self {
        Self::parse(
            get("LARP_RECOMP").as_deref(),
            get("LARP_RECOMP_TABLES").as_deref(),
            get("LARP_RECOMP_RING").as_deref(),
            get("LARP_RECOMP_READBACK").as_deref(),
            get("LARP_RECOMP_SYNC").as_deref(),
            get("LARP_RECOMP_RENDER").as_deref(),
            get("LARP_RECOMP_LOOKUP").as_deref(),
            get("LARP_RECOMP_ALLOC").as_deref(),
            get("LARP_RECOMP_LOD").as_deref(),
            get("LARP_RECOMP_SPATIAL").as_deref(),
            get("LARP_RECOMP_CORE").as_deref(),
            get("LARP_RECOMP_JOBS").as_deref(),
            get("LARP_RECOMP_STREAM").as_deref(),
            get("LARP_RECOMP_SKIP_SAME").as_deref(),
        )
    }
}

fn parse_bool(s: &str) -> Option<bool> {
    match s.trim().to_ascii_lowercase().as_str() {
        "1" | "on" | "true" | "yes" => Some(true),
        "0" | "off" | "false" | "no" => Some(false),
        _ => None,
    }
}

fn parse_readback_mode(s: &str) -> Option<u8> {
    match s.trim().to_ascii_lowercase().as_str() {
        "0" | "off" | "false" | "no" => Some(0),
        "1" | "on" | "true" | "yes" | "safe" => Some(1),
        "2" | "all" | "aggressive" => Some(2),
        _ => None,
    }
}

/// Summary of what `apply` installed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Applied {
    /// Both graphics and compute descriptor-table fillers were replaced.
    /// When true, `descriptor_sites::apply` must be skipped and
    /// `port_descriptors::hooked` informed with 6 hooked sites.
    pub tables_active: bool,
    /// Persistent descriptor-table record copiers replaced (out of 3).
    pub persistent_replaced: usize,
    /// Constant-ring allocation entries replaced (out of 4).
    pub ring_replaced: usize,
    /// Both graphics and compute constant-ring entry points (`+0x4d9f3e0`,
    /// `+0x4e32420`) are owned by recompiled Rust functions.
    pub ring_entries_owned: bool,
    /// Both Heap 0/2 resource allocator & deallocator were replaced.
    pub mem_active: bool,
    /// Active readback classification mode (`0` if `mem_active == false`).
    pub readback_mode: u8,
    /// Core concurrency/lock-free functions replaced (out of 5).
    pub sync_replaced: usize,
    /// Render-thread shader/table binding, AVX2 clear, & indirect draw functions replaced (out of 6).
    pub render_replaced: usize,
    /// Compact lookup functions replaced (out of 2).
    pub lookup_replaced: usize,
    /// LCM bump allocator & relative alignment functions replaced (out of 3).
    pub alloc_replaced: usize,
    /// LOD scale & multiplier functions replaced (out of 2).
    pub lod_replaced: usize,
    /// Spatial culling kernels replaced (out of 2).
    pub spatial_replaced: usize,
    /// Core guest runtime helpers replaced (out of 11).
    pub core_rt_replaced: usize,
    /// Job dependency ring / enqueue functions replaced (out of 2).
    pub jobs_replaced: usize,
    /// Streaming slot cache & script GC handle functions replaced (out of 3).
    pub stream_gc_replaced: usize,
}

/// A target function in the title image to replace with a compiled Rust
/// function of matching Windows x64 ABI.
pub struct FunctionTarget {
    pub name: &'static str,
    pub offset: usize,
    pub prologue: &'static [u8],
    pub replacement: usize,
}

/// Builds a 14-byte zero-clobber indirect absolute tail jump:
/// `jmp qword ptr [rip + 0]` followed by the 64-bit destination address.
/// Preserves every GPR, XMM/YMM register, flag, and stack alignment.
pub fn tail_jump_stub(target: usize) -> [u8; 14] {
    let mut out = [0u8; 14];
    out[..6].copy_from_slice(&[0xff, 0x25, 0x00, 0x00, 0x00, 0x00]);
    out[6..14].copy_from_slice(&(target as u64).to_le_bytes());
    out
}

const STUBS_LEN: usize = 64 * 1024;
const TLS_LOAD_LEN: usize = 9;

fn is_tls_load(c: &[u8]) -> bool {
    if c.len() < TLS_LOAD_LEN {
        return false;
    }
    let rex = c[1];
    let reg = usize::from((c[3] >> 3) & 7) | if rex & 4 != 0 { 8 } else { 0 };
    c[0] == 0x65
        && (rex == 0x48 || rex == 0x4c)
        && c[2] == 0x8b
        && (c[3] & 0xc7) == 0x04
        && c[4] == 0x25
        && c[5..9] == [0x58, 0, 0, 0]
        && reg != 4
}

fn is_redirected_tls_load(c: &[u8]) -> bool {
    c.len() >= TLS_LOAD_LEN && c[0] == 0xe8 && c[5..9] == [0x0f, 0x1f, 0x40, 0x00]
}

fn same_code(live: &[u8], expected: &[u8]) -> bool {
    if live.len() != expected.len() {
        return false;
    }
    let mut i = 0;
    while i < expected.len() {
        if is_tls_load(&expected[i..])
            && (live[i..i + TLS_LOAD_LEN] == expected[i..i + TLS_LOAD_LEN]
                || is_redirected_tls_load(&live[i..]))
        {
            i += TLS_LOAD_LEN;
        } else if live[i] == expected[i] {
            i += 1;
        } else {
            return false;
        }
    }
    true
}

fn encode_jmp_rel32(from: usize, to: usize) -> Option<[u8; 5]> {
    let disp = (to as i128) - ((from + 5) as i128);
    let rel = i32::try_from(disp).ok()?;
    let mut out = [0xe9, 0, 0, 0, 0];
    out[1..5].copy_from_slice(&rel.to_le_bytes());
    Some(out)
}

#[cfg(windows)]
fn near_exec(near_addr: usize) -> Option<usize> {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc};
    let step: usize = 64 * 1024;
    let base = near_addr & !(step - 1);
    let max_dist: usize = 0x7000_0000;
    for d in (step..=max_dist).step_by(step) {
        for cand in [base.checked_sub(d), base.checked_add(d)].into_iter().flatten() {
            if cand < 0x1_0000 {
                continue;
            }
            // SAFETY: requesting a new RWX allocation at a candidate address.
            let p = unsafe { VirtualAlloc(cand as *const _, STUBS_LEN, MEM_RESERVE | MEM_COMMIT, PAGE_EXECUTE_READWRITE) };
            if !p.is_null() {
                return Some(p as usize);
            }
        }
    }
    None
}

#[cfg(windows)]
unsafe fn write_code_bytes(at: usize, bytes: &[u8]) -> Result<(), &'static str> {
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut old: u32 = 0;
    // SAFETY: caller guarantees `[at, at + bytes.len())` is mapped title code and no thread executes it yet.
    if unsafe { VirtualProtect(at as *const _, bytes.len(), PAGE_EXECUTE_READWRITE, &mut old) } == 0 {
        return Err("VirtualProtect failed");
    }
    // SAFETY: page is now writable and owned before title threads start.
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), at as *mut u8, bytes.len());
        let _ = FlushInstructionCache(GetCurrentProcess(), at as *const _, bytes.len());
        let _ = VirtualProtect(at as *const _, bytes.len(), old, &mut old);
    }
    Ok(())
}

/// Pool of executable stub memory allocated within ±2 GiB of the title image
/// so 5-byte `jmp rel32` detours always reach.
#[cfg(windows)]
pub(crate) struct DetourPool {
    base: usize,
    used: usize,
    // The loader assigns this once, before any detours for this image.
    title_tls_index: Option<u32>,
}

#[cfg(windows)]
impl DetourPool {
    pub(crate) fn new(near_addr: usize) -> Option<Self> {
        Some(Self { base: near_exec(near_addr)?, used: 0, title_tls_index: title_tls_index() })
    }

    /// Allocates 16-byte-aligned stub space and writes a `tail_jump_stub` to
    /// `replacement`, returning the stub address.
    pub(crate) fn emit_tail_jump(&mut self, replacement: usize) -> Option<usize> {
        let stub = tail_jump_stub(replacement);
        let align_len = stub.len().next_multiple_of(16);
        if self.used + align_len > STUBS_LEN {
            return None;
        }
        let addr = self.base + self.used;
        // SAFETY: `self.base` is RWX memory allocated by `near_exec`,
        // of length `STUBS_LEN`, exclusively owned by this pool before any
        // title thread executes.
        unsafe {
            std::ptr::copy_nonoverlapping(stub.as_ptr(), addr as *mut u8, stub.len());
        }
        self.used += align_len;
        Some(addr)
    }
}

// Fail closed for new targets. Only replacements known to avoid title TLS
// (including indirect lock and allocator calls) may run without a title slot.
#[cfg(any(windows, test))]
fn target_tls_ready(offset: usize, title_index: Option<u32>) -> bool {
    const TLS_INDEPENDENT: &[usize] = &[
        alloc::ALIGN_DOWN_REL_RVA, alloc::ALIGN_UP_REL_RVA, alloc::FILL_BUFFER_NT_0XFF_RVA,
        alloc::ZERO_BUFFER_1024_NT_RVA, core_rt::COPY_CSTRING_BOUNDED_RVA,
        core_rt::PED_FIND_ACTIVE_TASK_IN_TREE_RVA, core_rt::AI_SEARCH_TASK_TREE_DFS_RVA,
        core_rt::ANIM_CHECK_CLIP_ACTIVE_DISPATCH_RVA, core_rt::ANIM_CHECK_CLIP_ACTIVE_BASE_RVA,
        jobs::ALLOC_DEPENDENCY_SLOT_RING_RVA, jobs::ENQUEUE_LOCK_FREE_NODE16_RVA,
        lookup::LOOKUP_SHADER_PARAM_RVA, lookup::OPEN_HASH_LOOKUP_U32_RVA, lookup::FIND_NEXT_PRIME_RVA,
        lookup::LOOKUP_CHAINED_MAP_U32_RVA, lookup::LOOKUP_GLOBAL_CHAINED_U64_RVA,
        lookup::FIND_KEY_IN_CHAINED_TABLES_RVA, lookup::MURMUR3_LOOKUP_U16_RVA, mem::ALLOC_HEAP0OR2_RVA,
        mem::FREE_HEAP0OR2_RVA, render::BIND_SHADER_PARAMS_RVA, render::CLEAR_BOUND_SLOTS_RVA,
        render::BIND_GFX_TABLES_RVA, render::BIND_CMP_TABLES_RVA, render::BIND_GFX_TABLES_ALT_RVA,
        render::INDIRECT_DRAW_DISPATCH_RVA, render::INDIRECT_DRAW_OFFSET_RVA, ring::RING_BUMP_FAST_RVA,
        ring::RING_INC_USERS_RVA, ring::RING_ALLOC_GFX_RVA, ring::RING_ALLOC_CMP_RVA,
        ring::RING_RELEASE_PAGE_RVA, ring::SET_BOUND_SRV_ENC_RVA, ring::SET_BOUND_SRV_DIR_RVA,
        ring::SET_BOUND_CBV_DIR_RVA, spatial::SPATIAL_RADIUS_CULL_RVA,
        spatial::ADVANCE_SPATIAL_GRID_ITER_RVA, sync::NODE_SPIN_LOCK_RVA, sync::NODE_SPIN_TRY_LOCK_RVA,
        sync::CRIT_SECTION_UNLOCK_RVA, sync::MPMC_PRIORITY_POP_RVA, sync::MPMC_PRIORITY_PUSH_RVA,
        sync::MPMC_DRAIN_QUEUE_RVA, sync::MARK_STREAMING_BIT_RVA, sync::MARK_STREAMING_RAW_RVA,
        sync::RWLOCK_REL_WRITE_RVA, sync::RWLOCK_REL_SHARED_DIRECT_RVA, tables::GFX_TABLE_FILL_RVA,
        tables::CMP_TABLE_FILL_RVA, tables::COPY_SRV_GATED_RVA, tables::COPY_CBV_GATED_RVA,
        tables::COPY_UAV_GATED_RVA,
    ];
    title_index.is_some() || TLS_INDEPENDENT.contains(&offset)
}

/// Verifies `target.prologue` at `base + target.offset` without modifying
/// memory, accepting TLS-redirected `mov r64, gs:[0x58]` loads via
/// [`same_code`].
///
/// # Safety
/// The image of `size` bytes at `base` must be mapped and readable.
#[cfg(windows)]
pub(crate) unsafe fn verify_target(base: usize, size: usize, target: &FunctionTarget) -> RecompStatus {
    if target.prologue.len() < 5 {
        return RecompStatus::Failed("prologue signature shorter than 5-byte jump");
    }
    if target.offset.checked_add(target.prologue.len()).is_none_or(|end| end > size) {
        return RecompStatus::Failed("target prologue extends past mapped image");
    }
    // SAFETY: delegated to caller; range checked within `[base, base + size)`.
    let live = unsafe { std::slice::from_raw_parts((base + target.offset) as *const u8, target.prologue.len()) };
    if same_code(live, target.prologue) {
        RecompStatus::Done
    } else {
        RecompStatus::Differs
    }
}

/// Installs a 5-byte `jmp rel32` at `base + target.offset` targeting a
/// `tail_jump_stub` in `pool` that transfers control to `target.replacement`.
///
/// # Safety
/// The image of `size` bytes at `base` stays mapped and no thread executes
/// `base + target.offset` yet. `target.replacement` must point to a valid
/// `extern "win64"` function with matching ABI that does not unwind.
#[cfg(windows)]
pub(crate) unsafe fn install_detour(base: usize, size: usize, pool: &mut DetourPool, target: &FunctionTarget) -> RecompStatus {
    // SAFETY: delegated to caller. Report an existing host hook as Differs
    // even when no title TLS slot is available.
    let verified = unsafe { verify_target(base, size, target) };
    if verified != RecompStatus::Done {
        return verified;
    }
    if !target_tls_ready(target.offset, pool.title_tls_index) {
        return RecompStatus::Failed("title TLS index unavailable");
    }
    let at = base + target.offset;
    let Some(stub_addr) = pool.emit_tail_jump(target.replacement) else {
        return RecompStatus::Failed("no room in detour pool");
    };
    let Some(jump) = encode_jmp_rel32(at, stub_addr) else {
        return RecompStatus::Failed("detour stub out of rel32 reach");
    };
    // SAFETY: verified >= 5 bytes inside mapped image, no thread running yet.
    match unsafe { write_code_bytes(at, &jump) } {
        Ok(()) => RecompStatus::Done,
        Err(why) => RecompStatus::Failed(why),
    }
}

/// Cumulative counters flushed in coarse batches from thread-local counters
/// to avoid cross-core cache-line contention on render threads.
pub struct RecompStats {
    pub gfx_tables: AtomicU64,
    pub cmp_tables: AtomicU64,
    pub persistent_copies: AtomicU64,
    pub descriptors_written: AtomicU64,
    pub descriptors_skipped_same: AtomicU64,
    pub ring_fast_allocs: AtomicU64,
    pub ring_slow_allocs: AtomicU64,
    pub ring_page_incs: AtomicU64,
    pub mem_allocs: AtomicU64,
    pub mem_frees: AtomicU64,
}

pub static STATS: RecompStats = RecompStats {
    gfx_tables: AtomicU64::new(0),
    cmp_tables: AtomicU64::new(0),
    persistent_copies: AtomicU64::new(0),
    descriptors_written: AtomicU64::new(0),
    descriptors_skipped_same: AtomicU64::new(0),
    ring_fast_allocs: AtomicU64::new(0),
    ring_slow_allocs: AtomicU64::new(0),
    ring_page_incs: AtomicU64::new(0),
    mem_allocs: AtomicU64::new(0),
    mem_frees: AtomicU64::new(0),
};

/// Snapshot of cumulative surgical-recomp counters.
#[derive(Debug, Clone, Copy, Default)]
pub struct StatsSnapshot {
    pub gfx_tables: u64,
    pub cmp_tables: u64,
    pub persistent_copies: u64,
    pub descriptors_written: u64,
    pub descriptors_skipped_same: u64,
    pub cbv_marks_elided: u64,
    pub ring_fast_allocs: u64,
    pub ring_slow_allocs: u64,
    pub ring_page_incs: u64,
    pub mem_allocs: u64,
    pub mem_frees: u64,
}

pub fn stats_snapshot() -> StatsSnapshot {
    let (t_gfx, t_cmp, t_pers, t_w, t_skip, t_cbv_elided) = tables::table_stats();
    let (r_fast, r_slow, r_incs) = ring::ring_stats();
    StatsSnapshot {
        gfx_tables: STATS.gfx_tables.load(Relaxed) + t_gfx,
        cmp_tables: STATS.cmp_tables.load(Relaxed) + t_cmp,
        persistent_copies: STATS.persistent_copies.load(Relaxed) + t_pers,
        descriptors_written: STATS.descriptors_written.load(Relaxed) + t_w,
        descriptors_skipped_same: STATS.descriptors_skipped_same.load(Relaxed) + t_skip,
        cbv_marks_elided: t_cbv_elided,
        ring_fast_allocs: STATS.ring_fast_allocs.load(Relaxed) + r_fast,
        ring_slow_allocs: STATS.ring_slow_allocs.load(Relaxed) + r_slow,
        ring_page_incs: STATS.ring_page_incs.load(Relaxed) + r_incs,
        mem_allocs: STATS.mem_allocs.load(Relaxed),
        mem_frees: STATS.mem_frees.load(Relaxed),
    }
}

static LAST_PERIODIC: Mutex<StatsSnapshot> = Mutex::new(StatsSnapshot {
    gfx_tables: 0,
    cmp_tables: 0,
    persistent_copies: 0,
    descriptors_written: 0,
    descriptors_skipped_same: 0,
    cbv_marks_elided: 0,
    ring_fast_allocs: 0,
    ring_slow_allocs: 0,
    ring_page_incs: 0,
    mem_allocs: 0,
    mem_frees: 0,
});

/// Logs per-frame deltas for surgical-recomp tables, constant ring, and Heap
/// 0/2 alloc/free hooks. Designed to be called from `larp-gpu`'s 5-second
/// periodic meter so telemetry appears even when the title exits via
/// `ExitProcess`.
pub fn log_periodic(frames: f64) {
    let cur = stats_snapshot();
    let mut prev = LAST_PERIODIC.lock().unwrap_or_else(|e| e.into_inner());
    let d_gfx = cur.gfx_tables.saturating_sub(prev.gfx_tables);
    let d_cmp = cur.cmp_tables.saturating_sub(prev.cmp_tables);
    let d_pers = cur.persistent_copies.saturating_sub(prev.persistent_copies);
    let d_w = cur.descriptors_written.saturating_sub(prev.descriptors_written);
    let d_skip = cur.descriptors_skipped_same.saturating_sub(prev.descriptors_skipped_same);
    let d_cbv_elided = cur.cbv_marks_elided.saturating_sub(prev.cbv_marks_elided);
    let d_rf = cur.ring_fast_allocs.saturating_sub(prev.ring_fast_allocs);
    let d_rs = cur.ring_slow_allocs.saturating_sub(prev.ring_slow_allocs);
    let d_ma = cur.mem_allocs.saturating_sub(prev.mem_allocs);
    let d_mf = cur.mem_frees.saturating_sub(prev.mem_frees);
    *prev = cur;
    drop(prev);

    if (d_gfx | d_cmp | d_pers | d_w | d_skip | d_cbv_elided | d_rf | d_rs | d_ma | d_mf) == 0 {
        return;
    }
    let f = frames.max(1.0);
    let total_desc = d_w + d_skip;
    let skip_pct = if total_desc > 0 { (d_skip as f64 * 100.0) / total_desc as f64 } else { 0.0 };
    tracing::info!(
        "surgical recomp per frame: tables {:.0} gfx / {:.0} cmp / {:.0} persistent, descriptors {:.0} written ({:.0} cbv marks elided) / {:.0} elided ({skip_pct:.1}%), ring {:.0} fast / {:.1} slow, heap0/2 +{d_ma}/-{d_mf} (total +{}/-{})",
        d_gfx as f64 / f,
        d_cmp as f64 / f,
        d_pers as f64 / f,
        d_w as f64 / f,
        d_cbv_elided as f64 / f,
        d_skip as f64 / f,
        d_rf as f64 / f,
        d_rs as f64 / f,
        cur.mem_allocs,
        cur.mem_frees,
    );
}

/// Logs the cumulative surgical-recomp statistics if any recompiled function
/// ran.
pub fn log_summary() {
    let s = stats_snapshot();
    if s.gfx_tables + s.cmp_tables + s.persistent_copies + s.ring_fast_allocs + s.ring_slow_allocs + s.ring_page_incs + s.mem_allocs == 0 {
        return;
    }
    let total_desc = s.descriptors_written + s.descriptors_skipped_same;
    let skip_pct = if total_desc > 0 { (s.descriptors_skipped_same as f64 * 100.0) / total_desc as f64 } else { 0.0 };
    tracing::info!(
        gfx_tables = s.gfx_tables,
        cmp_tables = s.cmp_tables,
        persistent_copies = s.persistent_copies,
        descriptors_written = s.descriptors_written,
        descriptors_skipped_same = s.descriptors_skipped_same,
        skip_pct = format_args!("{skip_pct:.1}%"),
        ring_fast_allocs = s.ring_fast_allocs,
        ring_slow_allocs = s.ring_slow_allocs,
        ring_page_incs = s.ring_page_incs,
        mem_allocs = s.mem_allocs,
        mem_frees = s.mem_frees,
        "surgical recomp summary"
    );
}

/// Applies all requested surgical recompilations to the title image at
/// `[base, base + size)`.
///
/// - `marks_addr`: address of `victory_gpu::port_descriptors::MARKS` (or 0 if
///   renderer port #2 is disabled).
/// - `cbv_min_align`: minimum alignment enforced inside recompiled
///   `vic_ConstantRingAllocGraphics`/`vic_ConstantRingAllocCompute` (pass `256`
///   when `VICTORY_TITLE_CBV_ALIGN=all`, otherwise `1`).
/// - `mem_cbs`: `larp-gpu::recomp_mem` allocation/free callbacks.
///
/// # Safety
/// The image of `size` bytes at `base` stays mapped for the lifetime of the
/// process and no thread executes its code yet.
#[cfg(windows)]
pub unsafe fn apply_asked(
    base: usize,
    size: usize,
    marks_addr: usize,
    cbv_min_align: u32,
    mem_cbs: mem::Callbacks,
) -> Applied {
    let cfg = Config::from_env();
    // SAFETY: delegated to caller.
    unsafe { apply_with_config(base, size, marks_addr, cbv_min_align, mem_cbs, cfg) }
}

/// Applies surgical recompilations according to an explicit [`Config`].
///
/// # Safety
/// Same requirements as [`apply_asked`].
#[cfg(windows)]
pub unsafe fn apply_with_config(
    base: usize,
    size: usize,
    marks_addr: usize,
    cbv_min_align: u32,
    mem_cbs: mem::Callbacks,
    cfg: Config,
) -> Applied {
    if !cfg.any() {
        return Applied::default();
    }
    let Some(mut pool) = DetourPool::new(base) else {
        tracing::warn!("surgical recomp: could not allocate executable stub pool near title image");
        return Applied::default();
    };
    // Initialize shared cross-module globals (`sync` CS locks, `alloc` TLS heap
    // scopes) unconditionally so partial env-var configs never see zero bases.
    sync::init_base(base);
    alloc::init_base(base);
    let mut applied = Applied::default();
    if cfg.tables {
        // SAFETY: delegated to caller.
        let (primary_ok, persistent) = unsafe { tables::install(base, size, marks_addr, cfg.skip_same, &mut pool) };
        applied.tables_active = primary_ok;
        applied.persistent_replaced = persistent;
        if primary_ok {
            println!(
                "surgical recomp [tables]: graphics + compute table fillers replaced in Rust ({persistent} of 3 persistent copiers, skip_same={})",
                cfg.skip_same
            );
            tracing::info!(
                persistent,
                skip_same = cfg.skip_same,
                marks = marks_addr != 0,
                "surgical recomp [tables]: active"
            );
        } else {
            tracing::warn!("surgical recomp [tables]: prologue verification failed; falling back to descriptor_sites");
        }
    }
    if cfg.ring {
        // SAFETY: delegated to caller.
        let (replaced, entries_owned) = unsafe { ring::install(base, size, cbv_min_align, &mut pool) };
        applied.ring_replaced = replaced;
        applied.ring_entries_owned = entries_owned;
        if replaced > 0 {
            println!(
                "surgical recomp [ring]: {replaced} of 8 constant-ring functions replaced in Rust (min_align={cbv_min_align})"
            );
            tracing::info!(replaced, entries_owned, cbv_min_align, "surgical recomp [ring]: active");
        } else {
            tracing::warn!("surgical recomp [ring]: prologue verification failed; leaving title ring untouched");
        }
    }
    if cfg.readback > 0 {
        // SAFETY: delegated to caller.
        let mem_ok = unsafe { mem::install(base, size, mem_cbs, &mut pool) };
        applied.mem_active = mem_ok;
        applied.readback_mode = if mem_ok { cfg.readback } else { 0 };
        if mem_ok {
            println!(
                "surgical recomp [mem]: Heap 0/2 resource alloc + free replaced in Rust (readback mode={})",
                cfg.readback
            );
            tracing::info!(mode = cfg.readback, "surgical recomp [mem]: active");
        } else {
            tracing::warn!("surgical recomp [mem]: prologue verification failed; readback classification off");
        }
    }
    if cfg.sync {
        // SAFETY: delegated to caller.
        let replaced = unsafe { sync::apply(base, size, &mut pool) };
        applied.sync_replaced = replaced;
        if replaced > 0 {
            println!("surgical recomp [sync]: {replaced} of 13 lock/MPMC/RWLock/streaming-bit functions replaced in Rust");
            tracing::info!(replaced, "surgical recomp [sync]: active");
        }
    }
    if cfg.render {
        // SAFETY: delegated to caller.
        let replaced = unsafe { render::apply(base, size, &mut pool) };
        applied.render_replaced = replaced;
        if replaced > 0 {
            println!("surgical recomp [render]: {replaced} of 8 render-thread binding/clear/indirect functions replaced in Rust");
            tracing::info!(replaced, "surgical recomp [render]: active");
        }
    }
    if cfg.lookup {
        // SAFETY: delegated to caller.
        let replaced = unsafe { lookup::apply(base, size, &mut pool) };
        applied.lookup_replaced = replaced;
        if replaced > 0 {
            println!("surgical recomp [lookup]: {replaced} of 8 hot lookup functions replaced in Rust");
            tracing::info!(replaced, "surgical recomp [lookup]: active");
        }
    }
    if cfg.alloc {
        // SAFETY: delegated to caller.
        let replaced = unsafe { alloc::apply(base, size, &mut pool) };
        applied.alloc_replaced = replaced;
        if replaced > 0 {
            println!("surgical recomp [alloc]: {replaced} of 14 LCM-bump, cache/NT, and TLS-alloc functions replaced in Rust");
            tracing::info!(replaced, "surgical recomp [alloc]: active");
        }
    }
    if cfg.lod {
        // SAFETY: delegated to caller.
        let replaced = unsafe { lod::apply(base, size, &mut pool) };
        applied.lod_replaced = replaced;
        if replaced > 0 {
            println!("surgical recomp [lod]: {replaced} of 2 LOD scale & multiplier functions replaced in Rust");
            tracing::info!(replaced, "surgical recomp [lod]: active");
        }
    }
    if cfg.spatial {
        // SAFETY: delegated to caller.
        let replaced = unsafe { spatial::apply(base, size, &mut pool) };
        applied.spatial_replaced = replaced;
        if replaced > 0 {
            println!("surgical recomp [spatial]: {replaced} of 2 SIMD spatial culling & grid-iterator functions replaced in Rust");
            tracing::info!(replaced, "surgical recomp [spatial]: active");
        }
    }
    if cfg.core_rt {
        // SAFETY: delegated to caller.
        let replaced = unsafe { core_rt::apply(base, size, &mut pool) };
        applied.core_rt_replaced = replaced;
        if replaced > 0 {
            println!("surgical recomp [core_rt]: {replaced} of 11 core bitset/task/anim/weak-ref functions replaced in Rust");
            tracing::info!(replaced, "surgical recomp [core_rt]: active");
        }
    }
    if cfg.jobs {
        // SAFETY: delegated to caller.
        let replaced = unsafe { jobs::apply(base, size, &mut pool) };
        applied.jobs_replaced = replaced;
        if replaced > 0 {
            println!("surgical recomp [jobs]: {replaced} of 2 job dependency ring & lock-free enqueue functions replaced in Rust");
            tracing::info!(replaced, "surgical recomp [jobs]: active");
        }
    }
    if cfg.stream_gc {
        // SAFETY: delegated to caller.
        let replaced = unsafe { stream_gc::apply(base, size, &mut pool) };
        applied.stream_gc_replaced = replaced;
        if replaced > 0 {
            println!("surgical recomp [stream_gc]: {replaced} of 3 streaming slot & script-GC functions replaced in Rust");
            tracing::info!(replaced, "surgical recomp [stream_gc]: active");
        }
    }
    applied
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standalone_recomp_defaults_and_overrides() {
        let config = |master: Option<&str>| {
            Config::from_vars(|k| master.filter(|_| k == "LARP_RECOMP").map(str::to_owned))
        };
        let cpu = Config {
            sync: true, lookup: true, alloc: true, lod: true, spatial: true,
            core_rt: true, jobs: true, stream_gc: true, ..Config::default()
        };
        assert_eq!(config(None), Config::default());
        assert_eq!(config(Some("0")), Config::default());
        assert_eq!(config(Some("1")), cpu);
        assert_eq!(config(Some("2")), Config { tables: true, ring: true, readback: 2, render: true, ..cpu });
        let list = Config { lookup: true, spatial: true, ..Config::default() };
        assert_eq!(config(Some("lookup,spatial")), list);
        assert_eq!(
            Config::from_vars(|k| matches!(k, "LARP_RECOMP_LOOKUP" | "LARP_RECOMP_SPATIAL").then(|| "1".into())),
            list
        );
    }

    #[test]
    fn unknown_title_tls_refuses_direct_and_indirect_users_only() {
        for offset in [
            sync::CRIT_SECTION_LOCK_RVA, sync::CRIT_SECTION_LOCK_FAST_RVA, sync::RWLOCK_ACQ_READ_RVA,
            sync::RWLOCK_ACQ_WRITE_RVA, sync::RWLOCK_REL_READ_RVA, sync::WAIT_GFX_FLUSH_RVA,
            alloc::ALLOC_LCM_BUMP_RVA, alloc::SET_TLS_ALLOCATOR_RVA, alloc::PUSH_SCOPED_TLS_ALLOC_RVA,
            alloc::ALLOC_ENGINE_ALIGNED_RVA, alloc::FREE_ENGINE_BLOCK_DIRECT_RVA,
            alloc::PUSH_SCOPED_MEM_TYPE_HEAP_RVA, alloc::PUSH_DEFAULT_HEAP_TLS_SCOPE_RVA,
            alloc::POP_DEFAULT_HEAP_TLS_SCOPE_RVA, core_rt::SET_TLS_BITSET_PLANE_FLAGS_RVA,
            core_rt::PUSH_AND_COPY_FIVE_PLANE_BITSET_RVA, core_rt::CLEAR_FIVE_PLANE_BITSET_ARRAY_RVA,
            core_rt::SET_TLS_SECONDARY_BITSET_FLAGS_RVA, core_rt::UNLINK_POOL_LIST_NODE_RVA,
            core_rt::ADD_WEAK_REF_NODE_TO_OBJECT_RVA, lod::COMPUTE_LOD_SCALE_RVA, lod::GET_LOD_MULTIPLIERS_RVA,
            lookup::MURMUR3_LOCKED_LOOKUP_PTR_RVA, render::BIND_DRAW_VERTEX_STREAMS_RVA,
            stream_gc::STREAM_FIND_OR_CREATE_SLOT_RVA, stream_gc::SCR_RELEASE_GC_HANDLE_RVA,
            stream_gc::SCR_FLUSH_DEFERRED_GC_HANDLES_RVA,
            usize::MAX, // New targets need an explicit classification.
        ] {
            assert!(!target_tls_ready(offset, None), "offset {offset:#x}");
            assert!(target_tls_ready(offset, Some(7)));
        }
        for offset in [
            alloc::ALIGN_UP_REL_RVA, core_rt::COPY_CSTRING_BOUNDED_RVA, jobs::ENQUEUE_LOCK_FREE_NODE16_RVA,
            lookup::OPEN_HASH_LOOKUP_U32_RVA, mem::ALLOC_HEAP0OR2_RVA, render::CLEAR_BOUND_SLOTS_RVA,
            ring::RING_INC_USERS_RVA, spatial::SPATIAL_RADIUS_CULL_RVA, sync::MPMC_PRIORITY_POP_RVA,
            tables::GFX_TABLE_FILL_RVA,
        ] {
            assert!(target_tls_ready(offset, None), "offset {offset:#x}");
        }
    }

    #[test]
    fn config_parsing() {
        assert_eq!(
            Config::parse(Some("0"), None, None, None, None, None, None, None, None, None, None, None, None, None),
            Config::default()
        );
        assert_eq!(
            Config::parse(None, None, None, None, None, None, None, None, None, None, None, None, None, None),
            Config::default()
        );
        assert_eq!(
            Config::parse(Some("1"), None, None, None, None, None, None, None, None, None, None, None, None, None),
            Config {
                tables: false,
                ring: false,
                readback: 0,
                sync: true,
                render: false,
                lookup: true,
                alloc: true,
                lod: true,
                spatial: true,
                core_rt: true,
                jobs: true,
                stream_gc: true,
                skip_same: false,
            }
        );
        assert_eq!(
            Config::parse(Some("2"), None, None, None, None, None, None, None, None, None, None, None, None, None),
            Config {
                tables: true,
                ring: true,
                readback: 2,
                sync: true,
                render: true,
                lookup: true,
                alloc: true,
                lod: true,
                spatial: true,
                core_rt: true,
                jobs: true,
                stream_gc: true,
                skip_same: false,
            }
        );
        assert_eq!(
            Config::parse(Some("tables,sync,alloc,spatial,core,jobs,stream"), None, None, None, None, None, None, None, None, None, None, None, None, Some("1")),
            Config {
                tables: true,
                ring: false,
                readback: 0,
                sync: true,
                render: false,
                lookup: false,
                alloc: true,
                lod: false,
                spatial: true,
                core_rt: true,
                jobs: true,
                stream_gc: true,
                skip_same: true,
            }
        );
        assert_eq!(
            Config::parse(Some("1"), Some("0"), None, Some("2"), None, Some("0"), None, None, Some("0"), Some("0"), Some("0"), None, Some("0"), None),
            Config {
                tables: false,
                ring: false,
                readback: 2,
                sync: true,
                render: false,
                lookup: true,
                alloc: true,
                lod: false,
                spatial: false,
                core_rt: false,
                jobs: true,
                stream_gc: false,
                skip_same: false,
            }
        );
        assert_eq!(
            Config::parse(Some("0"), None, None, Some("1"), None, None, Some("1"), None, Some("1"), Some("1"), Some("1"), Some("1"), Some("1"), None),
            Config {
                tables: false,
                ring: false,
                readback: 1,
                sync: false,
                render: false,
                lookup: true,
                alloc: false,
                lod: true,
                spatial: true,
                core_rt: true,
                jobs: true,
                stream_gc: true,
                skip_same: false,
            }
        );
    }

    #[test]
    fn tail_jump_stub_encoding() {
        let addr = 0x1122_3344_5566_7788usize;
        let stub = tail_jump_stub(addr);
        assert_eq!(&stub[..6], &[0xff, 0x25, 0x00, 0x00, 0x00, 0x00]);
        assert_eq!(u64::from_le_bytes(stub[6..14].try_into().unwrap()), addr as u64);
    }

    #[cfg(windows)]
    #[test]
    fn lock_and_heap_need_title_tls_and_unclaimed_entries() {
        let mut image = vec![0u8; alloc::ALLOC_LCM_BUMP_RVA + 64];
        let base = image.as_mut_ptr() as usize;
        let mut pool = DetourPool::new(base).unwrap();
        assert_eq!(pool.title_tls_index, None);
        for (offset, prologue, replacement) in [
            (sync::CRIT_SECTION_LOCK_RVA, sync::CRIT_SECTION_LOCK_PROLOGUE,
                sync::recomp_critical_section_lock as *const () as usize),
            (alloc::ALLOC_LCM_BUMP_RVA, alloc::ALLOC_LCM_BUMP_PROLOGUE,
                alloc::recomp_alloc_lcm_bump as *const () as usize),
        ] {
            let target = FunctionTarget { name: "host", offset, prologue, replacement };
            image[offset..offset + prologue.len()].copy_from_slice(prologue);
            // SAFETY: both prologues fit in this idle synthetic image. The
            // simulated title slot is for installation only. Never run this code.
            unsafe {
                pool.title_tls_index = None;
                assert_eq!(
                    install_detour(base, image.len(), &mut pool, &target),
                    RecompStatus::Failed("title TLS index unavailable")
                );
                assert_eq!(&image[offset..offset + prologue.len()], prologue);
                pool.title_tls_index = Some(7);
                image[offset..offset + 5].copy_from_slice(&[0xe9, 0, 0, 0, 0]);
                assert_eq!(install_detour(base, image.len(), &mut pool, &target), RecompStatus::Differs);
                image[offset..offset + prologue.len()].copy_from_slice(prologue);
                assert_eq!(install_detour(base, image.len(), &mut pool, &target), RecompStatus::Done);
                assert_eq!(image[offset], 0xe9);
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn detour_transfers_control_with_full_win64_abi() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree};

        extern "win64" fn replacement(a: u64, b: u64, c: u64, d: u64) -> u64 {
            a.wrapping_mul(3).wrapping_add(b.wrapping_mul(5)).wrapping_add(c.wrapping_mul(7)).wrapping_add(d.wrapping_mul(11))
        }

        const ORIG: [u8; 16] = [0x48, 0x83, 0xec, 0x28, 0x31, 0xc0, 0x48, 0x83, 0xc4, 0x28, 0xc3, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc];
        unsafe {
            let mem = VirtualAlloc(std::ptr::null(), 0x10000, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) as *mut u8;
            assert!(!mem.is_null());
            let off = ring::SET_BOUND_SRV_DIR_RVA; // TLS-independent test site
            std::ptr::copy_nonoverlapping(ORIG.as_ptr(), mem.add(off), ORIG.len());

            let mut pool = DetourPool::new(mem as usize).expect("detour pool");
            let target = FunctionTarget {
                name: "test_fn",
                offset: off,
                prologue: &ORIG[..11],
                replacement: replacement as *const () as usize,
            };
            assert_eq!(install_detour(mem as usize, 0x10000, &mut pool, &target), RecompStatus::Done);

            let f: extern "win64" fn(u64, u64, u64, u64) -> u64 = std::mem::transmute(mem.add(off));
            assert_eq!(f(2, 3, 5, 7), 2 * 3 + 3 * 5 + 5 * 7 + 7 * 11);

            assert_eq!(install_detour(mem as usize, 0x10000, &mut pool, &target), RecompStatus::Differs);

            VirtualFree(mem.cast(), 0, MEM_RELEASE);
        }
    }

    #[cfg(windows)]
    #[test]
    fn real_title_prologues_match_when_game_exe_env_set() {
        let Ok(path) = std::env::var("VICTORY_TEST_GAME_EXE") else {
            return;
        };
        let bytes = std::fs::read(&path).expect("read VICTORY_TEST_GAME_EXE");
        let pe_off = u32::from_le_bytes(bytes[0x3c..0x40].try_into().unwrap()) as usize;
        let num_sec = u16::from_le_bytes(bytes[pe_off + 6..pe_off + 8].try_into().unwrap()) as usize;
        let opt_sz = u16::from_le_bytes(bytes[pe_off + 20..pe_off + 22].try_into().unwrap()) as usize;
        let sec_start = pe_off + 24 + opt_sz;
        let sections: Vec<(usize, usize, usize, usize)> = (0..num_sec)
            .map(|i| {
                let s = &bytes[sec_start + i * 40..sec_start + (i + 1) * 40];
                let vs = u32::from_le_bytes(s[8..12].try_into().unwrap()) as usize;
                let va = u32::from_le_bytes(s[12..16].try_into().unwrap()) as usize;
                let rs = u32::from_le_bytes(s[16..20].try_into().unwrap()) as usize;
                let rp = u32::from_le_bytes(s[20..24].try_into().unwrap()) as usize;
                (va, vs, rp, rs)
            })
            .collect();

        let rva_bytes = |rva: usize, len: usize| -> &[u8] {
            for &(va, vs, rp, rs) in &sections {
                if rva >= va && rva + len <= va + vs.max(rs) {
                    let off = rp + (rva - va);
                    return &bytes[off..off + len];
                }
            }
            panic!("RVA {rva:#x} not found in any PE section");
        };

        // Verify all 78 surgical recomp target prologues match bit-for-bit at their RVAs.
        for (name, rva, expected) in [
            ("vic_FillGraphicsDescriptorTable", tables::GFX_TABLE_FILL_RVA, tables::GFX_PROLOGUE),
            ("vic_FillComputeDescriptorTable", tables::CMP_TABLE_FILL_RVA, tables::CMP_PROLOGUE),
            ("vic_CopySrvRecordGated", tables::COPY_SRV_GATED_RVA, tables::COPY_SRV_PROLOGUE),
            ("vic_CopyCbvRecordGated", tables::COPY_CBV_GATED_RVA, tables::COPY_CBV_PROLOGUE),
            ("vic_CopyUavRecordGated", tables::COPY_UAV_GATED_RVA, tables::COPY_UAV_PROLOGUE),
            ("vic_ConstantRingBumpAllocFast", ring::RING_BUMP_FAST_RVA, ring::BUMP_FAST_PROLOGUE),
            ("vic_ConstantRingIncPageUsers", ring::RING_INC_USERS_RVA, ring::INC_USERS_PROLOGUE),
            ("vic_ConstantRingAllocGraphics", ring::RING_ALLOC_GFX_RVA, ring::ALLOC_GFX_PROLOGUE),
            ("vic_ConstantRingAllocCompute", ring::RING_ALLOC_CMP_RVA, ring::ALLOC_CMP_PROLOGUE),
            ("MEM_ReleaseConstantRingPageForPtr", ring::RING_RELEASE_PAGE_RVA, ring::RELEASE_PAGE_PROLOGUE),
            ("GFX_SetBoundSrvRingPtrEncoded", ring::SET_BOUND_SRV_ENC_RVA, ring::SET_BOUND_SRV_ENC_PROLOGUE),
            ("GFX_SetBoundSrvRingPtrDirect", ring::SET_BOUND_SRV_DIR_RVA, ring::SET_BOUND_SRV_DIR_PROLOGUE),
            ("GFX_SetBoundCbvRingPtrDirect", ring::SET_BOUND_CBV_DIR_RVA, ring::SET_BOUND_CBV_DIR_PROLOGUE),
            ("vic_AllocResourceMemoryFromHeap0or2", mem::ALLOC_HEAP0OR2_RVA, mem::ALLOC_HEAP0OR2_PROLOGUE),
            ("vic_FreeResourceMemoryFromHeap0or2", mem::FREE_HEAP0OR2_RVA, mem::FREE_HEAP0OR2_PROLOGUE),
            ("vic_CriticalSectionLock", sync::CRIT_SECTION_LOCK_RVA, sync::CRIT_SECTION_LOCK_PROLOGUE),
            ("SYNC_UnlockCriticalSection", sync::CRIT_SECTION_UNLOCK_RVA, sync::CRIT_SECTION_UNLOCK_PROLOGUE),
            ("vic_MpmcPriorityPop", sync::MPMC_PRIORITY_POP_RVA, sync::MPMC_PRIORITY_POP_PROLOGUE),
            ("SYNC_PushMpmcPriorityQueue", sync::MPMC_PRIORITY_PUSH_RVA, sync::MPMC_PRIORITY_PUSH_PROLOGUE),
            ("vic_MpmcDrainQueue", sync::MPMC_DRAIN_QUEUE_RVA, sync::MPMC_DRAIN_QUEUE_PROLOGUE),
            ("vic_MarkStreamingBit", sync::MARK_STREAMING_BIT_RVA, sync::MARK_STREAMING_BIT_PROLOGUE),
            ("vic_MarkStreamingBitRaw", sync::MARK_STREAMING_RAW_RVA, sync::MARK_STREAMING_RAW_PROLOGUE),
            ("SYNC_AcquireRwLockRead", sync::RWLOCK_ACQ_READ_RVA, sync::RWLOCK_ACQ_READ_PROLOGUE),
            ("SYNC_AcquireRwLockWrite", sync::RWLOCK_ACQ_WRITE_RVA, sync::RWLOCK_ACQ_WRITE_PROLOGUE),
            ("SYNC_UnlockRwLockRead", sync::RWLOCK_REL_READ_RVA, sync::RWLOCK_REL_READ_PROLOGUE),
            ("SYNC_UnlockRwLockWrite", sync::RWLOCK_REL_WRITE_RVA, sync::RWLOCK_REL_WRITE_PROLOGUE),
            ("SYNC_ReleaseSharedRwLockDirect", sync::RWLOCK_REL_SHARED_DIRECT_RVA, sync::RWLOCK_REL_SHARED_DIRECT_PROLOGUE),
            ("D3D12_WaitGfxFlushSyncSignal", sync::WAIT_GFX_FLUSH_RVA, sync::WAIT_GFX_FLUSH_PROLOGUE),
            ("vic_BindShaderMaterialParams", render::BIND_SHADER_PARAMS_RVA, render::BIND_SHADER_PARAMS_PROLOGUE),
            ("vic_ClearBoundDescriptorSlots", render::CLEAR_BOUND_SLOTS_RVA, render::CLEAR_BOUND_SLOTS_PROLOGUE),
            ("vic_BindGraphicsDescriptorTables", render::BIND_GFX_TABLES_RVA, render::BIND_GFX_TABLES_PROLOGUE),
            ("vic_BindComputeDescriptorTables", render::BIND_CMP_TABLES_RVA, render::BIND_CMP_TABLES_PROLOGUE),
            ("vic_BindGraphicsDescriptorTablesAlt", render::BIND_GFX_TABLES_ALT_RVA, render::BIND_GFX_TABLES_ALT_PROLOGUE),
            ("vic_BindDrawVertexStreams", render::BIND_DRAW_VERTEX_STREAMS_RVA, render::BIND_DRAW_VERTEX_STREAMS_PROLOGUE),
            ("vic_IndirectDrawDispatch", render::INDIRECT_DRAW_DISPATCH_RVA, render::INDIRECT_DRAW_DISPATCH_PROLOGUE),
            ("vic_IndirectDrawOffset", render::INDIRECT_DRAW_OFFSET_RVA, render::INDIRECT_DRAW_OFFSET_PROLOGUE),
            ("vic_LookupShaderParamSet", lookup::LOOKUP_SHADER_PARAM_RVA, lookup::LOOKUP_SHADER_PARAM_PROLOGUE),
            ("vic_OpenHashLookupU32", lookup::OPEN_HASH_LOOKUP_U32_RVA, lookup::OPEN_HASH_LOOKUP_U32_PROLOGUE),
            ("HASH_FindNextPrimeTableSize", lookup::FIND_NEXT_PRIME_RVA, lookup::FIND_NEXT_PRIME_PROLOGUE),
            ("HASH_LookupChainedMapU32", lookup::LOOKUP_CHAINED_MAP_U32_RVA, lookup::LOOKUP_CHAINED_MAP_U32_PROLOGUE),
            ("HASH_LookupGlobalChainedMapU64", lookup::LOOKUP_GLOBAL_CHAINED_U64_RVA, lookup::LOOKUP_GLOBAL_CHAINED_U64_PROLOGUE),
            ("HASH_FindKeyInChainedTables", lookup::FIND_KEY_IN_CHAINED_TABLES_RVA, lookup::FIND_KEY_IN_CHAINED_TABLES_PROLOGUE),
            ("HASH_Murmur3LookupU16", lookup::MURMUR3_LOOKUP_U16_RVA, lookup::MURMUR3_LOOKUP_U16_PROLOGUE),
            ("HASH_Murmur3LockedLookupPtr", lookup::MURMUR3_LOCKED_LOOKUP_PTR_RVA, lookup::MURMUR3_LOCKED_LOOKUP_PTR_PROLOGUE),
            ("vic_AllocLcmBump", alloc::ALLOC_LCM_BUMP_RVA, alloc::ALLOC_LCM_BUMP_PROLOGUE),
            ("vic_AlignDownRel", alloc::ALIGN_DOWN_REL_RVA, alloc::ALIGN_DOWN_REL_PROLOGUE),
            ("vic_AlignUpRel", alloc::ALIGN_UP_REL_RVA, alloc::ALIGN_UP_REL_PROLOGUE),
            ("MEM_FlushCpuCacheRangeClwb", alloc::FLUSH_CPU_CACHE_CLWB_RVA, alloc::FLUSH_CPU_CACHE_CLWB_PROLOGUE),
            ("GFX_FlushVideoDecoderPlanesClwb", alloc::FLUSH_VIDEO_PLANES_CLWB_RVA, alloc::FLUSH_VIDEO_PLANES_CLWB_PROLOGUE),
            ("GFX_FillBufferNonTemporal0xFF", alloc::FILL_BUFFER_NT_0XFF_RVA, alloc::FILL_BUFFER_NT_0XFF_PROLOGUE),
            ("AUDIO_ZeroBuffer1024NonTemporal", alloc::ZERO_BUFFER_1024_NT_RVA, alloc::ZERO_BUFFER_1024_NT_PROLOGUE),
            ("MEM_SetTlsAllocator", alloc::SET_TLS_ALLOCATOR_RVA, alloc::SET_TLS_ALLOCATOR_PROLOGUE),
            ("MEM_PushScopedTlsAllocator", alloc::PUSH_SCOPED_TLS_ALLOC_RVA, alloc::PUSH_SCOPED_TLS_ALLOC_PROLOGUE),
            ("MEM_AllocEngineAligned", alloc::ALLOC_ENGINE_ALIGNED_RVA, alloc::ALLOC_ENGINE_ALIGNED_PROLOGUE),
            ("MEM_FreeEngineBlockDirect", alloc::FREE_ENGINE_BLOCK_DIRECT_RVA, alloc::FREE_ENGINE_BLOCK_DIRECT_PROLOGUE),
            ("MEM_PushScopedMemTypeHeap", alloc::PUSH_SCOPED_MEM_TYPE_HEAP_RVA, alloc::PUSH_SCOPED_MEM_TYPE_HEAP_PROLOGUE),
            ("MEM_PushDefaultHeapTlsScope", alloc::PUSH_DEFAULT_HEAP_TLS_SCOPE_RVA, alloc::PUSH_DEFAULT_HEAP_TLS_SCOPE_PROLOGUE),
            ("MEM_PopDefaultHeapTlsScope", alloc::POP_DEFAULT_HEAP_TLS_SCOPE_RVA, alloc::POP_DEFAULT_HEAP_TLS_SCOPE_PROLOGUE),
            ("vic_ComputeLodScale", lod::COMPUTE_LOD_SCALE_RVA, lod::COMPUTE_LOD_SCALE_PROLOGUE),
            ("vic_GetLodMultipliers", lod::GET_LOD_MULTIPLIERS_RVA, lod::GET_LOD_MULTIPLIERS_PROLOGUE),
            ("vic_SpatialRadiusCullAvx2", spatial::SPATIAL_RADIUS_CULL_RVA, spatial::SPATIAL_RADIUS_CULL_PROLOGUE),
            ("CULL_AdvanceSpatialGridIterator", spatial::ADVANCE_SPATIAL_GRID_ITER_RVA, spatial::ADVANCE_SPATIAL_GRID_ITER_PROLOGUE),
            ("Title_SetTlsBitsetPlaneFlags", core_rt::SET_TLS_BITSET_PLANE_FLAGS_RVA, core_rt::SET_TLS_BITSET_PLANE_FLAGS_PROLOGUE),
            ("Title_PushAndCopyFivePlaneBitset", core_rt::PUSH_AND_COPY_FIVE_PLANE_BITSET_RVA, core_rt::PUSH_AND_COPY_FIVE_PLANE_BITSET_PROLOGUE),
            ("Title_ClearFivePlaneBitsetArray", core_rt::CLEAR_FIVE_PLANE_BITSET_ARRAY_RVA, core_rt::CLEAR_FIVE_PLANE_BITSET_ARRAY_PROLOGUE),
            ("Title_SetTlsSecondaryBitsetFlags", core_rt::SET_TLS_SECONDARY_BITSET_FLAGS_RVA, core_rt::SET_TLS_SECONDARY_BITSET_FLAGS_PROLOGUE),
            ("Title_CopyCStringBounded", core_rt::COPY_CSTRING_BOUNDED_RVA, core_rt::COPY_CSTRING_BOUNDED_PROLOGUE),
            ("PED_FindActiveTaskInTree", core_rt::PED_FIND_ACTIVE_TASK_IN_TREE_RVA, core_rt::PED_FIND_ACTIVE_TASK_IN_TREE_PROLOGUE),
            ("AI_SearchTaskTreeDfsByType", core_rt::AI_SEARCH_TASK_TREE_DFS_RVA, core_rt::AI_SEARCH_TASK_TREE_DFS_PROLOGUE),
            ("ANIM_CheckClipStateActiveDispatch", core_rt::ANIM_CHECK_CLIP_ACTIVE_DISPATCH_RVA, core_rt::ANIM_CHECK_CLIP_ACTIVE_DISPATCH_PROLOGUE),
            ("ANIM_CheckClipStateActiveBase", core_rt::ANIM_CHECK_CLIP_ACTIVE_BASE_RVA, core_rt::ANIM_CHECK_CLIP_ACTIVE_BASE_PROLOGUE),
            ("Title_UnlinkPoolListNode", core_rt::UNLINK_POOL_LIST_NODE_RVA, core_rt::UNLINK_POOL_LIST_NODE_PROLOGUE),
            ("Title_AddWeakRefNodeToObject", core_rt::ADD_WEAK_REF_NODE_TO_OBJECT_RVA, core_rt::ADD_WEAK_REF_NODE_TO_OBJECT_PROLOGUE),
            ("JOB_AllocDependencySlotRing", jobs::ALLOC_DEPENDENCY_SLOT_RING_RVA, jobs::ALLOC_DEPENDENCY_SLOT_RING_PROLOGUE),
            ("JOB_EnqueueLockFreeNode16", jobs::ENQUEUE_LOCK_FREE_NODE16_RVA, jobs::ENQUEUE_LOCK_FREE_NODE16_PROLOGUE),
            ("STREAM_FindOrCreateResourceSlot", stream_gc::STREAM_FIND_OR_CREATE_SLOT_RVA, stream_gc::STREAM_FIND_OR_CREATE_SLOT_PROLOGUE),
            ("SCR_ReleaseGcHandle", stream_gc::SCR_RELEASE_GC_HANDLE_RVA, stream_gc::SCR_RELEASE_GC_HANDLE_PROLOGUE),
            ("SCR_FlushDeferredGcHandles", stream_gc::SCR_FLUSH_DEFERRED_GC_HANDLES_RVA, stream_gc::SCR_FLUSH_DEFERRED_GC_HANDLES_PROLOGUE),
        ] {
            let slice = rva_bytes(rva, expected.len());
            assert_eq!(slice, expected, "{name} prologue mismatch at {rva:#x}");
        }
    }
}

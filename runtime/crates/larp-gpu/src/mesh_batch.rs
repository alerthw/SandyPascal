//! Batched GPU indirect-argument packer for Pascal software mesh-shader expansion.
//!
//! Reads the title's 12-byte indirect mesh records `(groups, 1, 1)`, bounds them
//! against the list's work budget, bump-allocates contiguous 256-byte-aligned slices
//! out of the shared mesh-expansion UAV scratch buffer, and writes 48-byte packed
//! slots `[RootUAV(u64), Dispatch(12), pad(4), RootSRV(u64), DrawInstanced(16)]`
//! so `draw::State::MeshBatch` can execute all compute expansions back-to-back,
//! emit one Enhanced Buffer Barrier, and run all raster draws back-to-back.
//!
//! Uses only `larp-gpu`'s native `hostmem::Pool::Bind`, `HostList::indirect_slot`,
//! `HostList::budget`, and `barriers::Wait::ClampAfter`.

use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;
use windows::core::s;

use crate::host::{HostList, host};

pub(crate) const JOBS: u32 = 512;
/// Header (4 dwords) + 512 jobs (4 dwords each) + 512 compute compact meta + 512 raster compact meta.
pub(crate) const META_C_OFFSET_DW: usize = 4 + 4 * JOBS as usize;
pub(crate) const META_R_OFFSET_DW: usize = META_C_OFFSET_DW + JOBS as usize;
pub(crate) const TABLE_BYTES: u64 = (META_R_OFFSET_DW + JOBS as usize) as u64 * 4;
pub(crate) const SLOT: u32 = 48;
/// Byte offset inside `dst` where the 512 compute + 512 raster compacted counts begin.
pub(crate) const COMPACT_COUNTS_OFFSET: u64 = JOBS as u64 * SLOT as u64;
pub(crate) const COMPACT_RASTER_COUNTS_OFFSET: u64 = COMPACT_COUNTS_OFFSET + JOBS as u64 * 4;
pub(crate) const DST_BYTES: u64 = COMPACT_RASTER_COUNTS_OFFSET + JOBS as u64 * 4;
pub(crate) const MESH_DRAW_OFFSET: u64 = 16;
pub(crate) const MESH_PACKED_DRAW_OFFSET: u64 = 24;
pub(crate) const SOURCES: usize = 12;

/// Hybrid 28 (`LARP_MESH_COMPACT_ZERO`, default ON): order-preserving GPU stream
/// compaction of zero-group (`groups == 0`) coalesced PackedIndirect mesh draws
/// via `ExecuteIndirect(..., pCountBuffer)` (0% visual change, skips culled launches).
pub(crate) fn compact_zero_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        !cfg!(feature = "diagnostics")
            && !matches!(
                std::env::var("LARP_MESH_COMPACT_ZERO").ok().as_deref().map(str::trim),
                Some("0" | "off" | "false" | "no")
            )
    })
}

const SOURCE: &str = r#"
StructuredBuffer<uint> src0 : register(t0);
StructuredBuffer<uint> src1 : register(t1);
StructuredBuffer<uint> src2 : register(t2);
StructuredBuffer<uint> src3 : register(t3);
StructuredBuffer<uint> src4 : register(t4);
StructuredBuffer<uint> src5 : register(t5);
StructuredBuffer<uint> src6 : register(t6);
StructuredBuffer<uint> src7 : register(t7);
StructuredBuffer<uint> src8 : register(t8);
StructuredBuffer<uint> src9 : register(t9);
StructuredBuffer<uint> src10 : register(t10);
StructuredBuffer<uint> src11 : register(t11);
// Header (4 dwords): job count, mesh scratch GPU VA lo/hi, mesh scratch capacity in 256B blocks.
// Per job (4 dwords):
//   w0: source (0..3), kind (4..7: 11=MeshPair, 12=MeshPacked), words (8..11), wave_reset/times (16..31)
//   w1: src byte offset
//   w2: dst byte offset (relative to dst_args base)
//   w3: vertices_per_group (0..15) | groups_or_blocks (16..31)
StructuredBuffer<uint> jobs : register(t12);
RWStructuredBuffer<uint> dst_args : register(u0);
RWStructuredBuffer<uint> budget : register(u1);
RWStructuredBuffer<uint> stats : register(u2);

static const uint BUDGET = 1u << 27;
#if defined(PASCAL_SHORT)
#define PASCAL_PREFIX 1
#endif
#if defined(PASCAL_PREFIX)
#define TILE 8
#define TILES (512 / TILE)
groupshared uint partial_costs[TILES], tails[TILES];
groupshared uint prior, replay;
#elif defined(PASCAL_SEGMENTS)
groupshared uint partial_cost[32];
#endif
groupshared uint costs[512];
groupshared uint fits[512];
groupshared uint mesh_need_blocks[512];
groupshared uint mesh_offset_blocks[512];
groupshared uint mesh_wave_reset[512];
groupshared uint alive_pref[512];
groupshared uint alive_tmp[512];
groupshared uint wave_peak, wave_ovf;
static const uint META_C_BASE = 4u + 4u * 512u;
static const uint META_R_BASE = META_C_BASE + 512u;
static const uint COUNT_C_BASE_DW = 512u * 12u;
static const uint COUNT_R_BASE_DW = COUNT_C_BASE_DW + 512u;

uint load_word(uint source, uint word_idx) {
    switch (source) {
    case 0: return src0[word_idx];
    case 1: return src1[word_idx];
    case 2: return src2[word_idx];
    case 3: return src3[word_idx];
    case 4: return src4[word_idx];
    case 5: return src5[word_idx];
    case 6: return src6[word_idx];
    case 7: return src7[word_idx];
    case 8: return src8[word_idx];
    case 9: return src9[word_idx];
    case 10: return src10[word_idx];
    default: return src11[word_idx];
    }
}

[numthreads(512, 1, 1)]
void main(uint3 id : SV_DispatchThreadID, uint gi : SV_GroupIndex) {
    uint count = jobs[0];
    uint hdr_lo = jobs[1];
    uint hdr_hi = jobs[2];
    uint hdr_blocks = jobs[3];
    bool active = id.x < count;

    uint j0 = 0, j1 = 0, j2 = 0, j3 = 0;
    uint rec0 = 0, rec1 = 0, rec2 = 0;
    uint kind = 0;
    uint cost = 0;
    uint need_blocks = 0;
    uint wave_reset = 0;

    if (active) {
        uint jb = 4u + id.x * 4u;
        j0 = jobs[jb + 0u];
        j1 = jobs[jb + 1u];
        j2 = jobs[jb + 2u];
        j3 = jobs[jb + 3u];
        uint src = j0 & 15u;
        kind = (j0 >> 4u) & 15u;
        uint woff = j1 >> 2u;
        rec0 = load_word(src, woff + 0u);
        rec1 = load_word(src, woff + 1u);
        rec2 = load_word(src, woff + 2u);
        if (rec0 > 65535u) {
            rec0 = 0u;
            rec1 = 0u;
            rec2 = 0u;
        }
        rec1 = min(rec1, 1u);
        rec2 = min(rec2, 1u);
        uint instances = rec0 * rec1 * rec2;
        if (kind == 11u && instances > (j3 >> 16u)) {
            rec0 = 0u;
        } else if (kind == 12u) {
            wave_reset = j0 >> 16u;
            uint gblocks = j3 >> 16u;
            // Both factors fit in 16 bits.
            need_blocks = instances * gblocks;
        }
        cost = rec0 * rec1 * rec2 * 128u;
    }

    costs[gi] = cost;
    mesh_need_blocks[gi] = need_blocks;
    mesh_wave_reset[gi] = wave_reset;
    if (gi == 0u) {
        wave_peak = 0u;
        wave_ovf = 0u;
    }
    GroupMemoryBarrierWithGroupSync();

    uint first = id.x - gi;
    uint n = count > first ? min(512u, count - first) : 0u;
#ifdef PASCAL_PREFIX
    // Local speculative offsets: one lane for each consecutive tile.
    // Prefix bit 31 means a reset was already seen. The low 31 bits
    // cannot wrap: 512 * 0x3fffff < 2^31 (0x3fffff blocks = 1 GiB).
    // Any clipped request is either rejected or handled in the exact
    // replay below. No warp ordering assumptions, all synchronizations
    // are unconditional. Table size is determined at execution, after
    // recording Dispatch.
    bool small = n <= 8u;
    if (gi == 0u) {
        prior = 0u;
        replay = uint(small || hdr_blocks >= 0x3fffffu);
    }
    if (!small && gi < TILES) {
        uint partial = 0u, cursor = 0u;
        [unroll] for (uint i = 0; i < TILE; ++i) {
            uint k = gi * TILE + i;
            partial += costs[k];
            if (mesh_wave_reset[k] != 0u) cursor = 0x80000000u;
            mesh_offset_blocks[k] = cursor;
            cursor += min(mesh_need_blocks[k], 0x3fffffu);
        }
        partial_costs[gi] = partial;
        tails[gi] = cursor;
    }
    GroupMemoryBarrierWithGroupSync();

    // Reserve once per table. A failed reservation is replayed from the
    // original budget, since skipped large jobs leave room for small ones.
    if (gi == 0u && n != 0u) {
        uint total_cost = 0u;
        if (small) {
            [unroll] for (uint i = 0; i < 8; ++i) total_cost += costs[i];
        } else {
            [loop] for (uint i = 0; i < TILES; ++i) total_cost += partial_costs[i];
        }
        uint before;
        InterlockedAdd(budget[0], min(total_cost, BUDGET), before);
        prior = before;
        if (before < BUDGET && total_cost > BUDGET - before) InterlockedOr(replay, 1u);
    }
    uint offset = 0u;
    if (!small && gi < n) {
        uint local = mesh_offset_blocks[gi];
        uint cursor = 0u;
#ifdef PASCAL_SHORT
        // Walk only preceding tiles, and stop at the nearest reset.
        // A local reset means no earlier tile contributes to this start.
        if (local < 0x80000000u) {
            [loop] for (uint i = gi / TILE; i != 0u; --i) {
                uint t = tails[i - 1u];
                cursor += t & 0x7fffffffu;
                if (t >= 0x80000000u) break;
            }
        }
#else
        [loop] for (uint i = 0; i < TILES - 1; ++i) {
            uint t = tails[i];
            uint next = (t >= 0x80000000u) ? (t & 0x7fffffffu) : cursor + t;
            if (i < gi / TILE) cursor = next;
        }
#endif
        uint start = (local >= 0x80000000u) ? (local & 0x7fffffffu) : cursor + local;
        if (need_blocks != 0u) {
            offset = start;
            if (start > hdr_blocks || need_blocks > hdr_blocks - start) InterlockedOr(replay, 1u);
        }
    }
    GroupMemoryBarrierWithGroupSync();
    if (gi == 0u && replay != 0u && n != 0u && prior < BUDGET) {
        uint cursor = 0u;
        uint before = prior;
        [loop] for (uint k = 0u; k < n; ++k) {
            uint c = costs[k];
            bool ok_budget = c == 0u || (before < BUDGET && c <= BUDGET - before);
            if (ok_budget) before += c;
            if (mesh_wave_reset[k] != 0u) cursor = 0u;
            uint nb = mesh_need_blocks[k];
            bool ok_scratch = nb <= hdr_blocks - cursor;
            if (ok_budget && !ok_scratch) wave_ovf += 1u;
            bool ok = ok_budget && ok_scratch;
            fits[k] = ok ? 1u : 0u;
            mesh_offset_blocks[k] = (ok && nb != 0u) ? cursor : 0u;
            if (ok) cursor += nb;
        }
    }
    GroupMemoryBarrierWithGroupSync();
    if (active) {
        // With an exhausted list only zero-work jobs survive, all at offset 0.
        if (prior >= BUDGET) {
            offset = 0u;
            if (cost != 0u) rec0 = rec1 = rec2 = 0u;
        } else if (replay != 0u) {
            offset = mesh_offset_blocks[gi];
            if (fits[gi] == 0u) rec0 = rec1 = rec2 = 0u;
        }
        if (kind == 12u && rec0 != 0u && need_blocks != 0u) {
            InterlockedMax(wave_peak, offset + need_blocks);
        }
    }
    GroupMemoryBarrierWithGroupSync();
    if (gi == 0u && n != 0u) {
        if (wave_peak != 0u) InterlockedMax(stats[0], wave_peak);
        if (wave_ovf != 0u) InterlockedAdd(stats[1], wave_ovf);
        InterlockedAdd(stats[2], 1u);
    }

#else
#ifdef PASCAL_SEGMENTS
    // Read consecutive banks across the first warp. Each job belongs to
    // precisely one segment, including pair jobs and zero-sized requests.
    if (gi < 32u) {
        uint subtotal = 0u;
        [unroll] for (uint j = gi; j < 512u; j += 32u) subtotal += costs[j];
        partial_cost[gi] = subtotal;
    }
    // The allocator resets at every independent scratch segment. Speculate
    // that the list budget fits, and replay in order if it does not.
    if (gi < n && (gi == 0u || wave_reset != 0u)) {
        uint cursor = 0u;
        [loop] for (uint k = gi; k < n; ++k) {
            if (k != gi && mesh_wave_reset[k] != 0u) break;
            uint nb = mesh_need_blocks[k];
            bool ok = nb <= hdr_blocks - cursor;
            if (!ok) InterlockedAdd(wave_ovf, 1u);
            fits[k] = ok ? 1u : 0u;
            mesh_offset_blocks[k] = (ok && nb != 0u) ? cursor : 0u;
            if (ok) cursor += nb;
        }
    }
    GroupMemoryBarrierWithGroupSync();
    if (gi == 0u && n > 0u) {
        uint total_cost = 0u;
        [unroll] for (uint j = 0u; j < 32u; ++j) total_cost += partial_cost[j];
        uint before;
        InterlockedAdd(budget[0], min(total_cost, BUDGET), before);
        // Rejected jobs consume no work budget. A scratch rejection still
        // consumes its accepted work cost. Preserve both rules exactly.
        if (before >= BUDGET || total_cost > BUDGET - before) {
            wave_ovf = 0u;
            uint cursor = 0u;
            [loop] for (uint k = 0u; k < n; ++k) {
                uint c = costs[k];
                bool ok_budget = c == 0u || (before < BUDGET && c <= BUDGET - before);
                if (ok_budget) before += c;
                if (mesh_wave_reset[k] != 0u) cursor = 0u;
                uint nb = mesh_need_blocks[k];
                bool ok_scratch = nb <= hdr_blocks - cursor;
                if (ok_budget && !ok_scratch) wave_ovf += 1u;
                bool ok = ok_budget && ok_scratch;
                fits[k] = ok ? 1u : 0u;
                mesh_offset_blocks[k] = (ok && nb != 0u) ? cursor : 0u;
                if (ok) cursor += nb;
            }
        }
    }
    GroupMemoryBarrierWithGroupSync();
#else
    if (gi == 0u && n > 0u) {
        // Compute total group cost and reserve once with a single InterlockedAdd
        // (no 32-iteration CAS retry loop, matching indirect.rs #1477).
        uint total_cost = 0u;
        for (uint j = 0u; j < n; j++) total_cost = min(total_cost + costs[j], BUDGET);
        uint before = BUDGET;
        if (total_cost > 0u) {
            InterlockedAdd(budget[0], total_cost, before);
        } else {
            InterlockedOr(budget[0], 0u, before);
        }
        uint at = before;
        uint cursor = 0u;
        for (uint k = 0u; k < n; k++) {
            uint c = costs[k];
            uint fit = 1u;
            if (c > 0u) {
                fit = (at < BUDGET && BUDGET - at >= c) ? 1u : 0u;
                if (fit != 0u) at += c;
            }
            fits[k] = fit;
            if (mesh_wave_reset[k] != 0u) {
                cursor = 0u;
            }
            uint nb = mesh_need_blocks[k];
            if (nb > 0u && fit != 0u) {
                if (nb <= hdr_blocks && cursor <= hdr_blocks - nb) {
                    mesh_offset_blocks[k] = cursor;
                    cursor += nb;
                } else {
                    wave_ovf += 1u;
                    fits[k] = 0u;
                    mesh_offset_blocks[k] = 0u;
                }
            } else {
                mesh_offset_blocks[k] = 0u;
            }
        }
    }
    GroupMemoryBarrierWithGroupSync();

#endif
    uint offset = 0u;
    if (active) {
        if (fits[gi] == 0u) {
            rec0 = 0u;
            rec1 = 0u;
            rec2 = 0u;
        }
        offset = mesh_offset_blocks[gi];
        if (kind == 12u && rec0 != 0u && need_blocks != 0u) {
            InterlockedMax(wave_peak, offset + need_blocks);
        }
    }
    GroupMemoryBarrierWithGroupSync();
    if (gi == 0u && n != 0u) {
        if (wave_peak != 0u) InterlockedMax(stats[0], wave_peak);
        if (wave_ovf != 0u) InterlockedAdd(stats[1], wave_ovf);
        InterlockedAdd(stats[2], 1u);
    }
#endif
    // Order-preserving Hillis-Steele inclusive prefix sum over alive PackedIndirect jobs
    // so coalesced Compute and Raster runs can independently skip zero-group culled draws
    // while preserving exact original draw order (safe for alpha-blended/decal passes).
    uint instances = active ? (rec0 * rec1 * rec2) : 0u;
    uint alive = (active && kind == 12u && instances != 0u) ? 1u : 0u;
    alive_pref[gi] = alive;
    GroupMemoryBarrierWithGroupSync();
    [unroll] for (uint step = 1u; step < 512u; step <<= 1u) {
        uint val = alive_pref[gi];
        if (gi >= step) val += alive_pref[gi - step];
        alive_tmp[gi] = val;
        GroupMemoryBarrierWithGroupSync();
        alive_pref[gi] = alive_tmp[gi];
        GroupMemoryBarrierWithGroupSync();
    }
    if (!active) return;
    uint dw = j2 >> 2u;
    if (kind == 12u) {
        uint ob = offset;
        uint off_lo = ob << 8u;
        uint off_hi = ob >> 24u;
        uint addr_lo = hdr_lo + off_lo;
        uint carry = (addr_lo < hdr_lo) ? 1u : 0u;
        uint addr_hi = hdr_hi + off_hi + carry;

        uint cm = jobs[META_C_BASE + gi];
        uint c_len = (cm >> 10u) & 0x3ffu;
        if (c_len > 1u) {
            uint c_start = cm & 0x1ffu;
            uint c_before = (c_start > 0u) ? alive_pref[c_start - 1u] : 0u;
            if (gi == c_start) {
                dst_args[COUNT_C_BASE_DW + c_start] = alive_pref[c_start + c_len - 1u] - c_before;
            }
            if (alive != 0u) {
                uint out_dw = (c_start + (alive_pref[gi] - 1u - c_before)) * 12u;
                dst_args[out_dw + 0u] = addr_lo;
                dst_args[out_dw + 1u] = addr_hi;
                dst_args[out_dw + 2u] = rec0;
                dst_args[out_dw + 3u] = rec1;
                dst_args[out_dw + 4u] = rec2;
                dst_args[out_dw + 5u] = 0u;
            }
        } else {
            dst_args[dw + 0u] = addr_lo;
            dst_args[dw + 1u] = addr_hi;
            dst_args[dw + 2u] = rec0;
            dst_args[dw + 3u] = rec1;
            dst_args[dw + 4u] = rec2;
            dst_args[dw + 5u] = 0u;
        }

        uint rm = jobs[META_R_BASE + gi];
        uint r_len = (rm >> 10u) & 0x3ffu;
        if (r_len > 1u) {
            uint r_start = rm & 0x1ffu;
            uint r_before = (r_start > 0u) ? alive_pref[r_start - 1u] : 0u;
            if (gi == r_start) {
                dst_args[COUNT_R_BASE_DW + r_start] = alive_pref[r_start + r_len - 1u] - r_before;
            }
            if (alive != 0u) {
                uint out_dw = (r_start + (alive_pref[gi] - 1u - r_before)) * 12u;
                dst_args[out_dw + 6u] = addr_lo;
                dst_args[out_dw + 7u] = addr_hi;
                dst_args[out_dw + 8u] = j3 & 65535u;
                dst_args[out_dw + 9u] = instances;
                dst_args[out_dw + 10u] = 0u;
                dst_args[out_dw + 11u] = 0u;
            }
        } else {
            dst_args[dw + 6u] = addr_lo;
            dst_args[dw + 7u] = addr_hi;
            dst_args[dw + 8u] = j3 & 65535u;
            dst_args[dw + 9u] = instances;
            dst_args[dw + 10u] = 0u;
            dst_args[dw + 11u] = 0u;
        }
    } else {
        dst_args[dw + 0u] = rec0;
        dst_args[dw + 1u] = rec1;
        dst_args[dw + 2u] = rec2;
        dst_args[dw + 3u] = 0u;
        dst_args[dw + 4u] = j3 & 65535u;
        dst_args[dw + 5u] = instances;
        dst_args[dw + 6u] = 0u;
        dst_args[dw + 7u] = 0u;
    }
}
"#;

use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};

static MODE: AtomicU8 = AtomicU8::new(0);
static COMPLETED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

pub(crate) fn completed(jobs: u64, tables: u64, large: u64) {
    for (counter, value) in COMPLETED.iter().zip([jobs, tables, large]) {
        counter.fetch_add(value, Ordering::Relaxed);
    }
}

pub(crate) fn report(frames: f64) {
    let [jobs, tables, large] = COMPLETED.each_ref().map(|v| v.swap(0, Ordering::Relaxed));
    crate::hybrid18::MESH.store((jobs as f64 * 1000. / frames.max(1.)) as u64, Ordering::Relaxed);
    let mode = ["inactive", "serial", "segments", "prefix", "short-prefix"][MODE.load(Ordering::Relaxed) as usize];
    tracing::info!(
        "mesh pack GPU completed: mode={mode} jobs={jobs} tables={tables} tables_over_8={large} frames={frames:.0}"
    );
}

struct Packer {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
    stats_uav: ID3D12Resource,
    stats_uav_gpu: u64,
    stats_rb: ID3D12Resource,
    stats_rb_ptr: usize,
    stats_copies: AtomicU64,
}

// SAFETY: D3D12 objects are free-threaded; `stats_rb_ptr` is a persistently mapped
// 16-byte readback buffer alive for the lifetime of the static `Packer`.
unsafe impl Send for Packer {}
unsafe impl Sync for Packer {}

/// Snapshot of GPU mesh-scratch utilization `(peak_blocks, overflows, waves)`
/// read asynchronously from the 16-byte mapped readback buffer (0 GPU stall).
pub(crate) fn gpu_scratch_stats() -> (u32, u32, u32) {
    let Some(p) = packer() else {
        return (0, 0, 0);
    };
    let ptr = p.stats_rb_ptr as *const u32;
    if ptr.is_null() {
        return (0, 0, 0);
    }
    // SAFETY: `stats_rb_ptr` is a persistently mapped 16-byte aligned readback buffer.
    unsafe { (ptr.read_volatile(), ptr.add(1).read_volatile(), ptr.add(2).read_volatile()) }
}

fn packer() -> Option<&'static Packer> {
    static MADE: std::sync::OnceLock<Option<Packer>> = std::sync::OnceLock::new();
    MADE.get_or_init(|| {
        let mode = match std::env::var("LARP_MESH_SEGMENTS").as_deref() {
            Ok("3") => Some("PASCAL_SHORT"),
            Ok("2") => Some("PASCAL_PREFIX"),
            Ok("1") => Some("PASCAL_SEGMENTS"),
            _ => None,
        };
        if let Some(mode) = mode {
            match make_packer(Some(mode)) {
                Ok(p) => return Some(p),
                Err(e) => tracing::warn!(error = %e, "mesh_batch: using serial packer"),
            }
        }
        match make_packer(None) {
            Ok(p) => Some(p),
            Err(e) => {
                tracing::warn!(error = %e, "mesh_batch: packer shader failed to compile");
                None
            }
        }
    })
    .as_ref()
}

fn make_packer(mode: Option<&str>) -> windows::core::Result<Packer> {
    let variant;
    let source = if let Some(mode) = mode {
        variant = format!("#define {mode} 1\n{SOURCE}");
        variant.as_str()
    } else {
        SOURCE
    };
    let device = &host().ok_or_else(windows::core::Error::empty)?.device;
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    // SAFETY: source and entry strings live through D3DCompile.
    let compiled = unsafe {
        D3DCompile(
            source.as_ptr().cast(),
            source.len(),
            s!("mesh_batch"),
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
            // SAFETY: valid D3DBlob buffer.
            let text = unsafe {
                std::slice::from_raw_parts(
                    errors.GetBufferPointer().cast::<u8>(),
                    errors.GetBufferSize(),
                )
            };
            tracing::warn!(
                "mesh_batch shader compile error: {}",
                String::from_utf8_lossy(text)
            );
        }
        return Err(e);
    }
    let code = code.ok_or_else(windows::core::Error::empty)?;
    let mut params = Vec::with_capacity(SOURCES + 4);
    for r in 0..(SOURCES as u32 + 1) {
        params.push(crate::host::root_param_descriptor(
            D3D12_ROOT_PARAMETER_TYPE_SRV,
            r,
        ));
    }
    params.push(crate::host::root_param_descriptor(
        D3D12_ROOT_PARAMETER_TYPE_UAV,
        0,
    ));
    params.push(crate::host::root_param_descriptor(
        D3D12_ROOT_PARAMETER_TYPE_UAV,
        1,
    ));
    params.push(crate::host::root_param_descriptor(
        D3D12_ROOT_PARAMETER_TYPE_UAV,
        2,
    ));
    let root = crate::host::root_signature_from_params(device, &params)?;
    let h = host().ok_or_else(windows::core::Error::empty)?;
    let stats_uav = h
        .uav_buffer(crate::hostmem::Pool::Bind, 256)
        .ok_or_else(windows::core::Error::empty)?;
    let stats_rb = h
        .read_back_buffer(crate::hostmem::Pool::Bind, 256)
        .ok_or_else(windows::core::Error::empty)?;
    // SAFETY: valid shader blob, root signature, and 256-byte readback buffer.
    unsafe {
        let mut mapped = std::ptr::null_mut();
        stats_rb.Map(0, None, Some(&mut mapped))?;
        let stats_uav_gpu = stats_uav.GetGPUVirtualAddress();
        let bytes =
            std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize());
        let pso = device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(&root),
            CS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: bytes.as_ptr().cast(),
                BytecodeLength: bytes.len(),
            },
            ..Default::default()
        })?;
        MODE.store(match mode {
            Some("PASCAL_SHORT") => 4,
            Some("PASCAL_PREFIX") => 3,
            Some("PASCAL_SEGMENTS") => 2,
            _ => 1,
        }, Ordering::Relaxed);
        Ok(Packer {
            root,
            pso,
            stats_uav,
            stats_uav_gpu,
            stats_rb,
            stats_rb_ptr: mapped as usize,
            stats_copies: AtomicU64::new(0),
        })
    }
}

#[derive(Clone, Copy)]
pub(crate) enum JobKind {
    Pair {
        vertices: u16,
        groups: u16,
    },
    Packed {
        vertices: u16,
        group_blocks: u16,
        wave_reset: bool,
    },
}

/// One open GPU batch-pack pass on a command list.
pub(crate) struct Table {
    /// Mapped upload buffer address (`TABLE_BYTES`).
    pub(crate) at: usize,
    /// Host copies bound as `t0..t7` (by `Shadow::id()`, 0 = unused).
    sources: [u64; SOURCES],
    /// Output scratch buffer & byte offset where slot 0 begins.
    pub(crate) dst: ID3D12Resource,
    pub(crate) dst_base: u64,
    /// Number of jobs placed so far (<= JOBS).
    count: u32,
    /// Shared mesh scratch buffer assigned to this pass (if packed).
    pub(crate) mesh_scratch: Option<ID3D12Resource>,
    /// Minimum scratch limit (in 256B blocks) written to `hdr[3]` across all waves in this table.
    min_scratch_blocks: u32,
}

// SAFETY: `at` points to upload memory kept alive on the HostList (`list.keep`).
unsafe impl Send for Table {}

impl Table {
    /// Records a new batch-pack compute dispatch on `list` that reads up to 8 source
    /// buffers (`srcs`) and writes up to `JOBS` packed 48-byte records into `list.indirect_slot`.
    pub(crate) fn open(list: &HostList, srcs: &[(u64, &ID3D12Resource)]) -> Option<Self> {
        let p = packer()?;
        let budget = list.budget()?;
        // Allocate the 4 KiB job table from the list's already-mapped scratch upload chunk
        // (bump pointer, zero CreatePlacedResource / Map / COM refcount churn per batch).
        let (_table_buf, _table_off, fallback_gpu, table_ptr) = list.scratch_view(TABLE_BYTES)?;
        let (dst, dst_base) = list.indirect_slot(DST_BYTES)?;
        // SAFETY: `table_ptr` is `TABLE_BYTES` of mapped scratch upload memory held by `list`.
        unsafe {
            let hdr = table_ptr.cast::<u32>();
            for k in 0..4 {
                hdr.add(k).write_volatile(0);
            }
            // Zero-init compact metadata so non-compacted jobs write directly to their own slot.
            std::ptr::write_bytes(hdr.add(META_C_OFFSET_DW), 0, JOBS as usize * 2);
        }
        let mut sources = [0u64; SOURCES];
        let l = &list.list;
        // SAFETY: open command list; all bound resources are held on `list`.
        unsafe {
            l.SetComputeRootSignature(&p.root);
            l.SetPipelineState(&p.pso);
            for i in 0..SOURCES {
                let gpu = if let Some(&(id, res)) = srcs.get(i) {
                    sources[i] = id;
                    list.keep(res);
                    res.GetGPUVirtualAddress()
                } else {
                    fallback_gpu
                };
                l.SetComputeRootShaderResourceView(i as u32, gpu);
            }
            l.SetComputeRootShaderResourceView(SOURCES as u32, fallback_gpu);
            l.SetComputeRootUnorderedAccessView(SOURCES as u32 + 1, dst.GetGPUVirtualAddress() + dst_base);
            l.SetComputeRootUnorderedAccessView(SOURCES as u32 + 2, budget);
            l.SetComputeRootUnorderedAccessView(SOURCES as u32 + 3, p.stats_uav_gpu);
            crate::cardzones::own(list, "mesh indirect pack");
            l.Dispatch(1, 1, 1);
            // Sample GPU peak scratch usage + overflow count once every 256 tables
            // (16-byte async copy to persistently mapped readback; 0 stall, 0 state drift).
            if (p.stats_copies.fetch_add(1, Ordering::Relaxed) & 255) == 0 {
                if crate::barriers::legacy_on() {
                    crate::barriers::legacy_buffer_uav(&list.list, Some(&p.stats_uav));
                    l.CopyBufferRegion(&p.stats_rb, 0, &p.stats_uav, 0, 16);
                    crate::barriers::legacy_buffer_uav(&list.list, Some(&p.stats_uav));
                } else {
                    let to_copy = D3D12_BUFFER_BARRIER {
                        SyncBefore: D3D12_BARRIER_SYNC_COMPUTE_SHADING,
                        SyncAfter: D3D12_BARRIER_SYNC_COPY,
                        AccessBefore: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
                        AccessAfter: D3D12_BARRIER_ACCESS_COPY_SOURCE,
                        pResource: std::mem::transmute_copy(&p.stats_uav),
                        Offset: 0,
                        Size: u64::MAX,
                    };
                    let g1 = D3D12_BARRIER_GROUP {
                        Type: D3D12_BARRIER_TYPE_BUFFER,
                        NumBarriers: 1,
                        Anonymous: D3D12_BARRIER_GROUP_0 { pBufferBarriers: &raw const to_copy },
                    };
                    list.list7.Barrier(&[g1]);
                    l.CopyBufferRegion(&p.stats_rb, 0, &p.stats_uav, 0, 16);
                    let to_uav = D3D12_BUFFER_BARRIER {
                        SyncBefore: D3D12_BARRIER_SYNC_COPY,
                        SyncAfter: D3D12_BARRIER_SYNC_COMPUTE_SHADING,
                        AccessBefore: D3D12_BARRIER_ACCESS_COPY_SOURCE,
                        AccessAfter: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
                        pResource: std::mem::transmute_copy(&p.stats_uav),
                        Offset: 0,
                        Size: u64::MAX,
                    };
                    let g2 = D3D12_BARRIER_GROUP {
                        Type: D3D12_BARRIER_TYPE_BUFFER,
                        NumBarriers: 1,
                        Anonymous: D3D12_BARRIER_GROUP_0 { pBufferBarriers: &raw const to_uav },
                    };
                    list.list7.Barrier(&[g2]);
                }
            }
        }
        crate::barriers::clamp_after(list, &dst);
        Some(Self {
            at: table_ptr as usize,
            sources,
            dst,
            dst_base,
            count: 0,
            mesh_scratch: None,
            min_scratch_blocks: u32::MAX,
        })
    }

    pub(crate) fn set_mesh_scratch(&mut self, scratch: &ID3D12Resource, capacity_bytes: u64) {
        // SAFETY: `scratch` is a live UAV buffer.
        let gpu = unsafe { scratch.GetGPUVirtualAddress() };
        let blocks = (capacity_bytes >> 8).min(u64::from(u32::MAX)) as u32;
        let hdr = self.at as *mut u32;
        // SAFETY: `self.at` is mapped upload memory of `TABLE_BYTES`.
        unsafe {
            hdr.add(1).write_volatile(gpu as u32);
            hdr.add(2).write_volatile((gpu >> 32) as u32);
            hdr.add(3).write_volatile(blocks);
        }
        self.mesh_scratch = Some(scratch.clone());
        self.min_scratch_blocks = blocks;
    }

    #[inline]
    pub(crate) fn mesh_scratch_matches(&self, scratch: &ID3D12Resource) -> bool {
        self.mesh_scratch
            .as_ref()
            .is_some_and(|s| s.as_raw() == scratch.as_raw())
    }

    /// Lowers `hdr[3]` (the GPU packer's upper scratch bound in 256-byte blocks)
    /// when direct mesh draws claim space from the top of the same scratch buffer.
    #[inline]
    pub(crate) fn clamp_mesh_scratch(&mut self, max_bytes: u64) {
        let blocks = (max_bytes >> 8).min(u64::from(u32::MAX)) as u32;
        if blocks < self.min_scratch_blocks {
            self.min_scratch_blocks = blocks;
            let hdr = self.at as *mut u32;
            // SAFETY: `self.at` is mapped upload memory read when the list executes.
            unsafe {
                hdr.add(3).write_volatile(blocks);
            }
        }
    }

    pub(crate) fn place(&mut self, list: &HostList, source_id: u64, src_offset: u64, job: JobKind) -> Option<u64> {
        let src_idx = self.sources.iter().position(|&id| id == source_id)? as u32;
        let off = u32::try_from(src_offset)
            .ok()
            .filter(|o| o.is_multiple_of(4))?;
        off.checked_add(12)?;
        if self.count >= JOBS {
            return None;
        }
        let i = self.count;
        self.count += 1;
        let (kind, extra_hi_flag, w3) = match job {
            JobKind::Pair { vertices, groups } => {
                (11u32, 1u32, u32::from(vertices) | (u32::from(groups) << 16))
            }
            JobKind::Packed {
                vertices,
                group_blocks,
                wave_reset,
            } => (
                12u32,
                u32::from(wave_reset),
                u32::from(vertices) | (u32::from(group_blocks) << 16),
            ),
        };
        let w0 = src_idx | (kind << 4) | (3u32 << 8) | (extra_hi_flag << 16);
        let rel_dst = i * SLOT;
        let table = self.at as *mut u32;
        // SAFETY: slot `i < JOBS` inside mapped `TABLE_BYTES`.
        unsafe {
            let entry = table.add(4 + 4 * i as usize);
            // All four words are adjacent and have the same lifetime.
            entry.cast::<[u32; 4]>().write_volatile([w0, off, rel_dst, w3]);
            table.write_volatile(self.count);
        }
        list.zones.mesh_job(i);
        Some(self.dst_base + u64::from(rel_dst))
    }
}

/// Stamps order-preserving compaction metadata into a `Table`'s mapped upload buffer
/// for a coalesced run `[start .. start + count)` (`count >= 2`) and returns the byte
/// offset of its GPU count dword inside `dst` for `ExecuteIndirect(..., pCountBuffer)`.
///
/// # Safety
/// `table_ptr` must be a live `Table::at` address belonging to the currently open
/// command list (before `Close()`), and `start + count <= JOBS`.
#[inline]
pub(crate) unsafe fn mark_compact_run(
    table_ptr: usize,
    dst_base: u64,
    start: u32,
    count: u32,
    raster: bool,
) -> Option<u64> {
    if table_ptr == 0 || count < 2 || start.checked_add(count).is_none_or(|e| e > JOBS) {
        return None;
    }
    let word = (start & 0x1ff) | ((count & 0x3ff) << 10);
    let base_dw = if raster { META_R_OFFSET_DW } else { META_C_OFFSET_DW };
    // SAFETY: caller guarantees `table_ptr` is mapped and `start + count <= JOBS`.
    unsafe {
        let ptr = (table_ptr as *mut u32).add(base_dw + start as usize);
        for i in 0..count as usize {
            ptr.add(i).write_volatile(word);
        }
    }
    let counts_off = if raster {
        COMPACT_RASTER_COUNTS_OFFSET
    } else {
        COMPACT_COUNTS_OFFSET
    };
    Some(dst_base + counts_off + u64::from(start) * 4)
}

#[cfg(test)]
#[test]
#[ignore = "requires a D3D12 GPU"]
fn pascal_packed_mesh_on_gpu() {
    use crate::hostmem::Pool;
    let host = host().unwrap();
    let list = host.new_list().unwrap();
    let (upload, mapped) = host.upload_buffer(Pool::Bind, 24).unwrap();
    let input = [2u32, 1, 1, 3, 1, 1];
    unsafe {
        std::ptr::copy_nonoverlapping(input.as_ptr().cast::<u8>(), mapped, 24);
    }
    let scratch = host.uav_buffer(Pool::Bind, 4096).unwrap();
    let base = unsafe { scratch.GetGPUVirtualAddress() };
    let mut table = Table::open(&list, &[(1, &upload)]).unwrap();
    table.set_mesh_scratch(&scratch, 4096);
    let offset = table
        .place(
            &list,
            1,
            0,
            JobKind::Packed {
                vertices: 12,
                group_blocks: 2,
                wave_reset: true,
            },
        )
        .unwrap();
    let next = table
        .place(
            &list,
            1,
            12,
            JobKind::Packed {
                vertices: 9,
                group_blocks: 1,
                wave_reset: false,
            },
        )
        .unwrap();
    assert_eq!(next, offset + u64::from(SLOT));
    // Cross tile boundaries, including resets inside tiles. Every segment
    // fits in the 16-block scratch allocation, so no serial budget replay.
    for i in 2..JOBS {
        let at = table.place(&list, 1, 12, JobKind::Packed {
            vertices: 9, group_blocks: 1, wave_reset: i % 5 == 0,
        }).unwrap();
        assert_eq!(at, offset + u64::from(SLOT) * u64::from(i));
    }
    if matches!(std::env::var("LARP_MESH_SEGMENTS").as_deref(), Ok("2" | "3")) {
        assert_eq!(MODE.load(Ordering::Relaxed), if std::env::var("LARP_MESH_SEGMENTS").as_deref() == Ok("3") { 4 } else { 3 }, "prefix unexpectedly fell back");
    }
    let bytes = u64::from(SLOT) * u64::from(JOBS);
    let readback = host.read_back_buffer(Pool::Bind, bytes).unwrap();
    let records = table.dst;
    let barrier = D3D12_GLOBAL_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC_COMPUTE_SHADING,
        SyncAfter: D3D12_BARRIER_SYNC_COPY,
        AccessBefore: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
        AccessAfter: D3D12_BARRIER_ACCESS_COPY_SOURCE,
    };
    let group = D3D12_BARRIER_GROUP {
        Type: D3D12_BARRIER_TYPE_GLOBAL,
        NumBarriers: 1,
        Anonymous: D3D12_BARRIER_GROUP_0 {
            pGlobalBarriers: &raw const barrier,
        },
    };
    // SAFETY: this list and upload/read-back buffers remain alive through the fence.
    unsafe {
        list.list7.Barrier(&[group]);
        list.list
            .CopyBufferRegion(&readback, 0, &records, offset, bytes);
        list.list.Close().unwrap();
        let fence: ID3D12Fence = host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        host.run_own(&list.list, &fence, 1).unwrap();
        let started = std::time::Instant::now();
        while fence.GetCompletedValue() == 0 {
            assert!(
                started.elapsed().as_secs() < 10,
                "mesh argument dispatch timed out"
            );
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        host.device.GetDeviceRemovedReason().unwrap();
        let mut mapped = std::ptr::null_mut();
        readback.Map(0, None, Some(&mut mapped)).unwrap();
        let words = std::slice::from_raw_parts(mapped.cast::<u32>(), JOBS as usize * 12);
        for (rec, (addr, groups, vertices)) in words
            .chunks_exact(12)
            .zip((0..JOBS).map(|i| {
                if i == 0 {
                    (base, 2, 12)
                } else {
                    let blocks = (i % 5) * 3 + u32::from(i < 5);
                    (base + u64::from(blocks) * 256, 3, 9)
                }
            }))
        {
            assert_eq!(&rec[0..2], &[addr as u32, (addr >> 32) as u32]);
            assert_eq!(&rec[2..5], &[groups, 1, 1]);
            assert_eq!(&rec[6..8], &rec[0..2]);
            assert_eq!(&rec[8..12], &[vertices, groups, 0, 0]);
        }
        readback.Unmap(0, None);
    }
}

#[cfg(test)]
#[test]
#[ignore = "requires a D3D12 GPU"]
fn pascal_compacted_zero_mesh_on_gpu() {
    use crate::hostmem::Pool;
    let host = host().unwrap();
    let list = host.new_list().unwrap();
    // 8 indirect source records: alternating non-zero (groups 2,0,3,0,5,0,1,0)
    let input = [
        2u32, 1, 1,
        0, 1, 1,
        3, 1, 1,
        0, 1, 1,
        5, 1, 1,
        0, 1, 1,
        1, 1, 1,
        0, 1, 1,
    ];
    let (upload, mapped) = host.upload_buffer(Pool::Bind, std::mem::size_of_val(&input) as u64).unwrap();
    unsafe {
        std::ptr::copy_nonoverlapping(input.as_ptr().cast::<u8>(), mapped, std::mem::size_of_val(&input));
    }
    let scratch = host.uav_buffer(Pool::Bind, 16384).unwrap();
    let mut table = Table::open(&list, &[(1, &upload)]).unwrap();
    table.set_mesh_scratch(&scratch, 16384);
    for i in 0..8u32 {
        let _ = table
            .place(
                &list,
                1,
                u64::from(i) * 12,
                JobKind::Packed {
                    vertices: (10 + i) as u16,
                    group_blocks: 1,
                    wave_reset: i == 0,
                },
            )
            .unwrap();
    }
    // Deliberately test DIFFERENT Compute vs Raster segment boundaries:
    // Compute: [0..4) (2 alive: groups 2, 3) and [4..8) (2 alive: groups 5, 1)
    // Raster:  [0..8) (all 4 alive in exact order: vertices 10, 12, 14, 16!)
    unsafe {
        assert!(mark_compact_run(table.at, table.dst_base, 0, 4, false).is_some());
        assert!(mark_compact_run(table.at, table.dst_base, 4, 4, false).is_some());
        assert!(mark_compact_run(table.at, table.dst_base, 0, 8, true).is_some());
    }
    let readback = host.read_back_buffer(Pool::Bind, DST_BYTES).unwrap();
    let records = table.dst;
    let base_off = table.dst_base;
    let barrier = D3D12_GLOBAL_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC_COMPUTE_SHADING,
        SyncAfter: D3D12_BARRIER_SYNC_COPY,
        AccessBefore: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
        AccessAfter: D3D12_BARRIER_ACCESS_COPY_SOURCE,
    };
    let group = D3D12_BARRIER_GROUP {
        Type: D3D12_BARRIER_TYPE_GLOBAL,
        NumBarriers: 1,
        Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &raw const barrier },
    };
    unsafe {
        list.list7.Barrier(&[group]);
        list.list.CopyBufferRegion(&readback, 0, &records, base_off, DST_BYTES);
        list.list.Close().unwrap();
        let fence: ID3D12Fence = host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        host.run_own(&list.list, &fence, 1).unwrap();
        let started = std::time::Instant::now();
        while fence.GetCompletedValue() == 0 {
            assert!(started.elapsed().as_secs() < 10, "compacted mesh pack timed out");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        host.device.GetDeviceRemovedReason().unwrap();
        let mut ptr = std::ptr::null_mut();
        readback.Map(0, None, Some(&mut ptr)).unwrap();
        let dwords = std::slice::from_raw_parts(ptr.cast::<u32>(), (DST_BYTES / 4) as usize);
        let c_cnt_base = (COMPACT_COUNTS_OFFSET / 4) as usize;
        let r_cnt_base = (COMPACT_RASTER_COUNTS_OFFSET / 4) as usize;
        // Compute counts: [0..4) -> 2, [4..8) -> 2
        assert_eq!(dwords[c_cnt_base + 0], 2);
        assert_eq!(dwords[c_cnt_base + 4], 2);
        // Compacted Compute slots: 0 -> groups 2, 1 -> groups 3, 4 -> groups 5, 5 -> groups 1
        assert_eq!(dwords[0 * 12 + 2], 2);
        assert_eq!(dwords[1 * 12 + 2], 3);
        assert_eq!(dwords[4 * 12 + 2], 5);
        assert_eq!(dwords[5 * 12 + 2], 1);
        // Raster count: [0..8) -> 4
        assert_eq!(dwords[r_cnt_base + 0], 4);
        // Compacted Raster slots 0..4 preserve exact order: (verts=10,inst=2), (12,3), (14,5), (16,1)
        for (slot, (v, inst)) in [(0, (10, 2)), (1, (12, 3)), (2, (14, 5)), (3, (16, 1))] {
            assert_eq!(dwords[slot * 12 + 8], v, "raster slot {slot} vertices");
            assert_eq!(dwords[slot * 12 + 9], inst, "raster slot {slot} instances");
        }
        readback.Unmap(0, None);
    }
}

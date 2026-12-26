use super::*;
use crate::hostmem::Pool;
use crate::pipeline::host::MeshDraw;

const SCRATCH_BYTES: u64 = 96 << 20;

fn scratch(list: &HostList, bytes: u64) -> Option<ID3D12Resource> {
    static BANKS: [std::sync::OnceLock<ID3D12Resource>; 2] =
        [const { std::sync::OnceLock::new() }; 2];
    if list.compute || bytes == 0 || bytes > u64::from(u32::MAX) {
        return None;
    }
    let host = crate::host::host()?;
    let bank = &BANKS[list.title_queue];
    if bytes <= SCRATCH_BYTES {
        if let Some(buffer) = bank.get() {
            return Some(buffer.clone());
        }
        let buffer = host.uav_buffer(Pool::Bind, SCRATCH_BYTES)?;
        let _ = bank.set(buffer);
        return bank.get().cloned();
    }
    let buffer = host.uav_buffer(Pool::Bind, bytes)?;
    list.keep(&buffer);
    Some(buffer)
}

impl State {
    fn is_shadow_mesh_pass(&self, list: &HostList) -> bool {
        static ENV_POLICY: std::sync::OnceLock<Option<ShadowMeshPolicy>> = std::sync::OnceLock::new();
        let env_policy = *ENV_POLICY.get_or_init(|| {
            std::env::var("LARP_SKIP_SHADOW_MESH")
                .ok()
                .map(|v| parse_shadow_mesh_policy(&v))
        });
        let policy = if let Some(live) = crate::shadow_rendering::live_override() {
            let eff = match live {
                crate::shadow_rendering::Mode::All if crate::shadow_rendering::temporal_env_on() => {
                    crate::shadow_rendering::Mode::Temporal
                }
                other => other,
            };
            ShadowMeshPolicy::from_mode(eff)
        } else if let Some(p) = env_policy {
            p
        } else {
            ShadowMeshPolicy::from_mode(crate::shadow_rendering::Mode::effective())
        };
        if !policy.active() {
            return false;
        }
        if !self.target_handles.iter().all(|&t| t == 0) || self.depth_handle == 0 {
            return false;
        }
        let Some(vp) = self.viewports.first() else {
            return false;
        };
        if !(vp.Width > 0.0 && vp.Width == vp.Height) {
            return false;
        }
        let Some(record) = self.depth_view else {
            return false;
        };
        let Some(tex) = crate::resource::host_resource(record.resource) else {
            return false;
        };
        let desc = unsafe { tex.GetDesc() };
        let (tex_w, tex_h, array_size) = (desc.Width as u32, desc.Height, u32::from(desc.DepthOrArraySize));
        let tile = vp.Width.round() as u32;
        let first_slice = record
            .depth_desc()
            .filter(|d| d.ViewDimension == D3D12_DSV_DIMENSION_TEXTURE2DARRAY)
            .map_or(0, |d| unsafe { d.Anonymous.Texture2DArray.FirstArraySlice });
        let cascade_idx = if first_slice > 0 {
            first_slice
        } else if tex_w > 0
            && tex_h > 0
            && (tex_w as f32 > vp.Width + 0.5 || tex_h as f32 > vp.Height + 0.5)
        {
            let cols = ((tex_w as f32 / vp.Width).round() as u32).max(1);
            let col = (vp.TopLeftX / vp.Width).round().max(0.0) as u32;
            let row = (vp.TopLeftY / vp.Height).round().max(0.0) as u32;
            row.saturating_mul(cols).saturating_add(col)
        } else {
            0
        };
        if policy.temporal {
            return crate::shadow_rendering::temporal_skips_draw(
                record.resource as usize,
                (tex_w, tex_h, array_size, first_slice),
                tile,
                cascade_idx,
                list.frame_id(),
            );
        }
        policy.should_skip(tex_w, tex_h, array_size, tile, cascade_idx)
    }

    fn mesh_compute(&mut self, list: &HostList, mesh: &MeshDraw, gpu: u64) -> bool {
        if !self.bind_from(list, &mesh.expansion, true, false) {
            return false;
        }
        // SAFETY: on the open list, the expansion root has a raw UAV at this slot.
        unsafe { list.list.SetComputeRootUnorderedAccessView(mesh.uav, gpu) };
        true
    }

    fn mesh_raster(
        &mut self,
        list: &HostList,
        p: &HostPipeline,
        mesh: &MeshDraw,
        gpu: u64,
    ) -> bool {
        if !self.prepare_selected(list, p, false) {
            return false;
        }
        // SAFETY: the raster root has a raw SRV at this slot and the VS emits triangle lists.
        unsafe {
            list.list.SetGraphicsRootShaderResourceView(mesh.srv, gpu);
            if self.host_topology != Some(4) {
                list.list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY(4));
            }
        }
        self.host_topology = Some(4);
        true
    }

    pub(super) fn dispatch_pascal_mesh(&mut self, list: &HostList, groups: u32) -> bool {
        if list.compute {
            return false;
        }
        if self.is_shadow_mesh_pass(list) || groups == 0 {
            return true;
        }
        if crate::pipeline::is_skipped(self.pipeline as This) {
            return false;
        }
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return false;
        };
        let p = self.quad_pipeline(p);
        let Some(mesh) = &p.mesh_draw else {
            return false;
        };
        list.note_gpu_work();
        if Self::pipeline_writes_buffers(p) || Self::pipeline_writes_buffers(&mesh.expansion) {
            list.bump_indirect_epoch();
        }
        let ran = self.draw_expanded(list, p, mesh, ExpandedWork::Direct(groups));
        if ran {
            inc_drawn();
        }
        ran
    }

    pub(super) fn execute_pascal_mesh(
        &mut self,
        list: &HostList,
        p: &HostPipeline,
        (stride, max): (u32, u32),
        arguments: u64,
        count: Option<u64>,
    ) -> bool {
        if list.compute {
            return false;
        }
        if self.is_shadow_mesh_pass(list) || max == 0 {
            return true;
        }
        if stride < 12 || !stride.is_multiple_of(4) {
            return false;
        }
        let Some(mesh) = &p.mesh_draw else {
            return false;
        };
        if max == 1 && count.is_none() && stride == 12 && mesh_batch_on() {
            let m = mesh;
            list.note_gpu_work();
            if Self::pipeline_writes_buffers(p) || Self::pipeline_writes_buffers(&m.expansion) {
                list.bump_indirect_epoch();
            }
            let list_id = list.id();
            let prev_held = self.indirect_held;
            let Some((args_id, args_off, new_held)) = self
                .memo
                .find_ref(arguments, 12, Asker::Indirect)
                .map(|a| {
                    let id = a.id();
                    let off = a.offset(arguments);
                    let ptr = std::sync::Arc::as_ptr(a) as usize;
                    let only_held = a.only_held() && !a.has_uploaded();
                    if only_held && prev_held == (list_id, ptr) {
                        if mesh_stats_on() {
                            MESH_INDIRECT_FAST.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        }
                        (id, off, None)
                    } else {
                        a.refresh(list, arguments, 12, Ask::sized(Who::Indirect, 12));
                        (id, off, only_held.then_some((list_id, ptr)))
                    }
                })
            else {
                return false;
            };
            if let Some(held) = new_held {
                self.indirect_held = held;
            }
            let Some(commands) = mesh_indirect() else {
                return false;
            };
            let Some(vertices) = u16::try_from(m.group_vertices).ok().filter(|&n| n > 0) else {
                return false;
            };
            if let Some(dispatch_sig) = &m.indirect_dispatch
                && let Some(draw_sig) = &m.indirect_draw
                && let Some(group_blocks) = u16::try_from(u64::from(m.group_bytes).div_ceil(256))
                    .ok()
                    .filter(|&b| b > 0)
            {
                let est_grp = mesh_est_groups(commands.bytes);
                let est = (u64::from(m.group_bytes) * est_grp)
                    .max(64 << 10)
                    .min(commands.bytes);
                if let Some(b) = self.mesh_batch.as_ref() {
                    if !mesh_unified_batch_on() && !b.has_packed {
                        self.flush_mesh_batch_why(list, FlushReason::ModeSwitch);
                    } else if b.packed_cursor + est > b.direct_bottom
                        || (!b.has_packed && b.direct_bottom < (b.capacity * 4) / 5)
                    {
                        self.flush_mesh_batch_why(list, FlushReason::Capacity);
                    } else if !b.has_packed
                        && self.mesh_pack.as_ref().is_some_and(|t| {
                            t.mesh_scratch.is_some() && !t.mesh_scratch_matches(&b.scratch)
                        })
                    {
                        self.flush_mesh_batch_why(list, FlushReason::ModeSwitch);
                    }
                }
                let Some((packed_args, at, scratch)) = self.batched_mesh_packed(
                    list,
                    args_id,
                    args_off,
                    arguments,
                    commands,
                    vertices,
                    group_blocks,
                ) else {
                    return false;
                };
                if !self.draw_expanded(
                    list,
                    p,
                    m,
                    ExpandedWork::PackedIndirect {
                        args: packed_args,
                        at,
                        scratch,
                        dispatch_sig,
                        draw_sig,
                        est,
                    },
                ) {
                    return false;
                }
                inc_drawn();
                return true;
            }
            let slice_bytes = mesh_indirect_slice_bytes(m.group_bytes, commands.bytes);
            let groups = (slice_bytes / u64::from(m.group_bytes)).min(u64::from(u16::MAX)) as u16;
            if groups == 0 {
                return false;
            }
            let Some((pair_args, at)) =
                self.batched_mesh_pair(list, args_id, args_off, arguments, vertices, groups)
            else {
                return false;
            };
            if !self.draw_expanded(
                list,
                p,
                m,
                ExpandedWork::Indirect {
                    args: &pair_args,
                    at,
                    commands,
                    slice_bytes,
                },
            ) {
                return false;
            }
            inc_drawn();
            return true;
        }
        self.flush_mesh_batch_and_pack(list);
        let len = u64::from(stride) * u64::from(max - 1) + 12;
        let Some(args) = self.memo.find(arguments, len, Asker::Indirect) else {
            return false;
        };
        let counter = match count {
            Some(at) => {
                let Some(shadow) = self.memo.find(at, 4, Asker::Indirect) else {
                    return false;
                };
                Some((shadow, at))
            }
            None => None,
        };
        let Some(group_limit) = SCRATCH_BYTES.checked_div(u64::from(mesh.group_bytes)) else {
            return false;
        };
        let group_limit = group_limit.min(65_535) as u32;
        let Some(buffer) = scratch(list, u64::from(group_limit) * u64::from(mesh.group_bytes))
        else {
            return false;
        };
        let Some(dispatch) = host_signature_cloned(2, 12) else {
            return false;
        };
        let Some(draw) = host_signature_cloned(0, 16) else {
            return false;
        };
        args.refresh(list, arguments, len, Ask::sized(Who::Indirect, len));
        if let Some((s, at)) = &counter {
            s.refresh(list, *at, 4, Ask::sized(Who::Indirect, 4));
        }
        let Some((records, at)) = crate::indirect::mesh_records(
            list,
            (&args.buffer, args.offset(arguments)),
            counter.as_ref().map(|(s, at)| (&s.buffer, s.offset(*at))),
            stride,
            max,
            group_limit,
            mesh.group_vertices,
        ) else {
            return false;
        };
        // The argument builder bound its own PSO and compute root signature.
        self.host_pipeline = 0;
        self.host_roots[1] = 0;
        let gpu = unsafe { buffer.GetGPUVirtualAddress() };
        list.note_program(|| self.program_text("indirect mesh"));
        if Self::pipeline_writes_buffers(p) || Self::pipeline_writes_buffers(&mesh.expansion) {
            list.bump_indirect_epoch();
        }
        for i in 0..max {
            let arg = at + u64::from(i) * crate::indirect::MESH_ARGS_STRIDE;
            if !self.mesh_compute(list, mesh, gpu) {
                return false;
            }
            // SAFETY: the builder wrote the dispatch/draw records in INDIRECT_ARGUMENT state.
            unsafe {
                list.list
                    .ExecuteIndirect(&dispatch, 1, &records, arg, None, 0)
            };
            crate::barriers::mesh_scratch_barrier(list, &buffer, true);
            let ran = self.mesh_raster(list, p, mesh, gpu);
            if ran {
                unsafe {
                    list.list.ExecuteIndirect(
                        &draw,
                        1,
                        &records,
                        arg + crate::indirect::MESH_DRAW_OFFSET,
                        None,
                        0,
                    );
                }
            }
            crate::barriers::mesh_scratch_barrier(list, &buffer, false);
            if self.topology_set {
                self.apply_topology(list);
            }
            if !ran {
                return false;
            }
        }
        inc_drawn();
        true
    }
}

/// Opt-in telemetry (`LARP_MESH_STATS=1`, default OFF) with zero hot-path
/// atomic overhead in normal release runs.
fn mesh_stats_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        matches!(
            std::env::var("LARP_MESH_STATS").ok().as_deref().map(str::trim),
            Some("1" | "on" | "true" | "yes")
        )
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FlushReason {
    Capacity = 0,
    Pack = 1,
    Viewport = 2,
    Scissor = 3,
    Targets = 4,
    NonMesh = 5,
    BarrierOrExternal = 6,
    CloseOrCut = 7,
    ModeSwitch = 8,
}

/// Double-ended unified Direct + PackedIndirect mesh batching (`LARP_MESH_UNIFIED_BATCH`,
/// default ON): PackedIndirect grows upward from 0 while Direct allocates downward from
/// `capacity`, eliminating Direct <-> PackedIndirect mode-switch flushes.
fn mesh_unified_batch_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        !matches!(
            std::env::var("LARP_MESH_UNIFIED_BATCH").ok().as_deref().map(str::trim),
            Some("0" | "off" | "false" | "no")
        )
    })
}

/// Zero-bind replay + raster coalescing for depth/shadow-only expanded mesh draws
/// (`LARP_MESH_TRIVIAL_FAST`, default ON).
fn mesh_trivial_fast_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        !matches!(
            std::env::var("LARP_MESH_TRIVIAL_FAST").ok().as_deref().map(str::trim),
            Some("0" | "off" | "false" | "no")
        )
    })
}

/// Hybrid 28 (`LARP_MESH_STAGE_MASK`, default ON): compare and snapshot only
/// stage-used root/table slots (`m.expansion` for compute coalescing, `p` for
/// raster replay & multi-draw merging), and stash only `ps_shared_table_mask`
/// transient `Built` tables across compute -> raster.
fn mesh_stage_mask_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        !cfg!(feature = "diagnostics")
            && !matches!(
                std::env::var("LARP_MESH_STAGE_MASK").ok().as_deref().map(str::trim),
                Some("0" | "off" | "false" | "no")
            )
    })
}

#[inline]
fn slot_table_gen(st: &SlotTable) -> u64 {
    match st.described {
        Described::Persistent(i) => crate::tablefill::writes(i),
        Described::Transient(_) => st.fill_gen,
        Described::None => 0,
    }
}

static MESH_FLUSHES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static MESH_ITEMS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static MESH_EXACT_SKIP: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static MESH_BUILT_HIT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static MESH_BUILT_MISS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static MESH_INDIRECT_FAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static MESH_DIRECT_MERGED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static MESH_TRIVIAL_FAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static MESH_RASTER_MERGED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static MESH_STENCIL_DEFERRED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static MESH_BLEND_DEFERRED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static MESH_DEPTH_BOUNDS_DEFERRED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static MESH_FLUSH_REASONS: [std::sync::atomic::AtomicU64; 9] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 9];
static MESH_LAST_STAT_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Adaptive per-draw meshlet group estimate (`LARP_MESH_EST_GROUPS`: `auto` or `4..=64`).
/// Starts safely at 32 and only steps down (32 -> 24 -> 18 -> 14 -> 10 -> 8) when the
/// GPU packer's async readback confirms 0 scratch overflows and peak utilization < 55%.
/// Any detected GPU scratch overflow immediately doubles the estimate and raises its floor.
static MESH_EST_CUR: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(14);
static MESH_EST_FLOOR: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(6);
static MESH_EST_PREV_OVF: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static MESH_EST_PREV_WAVES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static MESH_EST_TICKS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

enum MeshEstMode {
    Auto,
    Fixed(u64),
}

fn mesh_est_mode() -> &'static MeshEstMode {
    static MODE: std::sync::OnceLock<MeshEstMode> = std::sync::OnceLock::new();
    MODE.get_or_init(|| match std::env::var("LARP_MESH_EST_GROUPS").ok().as_deref().map(str::trim) {
        Some(s) if s.eq_ignore_ascii_case("auto") => MeshEstMode::Auto,
        Some(s) => match s.parse::<u64>() {
            Ok(v) => MeshEstMode::Fixed(v.clamp(4, 64)),
            Err(_) => MeshEstMode::Auto,
        },
        None => MeshEstMode::Auto,
    })
}

#[inline]
fn mesh_est_groups(scratch_bytes: u64) -> u64 {
    use std::sync::atomic::Ordering::Relaxed;
    match *mesh_est_mode() {
        MeshEstMode::Fixed(v) => v,
        MeshEstMode::Auto => {
            if (MESH_EST_TICKS.fetch_add(1, Relaxed) & 4095) == 0 {
                let (peak_blocks, ovf, waves) = crate::mesh_batch::gpu_scratch_stats();
                let hdr_blocks = (scratch_bytes >> 8).max(1);
                let prev_ovf = MESH_EST_PREV_OVF.load(Relaxed);
                let cur = MESH_EST_CUR.load(Relaxed);
                if ovf > prev_ovf {
                    MESH_EST_PREV_OVF.store(ovf, Relaxed);
                    let raised = (cur + 4).min(24);
                    MESH_EST_FLOOR.fetch_max(cur.saturating_add(2).min(20), Relaxed);
                    MESH_EST_CUR.store(raised, Relaxed);
                    MESH_EST_PREV_WAVES.store(waves, Relaxed);
                    tracing::warn!(
                        prev_est = cur,
                        new_est = raised,
                        overflows = ovf,
                        peak_blocks,
                        hdr_blocks,
                        "mesh_batch: GPU scratch overflow detected; raising adaptive est_groups"
                    );
                } else if waves >= MESH_EST_PREV_WAVES.load(Relaxed).saturating_add(128) {
                    MESH_EST_PREV_WAVES.store(waves, Relaxed);
                    let peak_pct = u64::from(peak_blocks) * 100 / hdr_blocks;
                    let floor = MESH_EST_FLOOR.load(Relaxed);
                    if peak_pct > 80 && cur < 24 {
                        MESH_EST_CUR.store((cur + 2).min(24), Relaxed);
                    } else if peak_pct < 55 && cur > floor {
                        let next = match cur {
                            25..=64 => 24,
                            19..=24 => 18,
                            15..=18 => 14,
                            11..=14 => 10,
                            _ => 8,
                        }
                        .max(floor);
                        MESH_EST_CUR.store(next, Relaxed);
                    }
                }
            }
            MESH_EST_CUR.load(Relaxed)
        }
    }
}

#[inline(always)]
pub(super) fn note_stencil_deferred() {
    if mesh_stats_on() {
        MESH_STENCIL_DEFERRED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

#[inline(always)]
pub(super) fn note_blend_deferred() {
    if mesh_stats_on() {
        MESH_BLEND_DEFERRED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

#[inline(always)]
pub(super) fn note_depth_bounds_deferred() {
    if mesh_stats_on() {
        MESH_DEPTH_BOUNDS_DEFERRED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

#[inline]
fn opt_f32_array_eq<const N: usize>(a: Option<[f32; N]>, b: Option<[f32; N]>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => f32_array_eq(&x, &y),
        _ => false,
    }
}

const MAX_BATCH_TRANSIENT_BUILT: usize = 512;
const MAX_TRANSIENT_POOL_ITEMS: usize = 256;
const MAX_TRANSIENT_POOL_BYTES: usize = 256 << 10;

#[inline]
fn recycle_built_into(pool: &mut Vec<Box<Built>>, mut built: Box<Built>) {
    if pool.len() < MAX_TRANSIENT_POOL_ITEMS {
        built.reuse();
        pool.push(built);
    }
}

/// Snapshots any newly built standing transient `Built` tables from the compute
/// expansion pass into `batch.transient_built` so `flush_mesh_batch` can swap
/// them straight back in O(1) without rebuilding descriptor tables a second time.
/// When `slot_mask != u64::MAX`, skips slots that the raster pixel stage never reads.
#[inline]
fn stash_mesh_transient_built(batch: &mut MeshBatch, slots: &[SlotTable], slot_mask: u64) {
    if slot_mask == 0 {
        return;
    }
    for (slot_idx, st) in slots.iter().enumerate() {
        if slot_mask != u64::MAX && (slot_idx >= 64 || (slot_mask & (1u64 << slot_idx)) == 0) {
            continue;
        }
        if let Described::Transient(layout) = st.described
            && st.built.made
            && slot_idx <= u8::MAX as usize
        {
            let key = (slot_idx as u8, st.table);
            if batch.transient_built.len() >= MAX_BATCH_TRANSIENT_BUILT
                && !batch.transient_built.contains_key(&key)
            {
                continue;
            }
            match batch.transient_built.get_mut(&key) {
                Some(existing) if existing.layout == layout && existing.chunk == st.built.chunk && existing.offset == st.built.offset => {}
                Some(existing) => existing.copy_standing_from(&st.built),
                None => {
                    let mut copy = batch.transient_pool.pop().unwrap_or_default();
                    copy.copy_standing_from(&st.built);
                    batch.transient_built.insert(key, copy);
                }
            }
        }
    }
}

/// Snapshots newly built PS-stage transient `Built` tables during raster replay
/// (for slots not currently borrowed from `batch.transient_built`) so subsequent
/// mesh draws sharing the same PS material table hit in O(1).
#[inline]
fn stash_mesh_transient_built_unborrowed(
    transient_built: &mut crate::host::FastMap<(u8, u64), Box<Built>>,
    transient_pool: &mut Vec<Box<Built>>,
    slots: &[SlotTable],
    borrowed: &[Option<((u8, u64), Box<Built>)>],
    slot_mask: u64,
) {
    if slot_mask == 0 {
        return;
    }
    for (slot_idx, st) in slots.iter().enumerate() {
        if slot_mask != u64::MAX && (slot_idx >= 64 || (slot_mask & (1u64 << slot_idx)) == 0) {
            continue;
        }
        if slot_idx < borrowed.len() && borrowed[slot_idx].is_some() {
            continue;
        }
        if let Described::Transient(layout) = st.described
            && st.built.made
            && slot_idx <= u8::MAX as usize
        {
            let key = (slot_idx as u8, st.table);
            if transient_built.len() >= MAX_BATCH_TRANSIENT_BUILT
                && !transient_built.contains_key(&key)
            {
                continue;
            }
            match transient_built.get_mut(&key) {
                Some(existing) if existing.layout == layout && existing.chunk == st.built.chunk && existing.offset == st.built.offset => {}
                Some(existing) => existing.copy_standing_from(&st.built),
                None => {
                    let mut copy = transient_pool.pop().unwrap_or_default();
                    copy.copy_standing_from(&st.built);
                    transient_built.insert(key, copy);
                }
            }
        }
    }
}

struct ArgsBuf {
    res: ID3D12Resource,
    dst_base: u64,
    table_ptr: usize,
}

#[inline]
fn find_args_buf_idx(bufs: &[ArgsBuf], raw: *mut std::ffi::c_void, dst_base: u64, table_ptr: usize) -> Option<u16> {
    bufs.iter()
        .position(|b| b.res.as_raw() == raw && b.dst_base == dst_base && b.table_ptr == table_ptr)
        .and_then(|i| u16::try_from(i).ok())
}

#[inline]
fn push_args_buf(bufs: &mut Vec<ArgsBuf>, res: &ID3D12Resource) -> u16 {
    let raw = res.as_raw();
    if let Some(idx) = find_args_buf_idx(bufs, raw, 0, 0) {
        return idx;
    }
    let idx = bufs.len() as u16;
    bufs.push(ArgsBuf { res: res.clone(), dst_base: 0, table_ptr: 0 });
    idx
}

#[inline]
fn push_args_buf_owned(bufs: &mut Vec<ArgsBuf>, res: ID3D12Resource, dst_base: u64, table_ptr: usize) -> u16 {
    let raw = res.as_raw();
    if let Some(idx) = find_args_buf_idx(bufs, raw, dst_base, table_ptr) {
        return idx;
    }
    let idx = bufs.len() as u16;
    bufs.push(ArgsBuf { res, dst_base, table_ptr });
    idx
}

#[inline]
fn masked_roots_eq(stored: &[(u8, Root)], graphics: &[Root], mask: u64) -> bool {
    if mask == u64::MAX {
        return stored.len() == graphics.len()
            && stored
                .iter()
                .enumerate()
                .all(|(i, (s, r))| usize::from(*s) == i && *r == graphics[i]);
    }
    if stored.len() != mask.count_ones() as usize {
        return false;
    }
    let mut rem = mask;
    let mut idx = 0usize;
    while rem != 0 {
        let slot = rem.trailing_zeros() as usize;
        rem &= rem - 1;
        let (s, r) = &stored[idx];
        idx += 1;
        if usize::from(*s) != slot {
            return false;
        }
        match graphics.get(slot) {
            Some(cur) => {
                if r != cur {
                    return false;
                }
            }
            None => {
                if !matches!(r, Root::None) {
                    return false;
                }
            }
        }
    }
    true
}

#[inline]
fn push_masked_roots_into(buf: &mut Vec<(u8, Root)>, graphics: &[Root], mask: u64) -> (u32, u16) {
    let start = buf.len() as u32;
    if mask == 0 {
        return (0, 0);
    }
    if mask == u64::MAX {
        for (i, r) in graphics.iter().enumerate() {
            buf.push((i as u8, r.clone()));
        }
        return (start, graphics.len() as u16);
    }
    let mut rem = mask;
    while rem != 0 {
        let slot = rem.trailing_zeros() as usize;
        rem &= rem - 1;
        let r = graphics.get(slot).cloned().unwrap_or(Root::None);
        buf.push((slot as u8, r));
    }
    let len = (buf.len() - start as usize) as u16;
    (start, len)
}

#[inline]
fn masked_tables_eq(stored: &[(u8, u64, Described, u64)], slots: &[SlotTable], mask: u64) -> bool {
    if mask == u64::MAX {
        return stored.len() == slots.len()
            && stored.iter().enumerate().all(|(i, &(s, t, d, g))| {
                usize::from(s) == i
                    && slots[i].table == t
                    && slots[i].described == d
                    && slot_table_gen(&slots[i]) == g
            });
    }
    if stored.len() != mask.count_ones() as usize {
        return false;
    }
    let mut rem = mask;
    let mut idx = 0usize;
    while rem != 0 {
        let slot = rem.trailing_zeros() as usize;
        rem &= rem - 1;
        let (s, t, d, g) = stored[idx];
        idx += 1;
        if usize::from(s) != slot {
            return false;
        }
        match slots.get(slot) {
            Some(st) => {
                if st.table != t || st.described != d || slot_table_gen(st) != g {
                    return false;
                }
            }
            None => {
                if t != 0 || d != Described::None || g != 0 {
                    return false;
                }
            }
        }
    }
    true
}

#[inline]
fn push_masked_tables_into(
    buf: &mut Vec<(u8, u64, Described, u64)>,
    slots: &[SlotTable],
    mask: u64,
) -> (u32, u16) {
    let start = buf.len() as u32;
    if mask == 0 {
        return (0, 0);
    }
    if mask == u64::MAX {
        for (i, st) in slots.iter().enumerate() {
            buf.push((i as u8, st.table, st.described, slot_table_gen(st)));
        }
        return (start, slots.len() as u16);
    }
    let mut rem = mask;
    while rem != 0 {
        let slot = rem.trailing_zeros() as usize;
        rem &= rem - 1;
        match slots.get(slot) {
            Some(st) => buf.push((slot as u8, st.table, st.described, slot_table_gen(st))),
            None => buf.push((slot as u8, 0, Described::None, 0)),
        }
    }
    let len = (buf.len() - start as usize) as u16;
    (start, len)
}

/// Appends stage-masked `graphics` to `batch.roots` or reuses the immediately preceding
/// item's slice when identical (zero copy + O(1) key equality in `flush_mesh_batch`).
#[inline]
fn push_dedup_roots(batch: &mut MeshBatch, graphics: &[Root], mask: u64) -> (u32, u16) {
    if mask == 0 {
        return (0, 0);
    }
    if let Some(last) = batch.pending.last() {
        let ls = last.roots_start as usize;
        let ll = last.roots_len as usize;
        if last.roots_mask == mask && masked_roots_eq(&batch.roots[ls..ls + ll], graphics, mask) {
            return (last.roots_start, last.roots_len);
        }
    }
    push_masked_roots_into(&mut batch.roots, graphics, mask)
}

/// Appends stage-masked `slots` metadata (including `fill_gen` / persistent `writes`)
/// to `batch.table_meta` or reuses the immediately preceding item's slice when identical.
#[inline]
fn push_dedup_tables(batch: &mut MeshBatch, slots: &[SlotTable], mask: u64) -> (u32, u16) {
    if mask == 0 {
        return (0, 0);
    }
    if let Some(last) = batch.pending.last() {
        let ls = last.tables_start as usize;
        let ll = last.tables_len as usize;
        if last.tables_mask == mask && masked_tables_eq(&batch.table_meta[ls..ls + ll], slots, mask) {
            return (last.tables_start, last.tables_len);
        }
    }
    push_masked_tables_into(&mut batch.table_meta, slots, mask)
}

fn maybe_log_mesh_stats() {
    use std::sync::atomic::Ordering::Relaxed;
    let flushes = MESH_FLUSHES.load(Relaxed);
    if flushes < 64 || (flushes & 63) != 0 {
        return;
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    let last = MESH_LAST_STAT_MS.load(Relaxed);
    if now.saturating_sub(last) >= 5_000
        && MESH_LAST_STAT_MS.compare_exchange(last, now, Relaxed, Relaxed).is_ok()
    {
        let flushes = MESH_FLUSHES.swap(0, Relaxed);
        let items = MESH_ITEMS.swap(0, Relaxed);
        let exact = MESH_EXACT_SKIP.swap(0, Relaxed);
        let built_hit = MESH_BUILT_HIT.swap(0, Relaxed);
        let built_miss = MESH_BUILT_MISS.swap(0, Relaxed);
        let indirect_fast = MESH_INDIRECT_FAST.swap(0, Relaxed);
        let direct_merged = MESH_DIRECT_MERGED.swap(0, Relaxed);
        let trivial_fast = MESH_TRIVIAL_FAST.swap(0, Relaxed);
        let raster_merged = MESH_RASTER_MERGED.swap(0, Relaxed);
        let stencil_def = MESH_STENCIL_DEFERRED.swap(0, Relaxed);
        let blend_def = MESH_BLEND_DEFERRED.swap(0, Relaxed);
        let depth_def = MESH_DEPTH_BOUNDS_DEFERRED.swap(0, Relaxed);
        let r: [u64; 9] = std::array::from_fn(|i| MESH_FLUSH_REASONS[i].swap(0, Relaxed));
        if items > 0 {
            let (peak_blocks, gpu_ovf, _waves) = crate::mesh_batch::gpu_scratch_stats();
            let hdr_blocks = mesh_indirect().map_or(1, |c| (c.bytes >> 8).max(1));
            let gpu_peak_pct = u64::from(peak_blocks) * 100 / hdr_blocks;
            let est_grp = match *mesh_est_mode() {
                MeshEstMode::Fixed(v) => v,
                MeshEstMode::Auto => MESH_EST_CUR.load(Relaxed),
            };
            tracing::info!(
                flushes,
                items,
                items_per_flush = format_args!("{:.1}", items as f64 / flushes.max(1) as f64),
                est_grp,
                gpu_peak_pct,
                gpu_ovf,
                exact_skip = exact,
                built_hit,
                built_miss,
                indirect_fast,
                direct_merged,
                trivial_fast,
                raster_merged,
                stencil_def,
                blend_def,
                depth_def,
                reasons = format_args!(
                    "cap={} mode={} pack={} vp={} sc={} tgt={} nonmesh={} ext={} close={}",
                    r[0], r[8], r[1], r[2], r[3], r[4], r[5], r[6], r[7]
                ),
                "mesh_batch: replay stats (5s)"
            );
        }
    }
}

impl State {
    #[allow(dead_code)]
    pub(crate) fn flush_mesh_batch(&mut self, list: &HostList) {
        self.flush_mesh_batch_why(list, FlushReason::BarrierOrExternal);
    }

    pub(super) fn flush_mesh_batch_why(&mut self, list: &HostList, reason: FlushReason) {
        let Some(mut batch) = self.mesh_batch.take() else {
            return;
        };
        struct MeshFlushTimer(Option<std::time::Instant>);
        impl Drop for MeshFlushTimer {
            fn drop(&mut self) {
                if let Some(t) = self.0 {
                    crate::hybrid16::MESH_FLUSH_US
                        .fetch_add(t.elapsed().as_micros() as u64, std::sync::atomic::Ordering::Relaxed);
                }
            }
        }
        let _mesh_timer = MeshFlushTimer(crate::hybrid16::sample_mesh_flush());
        crate::hybrid16::MESH_FLUSH.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if matches!(reason, FlushReason::Capacity) {
            crate::hybrid16::MESH_CAPACITY.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        if mesh_stats_on() {
            MESH_FLUSH_REASONS[reason as usize].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        batch.flush_packed_dispatch(&list.list);
        crate::barriers::mesh_scratch_barrier(list, &batch.scratch, true);
        if batch.pending.is_empty() {
            if let Some(reference) = self.stencil {
                crate::draw::stencil_ref(list, reference);
            }
            if let Some(factor) = self.blend {
                crate::draw::blend_factor(list, Some(&factor));
            }
            if let Some([min, max]) = self.depth_bounds {
                crate::draw::depth_bounds(list, min, max);
            }
            BatchBuffers::from_batch(batch, Vec::new()).recycle();
            return;
        }
        let commands = mesh_indirect();
        let saved_pipeline = self.pipeline;
        let saved_graphics = std::mem::replace(&mut self.graphics, std::mem::take(&mut batch.replay));
        let saved_heaps = self.heaps;
        let saved_stencil = self.stencil;
        let saved_blend = self.blend;
        let saved_depth_bounds = self.depth_bounds;
        let saved_topology = self.topology;
        let saved_topology_set = self.topology_set;
        let saved_quad_mask = self.quad_mask;
        let saved_quad_classed = self.quad_classed;
        let saved_table_count = self.table_slots[0].len();
        let mut saved_tables_inline = [(0u64, Described::None); 16];
        let mut saved_tables_overflow = Vec::new();
        if saved_table_count <= saved_tables_inline.len() {
            for (dst, st) in saved_tables_inline
                .iter_mut()
                .zip(self.table_slots[0].iter())
            {
                *dst = (st.table, st.described);
            }
        } else {
            saved_tables_overflow.extend(
                self.table_slots[0]
                    .iter()
                    .map(|st| (st.table, st.described)),
            );
        }
        // Track original working `Built` boxes per slot while swapping in stashed
        // compute-phase `Built` tables in O(1), keeping `orig_built` and its
        // `records` completely intact for PS-only `from_before` carry and post-flush draws.
        let mut slot_borrowed: [Option<((u8, u64), Box<Built>)>; 16] =
            std::array::from_fn(|_| None);
        let mut slot_orig_table = [(0u64, Described::None); 16];
        for (slot, dst) in slot_orig_table
            .iter_mut()
            .enumerate()
            .take(saved_table_count.min(16))
        {
            let st = &self.table_slots[0][slot];
            *dst = (st.table, st.described);
        }
        let l = &list.list;
        let mut last_roots: Option<(u32, u16)> = None;
        let mut last_tables: Option<(u32, u16)> = None;
        let mut last_bound_key: Option<(usize, Option<u64>, [usize; 2], (u32, u16))> = None;
        let mut last_bound_roots: Option<(u32, u16)> = None;
        let mut cached_pipe_key: Option<(usize, Option<u64>)> = None;
        let mut cached_pipe: Option<&'static HostPipeline> = None;
        let mut targets_marked = false;
        let mut last_stencil: Option<Option<u32>> = None;
        let mut last_blend: Option<Option<[f32; 4]>> = None;
        let mut last_depth_bounds: Option<Option<[f32; 2]>> = None;
        let stats_on = mesh_stats_on();
        let mut n_items = 0u64;
        let mut n_exact = 0u64;
        let mut n_built_hit = 0u64;
        let mut n_built_miss = 0u64;
        let mut n_trivial_fast = 0u64;
        for item in batch.pending.drain(..) {
            n_items += 1;
            self.pipeline = item.pipeline;
            self.quad_mask = item.quad_mask;
            self.quad_classed = None;
            let trivial_fast = item.trivial_raster && !list.pass_state_left();
            let rs_key = (item.roots_start, item.roots_len);
            let ts_key = (item.tables_start, item.tables_len);
            if !trivial_fast {
                if last_roots != Some(rs_key) {
                    last_roots = Some(rs_key);
                    let rs = item.roots_start as usize;
                    let re = rs + item.roots_len as usize;
                    let roots = &batch.roots[rs..re];
                    if item.roots_mask == u64::MAX {
                        self.graphics.clear();
                        for &(_, ref r) in roots {
                            self.graphics.push(r.clone());
                        }
                    } else {
                        for &(slot, ref r) in roots {
                            let idx = usize::from(slot);
                            if self.graphics.len() <= idx {
                                self.graphics.resize(idx + 1, Root::None);
                            }
                            self.graphics[idx] = r.clone();
                        }
                    }
                }
                if last_tables != Some(ts_key) {
                    last_tables = Some(ts_key);
                    let ts = item.tables_start as usize;
                    let te = ts + item.tables_len as usize;
                    let needed_tables = &batch.table_meta[ts..te];
                    for &(slot_u8, tbl, desc, _gen) in needed_tables {
                        let slot = usize::from(slot_u8);
                        if tbl == 0 && desc == Described::None && slot >= self.table_slots[0].len() {
                            continue;
                        }
                        if self.table_slots[0].len() <= slot {
                            self.table_slots[0].resize_with(slot + 1, SlotTable::default);
                        }
                        let st = &mut self.table_slots[0][slot];
                        if st.table == tbl && st.described == desc {
                            if stats_on && matches!(desc, Described::Transient(_)) && st.built.made {
                                n_built_hit += 1;
                            }
                            continue;
                        }
                        if slot < slot_borrowed.len()
                            && let Some((prev_key, orig_built)) = slot_borrowed[slot].take()
                        {
                            let returned = std::mem::replace(&mut st.built, orig_built);
                            batch.transient_built.insert(prev_key, returned);
                        }
                        if slot < slot_borrowed.len()
                            && let Described::Transient(layout) = desc
                            && let Some(cached) = batch.transient_built.remove(&(slot as u8, tbl))
                        {
                            if cached.layout == layout {
                                let orig_built = std::mem::replace(&mut st.built, cached);
                                slot_borrowed[slot] = Some(((slot as u8, tbl), orig_built));
                                st.table = tbl;
                                st.described = desc;
                                st.used = true;
                                if stats_on {
                                    n_built_hit += 1;
                                }
                                continue;
                            }
                            recycle_built_into(&mut batch.transient_pool, cached);
                        }
                        // Miss (e.g. PS-only transient table or persistent slot): preserve
                        // `prior` for transient `from_before` carry instead of wiping it.
                        let is_transient = matches!(desc, Described::Transient(_));
                        st.built.prior = is_transient && st.built.made;
                        st.table = tbl;
                        st.described = desc;
                        st.built.made = false;
                        st.used = true;
                        if slot < slot_orig_table.len() {
                            slot_orig_table[slot] = (tbl, desc);
                        }
                        if stats_on && is_transient {
                            n_built_miss += 1;
                        }
                    }
                }
            }
            self.heaps = item.heaps;
            self.stencil = item.stencil;
            self.blend = item.blend;
            self.depth_bounds = item.depth_bounds;
            self.topology = item.topology;
            self.topology_set = item.topology_set;
            let pipe_key = (item.pipeline, item.quad_mask);
            let p = if cached_pipe_key == Some(pipe_key) {
                match cached_pipe {
                    Some(p) => p,
                    None => continue,
                }
            } else {
                cached_pipe_key = Some(pipe_key);
                let resolved = crate::pipeline::host_pipeline(self.pipeline as This)
                    .filter(|pb| !pb.compute && pb.mesh)
                    .map(|pb| self.quad_pipeline(pb));
                cached_pipe = resolved;
                match resolved {
                    Some(p) => p,
                    None => continue,
                }
            };
            let Some(m) = &p.mesh_draw else {
                continue;
            };
            let cur_bound_key = (item.pipeline, item.quad_mask, item.heaps, ts_key);
            let bound = if trivial_fast && m.trivial_raster {
                self.flush_replay(list);
                let root = p.root.as_raw() as usize;
                if self.host_roots[0] != root {
                    // SAFETY: open command list and live root signature.
                    unsafe { l.SetGraphicsRootSignature(&p.root) };
                    self.host_roots[0] = root;
                    self.sent.begin(false);
                    let list_id = list.id();
                    if self.kept_list != list_id {
                        self.kept_list = list_id;
                        self.kept_ptrs.clear();
                        self.noted_pipelines.clear();
                        self.kept_unk.clear();
                    }
                    self.keep_unk(list, root, p.root_unk.as_ref());
                    last_bound_key = None;
                    last_bound_roots = None;
                }
                let pso = p.pso.as_raw() as usize;
                if self.host_pipeline != pso {
                    let list_id = list.id();
                    if self.kept_list != list_id {
                        self.kept_list = list_id;
                        self.kept_ptrs.clear();
                        self.noted_pipelines.clear();
                        self.kept_unk.clear();
                    }
                    // SAFETY: open command list and live pipeline.
                    unsafe { l.SetPipelineState(&p.pso) };
                    self.host_pipeline = pso;
                    if self.noted_pipelines.insert(pso) {
                        list.used_pipeline(&p.name);
                    }
                    self.keep_unk(list, pso, p.pso_unk.as_ref());
                    last_bound_key = None;
                    last_bound_roots = None;
                }
                if stats_on {
                    n_trivial_fast += 1;
                }
                true
            } else if last_bound_key == Some(cur_bound_key)
                && last_bound_roots == Some(rs_key)
                && !list.pass_state_left()
            {
                if stats_on {
                    n_exact += 1;
                }
                true
            } else {
                let ok = self.bind(list, p, false);
                if ok {
                    let ps_tbl_mask = if mesh_stage_mask_on() { p.used_table_mask } else { u64::MAX };
                    stash_mesh_transient_built_unborrowed(
                        &mut batch.transient_built,
                        &mut batch.transient_pool,
                        &self.table_slots[0],
                        &slot_borrowed,
                        ps_tbl_mask,
                    );
                }
                ok
            };
            if bound {
                if !(trivial_fast && m.trivial_raster) {
                    last_bound_key = Some(cur_bound_key);
                    last_bound_roots = Some(rs_key);
                }
                if !targets_marked {
                    self.targets_used(list);
                    targets_marked = true;
                }
                if let Some(reference) = item.stencil
                    && last_stencil != Some(Some(reference))
                {
                    crate::draw::stencil_ref(list, reference);
                    last_stencil = Some(Some(reference));
                }
                if let Some(factor) = item.blend
                    && !last_blend.is_some_and(|prev| opt_f32_array_eq(prev, Some(factor)))
                {
                    crate::draw::blend_factor(list, Some(&factor));
                    last_blend = Some(Some(factor));
                }
                if let Some([min, max]) = item.depth_bounds
                    && !last_depth_bounds.is_some_and(|prev| opt_f32_array_eq(prev, Some([min, max])))
                {
                    crate::draw::depth_bounds(list, min, max);
                    last_depth_bounds = Some(Some([min, max]));
                }
                let set_tri = self.host_topology != Some(4);
                // SAFETY: `batch.scratch` passed the UAV->VS Enhanced Buffer Barrier,
                // and `p.root` (matching `m.srv` and `m.indirect_draw`) was just bound above.
                unsafe {
                    if set_tri {
                        l.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY(4));
                    }
                    match item.work {
                        PendingRasterWork::Direct(groups) => {
                            l.SetGraphicsRootShaderResourceView(m.srv, item.scratch_gpu);
                            l.DrawInstanced(m.group_vertices, groups, 0, 0);
                        }
                        PendingRasterWork::Indirect { args_idx, at } => {
                            l.SetGraphicsRootShaderResourceView(m.srv, item.scratch_gpu);
                            if let Some(commands) = commands {
                                let args = &batch.args_bufs[usize::from(args_idx)].res;
                                l.ExecuteIndirect(
                                    &commands.draw,
                                    1,
                                    args,
                                    at + crate::mesh_batch::MESH_DRAW_OFFSET,
                                    None::<&ID3D12Resource>,
                                    0,
                                );
                            }
                        }
                        PendingRasterWork::PackedIndirect {
                            args_idx,
                            at,
                            count,
                        } => {
                            if let Some(draw_sig) = &m.indirect_draw {
                                let entry = &batch.args_bufs[usize::from(args_idx)];
                                let count_off = if count >= 2
                                    && crate::mesh_batch::compact_zero_on()
                                    && entry.table_ptr != 0
                                    && at >= entry.dst_base
                                    && (at - entry.dst_base)
                                        .is_multiple_of(u64::from(crate::mesh_batch::SLOT))
                                {
                                    let start = ((at - entry.dst_base)
                                        / u64::from(crate::mesh_batch::SLOT))
                                        as u32;
                                    crate::mesh_batch::mark_compact_run(
                                        entry.table_ptr,
                                        entry.dst_base,
                                        start,
                                        count,
                                        true,
                                    )
                                } else {
                                    None
                                };
                                l.ExecuteIndirect(
                                    draw_sig,
                                    count,
                                    &entry.res,
                                    at + crate::mesh_batch::MESH_PACKED_DRAW_OFFSET,
                                    count_off.map(|_| &entry.res),
                                    count_off.unwrap_or(0),
                                );
                            }
                        }
                    }
                }
                self.host_topology = Some(4);
            } else {
                last_bound_key = None;
                last_bound_roots = None;
            }
        }
        // Return any still-borrowed stashed Built boxes and restore original slot metadata.
        for (slot, borrowed) in slot_borrowed.iter_mut().enumerate() {
            if let Some((prev_key, orig_built)) = borrowed.take() {
                let st = &mut self.table_slots[0][slot];
                let returned = std::mem::replace(&mut st.built, orig_built);
                batch.transient_built.insert(prev_key, returned);
                (st.table, st.described) = slot_orig_table[slot];
            }
        }
        if stats_on && n_items > 0 {
            use std::sync::atomic::Ordering::Relaxed;
            MESH_FLUSHES.fetch_add(1, Relaxed);
            MESH_ITEMS.fetch_add(n_items, Relaxed);
            MESH_EXACT_SKIP.fetch_add(n_exact, Relaxed);
            MESH_BUILT_HIT.fetch_add(n_built_hit, Relaxed);
            MESH_BUILT_MISS.fetch_add(n_built_miss, Relaxed);
            MESH_TRIVIAL_FAST.fetch_add(n_trivial_fast, Relaxed);
            maybe_log_mesh_stats();
        }
        self.pipeline = saved_pipeline;
        self.mark_scratch_read_by_vs(&batch.scratch);
        let replay_buf = std::mem::replace(&mut self.graphics, saved_graphics);
        BatchBuffers::from_batch(batch, replay_buf).recycle();
        self.heaps = saved_heaps;
        self.stencil = saved_stencil;
        self.blend = saved_blend;
        self.depth_bounds = saved_depth_bounds;
        self.topology = saved_topology;
        self.topology_set = saved_topology_set;
        self.quad_mask = saved_quad_mask;
        self.quad_classed = saved_quad_classed;
        let saved_slice = if saved_table_count <= saved_tables_inline.len() {
            &saved_tables_inline[..saved_table_count]
        } else {
            &saved_tables_overflow[..]
        };
        for (slot, &(tbl, desc)) in saved_slice.iter().enumerate() {
            let st = &mut self.table_slots[0][slot];
            if st.table != tbl || st.described != desc {
                st.built.prior = matches!(desc, Described::Transient(_)) && st.built.made;
                st.table = tbl;
                st.described = desc;
                st.built.made = false;
            }
        }
        if let Some(reference) = self.stencil
            && last_stencil != Some(Some(reference))
        {
            crate::draw::stencil_ref(list, reference);
        }
        if let Some(factor) = self.blend
            && !last_blend.is_some_and(|prev| opt_f32_array_eq(prev, Some(factor)))
        {
            crate::draw::blend_factor(list, Some(&factor));
        }
        if let Some([min, max]) = self.depth_bounds
            && !last_depth_bounds.is_some_and(|prev| opt_f32_array_eq(prev, Some([min, max])))
        {
            crate::draw::depth_bounds(list, min, max);
        }
        if self.topology_set {
            self.apply_topology(list);
        }
    }

    /// Flushes any open expanded-mesh batch AND invalidates the indirect-argument packer pass
    /// (called before barriers, compute dispatches, copies, clears, or list cuts/close).
    pub(crate) fn flush_mesh_batch_and_pack(&mut self, list: &HostList) {
        self.flush_mesh_batch_and_pack_why(list, FlushReason::BarrierOrExternal);
    }

    pub(super) fn flush_mesh_batch_and_pack_why(&mut self, list: &HostList, reason: FlushReason) {
        self.flush_mesh_batch_why(list, reason);
        self.mesh_pack = None;
    }

    fn open_mesh_pack(
        &mut self,
        list: &HostList,
        args: &crate::shadow::Shadow,
    ) -> Option<&mut crate::mesh_batch::Table> {
        // Opening a new packer table only conflicts with an open batch that already
        // contains PackedIndirect draws from the previous table; a Direct-only batch
        // writes from the top of `scratch` downward and stays open cleanly.
        if self
            .mesh_batch
            .as_ref()
            .is_some_and(|b| b.has_packed || !mesh_unified_batch_on())
        {
            self.flush_mesh_batch_why(list, FlushReason::Pack);
        }
        let id = args.id();
        if let Some(pos) = self.mesh_sources.iter().position(|&(sid, _)| sid == id) {
            if pos + 1 != self.mesh_sources.len() {
                let item = self.mesh_sources.remove(pos);
                self.mesh_sources.push(item);
            }
        } else {
            if self.mesh_sources.len() >= crate::mesh_batch::SOURCES {
                self.mesh_sources.remove(0);
            }
            self.mesh_sources.push((id, args.buffer.clone()));
        }
        let mut srcs: [(u64, &ID3D12Resource); crate::mesh_batch::SOURCES] =
            std::array::from_fn(|_| (0u64, &args.buffer));
        let n = self.mesh_sources.len().min(crate::mesh_batch::SOURCES);
        for (dst, (sid, res)) in srcs.iter_mut().zip(self.mesh_sources.iter().take(n)) {
            *dst = (*sid, res);
        }
        let tbl = crate::mesh_batch::Table::open(list, &srcs[..n])?;
        self.host_pipeline = 0;
        self.host_roots[1] = 0;
        self.sent.begin(true);
        self.mesh_pack = Some(tbl);
        self.mesh_pack.as_mut()
    }

    fn batched_mesh_packed(
        &mut self,
        list: &HostList,
        args_id: u64,
        args_off: u64,
        arguments: u64,
        commands: &'static MeshIndirect,
        vertices: u16,
        group_blocks: u16,
    ) -> Option<(PackedArgs, u64, Option<ID3D12Resource>)> {
        let batch_has_packed = self.mesh_batch.as_ref().is_some_and(|b| b.has_packed);
        let job = crate::mesh_batch::JobKind::Packed {
            vertices,
            group_blocks,
            wave_reset: !batch_has_packed,
        };
        if let Some(tbl) = self.mesh_pack.as_mut()
            && let Some(at) = tbl.place(list, args_id, args_off, job)
        {
            let scratch = if let Some(b) = self.mesh_batch.as_ref() {
                if !b.has_packed {
                    if tbl.mesh_scratch.is_none() {
                        tbl.set_mesh_scratch(&b.scratch, b.direct_bottom);
                    } else {
                        tbl.clamp_mesh_scratch(b.direct_bottom);
                    }
                }
                None
            } else {
                Some(tbl.mesh_scratch.clone().unwrap_or_else(|| {
                    let s = next_indirect_scratch(&mut self.mesh_pingpong, commands).clone();
                    tbl.set_mesh_scratch(&s, commands.bytes);
                    s
                }))
            };
            let existing_idx = self
                .mesh_batch
                .as_ref()
                .and_then(|b| find_args_buf_idx(&b.args_bufs, tbl.dst.as_raw(), tbl.dst_base, tbl.at));
            let packed_args = match existing_idx {
                Some(idx) => PackedArgs::Existing(idx),
                None => PackedArgs::New(tbl.dst.clone(), tbl.dst_base, tbl.at),
            };
            return Some((packed_args, at, scratch));
        }
        let args = self.memo.find(arguments, 12, Asker::Indirect)?;
        let open_direct = self
            .mesh_batch
            .as_ref()
            .filter(|b| !b.has_packed && mesh_unified_batch_on())
            .map(|b| (b.scratch.clone(), b.direct_bottom));
        let new_scratch = if open_direct.is_none() {
            Some(next_indirect_scratch(&mut self.mesh_pingpong, commands).clone())
        } else {
            None
        };
        let tbl = self.open_mesh_pack(list, &args)?;
        if let Some((ref s, limit)) = open_direct {
            tbl.set_mesh_scratch(s, limit);
        } else if let Some(ref s) = new_scratch {
            tbl.set_mesh_scratch(s, commands.bytes);
        }
        let first_job = crate::mesh_batch::JobKind::Packed {
            vertices,
            group_blocks,
            wave_reset: true,
        };
        let at = tbl.place(list, args_id, args_off, first_job)?;
        let dst = tbl.dst.clone();
        let dst_base = tbl.dst_base;
        let table_ptr = tbl.at;
        Some((PackedArgs::New(dst, dst_base, table_ptr), at, new_scratch))
    }

    fn batched_mesh_pair(
        &mut self,
        list: &HostList,
        args_id: u64,
        args_off: u64,
        arguments: u64,
        vertices: u16,
        groups: u16,
    ) -> Option<(ID3D12Resource, u64)> {
        let job = crate::mesh_batch::JobKind::Pair { vertices, groups };
        if let Some(tbl) = self.mesh_pack.as_mut()
            && let Some(at) = tbl.place(list, args_id, args_off, job)
        {
            return Some((tbl.dst.clone(), at));
        }
        let args = self.memo.find(arguments, 12, Asker::Indirect)?;
        let tbl = self.open_mesh_pack(list, &args)?;
        let at = tbl.place(list, args_id, args_off, job)?;
        let dst = tbl.dst.clone();
        Some((dst, at))
    }

    fn draw_expanded(
        &mut self,
        list: &HostList,
        p: &HostPipeline,
        m: &crate::pipeline::host::MeshDraw,
        work: ExpandedWork<'_>,
    ) -> bool {
        if mesh_batch_on()
            && let Some(commands) = mesh_indirect()
        {
            if let ExpandedWork::PackedIndirect {
                args,
                at,
                scratch,
                dispatch_sig,
                est,
                ..
            } = work
            {
                if let Some(b) = self.mesh_batch.as_ref() {
                    if !mesh_unified_batch_on() && !b.has_packed {
                        self.flush_mesh_batch_why(list, FlushReason::ModeSwitch);
                    } else if b.packed_cursor + est > b.direct_bottom {
                        self.flush_mesh_batch_why(list, FlushReason::Capacity);
                    }
                }
                let trivial_raster = m.trivial_raster && mesh_trivial_fast_on();
                let stage_mask = mesh_stage_mask_on();
                let cs_root_mask = if stage_mask { m.expansion.used_root_mask } else { u64::MAX };
                let cs_table_mask = if stage_mask { m.expansion.used_table_mask } else { u64::MAX };
                let ps_root_mask = if stage_mask { p.used_root_mask } else { u64::MAX };
                let ps_table_mask = if stage_mask { p.used_table_mask } else { u64::MAX };
                let can_coalesce = self.mesh_batch.as_ref().is_some_and(|b| {
                    let args_match = match &args {
                        PackedArgs::Existing(idx) => {
                            b.packed_dispatch.as_ref().is_some_and(|pd| pd.args_idx == *idx)
                        }
                        PackedArgs::New(res, dst_base, table_ptr) => b.packed_dispatch.as_ref().is_some_and(|pd| {
                            let e = &b.args_bufs[usize::from(pd.args_idx)];
                            e.res.as_raw() == res.as_raw() && e.dst_base == *dst_base && e.table_ptr == *table_ptr
                        }),
                    };
                    b.has_packed
                        && args_match
                        && b.packed_dispatch.as_ref().is_some_and(|pd| {
                            pd.pipeline == self.pipeline
                                && pd.quad_mask == self.quad_mask
                                && pd.root_raw == m.expansion.root.as_raw() as usize
                                && self.host_roots[1] == pd.root_raw
                                && pd.heaps == self.heaps
                                && pd.cs_roots_mask == cs_root_mask
                                && pd.cs_tables_mask == cs_table_mask
                                && pd.at + u64::from(pd.count) * u64::from(crate::mesh_batch::SLOT)
                                    == at
                                && masked_roots_eq(&b.cs_roots, &self.graphics, cs_root_mask)
                                && masked_tables_eq(&b.cs_table_meta, &self.table_slots[0], cs_table_mask)
                        })
                });
                if can_coalesce {
                    let batch = self.mesh_batch.as_mut().expect("open mesh batch");
                    batch.packed_cursor += est;
                    let (args_idx, pd_rs, pd_rl, pd_ts, pd_tl) = {
                        let pd = batch.packed_dispatch.as_mut().expect("packed dispatch");
                        pd.count += 1;
                        (pd.args_idx, pd.ps_roots_start, pd.ps_roots_len, pd.ps_tables_start, pd.ps_tables_len)
                    };
                    // Compute coalesced; now check if PS-masked state also matches the previous raster item!
                    let (rs, rl, ts, tl) = if trivial_raster {
                        (0, 0, 0, 0)
                    } else if stage_mask {
                        let (r0, r1) = push_dedup_roots(batch, &self.graphics, ps_root_mask);
                        let (t0, t1) = push_dedup_tables(batch, &self.table_slots[0], ps_table_mask);
                        (r0, r1, t0, t1)
                    } else {
                        (pd_rs, pd_rl, pd_ts, pd_tl)
                    };
                    let merged_raster = batch.pending.last_mut().is_some_and(|last| {
                        last.pipeline == self.pipeline
                            && last.quad_mask == self.quad_mask
                            && last.heaps == self.heaps
                            && last.trivial_raster == trivial_raster
                            && last.roots_start == rs
                            && last.roots_len == rl
                            && last.roots_mask == (if trivial_raster { 0 } else { ps_root_mask })
                            && last.tables_start == ts
                            && last.tables_len == tl
                            && last.tables_mask == (if trivial_raster { 0 } else { ps_table_mask })
                            && last.stencil == self.stencil
                            && opt_f32_array_eq(last.blend, self.blend)
                            && opt_f32_array_eq(last.depth_bounds, self.depth_bounds)
                            && last.topology == self.topology
                            && last.topology_set == self.topology_set
                            && matches!(
                                &mut last.work,
                                PendingRasterWork::PackedIndirect {
                                    args_idx: lidx,
                                    at: lat,
                                    count: lc,
                                } if *lidx == args_idx
                                    && *lat + u64::from(*lc) * u64::from(crate::mesh_batch::SLOT) == at
                            )
                    });
                    if merged_raster {
                        if let Some(PendingMeshDraw {
                            work: PendingRasterWork::PackedIndirect { count, .. },
                            ..
                        }) = batch.pending.last_mut()
                        {
                            *count += 1;
                        }
                        if mesh_stats_on() {
                            MESH_RASTER_MERGED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        }
                    } else {
                        batch.pending.push(PendingMeshDraw {
                            pipeline: self.pipeline,
                            quad_mask: self.quad_mask,
                            roots_start: rs,
                            roots_len: rl,
                            roots_mask: if trivial_raster { 0 } else { ps_root_mask },
                            tables_start: ts,
                            tables_len: tl,
                            tables_mask: if trivial_raster { 0 } else { ps_table_mask },
                            heaps: self.heaps,
                            stencil: self.stencil,
                            blend: self.blend,
                            depth_bounds: self.depth_bounds,
                            topology: self.topology,
                            topology_set: self.topology_set,
                            trivial_raster,
                            srv_slot: m.srv,
                            group_vertices: m.group_vertices,
                            scratch_gpu: 0,
                            work: PendingRasterWork::PackedIndirect {
                                args_idx,
                                at,
                                count: 1,
                            },
                        });
                    }
                    return true;
                }
                if let Some(batch) = self.mesh_batch.as_mut() {
                    batch.flush_packed_dispatch(&list.list);
                }
                if !self.bind_from(list, &m.expansion, true, false) {
                    return false;
                }
                if self.mesh_batch.is_none() {
                    let scratch_res = match scratch {
                        Some(s) => s,
                        None => next_indirect_scratch(&mut self.mesh_pingpong, commands).clone(),
                    };
                    // SAFETY: `scratch_res` is a live UAV buffer.
                    let scratch_gpu = unsafe { scratch_res.GetGPUVirtualAddress() };
                    self.ensure_scratch_writable(list, &scratch_res, Some(commands));
                    let buffers = BatchBuffers::take();
                    self.mesh_batch = Some(MeshBatch {
                        scratch: scratch_res,
                        scratch_gpu,
                        capacity: commands.bytes,
                        packed_cursor: 0,
                        direct_bottom: commands.bytes,
                        has_packed: true,
                        packed_dispatch: None,
                        args_bufs: buffers.args_bufs,
                        roots: buffers.roots,
                        table_meta: buffers.tables,
                        cs_roots: buffers.cs_roots,
                        cs_table_meta: buffers.cs_tables,
                        pending: buffers.pending,
                        replay: buffers.replay,
                        transient_built: buffers.transient_built,
                        transient_pool: buffers.transient_pool,
                    });
                }
                let batch = self.mesh_batch.as_mut().expect("open mesh batch");
                batch.has_packed = true;
                batch.packed_cursor += est;
                if !trivial_raster {
                    let stash_mask = if stage_mask { m.ps_shared_table_mask } else { u64::MAX };
                    stash_mesh_transient_built(batch, &self.table_slots[0], stash_mask);
                }
                let args_idx = match args {
                    PackedArgs::Existing(idx) => idx,
                    PackedArgs::New(res, dst_base, table_ptr) => {
                        push_args_buf_owned(&mut batch.args_bufs, res, dst_base, table_ptr)
                    }
                };
                batch.cs_roots.clear();
                let _ = push_masked_roots_into(&mut batch.cs_roots, &self.graphics, cs_root_mask);
                batch.cs_table_meta.clear();
                let _ = push_masked_tables_into(&mut batch.cs_table_meta, &self.table_slots[0], cs_table_mask);
                let (roots_start, roots_len) = if trivial_raster {
                    (0, 0)
                } else {
                    push_dedup_roots(batch, &self.graphics, ps_root_mask)
                };
                let (tables_start, tables_len) = if trivial_raster {
                    (0, 0)
                } else {
                    push_dedup_tables(batch, &self.table_slots[0], ps_table_mask)
                };
                batch.packed_dispatch = Some(PendingPackedDispatch {
                    pipeline: self.pipeline,
                    quad_mask: self.quad_mask,
                    root_raw: m.expansion.root.as_raw() as usize,
                    heaps: self.heaps,
                    cs_roots_mask: cs_root_mask,
                    cs_tables_mask: cs_table_mask,
                    ps_roots_start: roots_start,
                    ps_roots_len: roots_len,
                    ps_tables_start: tables_start,
                    ps_tables_len: tables_len,
                    args_idx,
                    at,
                    count: 1,
                    dispatch_sig: dispatch_sig.clone(),
                });
                // Hybrid 28: merge contiguous PackedIndirect raster ExecuteIndirect slots
                // whenever PS-masked roots & `fill_gen`-verified PS-masked tables match
                // (even when MS-only compute roots differed between consecutive draws!).
                let ps_rm = if trivial_raster { 0 } else { ps_root_mask };
                let ps_tm = if trivial_raster { 0 } else { ps_table_mask };
                let merged_raster = (trivial_raster || stage_mask)
                    && batch.pending.last_mut().is_some_and(|last| {
                        last.trivial_raster == trivial_raster
                            && (trivial_raster
                                || (last.heaps == self.heaps
                                    && last.srv_slot == m.srv
                                    && last.group_vertices == m.group_vertices
                                    && last.roots_start == roots_start
                                    && last.roots_len == roots_len
                                    && last.roots_mask == ps_rm
                                    && last.tables_start == tables_start
                                    && last.tables_len == tables_len
                                    && last.tables_mask == ps_tm))
                            && last.pipeline == self.pipeline
                            && last.quad_mask == self.quad_mask
                            && last.stencil == self.stencil
                            && opt_f32_array_eq(last.blend, self.blend)
                            && opt_f32_array_eq(last.depth_bounds, self.depth_bounds)
                            && last.topology == self.topology
                            && last.topology_set == self.topology_set
                            && matches!(
                                &mut last.work,
                                PendingRasterWork::PackedIndirect {
                                    args_idx: lidx,
                                    at: lat,
                                    count: lc,
                                } if *lidx == args_idx
                                    && *lat + u64::from(*lc) * u64::from(crate::mesh_batch::SLOT) == at
                            )
                    });
                if merged_raster {
                    if !trivial_raster {
                        crate::hybrid18::RASTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                    if let Some(PendingMeshDraw {
                        work: PendingRasterWork::PackedIndirect { count, .. },
                        ..
                    }) = batch.pending.last_mut()
                    {
                        *count += 1;
                    }
                    if mesh_stats_on() {
                        MESH_RASTER_MERGED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                } else {
                    batch.pending.push(PendingMeshDraw {
                        pipeline: self.pipeline,
                        quad_mask: self.quad_mask,
                        roots_start,
                        roots_len,
                        roots_mask: ps_rm,
                        tables_start,
                        tables_len,
                        tables_mask: ps_tm,
                        heaps: self.heaps,
                        stencil: self.stencil,
                        blend: self.blend,
                        depth_bounds: self.depth_bounds,
                        topology: self.topology,
                        topology_set: self.topology_set,
                        trivial_raster,
                        srv_slot: m.srv,
                        group_vertices: m.group_vertices,
                        scratch_gpu: 0,
                        work: PendingRasterWork::PackedIndirect {
                            args_idx,
                            at,
                            count: 1,
                        },
                    });
                }
                return true;
            }
            let slice_bytes = match work {
                ExpandedWork::Direct(groups) => {
                    if groups == 0 {
                        return true;
                    }
                    if groups > 65_535 {
                        once!(
                            groups,
                            "an expanded mesh dispatch exceeds the host group limit"
                        );
                        return false;
                    }
                    let raw = u64::from(groups) * u64::from(m.group_bytes);
                    if raw > 1 << 32 {
                        once!(
                            raw,
                            "an expanded mesh dispatch exceeds its shader's byte address space"
                        );
                        return false;
                    }
                    ((raw + 255) & !255).max(256)
                }
                ExpandedWork::Indirect { slice_bytes, .. } => slice_bytes,
                ExpandedWork::PackedIndirect { .. } => unreachable!(),
            };
            if slice_bytes <= commands.bytes {
                if let Some(b) = self.mesh_batch.as_ref() {
                    if !mesh_unified_batch_on() && b.has_packed {
                        self.flush_mesh_batch_why(list, FlushReason::ModeSwitch);
                    } else if b.packed_cursor + slice_bytes > b.direct_bottom
                        || (b.has_packed
                            && b.direct_bottom.saturating_sub(slice_bytes) < (b.capacity * 4) / 5)
                    {
                        self.flush_mesh_batch_why(list, FlushReason::Capacity);
                    }
                }
                if let Some(batch) = self.mesh_batch.as_mut() {
                    batch.flush_packed_dispatch(&list.list);
                }
                if !self.bind_from(list, &m.expansion, true, false) {
                    return false;
                }
                if self.mesh_batch.is_none() {
                    // If a packer table is already open with a scratch buffer, open the
                    // Direct batch on that SAME scratch so the next PackedIndirect draw
                    // merges into this batch with zero flush!
                    let scratch_res = if mesh_unified_batch_on()
                        && let Some(s) = self
                            .mesh_pack
                            .as_ref()
                            .and_then(|t| t.mesh_scratch.as_ref())
                    {
                        s.clone()
                    } else {
                        next_indirect_scratch(&mut self.mesh_pingpong, commands).clone()
                    };
                    let scratch_gpu = unsafe { scratch_res.GetGPUVirtualAddress() };
                    self.ensure_scratch_writable(list, &scratch_res, Some(commands));
                    let buffers = BatchBuffers::take();
                    self.mesh_batch = Some(MeshBatch {
                        scratch: scratch_res,
                        scratch_gpu,
                        capacity: commands.bytes,
                        packed_cursor: 0,
                        direct_bottom: commands.bytes,
                        has_packed: false,
                        packed_dispatch: None,
                        args_bufs: buffers.args_bufs,
                        roots: buffers.roots,
                        table_meta: buffers.tables,
                        cs_roots: buffers.cs_roots,
                        cs_table_meta: buffers.cs_tables,
                        pending: buffers.pending,
                        replay: buffers.replay,
                        transient_built: buffers.transient_built,
                        transient_pool: buffers.transient_pool,
                    });
                }
                let trivial_raster = m.trivial_raster && mesh_trivial_fast_on();
                let stage_mask = mesh_stage_mask_on();
                let ps_root_mask = if stage_mask { p.used_root_mask } else { u64::MAX };
                let ps_table_mask = if stage_mask { p.used_table_mask } else { u64::MAX };
                let batch = self.mesh_batch.as_mut().expect("open mesh batch");
                batch.direct_bottom -= slice_bytes;
                let slice_gpu = batch.scratch_gpu + batch.direct_bottom;
                let direct_bottom = batch.direct_bottom;
                if batch.has_packed && mesh_stats_on() {
                    MESH_DIRECT_MERGED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                if !trivial_raster {
                    let stash_mask = if stage_mask { m.ps_shared_table_mask } else { u64::MAX };
                    stash_mesh_transient_built(batch, &self.table_slots[0], stash_mask);
                }
                let l = &list.list;
                unsafe {
                    l.SetComputeRootUnorderedAccessView(m.uav, slice_gpu);
                    match work {
                        ExpandedWork::Direct(groups) => l.Dispatch(groups, 1, 1),
                        ExpandedWork::Indirect {
                            args, at, commands, ..
                        } => {
                            l.ExecuteIndirect(
                                &commands.dispatch,
                                1,
                                args,
                                at,
                                None::<&ID3D12Resource>,
                                0,
                            );
                        }
                        ExpandedWork::PackedIndirect { .. } => unreachable!(),
                    }
                }
                let raster_work = match work {
                    ExpandedWork::Direct(groups) => PendingRasterWork::Direct(groups),
                    ExpandedWork::Indirect { args, at, .. } => {
                        let args_idx = push_args_buf(&mut batch.args_bufs, args);
                        PendingRasterWork::Indirect { args_idx, at }
                    }
                    ExpandedWork::PackedIndirect { .. } => unreachable!(),
                };
                let (roots_start, roots_len) = if trivial_raster {
                    (0, 0)
                } else {
                    push_dedup_roots(batch, &self.graphics, ps_root_mask)
                };
                let (tables_start, tables_len) = if trivial_raster {
                    (0, 0)
                } else {
                    push_dedup_tables(batch, &self.table_slots[0], ps_table_mask)
                };
                batch.pending.push(PendingMeshDraw {
                    pipeline: self.pipeline,
                    quad_mask: self.quad_mask,
                    roots_start,
                    roots_len,
                    roots_mask: if trivial_raster { 0 } else { ps_root_mask },
                    tables_start,
                    tables_len,
                    tables_mask: if trivial_raster { 0 } else { ps_table_mask },
                    heaps: self.heaps,
                    stencil: self.stencil,
                    blend: self.blend,
                    depth_bounds: self.depth_bounds,
                    topology: self.topology,
                    topology_set: self.topology_set,
                    trivial_raster,
                    srv_slot: m.srv,
                    group_vertices: m.group_vertices,
                    scratch_gpu: slice_gpu,
                    work: raster_work,
                });
                if let (Some(batch), Some(tbl)) = (self.mesh_batch.as_ref(), self.mesh_pack.as_mut())
                    && tbl.mesh_scratch_matches(&batch.scratch)
                {
                    tbl.clamp_mesh_scratch(direct_bottom);
                }
                return true;
            }
        }
        // Unbatched fallback for oversized single direct draws or `LARP_MESH_BATCH=0`.
        self.flush_mesh_batch_why(list, FlushReason::Capacity);
        let local;
        let scratch = match &work {
            ExpandedWork::Indirect { commands, .. } => commands.next_scratch(),
            ExpandedWork::PackedIndirect { scratch, .. } => match scratch {
                Some(s) => s,
                None => return false,
            },
            ExpandedWork::Direct(groups) => {
                let groups = *groups;
                if groups == 0 {
                    return true;
                }
                if groups > 65_535 {
                    once!(
                        groups,
                        "an expanded mesh dispatch exceeds the host group limit"
                    );
                    return false;
                }
                let bytes = u64::from(groups) * u64::from(m.group_bytes);
                if bytes > 1 << 32 {
                    once!(
                        bytes,
                        "an expanded mesh dispatch exceeds its shader's byte address space"
                    );
                    return false;
                }
                if let Some(small) = direct_mesh_scratch(bytes) {
                    small
                } else if let Some(shared) = mesh_indirect().filter(|c| bytes <= c.bytes) {
                    shared.next_scratch()
                } else {
                    local = scratch(list, bytes);
                    let Some(s) = &local else {
                        return false;
                    };
                    s
                }
            }
        };
        if !self.bind_from(list, &m.expansion, true, false) {
            return false;
        }
        let l = &list.list;
        let gpu = unsafe { scratch.GetGPUVirtualAddress() };
        self.ensure_scratch_writable(list, scratch, mesh_indirect());
        unsafe {
            l.SetComputeRootUnorderedAccessView(m.uav, gpu);
            match &work {
                ExpandedWork::Direct(groups) => l.Dispatch(*groups, 1, 1),
                ExpandedWork::Indirect {
                    args, at, commands, ..
                } => {
                    l.ExecuteIndirect(&commands.dispatch, 1, *args, *at, None::<&ID3D12Resource>, 0);
                }
                ExpandedWork::PackedIndirect {
                    args: PackedArgs::New(args, ..),
                    at,
                    dispatch_sig,
                    ..
                } => {
                    l.ExecuteIndirect(*dispatch_sig, 1, args, *at, None::<&ID3D12Resource>, 0);
                }
                ExpandedWork::PackedIndirect {
                    args: PackedArgs::Existing(_),
                    ..
                } => return false,
            }
        }
        crate::barriers::mesh_scratch_barrier(list, scratch, true);
        let ready = self.prepare_for(list, false, true);
        if ready {
            let set_tri = self.host_topology != Some(4);
            unsafe {
                l.SetGraphicsRootShaderResourceView(m.srv, gpu);
                if set_tri {
                    l.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY(4));
                }
                match &work {
                    ExpandedWork::Direct(groups) => l.DrawInstanced(m.group_vertices, *groups, 0, 0),
                    ExpandedWork::Indirect {
                        args, at, commands, ..
                    } => l.ExecuteIndirect(
                        &commands.draw,
                        1,
                        *args,
                        *at + crate::mesh_batch::MESH_DRAW_OFFSET,
                        None::<&ID3D12Resource>,
                        0,
                    ),
                    ExpandedWork::PackedIndirect {
                        args: PackedArgs::New(args, ..),
                        at,
                        draw_sig,
                        ..
                    } => l.ExecuteIndirect(
                        *draw_sig,
                        1,
                        args,
                        *at + crate::mesh_batch::MESH_PACKED_DRAW_OFFSET,
                        None::<&ID3D12Resource>,
                        0,
                    ),
                    ExpandedWork::PackedIndirect {
                        args: PackedArgs::Existing(_),
                        ..
                    } => {}
                }
            }
            self.host_topology = Some(4);
            if self.topology_set {
                self.apply_topology(list);
            }
        }
        self.mark_scratch_read_by_vs(scratch);
        let _ = p;
        ready
    }

    fn ensure_scratch_writable(
        &mut self,
        list: &HostList,
        scratch: &ID3D12Resource,
        commands: Option<&MeshIndirect>,
    ) {
        let slot = commands.and_then(|c| c.slot_of(scratch));
        match self.mesh_pingpong.prepare_write(slot, pingpong_scratch_on()) {
            PingPongAction::Elide => {
                crate::barriers::smart_stats::PINGPONG_ELIDED
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            PingPongAction::EmitPair => {
                let cmds = commands.expect("group action requires MeshIndirect");
                crate::barriers::mesh_scratch_barrier_group(list, &cmds.scratches);
                crate::barriers::smart_stats::PINGPONG_EMITTED
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            PingPongAction::EmitSingle => {
                crate::barriers::mesh_scratch_barrier(list, scratch, false);
                crate::barriers::smart_stats::PINGPONG_EMITTED
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
        }
    }

    fn mark_scratch_read_by_vs(&mut self, scratch: &ID3D12Resource) {
        let slot = mesh_indirect().and_then(|c| c.slot_of(scratch));
        self.mesh_pingpong.mark_read_by_vs(slot);
    }
}

pub(super) fn pingpong_scratch_setting(value: Option<&str>) -> bool {
    !matches!(value.map(str::trim), Some("0"))
}

const MESH_ARENAS: usize = 4;

fn next_indirect_scratch(
    pingpong: &mut PingPongState,
    commands: &'static MeshIndirect,
) -> &'static ID3D12Resource {
    if pingpong_scratch_on() {
        let slot = pingpong.take_slot(commands.scratches.len());
        &commands.scratches[slot]
    } else {
        commands.next_scratch()
    }
}

fn pingpong_scratch_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        pingpong_scratch_setting(std::env::var("LARP_PINGPONG_SCRATCH").ok().as_deref())
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PingPongAction {
    Elide,
    EmitPair,
    EmitSingle,
}

/// Per-command-list 4-Arena rotating state for `MeshIndirect::scratches[0..4]`
/// (adapted from `vodka-legacy v0.9.2-a` 4-Arena pool): starts dirty on every
/// fresh/reset list, emits one batched 4-arena barrier on slot wrap, and elides
/// 75% of all `VS->CS` scratch barriers (`3 of every 4 batches`).
#[derive(Default, Clone, Copy, Debug)]
pub(super) struct PingPongState {
    clean: [bool; MESH_ARENAS],
    next: u8,
}

impl PingPongState {
    pub(super) fn reset(&mut self) {
        self.clean = [false; MESH_ARENAS];
        self.next = 0;
    }

    pub(super) fn take_slot(&mut self, arenas: usize) -> usize {
        let count = arenas.clamp(1, MESH_ARENAS);
        let s = (self.next as usize) % count;
        self.next = ((s + 1) % count) as u8;
        s
    }

    pub(super) fn prepare_write(&mut self, slot: Option<usize>, enabled: bool) -> PingPongAction {
        if !enabled {
            self.clean = [false; MESH_ARENAS];
            return PingPongAction::EmitSingle;
        }
        let Some(i) = slot.filter(|&i| i < MESH_ARENAS) else {
            return PingPongAction::EmitSingle;
        };
        if self.clean[i] {
            PingPongAction::Elide
        } else {
            // One batched barrier drains VS|CS for ALL rotating scratch arenas.
            self.clean = [true; MESH_ARENAS];
            PingPongAction::EmitPair
        }
    }

    pub(super) fn mark_read_by_vs(&mut self, slot: Option<usize>) {
        if let Some(i) = slot.filter(|&i| i < MESH_ARENAS) {
            self.clean[i] = false;
        }
    }
}
fn mesh_batch_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LARP_MESH_BATCH").is_none_or(|v| v != "0"))
}

fn mesh_indirect_slice_bytes(group_bytes: u32, capacity: u64) -> u64 {
    let target = (u64::from(group_bytes) * 256).max(2 << 20);
    target.min(capacity)
}

enum PackedArgs {
    Existing(u16),
    New(ID3D12Resource, u64, usize),
}

enum ExpandedWork<'a> {
    Direct(u32),
    Indirect {
        args: &'a ID3D12Resource,
        at: u64,
        commands: &'a MeshIndirect,
        slice_bytes: u64,
    },
    PackedIndirect {
        args: PackedArgs,
        at: u64,
        scratch: Option<ID3D12Resource>,
        dispatch_sig: &'a ID3D12CommandSignature,
        draw_sig: &'a ID3D12CommandSignature,
        est: u64,
    },
}

struct PendingPackedDispatch {
    pipeline: usize,
    quad_mask: Option<u64>,
    root_raw: usize,
    heaps: [usize; 2],
    cs_roots_mask: u64,
    cs_tables_mask: u64,
    ps_roots_start: u32,
    ps_roots_len: u16,
    ps_tables_start: u32,
    ps_tables_len: u16,
    args_idx: u16,
    at: u64,
    count: u32,
    dispatch_sig: ID3D12CommandSignature,
}

#[derive(Clone, Copy)]
enum PendingRasterWork {
    Direct(u32),
    Indirect {
        args_idx: u16,
        at: u64,
    },
    PackedIndirect {
        args_idx: u16,
        at: u64,
        count: u32,
    },
}

struct PendingMeshDraw {
    pipeline: usize,
    quad_mask: Option<u64>,
    roots_start: u32,
    roots_len: u16,
    roots_mask: u64,
    tables_start: u32,
    tables_len: u16,
    tables_mask: u64,
    heaps: [usize; 2],
    stencil: Option<u32>,
    blend: Option<[f32; 4]>,
    depth_bounds: Option<[f32; 2]>,
    topology: u32,
    topology_set: bool,
    trivial_raster: bool,
    #[allow(dead_code)]
    srv_slot: u32,
    #[allow(dead_code)]
    group_vertices: u32,
    scratch_gpu: u64,
    work: PendingRasterWork,
}

// One empty set per recording thread. Never retain live command signatures,
// descriptor snapshots or resources across batches.
#[derive(Default)]
struct BatchBuffers {
    args_bufs: Vec<ArgsBuf>,
    roots: Vec<(u8, Root)>,
    tables: Vec<(u8, u64, Described, u64)>,
    cs_roots: Vec<(u8, Root)>,
    cs_tables: Vec<(u8, u64, Described, u64)>,
    pending: Vec<PendingMeshDraw>,
    replay: Vec<Root>,
    transient_built: crate::host::FastMap<(u8, u64), Box<Built>>,
    transient_pool: Vec<Box<Built>>,
}

thread_local! {
    static SPARE_BATCH: std::cell::Cell<Option<BatchBuffers>> = const { std::cell::Cell::new(None) };
}

impl BatchBuffers {
    fn take() -> Self {
        SPARE_BATCH.with(|slot| slot.take()).unwrap_or_default()
    }

    fn from_batch(mut batch: MeshBatch, replay: Vec<Root>) -> Self {
        for (_, built) in batch.transient_built.drain() {
            recycle_built_into(&mut batch.transient_pool, built);
        }
        Self {
            args_bufs: batch.args_bufs,
            roots: batch.roots,
            tables: batch.table_meta,
            cs_roots: batch.cs_roots,
            cs_tables: batch.cs_table_meta,
            pending: batch.pending,
            replay,
            transient_built: batch.transient_built,
            transient_pool: batch.transient_pool,
        }
    }

    fn recycle(mut self) {
        self.args_bufs.clear();
        self.roots.clear();
        self.tables.clear();
        self.cs_roots.clear();
        self.cs_tables.clear();
        self.pending.clear();
        self.replay.clear();
        for (_, mut built) in self.transient_built.drain() {
            if self.transient_pool.len() < MAX_TRANSIENT_POOL_ITEMS {
                built.reuse();
                self.transient_pool.push(built);
            }
        }
        let mut pool_bytes = 0usize;
        self.transient_pool.retain(|b| {
            let sz = b.retained_bytes();
            if pool_bytes + sz <= MAX_TRANSIENT_POOL_BYTES {
                pool_bytes += sz;
                true
            } else {
                false
            }
        });
        let bytes = self.args_bufs.capacity() * size_of::<ArgsBuf>()
            + self.roots.capacity() * size_of::<(u8, Root)>()
            + self.tables.capacity() * size_of::<(u8, u64, Described, u64)>()
            + self.cs_roots.capacity() * size_of::<(u8, Root)>()
            + self.cs_tables.capacity() * size_of::<(u8, u64, Described, u64)>()
            + self.pending.capacity() * size_of::<PendingMeshDraw>()
            + self.replay.capacity() * size_of::<Root>();
        if bytes <= 128 * 1024 {
            SPARE_BATCH.with(|slot| slot.set(Some(self)));
        }
    }
}

#[test]
fn empty_batch_storage_is_bounded_and_reused() {
    let mut storage = BatchBuffers::take();
    storage.tables.push((0, 123, Described::None, 0));
    let addr = storage.tables.as_ptr();
    storage.recycle();
    let mut reused = BatchBuffers::take();
    assert_eq!(addr, reused.tables.as_ptr());
    assert!(reused.tables.is_empty());
    reused.tables.reserve(131073 / size_of::<(u8, u64, Described, u64)>() + 1);
    reused.recycle();
    assert_eq!(BatchBuffers::take().tables.capacity(), 0);
}

#[test]
fn pingpong_scratch_elides_even_batch_barriers_and_preserves_hazards() {
    assert!(pingpong_scratch_setting(None));
    assert!(pingpong_scratch_setting(Some("1")));
    assert!(!pingpong_scratch_setting(Some("0")));
    assert!(!pingpong_scratch_setting(Some(" 0 ")));

    let mut pp = PingPongState::default();
    // Fresh list starts dirty: Batch 1 (slot 0) emits group barrier draining all 4 arenas.
    let s0 = pp.take_slot(4);
    assert_eq!(s0, 0);
    assert_eq!(pp.prepare_write(Some(s0), true), PingPongAction::EmitPair);
    pp.mark_read_by_vs(Some(s0));

    // Batches 2, 3, 4 rotate to clean arenas 1, 2, 3 -> 75% of VS->CS barriers elided!
    for expected in [1usize, 2, 3] {
        let s = pp.take_slot(4);
        assert_eq!(s, expected);
        assert_eq!(pp.prepare_write(Some(s), true), PingPongAction::Elide);
        pp.mark_read_by_vs(Some(s));
    }

    // Batch 5 wraps back to dirty arena 0: emits group barrier draining all 4 arenas.
    let s4 = pp.take_slot(4);
    assert_eq!(s4, 0);
    assert_eq!(pp.prepare_write(Some(s4), true), PingPongAction::EmitPair);
    pp.mark_read_by_vs(Some(s4));

    // Reusing the SAME dirty slot 0 NEVER elides.
    assert_eq!(pp.prepare_write(Some(0), true), PingPongAction::EmitPair);
    pp.mark_read_by_vs(Some(0));

    // Non-arena buffer always emits single barrier.
    assert_eq!(pp.prepare_write(None, true), PingPongAction::EmitSingle);

    // Resetting for a new list forces a fresh group barrier before first write.
    pp.reset();
    assert_eq!(pp.prepare_write(Some(1), true), PingPongAction::EmitPair);

    // Kill-switch disabled always emits single barrier.
    assert_eq!(pp.prepare_write(Some(0), false), PingPongAction::EmitSingle);
    assert_eq!(pp.prepare_write(Some(1), false), PingPongAction::EmitSingle);
}

pub(super) struct MeshBatch {
    scratch: ID3D12Resource,
    scratch_gpu: u64,
    capacity: u64,
    /// Upward estimate cursor for GPU-packed indirect draws (`0..packed_cursor`).
    packed_cursor: u64,
    /// Downward exact allocator for CPU-sized Direct/Indirect draws (`direct_bottom..capacity`).
    direct_bottom: u64,
    /// True once at least one PackedIndirect draw is in this batch.
    has_packed: bool,
    packed_dispatch: Option<PendingPackedDispatch>,
    args_bufs: Vec<ArgsBuf>,
    replay: Vec<Root>,
    roots: Vec<(u8, Root)>,
    table_meta: Vec<(u8, u64, Described, u64)>,
    cs_roots: Vec<(u8, Root)>,
    cs_table_meta: Vec<(u8, u64, Described, u64)>,
    pending: Vec<PendingMeshDraw>,
    transient_built: crate::host::FastMap<(u8, u64), Box<Built>>,
    transient_pool: Vec<Box<Built>>,
}

// SAFETY: D3D12 objects held in MeshBatch are free-threaded.
unsafe impl Send for MeshBatch {}

impl MeshBatch {
    pub(super) fn invalidate_transient(&mut self, slot: u8, table: u64) {
        if let Some(old) = self.transient_built.remove(&(slot, table)) {
            recycle_built_into(&mut self.transient_pool, old);
        }
    }

    fn flush_packed_dispatch(&mut self, l: &ID3D12GraphicsCommandList) {
        if let Some(pd) = self.packed_dispatch.take() {
            let entry = &self.args_bufs[usize::from(pd.args_idx)];
            let count_off = if pd.count >= 2
                && crate::mesh_batch::compact_zero_on()
                && entry.table_ptr != 0
                && pd.at >= entry.dst_base
                && (pd.at - entry.dst_base).is_multiple_of(u64::from(crate::mesh_batch::SLOT))
            {
                let start = ((pd.at - entry.dst_base) / u64::from(crate::mesh_batch::SLOT)) as u32;
                // SAFETY: `entry.table_ptr` belongs to the open command list before `Close()`.
                unsafe {
                    crate::mesh_batch::mark_compact_run(
                        entry.table_ptr,
                        entry.dst_base,
                        start,
                        pd.count,
                        false,
                    )
                }
            } else {
                None
            };
            // SAFETY: open command list with `self.scratch` UAV barrier completed and compute state bound.
            unsafe {
                l.ExecuteIndirect(
                    &pd.dispatch_sig,
                    pd.count,
                    &entry.res,
                    pd.at,
                    count_off.map(|_| &entry.res),
                    count_off.unwrap_or(0),
                );
            }
        }
    }
}

struct MeshIndirect {
    scratches: Vec<ID3D12Resource>,
    turn: std::sync::atomic::AtomicUsize,
    bytes: u64,
    dispatch: ID3D12CommandSignature,
    draw: ID3D12CommandSignature,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for MeshIndirect {}
unsafe impl Sync for MeshIndirect {}

impl MeshIndirect {
    fn next_scratch(&self) -> &ID3D12Resource {
        let i = self.turn.fetch_add(1, Ordering::Relaxed) % self.scratches.len();
        &self.scratches[i]
    }

    fn slot_of(&self, scratch: &ID3D12Resource) -> Option<usize> {
        let raw = scratch.as_raw();
        self.scratches.iter().position(|s| s.as_raw() == raw)
    }
}

fn direct_mesh_scratch(bytes: u64) -> Option<&'static ID3D12Resource> {
    const RING_BYTES: u64 = 4 << 20;
    const SLOTS: usize = 4;
    if bytes > RING_BYTES {
        return None;
    }
    static SLOTS_BUF: [std::sync::OnceLock<Option<ID3D12Resource>>; SLOTS] =
        [const { std::sync::OnceLock::new() }; SLOTS];
    static TURN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let slot = TURN.fetch_add(1, Ordering::Relaxed) & (SLOTS - 1);
    SLOTS_BUF[slot]
        .get_or_init(|| {
            let b = crate::host::host()?.uav_buffer(crate::hostmem::Pool::Bind, RING_BYTES)?;
            crate::host::name(&b, || format!("expanded direct mesh ring {slot}"));
            Some(b)
        })
        .as_ref()
}

fn mesh_indirect() -> Option<&'static MeshIndirect> {
    static MADE: std::sync::OnceLock<Option<MeshIndirect>> = std::sync::OnceLock::new();
    MADE.get_or_init(|| {
        let dispatch = host_signature_cloned(2, 12)?;
        let draw = host_signature_cloned(0, 16)?;
        let arenas = std::env::var("LARP_MESH_ARENAS")
            .ok()
            .and_then(|s| s.trim().parse::<usize>().ok())
            .map(|n| if n <= 2 { 2 } else { MESH_ARENAS })
            .unwrap_or(MESH_ARENAS);
        let mb = std::env::var("LARP_MESH_EXPANSION_MB")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(256)
            .clamp(4, 1024);
        let per_mb = (mb / arenas as u64).max(1);
        let bytes = per_mb << 20;
        let host = crate::host::host()?;
        let mut scratches = Vec::with_capacity(arenas);
        for i in 0..arenas {
            let s = host.uav_buffer(crate::hostmem::Pool::Bind, bytes)?;
            crate::host::name(&s, || format!("expanded indirect mesh arena {i} ({per_mb} MiB)"));
            scratches.push(s);
        }
        tracing::info!(arenas, per_mb, total_mb = per_mb * arenas as u64, "mesh_indirect: initialized rotating mesh scratch arenas");
        Some(MeshIndirect {
            scratches,
            turn: std::sync::atomic::AtomicUsize::new(0),
            bytes,
            dispatch,
            draw,
        })
    })
    .as_ref()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ShadowMeshPolicy {
    skip_all: bool,
    keep_near: Option<u32>,
    skip_1536: bool,
    temporal: bool,
}

impl ShadowMeshPolicy {
    const KEEP_ALL: Self = Self {
        skip_all: false,
        keep_near: None,
        skip_1536: false,
        temporal: false,
    };

    fn from_mode(mode: crate::shadow_rendering::Mode) -> Self {
        use crate::shadow_rendering::Mode;
        match mode {
            Mode::All => Self::KEEP_ALL,
            Mode::Near => Self {
                skip_all: false,
                keep_near: Some(2),
                skip_1536: false,
                temporal: false,
            },
            Mode::Close => Self {
                skip_all: false,
                keep_near: Some(1),
                skip_1536: true,
                temporal: false,
            },
            Mode::Off => Self {
                skip_all: true,
                keep_near: None,
                skip_1536: false,
                temporal: false,
            },
            Mode::Temporal => Self {
                skip_all: false,
                keep_near: None,
                skip_1536: false,
                temporal: true,
            },
        }
    }

    fn active(self) -> bool {
        self.skip_all || self.keep_near.is_some() || self.skip_1536 || self.temporal
    }

    fn should_skip(self, tex_w: u32, tex_h: u32, array_size: u32, tile: u32, cascade_idx: u32) -> bool {
        if self.skip_all {
            return true;
        }
        if self.skip_1536 && tex_w == 1536 && tex_h == 1536 {
            return true;
        }
        // Matches all sun cascade layouts (including 512x512x4 / 256x256x4 /
        // 512x2048 / 1024x1024 2x2 when sun_shadow_tile_cap=512), while
        // excluding 6-slice local-light cube maps.
        crate::shadow_rendering::is_sun_cascade_atlas(tex_w, tex_h, array_size, tile)
            && self.keep_near.is_some_and(|keep| cascade_idx >= keep)
    }
}

fn parse_shadow_mesh_policy(raw: &str) -> ShadowMeshPolicy {
    let mut policy = ShadowMeshPolicy::KEEP_ALL;
    for part in raw
        .split(',')
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
    {
        match part.as_str() {
            "0" | "off" | "false" | "none" => return ShadowMeshPolicy::KEEP_ALL,
            "1" | "all" | "true" | "on" => policy.skip_all = true,
            "far" | "near" | "smart" => policy.keep_near = Some(2),
            "pascal" => {
                policy.keep_near = Some(1);
                policy.skip_1536 = true;
            }
            "temporal" => policy.temporal = true,
            "no1536" | "cut1536" => policy.skip_1536 = true,
            _ => {
                if let Some(n) = part
                    .strip_prefix("keep=")
                    .or_else(|| part.strip_prefix("near="))
                    .and_then(|s| s.parse::<u32>().ok())
                {
                    if n == 0 {
                        policy.skip_all = true;
                    } else {
                        policy.keep_near = Some(n);
                    }
                }
            }
        }
    }
    policy
}

#[cfg(test)]
mod hybrid6_tests {
    use super::*;

    #[test]
    fn copy_standing_from_preserves_standing_fields_and_clears_records() {
        let mut src = Built::default();
        src.made = true;
        src.part = 7;
        src.list = 42;
        src.live = 99;
        src.heap = 0x1234;
        src.writes = 5;
        src.counts = Counts {
            moved: 1,
            buffers: 2,
            textures: 3,
            objects: 4,
        };
        src.count = 16;
        src.owed = 2;
        src.lasts_mask = 0x05;
        src.chunk = 0xCAFE;
        src.offset = 0x200;
        src.prior = true;
        src.layout = 0xBEEF;
        src.entries = vec![1, 2, 3, 4];
        src.owing = vec![0b1010];
        src.at = vec![1, 2, 0, 3];
        src.words = vec![10, 20, 30, 40];
        src.bytes = vec![2];
        src.records = vec![[1, 2, 3, 4]; 4];
        src.before = vec![9, 9];
        src.found = vec![1];

        let mut dst = Built::default();
        dst.records = vec![[9, 9, 9, 9]];
        dst.copy_standing_from(&src);

        assert!(dst.made);
        assert!(!dst.prior);
        assert_eq!(dst.part, 7);
        assert_eq!(dst.list, 42);
        assert_eq!(dst.live, 99);
        assert_eq!(dst.heap, 0x1234);
        assert_eq!(dst.writes, 5);
        assert!(dst.counts == src.counts);
        assert_eq!(dst.count, 16);
        assert_eq!(dst.owed, 2);
        assert_eq!(dst.lasts_mask, 0x05);
        assert_eq!(dst.chunk, 0xCAFE);
        assert_eq!(dst.offset, 0x200);
        assert_eq!(dst.layout, 0xBEEF);
        assert_eq!(dst.entries, src.entries);
        assert_eq!(dst.owing, src.owing);
        assert_eq!(dst.at, src.at);
        assert_eq!(dst.words, src.words);
        assert_eq!(dst.bytes, src.bytes);
        assert!(dst.records.is_empty());
        assert!(dst.before.is_empty());
        assert!(dst.found.is_empty());
        // Source remains completely untouched for compute-phase `from_before` carry.
        assert_eq!(src.records.len(), 4);
    }

    #[test]
    fn batch_buffers_recycle_transient_pool_bounded() {
        let mut bufs = BatchBuffers::take();
        for i in 0..200u64 {
            let mut b = Box::new(Built::default());
            b.made = true;
            b.words = vec![i as u32; 32];
            bufs.transient_built.insert((0, 0x1000 + i * 32), b);
        }
        bufs.recycle();
        let reused = BatchBuffers::take();
        assert!(reused.transient_built.is_empty());
        assert!(reused.transient_pool.len() <= MAX_TRANSIENT_POOL_ITEMS);
        assert!(!reused.transient_pool.is_empty());
        assert!(reused.transient_pool.iter().all(|b| !b.made && b.words.is_empty()));
        reused.recycle();
    }

    #[test]
    fn shadow_mesh_policy_maps_all_live_modes() {
        use crate::shadow_rendering::Mode;
        assert!(!ShadowMeshPolicy::from_mode(Mode::All).active());
        let near = ShadowMeshPolicy::from_mode(Mode::Near);
        assert!(!near.should_skip(512, 512, 4, 512, 1));
        assert!(near.should_skip(512, 512, 4, 512, 2));
        assert!(!near.should_skip(1536, 1536, 1, 512, 0));
        let close = ShadowMeshPolicy::from_mode(Mode::Close);
        assert!(!close.should_skip(512, 512, 4, 512, 0));
        assert!(close.should_skip(512, 512, 4, 512, 1));
        assert!(close.should_skip(1536, 1536, 1, 512, 0));
        let off = ShadowMeshPolicy::from_mode(Mode::Off);
        assert!(off.should_skip(512, 512, 4, 512, 0));
    }

    #[test]
    fn bench_transient_built_stash_and_swap() {
        // Release-mode microbenchmark proving stash + O(1) swap cost (~50-120 ns/draw)
        // vs rebuilding a 32-entry descriptor table from scratch.
        let mut src = Built::default();
        src.made = true;
        src.part = 1;
        src.list = 10;
        src.live = 20;
        src.heap = 1;
        src.count = 32;
        src.layout = 0xABCD;
        src.entries = (0..32u32).collect();
        src.owing = vec![0];
        src.at = (1..=32u16).collect();
        src.words = (0..32u32).map(|x| x * 7).collect();
        src.bytes = vec![3, 7];

        let mut bufs = BatchBuffers::take();
        // Pre-warm pool with 64 boxes.
        for _ in 0..64 {
            let mut b = Box::new(Built::default());
            b.copy_standing_from(&src);
            b.reuse();
            bufs.transient_pool.push(b);
        }

        let iters = 2000usize;
        let draws_per_batch = 64usize;
        let t0 = std::time::Instant::now();
        let mut checksum = 0u64;
        for _ in 0..iters {
            for d in 0..draws_per_batch {
                let key = (0u8, 0x10000 + d as u64 * 1024);
                let mut copy = bufs.transient_pool.pop().unwrap_or_default();
                copy.copy_standing_from(&src);
                bufs.transient_built.insert(key, copy);
            }
            for d in 0..draws_per_batch {
                let key = (0u8, 0x10000 + d as u64 * 1024);
                if let Some(b) = bufs.transient_built.remove(&key) {
                    checksum = checksum.wrapping_add(u64::from(b.words[0]) + b.offset + u64::from(b.made));
                    let mut b = b;
                    b.reuse();
                    bufs.transient_pool.push(b);
                }
            }
        }
        let elapsed_ns = t0.elapsed().as_nanos() as f64;
        let ns_per_draw = elapsed_ns / (iters * draws_per_batch) as f64;
        assert_eq!(checksum, (iters * draws_per_batch) as u64);
        eprintln!(
            "BENCH transient_built stash+swap (32 entries, pooled): {:.1} ns/draw ({} draws)",
            ns_per_draw,
            iters * draws_per_batch
        );
        bufs.recycle();
    }
}


// Preserve the replay buffer's nested constant allocations across consecutive
// items. The live recording is separate (saved_graphics), never aliased here.
fn replay_roots(dst: &mut Vec<Root>, source: &[Root]) {
    dst.truncate(source.len());
    for (to, from) in dst.iter_mut().zip(source) {
        match (to,from) {
            (Root::Constants(a),Root::Constants(b)) => a.clone_from(b),
            (a,b) => *a = b.clone(),
        }
    }
    dst.extend_from_slice(&source[dst.len()..]);
}

#[test]
fn hybrid17_replay_preserves_constant_storage_and_restores_root_kinds() {
    let mut dst = vec![Root::Constants(vec![1,2,3,4]),Root::None];
    let Root::Constants(words) = &dst[0] else { unreachable!() };
    let address = words.as_ptr();
    let src = vec![Root::Constants(vec![4,3]),Root::Table(42),Root::View(44,8)];
    replay_roots(&mut dst,&src);
    assert_eq!(dst,src);
    let Root::Constants(words) = &dst[0] else { unreachable!() };
    assert_eq!(words.as_ptr(),address);
    replay_roots(&mut dst,&[Root::Table(23)]);
    assert_eq!(dst,vec![Root::Table(23)]);
    replay_roots(&mut dst,&[]);
    assert!(dst.is_empty());
}

#[test]
fn hybrid28_masked_roots_ignores_unmasked_slots_and_handles_oob() {
    let mut stored: Vec<(u8, Root)> = Vec::new();
    let g1 = vec![
        Root::Constants(vec![10, 20]),
        Root::Table(100),
        Root::View(200, 16),
    ];
    // Mask covers slots 0, 2, and out-of-bounds slot 5. Slot 1 is unmasked (e.g. MS-only).
    let mask = (1u64 << 0) | (1u64 << 2) | (1u64 << 5);
    let (start, len) = push_masked_roots_into(&mut stored, &g1, mask);
    assert_eq!(start, 0);
    assert_eq!(len, 3);
    assert_eq!(stored[0].0, 0);
    assert_eq!(stored[1].0, 2);
    assert_eq!(stored[2], (5, Root::None));

    // Changing unmasked slot 1 still matches!
    let mut g2 = g1.clone();
    g2[1] = Root::Table(999);
    assert!(masked_roots_eq(&stored, &g2, mask));

    // Changing masked slot 2 breaks equality.
    let mut g3 = g2.clone();
    g3[2] = Root::View(201, 16);
    assert!(!masked_roots_eq(&stored, &g3, mask));

    // Extending graphics so slot 5 becomes non-None breaks equality with stored Root::None.
    let mut g4 = g2.clone();
    g4.resize(6, Root::None);
    g4[5] = Root::Table(555);
    assert!(!masked_roots_eq(&stored, &g4, mask));
}

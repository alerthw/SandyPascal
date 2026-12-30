//! The water's mirror, steadier and as bright as before (the live switch
//! `water_calm`).
//!
//! The title sends one mirror ray a frame for each 2 x 2 pixels of water, and
//! its filter over time ([`PROGRAM`]) takes half of what that ray met at once.
//! Where a tree crown stands before the sky it is chance whether a ray meets a
//! leaf or goes through, so the mirrored crown jumps between dark and bright
//! as fast as frames come.
//!
//! A pass of ours, right after that filter and over the same tiles, makes the
//! pixels that had a ray in this frame once more: with the mean of the 3 x 3
//! rays around in the place of the one ray, as far as hits and misses mix
//! among them. What the picture held before is had back from what the title
//! wrote, which is half of that and half of the ray. So a pixel follows what
//! changes as fast as before, and where all the rays around met something (a
//! house, a wall) or none did (the sky) the title's own result stands.
//!
//! It runs on the title's own root signature with all the title's program had
//! bound, so nothing is bound for it. That is right only while the translation
//! binds what ours reads in the same places: [`bound_as_read`] looks, and
//! without it there is no pass. With the switch off nothing is recorded.
//!
//! The program is kept compiled beside its text, `water_calm.hlsl` says how it
//! is made: the layer compiles older shader models only while it runs, and
//! this one picks views from the heap as the translation does.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use larp_shader::{HwStage, RootType, emit::HostShader};
use windows::Win32::Graphics::Direct3D12::*;

use crate::host::HostList;
use crate::indirect::{PART, PART_BYTES};
use crate::live::{Live, on};
use crate::pipeline::host::{HostPipeline, Stage};

/// The program: the title's filter over time of the water's rays.
pub(crate) const PROGRAM: &str = "9a33a94e28209a2f";

static CODE: &[u8] = include_bytes!("water_calm.dxil");

/// The register of the title's constants, with the table's root slot and the
/// entry in it that the translation reads them from.
const CONSTANTS: (u8, u8, u32) = (128, 0, 129);
/// The same of the views ours reads, and their shapes: what scales the light,
/// the lens, the rays, how far they went, the waves, the exposure and the list
/// of tiles. A buffer read at fixed places is among them on NVIDIA's cards only
/// (`larp_shader`'s `constants_like_tables`).
const VIEWS: [(u8, u8, u32, u8); 7] =
    [(0, 0, 22, 11), (1, 1, 1, 11), (3, 1, 13, 2), (4, 1, 2, 2), (9, 1, 12, 2), (10, 0, 86, 2), (11, 1, 0, 10)];
/// The views ours finds through the table of root slot 1 alone, by their
/// entries: which blocks have no ray, and the written picture as colours and as
/// numbers. The translation has to find them there too.
const LISTED: [u32; 3] = [6, 16, 18];
/// The dwords of the user data ours reads: where that table begins, the first
/// group's number, and where raw buffers begin in their views.
const USER: [(u32, u8, RootType); 3] = [
    (5, 1, RootType::Table),
    (10, 0, RootType::Other(larp_shader::emit::USER_GROUP_BASE)),
    (11, 0, RootType::Other(larp_shader::emit::USER_PROMOTED_SRV_SHIFTS)),
];

/// Whether the translation binds what ours reads where ours reads it.
pub(crate) fn bound_as_read(host: &HostShader) -> bool {
    host.stage == HwStage::Cs
        && host.root_srvs.contains(&larp_shader::emit::SLOT_TABLES)
        && host.promoted_cbvs.contains(&CONSTANTS)
        && VIEWS.iter().all(|v| host.promoted_table_srvs.contains(v))
        && !host.promoted_table_srvs.iter().any(|v| v.1 == 1 && LISTED.contains(&v.2))
        && host.promoted_table_uavs.is_empty()
        && host.packed_shifts
        && USER.iter().all(|u| host.user_data.iter().any(|d| (d.index, d.slot, d.root) == *u))
}

/// Our pass on the root signature `root` of the pipeline of `stage`, where
/// that is the title's filter; `None` for every other program.
pub(crate) fn pipeline(stage: &Stage, root: &ID3D12RootSignature) -> Option<ID3D12PipelineState> {
    if !stage.shader.hash.eq_ignore_ascii_case(PROGRAM) {
        return None;
    }
    let translated = stage.translated();
    if stage.quad || stage.fallback || stage.lean || translated.replaced || !bound_as_read(&translated.host) {
        tracing::info!("the water's filter is not bound as ours reads it: water_calm does nothing");
        return None;
    }
    let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
        // SAFETY: a borrowed pointer the description never releases.
        pRootSignature: unsafe { std::mem::transmute_copy(root) },
        CS: D3D12_SHADER_BYTECODE { pShaderBytecode: CODE.as_ptr().cast(), BytecodeLength: CODE.len() },
        ..Default::default()
    };
    // SAFETY: the code and the root signature outlive the call.
    match unsafe { crate::host::host()?.device.CreateComputePipelineState::<ID3D12PipelineState>(&desc) } {
        Ok(pso) => {
            crate::host::name(&pso, || "larp: the water's mirror, steadier".to_owned());
            Some(pso)
        }
        Err(error) => {
            tracing::warn!(%error, "no pipeline for the water's mirror, steadier: water_calm does nothing");
            None
        }
    }
}

/// Passes recorded since the last line.
static PASSES: AtomicU64 = AtomicU64::new(0);

/// Our pass after a dispatch of `p`, if the switch asks for it.
pub(crate) fn wanted(p: &HostPipeline) -> Option<&ID3D12PipelineState> {
    let pass = p.calm.as_ref().filter(|_| on(Live::WaterCalm))?;
    PASSES.fetch_add(1, Relaxed);
    Some(pass)
}

/// Records our `pass` on `list` right after the title's dispatch, over the same
/// groups and with all the title's program had bound: the records in `records`
/// from `at` on, in as many `parts` as that one went (the root constant with
/// the first group's number, and how many parts). The pipeline bound is ours
/// afterwards.
pub(crate) fn record(
    list: &HostList,
    pass: &ID3D12PipelineState,
    signature: &ID3D12CommandSignature,
    records: &ID3D12Resource,
    at: u64,
    parts: Option<((u32, u32), u32)>,
) {
    crate::cardzones::own(list, "layer: the water's mirror, steadier (water_calm)");
    // One more dispatch in a row, where those are counted, and after what the title's wrote.
    crate::barriers::before_dispatch(list);
    let written = D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE_UAV, ..Default::default() };
    // SAFETY: an open list with everything set; `pass` was made on the bound root signature,
    // the title's dispatch keeps the records alive, and the barrier names no resource.
    unsafe {
        list.list.ResourceBarrier(&[written]);
        list.list.SetPipelineState(pass);
        let Some(((param, dword), count)) = parts else {
            list.list.ExecuteIndirect(signature, 1, records, at, None, 0);
            return;
        };
        for part in 0..count {
            list.list.SetComputeRoot32BitConstant(param, part * PART, dword);
            list.list.ExecuteIndirect(signature, 1, records, at + u64::from(part) * PART_BYTES, None, 0);
        }
        list.list.SetComputeRoot32BitConstant(param, 0, dword);
    }
}

/// The log's line every few seconds, while there is water and the switch is on.
pub(crate) fn line() {
    let passes = PASSES.swap(0, Relaxed);
    if passes != 0 {
        tracing::info!(passes, "the water's mirror, steadier (water_calm): passes since the last line");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Who changes the text has to compile it again, and to write down here of
    /// which text the compiled form is.
    #[test]
    fn the_compiled_form_is_of_this_text() {
        let text = include_str!("water_calm.hlsl").replace("\r\n", "\n");
        assert_eq!(&blake3::hash(text.as_bytes()).to_hex()[..16], MADE_OF);
        assert_eq!(&CODE[..4], b"DXBC");
        assert_eq!(CODE[4..20], larp_shader::emit::container_digest(CODE), "not signed");
        assert_eq!(u32::from_le_bytes(CODE[24..28].try_into().unwrap()) as usize, CODE.len());
    }

    const MADE_OF: &str = "6fac2273af4afe02";

    fn as_translated() -> HostShader {
        let user = |(index, slot, root)| larp_shader::emit::UserData { index, slot, root, dword: 0 };
        HostShader {
            stage: HwStage::Cs,
            dxil: Vec::new(),
            user_data: USER.into_iter().map(user).collect(),
            samplers: Vec::new(),
            static_samplers: Vec::new(),
            root_cbvs: Vec::new(),
            root_srvs: vec![larp_shader::emit::SLOT_TABLES],
            root_uavs: Vec::new(),
            root_indexed_views: Vec::new(),
            half_views: Vec::new(),
            half_accesses: 0,
            lds_meetings: [0; 2],
            constant_reads: Vec::new(),
            slot_views: Vec::new(),
            promoted_cbvs: vec![CONSTANTS],
            promoted_srvs: Vec::new(),
            promoted_table_srvs: VIEWS.to_vec(),
            promoted_bundle: 0,
            promoted_samplers: Vec::new(),
            promoted_table_uavs: Vec::new(),
            raw_uav_shift_base: 0,
            packed_shifts: true,
        }
    }

    #[test]
    fn a_program_bound_in_another_way_gets_no_pass() {
        assert!(bound_as_read(&as_translated()));
        for change in [
            (|h| h.promoted_table_srvs[1].2 += 1) as fn(&mut HostShader),
            |h| h.promoted_table_srvs[0].0 = 9,
            |h| h.promoted_table_srvs.clear(),
            |h| h.promoted_cbvs[0].0 = 129,
            |h| h.promoted_table_srvs[4].3 = 130,
            |h| h.promoted_table_srvs.push((5, 1, 6, 130)),
            |h| h.promoted_table_uavs.push((0, 1, 16, 2)),
            |h| h.packed_shifts = false,
            |h| h.user_data[0].slot = 0,
            |h| h.root_srvs.clear(),
            |h| h.user_data[1].root = RootType::Table,
            |h| h.stage = HwStage::Ps,
        ] {
            let mut other = as_translated();
            change(&mut other);
            assert!(!bound_as_read(&other));
        }
    }
}

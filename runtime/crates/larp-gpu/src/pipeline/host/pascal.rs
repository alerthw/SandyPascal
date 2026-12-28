use super::*;
use crate::pipeline::blobs;

pub(crate) struct MeshDraw {
    pub(crate) indirect_dispatch: Option<ID3D12CommandSignature>,
    pub(crate) indirect_draw: Option<ID3D12CommandSignature>,
    pub(crate) expansion: HostPipeline,
    pub(crate) uav: u32,
    pub(crate) srv: u32,
    pub(crate) group_bytes: u32,
    pub(crate) group_vertices: u32,
    /// True for depth/shadow-only expanded mesh pipelines (`pixel.is_none()` and no
    /// raster stages / GS): the raster root signature holds only `m.srv`, so replay
    /// can skip root/table snapshotting and full `State::bind` completely.
    pub(crate) trivial_raster: bool,
    /// Table slots shared between `expansion` (compute) and raster pixel stage `p`.
    /// Only slots in this mask need `Box<Built>` stashing across the compute -> raster boundary.
    pub(crate) ps_shared_table_mask: u64,
}

fn pipeline_root(
    host: &crate::host::Host,
    stages: &[(&Arc<Shader>, D3D12_SHADER_VISIBILITY, bool)],
    compute: bool,
    fallback: bool,
    kind: D3D12_ROOT_PARAMETER_TYPE,
    visibility: D3D12_SHADER_VISIBILITY,
) -> Option<(ID3D12RootSignature, Vec<u8>, Vec<Stage>, u32)> {
    let RootBindings {
        mut params,
        _ranges,
        samplers,
        places,
        bound,
    } = stage_bindings(host, stages, compute, fallback)?;
    let slot = params.len() as u32;
    params.push(D3D12_ROOT_PARAMETER1 {
        ParameterType: kind,
        Anonymous: D3D12_ROOT_PARAMETER1_0 {
            Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                ShaderRegister: u32::from(larp_shader::emit::SLOT_MESH_DATA),
                RegisterSpace: ROOT_CBV_SPACE,
                Flags: D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE,
            },
        },
        ShaderVisibility: visibility,
    });
    let has_pixel = stages
        .iter()
        .any(|&(_, visibility, _)| visibility == D3D12_SHADER_VISIBILITY_PIXEL);
    let flags = root_flags(compute, false, has_pixel, false, host.mesh_shaders());
    let (root, blob) = root_signature(&host.device, &params, &samplers, flags).ok()?;
    let mut blob = blob.to_vec();
    blob.extend(places);
    Some((root, blob, bound, slot))
}

pub(super) fn expanded(
    host: &crate::host::Host,
    mesh: &Arc<Shader>,
    pixel: Option<(&Arc<Shader>, bool)>,
    g: &GraphicsState,
    quad: bool,
    has_quad_stage: bool,
    fallback: bool,
) -> Result<HostPipeline, String> {
    use larp_shader::emit::SLOT_MESH_DATA;
    let original = &mesh
        .unreplaced_translated()
        .ok_or("mesh shader did not translate")?
        .host;
    let bindings_compatible = |m: &larp_shader::emit::MeshExpansion| {
        original.user_data == m.compute.user_data
            && original.static_samplers == m.compute.static_samplers
            && original.root_cbvs == m.compute.root_cbvs
            && original.root_srvs == m.compute.root_srvs
            && original.root_uavs.iter().copied().eq(m
                .compute
                .root_uavs
                .iter()
                .copied()
                .filter(|&slot| slot != SLOT_MESH_DATA))
    };
    if pixel.is_none()
        && let Ok(dm) = mesh.expanded_mesh_depth_only()
    {
        if bindings_compatible(dm) {
            return expanded_mesh_pipeline_with(
                host,
                mesh,
                pixel,
                g,
                quad,
                has_quad_stage,
                fallback,
                dm,
            );
        }
    }
    let m = mesh.expanded_mesh()?;
    if !bindings_compatible(m) {
        return Err("expanded compute changed the title's mesh bindings".into());
    }
    expanded_mesh_pipeline_with(host, mesh, pixel, g, quad, has_quad_stage, fallback, m)
}

fn expanded_mesh_pipeline_with(
    host: &crate::host::Host,
    mesh: &Arc<Shader>,
    pixel: Option<(&Arc<Shader>, bool)>,
    g: &GraphicsState,
    quad: bool,
    has_quad_stage: bool,
    fallback: bool,
    m: &larp_shader::emit::MeshExpansion,
) -> Result<HostPipeline, String> {
    use larp_shader::emit::{needs_barycentrics, triangle_inputs_gs};
    let ps_dxil = match pixel {
        Some((ps, pquad)) => {
            let t =
                translation(ps, pquad, fallback).ok_or("mesh pixel shader did not translate")?;
            let bytes = ps
                .dxil_bytes(pquad, fallback)
                .ok_or("mesh pixel shader DXIL unavailable")?;
            if t.replaced && host.triangle_inputs() && needs_barycentrics(&bytes) {
                return Err("pixel replacement needs native barycentrics".into());
            }
            Some(bytes)
        }
        None => None,
    };
    let ps_bytes: &[u8] = ps_dxil.as_deref().unwrap_or(&[]);
    let (ps_bytes, gs_bytes) = if host.triangle_inputs() && needs_barycentrics(ps_bytes) {
        if !matches!(pixel, Some((_, false))) {
            return Err(
                "quad mask barycentric variant skipped on Pascal (uses base pipeline)".into(),
            );
        }
        let ps = pixel.ok_or("no pixel shader")?.0.triangle_pixel()?;
        let gs = triangle_inputs_gs(&m.vertex.dxil, ps)
            .map_err(|e| e.to_string())?
            .ok_or("mesh pixel shader did not declare its corner inputs")?;
        (ps, Some(gs))
    } else {
        (ps_bytes, None)
    };
    let bytecode = |bytes: &[u8]| {
        if bytes.is_empty() {
            D3D12_SHADER_BYTECODE::default()
        } else {
            D3D12_SHADER_BYTECODE {
                pShaderBytecode: bytes.as_ptr().cast(),
                BytecodeLength: bytes.len(),
            }
        }
    };
    let compute_stages = [(mesh, D3D12_SHADER_VISIBILITY_ALL, false)];
    let (cs_root, cs_blob, cs_stages, uav) = pipeline_root(
        host,
        &compute_stages,
        true,
        true,
        D3D12_ROOT_PARAMETER_TYPE_UAV,
        D3D12_SHADER_VISIBILITY_ALL,
    )
    .ok_or("mesh expansion compute root refused")?;
    let cs_desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
        // SAFETY: borrowed root retained until PSO creation returns.
        pRootSignature: unsafe { std::mem::transmute_copy(&cs_root) },
        CS: bytecode(&m.compute.dxil),
        ..Default::default()
    };
    let cs_key = blobs::name("expanded mesh compute", &cs_blob, &[&m.compute.dxil], "");
    let cs = blobs::pipeline(&cs_key, "compute", |cached| unsafe {
        host.device
            .CreateComputePipelineState(&*with_cached(&cs_desc, cached, |d, c| d.CachedPSO = c))
    })
    .map_err(|e| e.to_string())?;
    crate::host::name(&cs, || format!("expand {mesh:?}"));

    let raster_stages: Vec<_> = pixel
        .into_iter()
        .map(|(p, pquad)| (p, D3D12_SHADER_VISIBILITY_PIXEL, pquad))
        .collect();
    let (root, root_blob, stages, srv) = pipeline_root(
        host,
        &raster_stages,
        false,
        fallback,
        D3D12_ROOT_PARAMETER_TYPE_SRV,
        D3D12_SHADER_VISIBILITY_VERTEX,
    )
    .ok_or("mesh expansion graphics root refused")?;
    let sample_mask = if quad { u32::MAX } else { g.sample_mask };
    let state = if quad {
        format!("{} quad mask", g.describe())
    } else {
        g.describe().to_owned()
    };
    let depth_bounds = g.depth_bounds && host.depth_bounds();
    let desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
        // SAFETY: borrowed root retained until PSO creation returns.
        pRootSignature: unsafe { std::mem::transmute_copy(&root) },
        VS: bytecode(&m.vertex.dxil),
        PS: bytecode(ps_bytes),
        GS: gs_bytes
            .as_deref()
            .map_or(D3D12_SHADER_BYTECODE::default(), bytecode),
        BlendState: host_blend(&g.blend, &g.targets),
        SampleMask: sample_mask,
        RasterizerState: g.rasterizer,
        DepthStencilState: g.depth,
        InputLayout: D3D12_INPUT_LAYOUT_DESC::default(),
        IBStripCutValue: D3D12_INDEX_BUFFER_STRIP_CUT_VALUE_DISABLED,
        PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
        NumRenderTargets: g.targets.NumRenderTargets,
        RTVFormats: g.targets.RTFormats,
        DSVFormat: g.depth_format,
        SampleDesc: g.samples,
        ..Default::default()
    };
    let name = blobs::name(
        "expanded mesh graphics",
        &root_blob,
        &[&m.vertex.dxil, ps_bytes, gs_bytes.as_deref().unwrap_or(&[])],
        &state,
    );
    let made = if depth_bounds {
        graphics_depth_bounds_pipeline(&host.device, &root, &desc, g.depth1(), &name)
    } else {
        blobs::pipeline(&name, "graphics", |cached| unsafe {
            host.device
                .CreateGraphicsPipelineState(&*with_cached(&desc, cached, |d, c| d.CachedPSO = c))
        })
    };
    let pso = made.map_err(|e| e.to_string())?;
    let label = format!("expanded {mesh:?} {:?}", pixel.map(|(p, _)| p));
    crate::host::name(&pso, || label.clone());
    tracing::debug!(
        ?mesh,
        group_bytes = m.bytes_per_group,
        "host expanded mesh pipeline made"
    );
    let (indirect_dispatch, indirect_draw) =
        mesh_indirect_signatures(&host.device, &cs_root, uav, &root, srv);
    let (cs_writes_buffers, cs_stores_buffers, cs_rr_view, cs_rr_hit_distance) = precompute_stage_flags(&cs_stages);
    let (cs_root_mask, cs_table_mask) = precompute_stage_masks(&cs_stages);
    let expansion = HostPipeline {
        compute: true,
        mesh: false,
        pso_unk: cs.cast().ok(),
        root_unk: cs_root.cast().ok(),
        pso: cs,
        root: cs_root,
        stages: cs_stages,
        slots: 0,
        inputs: Arc::from([]),
        input_ranges: [(0, 0); 32],
        rects: RectMode::None,
        group_base: None,
        triangle_inputs: false,
        writes_buffers: cs_writes_buffers,
        stores_buffers: cs_stores_buffers,
        rr_view: cs_rr_view,
        rr_hit_distance: cs_rr_hit_distance,
        used_root_mask: cs_root_mask,
        used_table_mask: cs_table_mask,
        corner_vertices: std::sync::atomic::AtomicU32::new(0),
        first_bind: super::FirstBind::default(),
        merged_table_bits: Vec::new(),
        mesh_draw: None,
        name: format!("expand {mesh:?}").into(),
        state: String::new(),
        samples: 1,
        sample_mask: u32::MAX,
        quad_stage: false,
        card_name: std::sync::OnceLock::new(),
    };
    let trivial_raster = pixel.is_none() && stages.is_empty() && gs_bytes.is_none();
    let (writes_buffers, stores_buffers, rr_view, rr_hit_distance) = precompute_stage_flags(&stages);
    let (ps_root_mask, ps_table_mask) = precompute_stage_masks(&stages);
    let ps_shared_table_mask = ps_table_mask & cs_table_mask;
    Ok(HostPipeline {
        compute: false,
        mesh: true,
        pso_unk: pso.cast().ok(),
        root_unk: root.cast().ok(),
        pso,
        root,
        stages,
        slots: 0,
        inputs: Arc::from([]),
        input_ranges: [(0, 0); 32],
        rects: RectMode::None,
        group_base: None,
        triangle_inputs: gs_bytes.is_some(),
        writes_buffers,
        stores_buffers,
        rr_view,
        rr_hit_distance,
        used_root_mask: ps_root_mask,
        merged_table_bits: Vec::new(),
        used_table_mask: ps_table_mask,
        corner_vertices: std::sync::atomic::AtomicU32::new(0),
        first_bind: super::FirstBind::default(),
        mesh_draw: Some(Box::new(MeshDraw {
            indirect_dispatch,
            indirect_draw,
            expansion,
            uav,
            srv,
            group_bytes: m.bytes_per_group,
            group_vertices: m.vertices_per_group,
            trivial_raster,
            ps_shared_table_mask,
        })),
        name: label.into(),
        state,
        samples: g.samples.Count.max(1),
        sample_mask: g.sample_mask,
        quad_stage: has_quad_stage,
        card_name: std::sync::OnceLock::new(),
    })
}

fn mesh_indirect_signatures(
    device: &ID3D12Device,
    cs_root: &ID3D12RootSignature,
    uav: u32,
    gfx_root: &ID3D12RootSignature,
    srv: u32,
) -> (
    Option<ID3D12CommandSignature>,
    Option<ID3D12CommandSignature>,
) {
    let dispatch_args = [
        D3D12_INDIRECT_ARGUMENT_DESC {
            Type: D3D12_INDIRECT_ARGUMENT_TYPE_UNORDERED_ACCESS_VIEW,
            Anonymous: D3D12_INDIRECT_ARGUMENT_DESC_0 {
                UnorderedAccessView: D3D12_INDIRECT_ARGUMENT_DESC_0_4 {
                    RootParameterIndex: uav,
                },
            },
        },
        D3D12_INDIRECT_ARGUMENT_DESC {
            Type: D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH,
            ..Default::default()
        },
    ];
    let dispatch_desc = D3D12_COMMAND_SIGNATURE_DESC {
        ByteStride: crate::mesh_batch::SLOT,
        NumArgumentDescs: dispatch_args.len() as u32,
        pArgumentDescs: dispatch_args.as_ptr(),
        NodeMask: 0,
    };
    let mut dispatch = None;
    // SAFETY: valid descriptors matching `cs_root`.
    if let Err(error) =
        unsafe { device.CreateCommandSignature(&dispatch_desc, Some(cs_root), &mut dispatch) }
    {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(
            || tracing::warn!(%error, uav, "packed mesh dispatch command signature refused"),
        );
    }
    let draw_args = [
        D3D12_INDIRECT_ARGUMENT_DESC {
            Type: D3D12_INDIRECT_ARGUMENT_TYPE_SHADER_RESOURCE_VIEW,
            Anonymous: D3D12_INDIRECT_ARGUMENT_DESC_0 {
                ShaderResourceView: D3D12_INDIRECT_ARGUMENT_DESC_0_3 {
                    RootParameterIndex: srv,
                },
            },
        },
        D3D12_INDIRECT_ARGUMENT_DESC {
            Type: D3D12_INDIRECT_ARGUMENT_TYPE_DRAW,
            ..Default::default()
        },
    ];
    let draw_desc = D3D12_COMMAND_SIGNATURE_DESC {
        ByteStride: crate::mesh_batch::SLOT,
        NumArgumentDescs: draw_args.len() as u32,
        pArgumentDescs: draw_args.as_ptr(),
        NodeMask: 0,
    };
    let mut draw = None;
    // SAFETY: valid descriptors matching `gfx_root`.
    if let Err(error) =
        unsafe { device.CreateCommandSignature(&draw_desc, Some(gfx_root), &mut draw) }
    {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(
            || tracing::warn!(%error, srv, "packed mesh draw command signature refused"),
        );
    }
    (dispatch, draw)
}

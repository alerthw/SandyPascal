use super::*;
use crate::testcard::Card;

/// Only an 8-bit picture with every rule on is the usual case.
#[test]
fn the_usual_case_has_a_program_of_its_own() {
    let rgba = DXGI_FORMAT_R8G8B8A8_UNORM;
    for flags in [0, F_DEPTH_INVERTED, F_SHOW_B, F_DEPTH_INVERTED | F_SHOW_B | F_MVFLIP] {
        assert_eq!(resolve_program(true, rgba, flags), PLAIN);
        assert_eq!(resolve_program(true, DXGI_FORMAT_B8G8R8A8_TYPELESS, flags), PLAIN);
        assert_eq!(resolve_program(false, rgba, flags), RESOLVE, "with the switch off");
        for format in [DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM_SRGB] {
            assert_eq!(resolve_program(true, format, flags), RESOLVE, "format {}", format.0);
        }
    }
    for flags in [F_HDR, 8, 16, 32, 64, 128, 0x8000_0000, F_DEPTH_INVERTED | 64] {
        assert_eq!(resolve_program(true, rgba, flags), RESOLVE, "flags {flags:#x}");
    }
}

#[test]
fn every_program_compiles() {
    for program in 0..=PLAIN {
        crate::host::compile(&source(program), windows::core::s!("main"), windows::core::s!("cs_5_1")).unwrap();
    }
    assert!(source(PLAIN).starts_with("#define PASS 6\n#define PLAIN\n") && !source(RESOLVE).contains("#define PLAIN\n"));
}

/// Made-up pictures for the generator: nearer things over farther ones, each
/// going its own way, one that stays where it is, and text the motion does not
/// tell of; the color at the picture's size, depth and motion at the inputs'.
const SCENE: &str = r"
cbuffer Scene : register(b0) { uint2 size; uint frame; uint what; };
RWTexture2D<unorm float4> color : register(u0);
RWTexture2D<float> depth : register(u2);
RWTexture2D<float2> motion : register(u3);
uint mix(uint h) { h ^= h >> 16; h *= 0x7feb352du; h ^= h >> 15; h *= 0x846ca68bu; return h ^ (h >> 16); }
float rnd(uint a, uint b, uint c) { return float(mix(a * 73856093u ^ b * 19349663u ^ c * 83492791u) & 0xffffu) / 65535.0; }
float3 rnd3(float2 at, uint k) { const int2 q = int2(floor(at)); return float3(rnd(q.x, q.y, k), rnd(q.x, q.y, k + 1u), rnd(q.x, q.y, k + 2u)); }
[numthreads(8, 8, 1)] void main(uint3 id : SV_DispatchThreadID)
{
    if (any(id.xy >= size))
        return;
    const float2 whole = float2(1328.0, 752.0), at = (float2(id.xy) + 0.5) / float2(size) * whole;
    float2 v = float2(7.3, 1.1);
    float z = 0.0;
    float2 own = at - v * frame;
    uint k = 0u;
    if (at.y > 300.0)
    {
        const float below = (at.y - 300.0) / 452.0;
        z = 0.0002 + 0.01 * below * below;
        v += float2(0.0, 30.0 * below);
        own = float2(at.x, at.y - 30.0 * below * frame);
        k = 1u;
    }
    for (uint i = 0u; i < 24u; ++i)
    {
        const float2 go = (float2(rnd(i, 1u, 0u), rnd(i, 2u, 0u)) - 0.5) * (i % 3u == 0u ? 6.0 : 60.0);
        const float2 reach = 2.0 + float2(rnd(i, 3u, 0u), rnd(i, 4u, 0u)) * (i % 4u == 0u ? float2(3.0, 200.0) : float2(90.0, 70.0));
        const float2 middle = float2(rnd(i, 5u, 0u), rnd(i, 6u, 0u)) * whole + go * (float(frame) - 3.0);
        if (all(abs(at - middle) < reach))
        {
            v = go;
            z = 0.0004 * (2.0 + i);
            own = at - middle;
            k = i + 2u;
        }
    }
    if (abs(at.x - 664.0) < 90.0 && at.y > 520.0 && at.y < 640.0)
    {
        v = 0.0;
        z = 0.03;
        own = at;
        k = 40u;
    }
    float3 c = 0.15 + 0.5 * rnd3(own / 23.0, k * 8u) + 0.15 * rnd3(own / 2.0, k * 8u + 4u);
    if (abs(at.x - 664.0) < 120.0 && at.y >= 640.0 && at.y < 680.0)
        c *= 0.35;
    if (at.y > 690.0 && at.y < 714.0 && abs(at.x - 664.0) < 200.0 && rnd(uint(at.x / 3.0), uint(at.y / 3.0), 99u) > 0.5)
        c = 0.95;
    if (what == 0u)
        color[id.xy] = float4(c, 1.0);
    else
    {
        depth[id.xy] = z;
        motion[id.xy] = -v;
    }
}";

/// The usual case's program makes the picture the one for every case makes,
/// bit for bit, from the same motion (scattered anew it is not even the same
/// twice: of texels as near and as slow any may win a place), at several times
/// between the frames, and for one that has no frame before it; and what the
/// last pass takes the card with each.
#[test]
#[ignore = "needs the card to itself"]
fn both_programs_make_the_same_picture_on_the_card() -> windows::core::Result<()> {
    // (the last has none before it)
    const FRAMES: u32 = 9;
    let (size, render) = ([1664u32, 936], [1328u32, 752]);
    let card = Card::new(false)?;
    let device = &card.device;
    let shared = Shared::new(device).unwrap();
    assert_eq!(shared.pipelines.len(), PLAIN + 1);
    let (uav, write, read) = (
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
    );
    let (rgba, depth, motion, wide) =
        (DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R32_FLOAT, DXGI_FORMAT_R16G16_FLOAT, DXGI_FORMAT_R16G16B16A16_FLOAT);
    let texture = |format, size| card.texture(format, size, uav, write);
    // The frame before and the frame: picture, depth and motion of each.
    let sides = [0, 1].map(|_| [(rgba, size), (depth, render), (motion, render)].map(|(f, s)| (texture(f, s).unwrap(), f)));
    let dilated = texture(wide, render)?;
    let keys = card.buffer(D3D12_HEAP_TYPE_DEFAULT, u64::from(render[0] * render[1]) * 4)?;
    let mut levels = vec![(texture(wide, render)?, render)];
    for l in 0..LEVELS {
        let s = levels[l].1.map(|n| n.div_ceil(2));
        levels.push((texture(wide, s)?, s));
    }
    let outputs = [texture(rgba, size)?, texture(rgba, size)?];

    // Tables 0 and 1 make the two frames, 2 and 3 generate into each output.
    let cpu = |table: u32, at: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: shared.cpu + ((table * TABLE + at) * shared.step) as usize };
    let table = |table: u32| D3D12_GPU_DESCRIPTOR_HANDLE { ptr: shared.gpu + u64::from(table * TABLE * shared.step) };
    // SAFETY: live resources and slots of the heap.
    let writes = |resource: &ID3D12Resource, at| unsafe { device.CreateUnorderedAccessView(resource, None::<&ID3D12Resource>, None, at) };
    for (side, of) in (0..).zip(&sides) {
        for (slot, (resource, _)) in [0, 2, 3].into_iter().zip(of) {
            writes(resource, cpu(side, SRVS + slot));
        }
    }
    for (k, output) in (2..).zip(&outputs) {
        let [a, b] = &sides;
        for (slot, (resource, format)) in [&a[0], &b[0], &b[1], &b[2], &a[1], &a[2]].into_iter().enumerate() {
            let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: *format,
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() } },
            };
            // SAFETY: as above.
            unsafe { device.CreateShaderResourceView(resource, Some(&desc), cpu(k, slot as u32)) };
        }
        writes(&dilated, cpu(k, 6));
        let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R32_UINT,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_UAV { NumElements: render[0] * render[1], ..Default::default() },
            },
        };
        // SAFETY: as above.
        unsafe { device.CreateUnorderedAccessView(&keys, None::<&ID3D12Resource>, Some(&desc), cpu(k, 7)) };
        for (slot, (level, _)) in (8..).zip(&levels) {
            writes(level, cpu(k, slot));
        }
        writes(output, cpu(k, 15));
    }
    let scene = crate::host::compile(SCENE, windows::core::s!("main"), windows::core::s!("cs_5_1"))?;
    // SAFETY: the description points at the live code and root signature.
    let scene: ID3D12PipelineState = unsafe {
        device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(&shared.root),
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: scene.as_ptr().cast(), BytecodeLength: scene.len() },
            ..Default::default()
        })?
    };
    let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
    let mut bytes = 0;
    // SAFETY: outputs for one subresource.
    unsafe { device.GetCopyableFootprints(&outputs[0].GetDesc(), 0, 1, 0, Some(&mut footprint), None, None, Some(&mut bytes)) };
    let back = [card.buffer(D3D12_HEAP_TYPE_READBACK, bytes)?, card.buffer(D3D12_HEAP_TYPE_READBACK, bytes)?];

    let mut ms = [0.0; 2];
    let mut between = 0usize;
    for frame in 1..=FRAMES {
        let flags = F_DEPTH_INVERTED | if frame == FRAMES { F_SHOW_B } else { 0 };
        // (which goes first changes, for what the first finds cold)
        let order = if frame % 2 == 0 { [0, 1] } else { [1, 0] };
        let took = card.timed(3, |list, mark| {
            let wait = || {
                let all = D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE_UAV, ..Default::default() };
                // SAFETY: an open list.
                unsafe { list.ResourceBarrier(&[all]) };
            };
            let dispatch = |pipeline: &ID3D12PipelineState, at: u32, constants: [u32; CONSTANTS as usize], size: [u32; 2]| {
                // SAFETY: an open list; everything named outlives it.
                unsafe {
                    list.SetPipelineState(pipeline);
                    list.SetComputeRoot32BitConstants(0, CONSTANTS, constants.as_ptr().cast(), 0);
                    list.SetComputeRootDescriptorTable(1, table(at));
                    list.Dispatch(size[0].div_ceil(8), size[1].div_ceil(8), 1);
                }
                wait();
            };
            let turn = |from, to| {
                let all: Vec<_> = sides.iter().flatten().map(|(r, _)| transition(r, from, to)).collect();
                // SAFETY: as above.
                unsafe { list.ResourceBarrier(&all) };
            };
            // SAFETY: as above.
            unsafe {
                list.SetDescriptorHeaps(&[Some(shared.views.clone())]);
                list.SetComputeRootSignature(&shared.root);
            }
            for side in 0..2 {
                for (what, of) in (0..).zip([size, render]) {
                    let mut constants = [0; CONSTANTS as usize];
                    constants[..4].copy_from_slice(&[of[0], of[1], frame - 1 + side, what]);
                    dispatch(&scene, side, constants, of);
                }
            }
            turn(write, read);
            let pass = |program: usize, at: u32, level: u32, size_: [u32; 2]| {
                let constants = Constants {
                    rsz: render,
                    rsz_a: render,
                    osz: size,
                    vscale: [1.0; 2],
                    vscale_a: [1.0; 2],
                    t: [0.5, 1.0 / 3.0, 0.5, 2.0 / 3.0, 0.25][frame as usize % 5],
                    level,
                    flags,
                    near: 0.1,
                    far: 8000.0,
                    pad: 0,
                };
                // SAFETY: as many plain values (asserted beside the type).
                dispatch(&shared.pipelines[program], at, unsafe { std::mem::transmute::<Constants, [u32; CONSTANTS as usize]>(constants) }, size_);
            };
            for program in [PREP, CLEAR, KEYS, SCATTER] {
                pass(program, 2, 0, render);
            }
            for l in 0..LEVELS {
                pass(DOWN, 2, l as u32, levels[l + 1].1);
            }
            for l in (0..LEVELS).rev() {
                pass(UP, 2, l as u32, levels[l].1);
            }
            for way in order {
                mark();
                pass([RESOLVE, PLAIN][way], 2 + way as u32, 0, size);
            }
            mark();
            turn(read, write);
            for (output, back) in outputs.iter().zip(&back) {
                // SAFETY: as above.
                unsafe {
                    list.ResourceBarrier(&[transition(output, write, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                    let dst = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(back),
                        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
                    };
                    let src = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(output),
                        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                    };
                    list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
                    list.ResourceBarrier(&[transition(output, D3D12_RESOURCE_STATE_COPY_SOURCE, write)]);
                }
            }
        })?;
        for (way, took) in order.into_iter().zip(took).filter(|_| frame < FRAMES) {
            ms[way] += took / f64::from(FRAMES - 1);
        }
        let pictures = [card.bytes(&back[0], bytes as usize)?, card.bytes(&back[1], bytes as usize)?];
        let differ = pictures[0].chunks_exact(4).zip(pictures[1].chunks_exact(4)).filter(|(a, b)| a != b).count();
        assert_eq!(differ, 0, "pixels of generated picture {frame} that differ");
        // (something was generated: it is no flat picture)
        between += pictures[0].chunks_exact(4).zip(pictures[0][4..].chunks_exact(4)).filter(|(a, b)| a != b).count();
    }
    assert!(between > (FRAMES * size[0] * size[1] / 8) as usize, "{between}");
    let [all, usual] = ms;
    println!("{FRAMES} pictures, the same bits; the last pass: {all:.3} ms by the program for every case, {usual:.3} by the usual case's");
    Ok(())
}

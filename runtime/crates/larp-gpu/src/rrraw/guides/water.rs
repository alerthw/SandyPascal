// Ported from larp-more-better v0.8.1 (GPL-3.0-or-later); the raw reflections are Beer by Foxhound's.
use std::sync::OnceLock;

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;
use windows::Win32::Graphics::Dxgi::Common::*;

use crate::host::HostList;

use super::super::distance::depth_view;
use super::super::energy::{
    ComputePass, Constants, OutputState, Prepared, ReadView, cached_pass, check_extent, groups,
    texture_desc, validate_slice,
};
use super::super::hit::Camera;
use super::{SURFACE, Targets, ray_views, view_words};

pub(crate) const BIAS_AT: u32 = 0x264;
const ROOT: &str = "RootConstants(num32BitConstants=18, b0), DescriptorTable(SRV(t0, numDescriptors=6), UAV(u0, numDescriptors=3))";
static PASS: OnceLock<Result<ComputePass, &'static str>> = OnceLock::new();

pub(crate) struct Inputs<'a> {
    pub surface: &'a ID3D12Resource,
    pub surface_depth: &'a ID3D12Resource,
    pub scene_depth: &'a ID3D12Resource,
    pub distance: &'a ID3D12Resource,
    pub owners: Option<&'a ID3D12Resource>,
    pub grid: [u32; 2],
    pub roughness_bias: Constants<'a, f32>,
}

fn pass() -> Result<&'static ComputePass, &'static str> {
    cached_pass(&PASS, ROOT, SURFACE, SOURCE)
}

pub(crate) fn prepare() -> Result<(), &'static str> {
    pass().map(|_| ())
}

/// Guide targets stay in their decode read state outside the dispatch.
pub(crate) fn record(
    list: &HostList,
    inputs: Inputs<'_>,
    targets: Targets<'_>,
    render: [u32; 2],
    camera: &Camera,
) -> Result<(), &'static str> {
    plan(inputs, targets, render, camera)?.record(list);
    Ok(())
}

pub(crate) fn plan<'a>(
    inputs: Inputs<'a>,
    targets: Targets<'a>,
    render: [u32; 2],
    camera: &Camera,
) -> Result<Prepared<'a, 6, 3, 18>, &'static str> {
    check_extent(render)?;
    let surface = texture_desc(inputs.surface, render)?;
    if !matches!(
        surface.Format,
        DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_R8G8B8A8_TYPELESS
    ) {
        return Err("raw reflection water surface format is invalid");
    }
    let [distance, owners] = ray_views(inputs.distance, inputs.owners, render, inputs.grid)?;
    let (frame, bias_bits, gpu_bias) = match inputs.roughness_bias {
        Constants::Cpu(value) => (ReadView::Raw(None), value.to_bits(), 0),
        Constants::Gpu(slice) => {
            validate_slice(&slice, BIAS_AT + 4)?;
            (ReadView::Raw(Some(slice)), BIAS_AT, 1)
        }
    };
    let words = words(
        camera,
        render,
        inputs.grid,
        bias_bits,
        gpu_bias | (u32::from(inputs.owners.is_some()) << 1),
    );
    let reads = [
        ReadView::texture(inputs.surface, DXGI_FORMAT_R8G8B8A8_UNORM),
        depth_view(inputs.surface_depth, render)?,
        depth_view(inputs.scene_depth, render)?,
        distance,
        owners,
        frame,
    ];
    pass()?.plan(
        reads,
        targets.views(render)?,
        words,
        groups(render, 8),
        OutputState::Read,
    )
}

fn words(
    camera: &Camera,
    render: [u32; 2],
    grid: [u32; 2],
    bias_bits: u32,
    flags: u32,
) -> [u32; 18] {
    let mut words = [0; 18];
    words[..4].copy_from_slice(&[render[0], render[1], 0, bias_bits]);
    words[4..16].copy_from_slice(&view_words(camera));
    words[15] = flags;
    words[16..].copy_from_slice(&grid);
    words
}

const SOURCE: &str = r#"
cbuffer Constants : register(b0) {
    uint2 size;
    uint unused;
    uint rough_bias_bits;
    float3 right;
    float scale_x;
    float3 up;
    float scale_y;
    float3 back;
    uint flags;
    uint2 grid;
};
Texture2D<float4> water_in : register(t0);
Texture2D<float> water_depth_in : register(t1);
Texture2D<float> depth_in : register(t2);
Texture2D<float2> water_hit_in : register(t3);
Texture2D<uint> water_owner_in : register(t4);
ByteAddressBuffer frame_in : register(t5);
RWTexture2D<float4> specular_out : register(u0);
RWTexture2D<float4> normals_out : register(u1);
RWTexture2D<float> hit_out : register(u2);

bool water_surface(float4 water) {
    return any(water.rgb) && ((uint(round(saturate(water.a) * 255.0))) & 63u) != 0u;
}

bool water_traced(uint2 p) {
    if ((flags & 2u) == 0u) return true;
    uint word = water_owner_in[p];
    return word != 0xffffffffu && (word & 0x20000000u) == 0u;
}

[RootSignature(RS)]
[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (any(id.xy >= size)) return;
    float4 water = water_in[id.xy];
    float water_depth = water_depth_in[id.xy];
    if (!water_surface(water) || !(water_depth > 0.0) || water_depth < depth_in[id.xy] * 0.999) return;

    uint3 b = uint3(round(saturate(water.rgb) * 255.0));
    float3 n = unpack_normal(b.x | (b.y << 8u) | (b.z << 16u), false);
    float bias = asfloat((flags & 1u) != 0u ? frame_in.Load(rough_bias_bits) : rough_bias_bits);
    bias = isfinite(bias) ? bias : 0.0;
    uint mask = uint(round(saturate(water.a) * 255.0)) & 63u;
    float roughness = saturate(float(mask) / 63.0 + bias);
    float2 ndc = (float2(id.xy) + 0.5) / float2(size) * float2(2.0, -2.0) + float2(-1.0, 1.0);
    float3 ray = normalize(ndc.x / scale_x * right + ndc.y / scale_y * up - back);
    float ndotv = saturate(dot(n, -ray));

    bool full = all(grid == size);
    int stride = full ? 1 : 2;
    int2 center = int2(id.xy / stride);
    float distance = water_hit_in[center].x;
    if (!water_traced(center) || !isfinite(distance) || distance == 0.0) {
        distance = 0.0;
        float best = 16.0;
        [loop]
        for (uint i = 0u; i < 24u; ++i) {
            if (i == 8u && distance != 0.0) break;
            int2 tap = center + neighbors[i];
            if (any(tap < 0) || any(tap >= int2(grid))) continue;
            if (!water_traced(tap)) continue;
            float d = water_hit_in[tap].x;
            if (!isfinite(d) || d == 0.0) continue;
            int2 at = int2(id.xy) + neighbors[i] * stride;
            if (any(at < 0) || any(at >= int2(size)) || !water_surface(water_in[at])) continue;
            float separation = dot(float2(neighbors[i]), float2(neighbors[i]));
            if (separation < best) {
                distance = d;
                best = separation;
            }
        }
    }
    specular_out[id.xy] = float4(env_brdf(0.02, roughness * roughness, ndotv), 1.0);
    normals_out[id.xy] = float4(n, roughness);
    hit_out[id.xy] = guide_distance(distance);
}
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rrraw::energy::{
        BufferSlice, GUIDES_READ,
        tests::{Fixture, READ, bytes_u16, bytes_u32},
    };
    use crate::rrraw::guides::tests::camera;
    use windows::Win32::Graphics::Direct3D12::*;

    #[test]
    fn rrraw_water_guide_keeps_occluded_pixels_and_decodes_x_from_the_low_12_bits_like_the_gbuffer_and_glass() {
        let mut f = Fixture::new();
        let pass = f.pass(ROOT, SURFACE, SOURCE);
        let no_occlusion = SOURCE.replace(" || water_depth < depth_in[id.xy] * 0.999", "");
        assert_ne!(no_occlusion, SOURCE);
        let control = f.pass(ROOT, SURFACE, &no_occlusion);
        let wrong_axis = SOURCE.replace("(b.z << 16u), false", "(b.z << 16u), true");
        assert_ne!(wrong_axis, SOURCE);
        let switched = f.pass(ROOT, SURFACE, &wrong_axis);
        let size = [2, 1];
        let water = f.texture(
            size,
            DXGI_FORMAT_R8G8B8A8_UNORM,
            4,
            &[0xff, 0xf7, 0xbf, 31, 0xff, 0xf7, 0xbf, 31],
            READ,
            false,
        );
        let surface_depth = f.texture(
            size,
            DXGI_FORMAT_R32_FLOAT,
            4,
            &bytes_u32([0.8f32, 0.3].map(f32::to_bits)),
            READ,
            false,
        );
        let depth = f.texture(
            size,
            DXGI_FORMAT_R32_FLOAT,
            4,
            &bytes_u32([0.5f32.to_bits(); 2]),
            READ,
            false,
        );
        let distance = f.texture(
            size,
            DXGI_FORMAT_R16G16_FLOAT,
            4,
            &bytes_u16([0xbc00, 0, 0x4000, 0]),
            READ,
            false,
        );
        let owners = f.texture(
            size,
            DXGI_FORMAT_R32_UINT,
            4,
            &bytes_u32([0x80000000; 2]),
            READ,
            false,
        );
        let guide = |f: &mut Fixture| {
            f.texture(
                size,
                DXGI_FORMAT_R16G16B16A16_FLOAT,
                8,
                &bytes_u16([0; 8]),
                GUIDES_READ,
                true,
            )
        };
        let (specular, normals) = (guide(&mut f), guide(&mut f));
        let hit = f.texture(
            size,
            DXGI_FORMAT_R16_FLOAT,
            2,
            &bytes_u16([0x3c00; 2]),
            GUIDES_READ,
            true,
        );
        let targets = Targets {
            specular: &specular,
            normals: &normals,
            hit: &hit,
        };
        let [distance_view, owners_view] = ray_views(&distance, Some(&owners), size, size).unwrap();
        let reads = [
            ReadView::texture(&water, DXGI_FORMAT_R8G8B8A8_UNORM),
            depth_view(&surface_depth, size).unwrap(),
            depth_view(&depth, size).unwrap(),
            distance_view,
            owners_view,
            ReadView::Raw(None),
        ];
        let writes = targets.views(size).unwrap();
        let constants = words(&camera(), size, size, 0.25f32.to_bits(), 2);
        f.dispatch(
            &pass,
            &reads,
            &writes,
            &constants,
            [1, 1],
            OutputState::Read,
        );
        let hits = f.read(&hit, 2, GUIDES_READ);
        let normal = f.read(&normals, 8, GUIDES_READ);
        f.dispatch(
            &control,
            &reads,
            &writes,
            &constants,
            [1, 1],
            OutputState::Read,
        );
        let rejected = f.read(&hit, 2, GUIDES_READ);
        f.dispatch(
            &switched,
            &reads,
            &writes,
            &constants,
            [1, 1],
            OutputState::Read,
        );
        let swapped = f.read(&normals, 8, GUIDES_READ);
        f.run();
        assert_eq!(hits.u16_words(), [0x7bff, 0x3c00]);
        assert_eq!(rejected.u16_words(), [0x7bff, 0x4000]);
        let normals = normal.u16_words();
        assert!(normals[1] > 0x3800 && normals[0] & 0x7fff < 0x1600 && normals[3] > 0x3800);
        let swapped = swapped.u16_words();
        assert!(swapped[0] > 0x3800 && swapped[1] & 0x7fff < 0x1600);
        assert_eq!(normals[4..], [0; 4]);
    }

    const FRAME_AT: u64 = 0x100;

    fn frame_buffer(device: &ID3D12Device, bias: f32) -> ID3D12Resource {
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_UPLOAD,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: 0x400,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            ..Default::default()
        };
        let mut buffer = None;
        unsafe {
            device
                .CreateCommittedResource(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_GENERIC_READ,
                    None,
                    &mut buffer,
                )
                .unwrap();
        }
        let buffer: ID3D12Resource = buffer.unwrap();
        let at = BIAS_AT as usize;
        unsafe {
            let mut ptr = std::ptr::null_mut();
            buffer.Map(0, None, Some(&mut ptr)).unwrap();
            let bytes = std::slice::from_raw_parts_mut(ptr.cast::<u8>(), 0x400);
            bytes.fill(0);
            bytes[at..][..4].copy_from_slice(&0.75f32.to_le_bytes());
            bytes[FRAME_AT as usize + at..][..4].copy_from_slice(&bias.to_le_bytes());
            buffer.Unmap(0, None);
        }
        buffer
    }

    fn decoded(texels: &[[u8; 4]], card: Option<f32>, cpu: f32) -> Vec<u16> {
        let host = crate::host::host().unwrap();
        let list = host.new_list().unwrap();
        let mut f = Fixture::on_device(host.device.clone());
        let count = texels.len();
        let size = [count as u32, 1];
        let water = f.texture(
            size,
            DXGI_FORMAT_R8G8B8A8_UNORM,
            4,
            &texels.concat(),
            READ,
            false,
        );
        let depth = bytes_u32(vec![0.5f32.to_bits(); count]);
        let depth = f.texture(size, DXGI_FORMAT_R32_FLOAT, 4, &depth, READ, false);
        let distance = bytes_u16([0x4000, 0].repeat(count));
        let distance = f.texture(size, DXGI_FORMAT_R16G16_FLOAT, 4, &distance, READ, false);
        let guide = |f: &mut Fixture| {
            let words = bytes_u16(vec![0x3c00; count * 4]);
            let format = DXGI_FORMAT_R16G16B16A16_FLOAT;
            f.texture(size, format, 8, &words, GUIDES_READ, true)
        };
        let (specular, normals) = (guide(&mut f), guide(&mut f));
        let hit = bytes_u16(vec![0; count]);
        let hit = f.texture(size, DXGI_FORMAT_R16_FLOAT, 2, &hit, GUIDES_READ, true);
        let frame = frame_buffer(&f.device, card.unwrap_or(0.0));
        let roughness_bias = match card {
            Some(_) => Constants::Gpu(BufferSlice {
                resource: &frame,
                offset: FRAME_AT,
                size: BIAS_AT + 4,
            }),
            None => Constants::Cpu(cpu),
        };
        let inputs = Inputs {
            surface: &water,
            surface_depth: &depth,
            scene_depth: &depth,
            distance: &distance,
            owners: None,
            grid: size,
            roughness_bias,
        };
        let targets = Targets {
            specular: &specular,
            normals: &normals,
            hit: &hit,
        };
        plan(inputs, targets, size, &camera())
            .unwrap()
            .record(&list);
        let upload = std::mem::replace(&mut f.list, list.list.clone());
        let got = f.read(&normals, 8, GUIDES_READ);
        f.run_lists(&[&upload, &f.list]);
        got.u16_words()
    }

    #[test]
    fn rrraw_water_roughness_masks_six_bits_and_adds_the_card_bias_at_0x264() {
        let texels = [
            [0xff, 0xf7, 0xbf, 0x60],
            [0xff, 0xf7, 0xbf, 0xc0],
            [0xff, 0xf7, 0xbf, 0xff],
        ];
        let step = 32.0f32 / 63.0;
        let plain = decoded(&texels, None, 0.0);
        assert_eq!(plain[3], 0x3810);
        assert_eq!(plain[4..8], [0x3c00; 4]);
        assert_eq!(plain[11], 0x3c00);
        assert!(plain[1] > 0x3800 && plain[0] & 0x7fff < 0x1600);
        let card = decoded(&texels, Some(-step), 0.0);
        assert!(card[3] <= 1, "{card:x?}");
        assert_eq!(card[4..8], [0x3c00; 4]);
        assert!((0x37df..=0x37e0).contains(&card[11]), "{card:x?}");
        assert_eq!(decoded(&texels, None, -step), card);
        assert_ne!(card, plain);
    }
}

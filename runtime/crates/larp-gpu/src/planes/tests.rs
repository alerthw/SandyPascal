use super::*;
use crate::host::transition;
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter, IDXGIFactory4};
use windows::core::Interface;

// Exercise the presentation shader itself. A float target keeps quantization
// out of the transfer-function comparison. Never install the WARP pass in
// the process-wide cache used by the real presenter.
#[test]
fn color_filter_sdr_and_hdr10_pixels() -> windows::core::Result<()> {
    // SAFETY: all command resources live through the blocking fence wait.
    unsafe {
        let adapter = CreateDXGIFactory1::<IDXGIFactory4>()?.EnumWarpAdapter::<IDXGIAdapter>()?;
        let mut device: Option<ID3D12Device> = None;
        D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut device)?;
        let device = device.unwrap();
        let pass = Pass::new(&device)?;
        let queue: ID3D12CommandQueue =
            device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default())?;
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
        let kind = D3D12_COMMAND_LIST_TYPE_DIRECT;
        let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(kind)?;
        let rtvs: ID3D12DescriptorHeap =
            device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                NumDescriptors: 1,
                ..Default::default()
            })?;
        let rtv = rtvs.GetCPUDescriptorHandleForHeapStart();
        let rt = D3D12_RESOURCE_STATE_RENDER_TARGET;
        let make = |format, width, height| -> windows::core::Result<ID3D12Resource> {
            let mut texture = None;
            device.CreateCommittedResource(
                &D3D12_HEAP_PROPERTIES {
                    Type: D3D12_HEAP_TYPE_DEFAULT,
                    ..Default::default()
                },
                D3D12_HEAP_FLAG_NONE,
                &D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                    Width: width,
                    Height: height,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    Format: format,
                    Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    ..Default::default()
                },
                rt,
                None,
                &mut texture,
            )?;
            Ok(texture.unwrap())
        };

        let format = DXGI_FORMAT_R32G32B32A32_FLOAT;
        let mut signal = 0;
        let mut pixel =
            |source: [f32; 4], layer: Layer, hdr: bool| -> windows::core::Result<[f32; 4]> {
                allocator.Reset()?;
                let list: ID3D12GraphicsCommandList =
                    device.CreateCommandList(0, kind, &allocator, None)?;
                let panel = make(format, 1, 1)?;
                let back = make(format, 1, 1)?;
                device.CreateRenderTargetView(&panel, None, rtv);
                list.ClearRenderTargetView(rtv, &source, None);
                list.ResourceBarrier(&[transition(
                    &panel,
                    rt,
                    D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
                )]);
                device.CreateRenderTargetView(&back, None, rtv);
                list.ClearRenderTargetView(rtv, &[0.0; 4], None);
                let pipeline = pass.pipeline(&device, format, layer.kind([1.0; 2])).unwrap();
                draw(
                    &pass,
                    &device,
                    &list,
                    &pipeline,
                    rtv,
                    [1, 1],
                    &panel,
                    format,
                    layer,
                    [1.0; 2],
                    hdr,
                );
                list.ResourceBarrier(&[transition(&back, rt, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
                let mut bytes = 0;
                device.GetCopyableFootprints(
                    &back.GetDesc(),
                    0,
                    1,
                    0,
                    Some(&mut footprint),
                    None,
                    None,
                    Some(&mut bytes),
                );
                let mut readback: Option<ID3D12Resource> = None;
                device.CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES {
                        Type: D3D12_HEAP_TYPE_READBACK,
                        ..Default::default()
                    },
                    D3D12_HEAP_FLAG_NONE,
                    &D3D12_RESOURCE_DESC {
                        Flags: D3D12_RESOURCE_FLAG_NONE,
                        ..crate::poolheap::buffer_desc(bytes)
                    },
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut readback,
                )?;
                let readback = readback.unwrap();
                let dst = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&readback),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: footprint,
                    },
                };
                let src = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&back),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        SubresourceIndex: 0,
                    },
                };
                list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
                list.Close()?;
                queue.ExecuteCommandLists(&[Some(list.cast()?)]);
                signal += 1;
                queue.Signal(&fence, signal)?;
                fence.SetEventOnCompletion(signal, Default::default())?;
                assert_eq!(fence.GetCompletedValue(), signal);
                let mut data = std::ptr::null_mut();
                readback.Map(0, None, Some(&mut data))?;
                let result = *data.cast::<[f32; 4]>();
                readback.Unmap(0, Some(&D3D12_RANGE::default()));
                Ok(result)
            };

        // Encode independently of the shader, from linear BT.709 or BT.2020 nits.
        for hdr in [false, true] {
            let encode = |v: f64| -> f32 {
                if hdr {
                    let y = (v / 10000.0).powf(2610.0 / 16384.0);
                    ((3424.0 + 2413.0 * 32.0 * y) / (4096.0 + 2392.0 * 32.0 * y))
                        .powf(2523.0 / 32.0) as f32
                } else if v <= 0.0031308 {
                    (12.92 * v) as f32
                } else {
                    (1.055 * v.powf(1.0 / 2.4) - 0.055) as f32
                }
            };
            let scale = if hdr { 1000.0 } else { 1.0 };
            let source = [
                encode(0.9 * scale),
                encode(0.8 * scale),
                encode(0.4 * scale),
                1.0,
            ];
            let overlay = pixel(source, Layer::Overlay, hdr)?;
            assert_eq!(pixel(source, Layer::Scene, hdr)?, source);
            assert_eq!(pixel(source, Layer::Corrected(0.0), hdr)?, source);
            for grey_or_yellow in [[0.5, 0.5, 0.5, 1.0], [1.0, 1.0, 0.0, 1.0]] {
                assert_eq!(
                    pixel(grey_or_yellow, Layer::Corrected(1.0), hdr)?,
                    grey_or_yellow
                );
            }
            for strength in [0.25, 0.5, 0.75, 1.0] {
                let got = pixel(source, Layer::Corrected(strength), hdr)?;
                let lift = 0.12 * f64::from(strength);
                let loss = lift * if hdr { 0.0593 } else { 0.0722 };
                for (channel, linear) in [0.9 - loss, 0.8 - loss, 0.4 + lift - loss]
                    .into_iter()
                    .enumerate()
                {
                    let expected = encode(linear * scale);
                    assert!(
                        (got[channel] - expected).abs() < 0.0001,
                        "HDR {hdr}, {strength}, {got:?}, channel {channel}: {expected}"
                    );
                }
                assert_eq!(got[3], 1.0);
            }
            assert_eq!(pixel(source, Layer::Overlay, hdr)?, overlay);
        }
    }
    Ok(())
}

/// A device, a queue and what one list at a time needs.
struct Card {
    device: ID3D12Device,
    queue: ID3D12CommandQueue,
    allocator: ID3D12CommandAllocator,
    fence: ID3D12Fence,
    rtvs: ID3D12DescriptorHeap,
}

impl Card {
    /// Windows' software renderer, or the first card.
    fn new(software: bool) -> windows::core::Result<Card> {
        // SAFETY: plain object creation.
        unsafe {
            let factory = CreateDXGIFactory1::<IDXGIFactory4>()?;
            let adapter: IDXGIAdapter =
                if software { factory.EnumWarpAdapter()? } else { factory.EnumAdapters(0)? };
            let mut device: Option<ID3D12Device> = None;
            D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut device)?;
            let device = device.unwrap();
            Ok(Card {
                queue: device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default())?,
                allocator: device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?,
                fence: device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?,
                rtvs: device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                    NumDescriptors: 1,
                    ..Default::default()
                })?,
                device,
            })
        }
    }

    fn resource(
        &self,
        heap: D3D12_HEAP_TYPE,
        desc: &D3D12_RESOURCE_DESC,
        state: D3D12_RESOURCE_STATES,
    ) -> windows::core::Result<ID3D12Resource> {
        let heap = D3D12_HEAP_PROPERTIES { Type: heap, ..Default::default() };
        let mut made = None;
        // SAFETY: live descriptions; the out pointer is ours.
        unsafe { self.device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, desc, state, None, &mut made)? };
        Ok(made.unwrap())
    }

    /// A render target of `size`.
    fn target(&self, format: DXGI_FORMAT, size: [u32; 2]) -> windows::core::Result<ID3D12Resource> {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: size[0].into(),
            Height: size[1],
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        self.resource(D3D12_HEAP_TYPE_DEFAULT, &desc, D3D12_RESOURCE_STATE_RENDER_TARGET)
    }

    fn read_back(&self, bytes: u64) -> windows::core::Result<ID3D12Resource> {
        let desc = D3D12_RESOURCE_DESC { Flags: D3D12_RESOURCE_FLAG_NONE, ..crate::poolheap::buffer_desc(bytes) };
        self.resource(D3D12_HEAP_TYPE_READBACK, &desc, D3D12_RESOURCE_STATE_COPY_DEST)
    }

    /// The list `record` fills, run to its end.
    fn run(&self, record: impl FnOnce(&ID3D12GraphicsCommandList)) -> windows::core::Result<()> {
        // SAFETY: the list has run before anything it names is dropped.
        unsafe {
            self.allocator.Reset()?;
            let list: ID3D12GraphicsCommandList =
                self.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &self.allocator, None)?;
            record(&list);
            list.Close()?;
            self.queue.ExecuteCommandLists(&[Some(list.cast()?)]);
            let next = self.fence.GetCompletedValue() + 1;
            self.queue.Signal(&self.fence, next)?;
            self.fence.SetEventOnCompletion(next, Default::default())
        }
    }
}

/// What a pixel of `size` is to be of a plane of `plane`, `texel` its values:
/// the texels around it by the Lanczos function of two lobes, in full.
fn scaled(plane: [u32; 2], size: [u32; 2], at: [u32; 2], texel: impl Fn(u32, u32) -> f64) -> f64 {
    let lobes = |x: f64| {
        let x = x.abs() * std::f64::consts::PI;
        if x < 1e-9 { 1.0 } else if x >= 2.0 * std::f64::consts::PI { 0.0 } else { 2.0 * x.sin() * (x / 2.0).sin() / (x * x) }
    };
    let weights = |k: usize| -> Vec<(u32, f64)> {
        let ratio = f64::from(plane[k]) / f64::from(size[k]);
        let center = (f64::from(at[k]) + 0.5) * ratio - 0.5;
        let around = -8..i64::from(plane[k]) + 8;
        let all: Vec<_> = around.map(|i| (i, lobes((i as f64 - center) / ratio))).filter(|w| w.1 != 0.0).collect();
        let sum: f64 = all.iter().map(|w| w.1).sum();
        all.into_iter().map(|(i, w)| (i.clamp(0, i64::from(plane[k]) - 1) as u32, w / sum)).collect()
    };
    let (across, down) = (weights(0), weights(1));
    down.iter().map(|(y, v)| v * across.iter().map(|(x, w)| w * texel(*x, *y)).sum::<f64>()).sum()
}

/// A scene larger than its target is filtered as `scaled` says, one of its
/// size is taken over as it is.
#[test]
fn a_scene_larger_than_the_window_is_filtered() -> windows::core::Result<()> {
    let card = Card::new(true)?;
    let pass = Pass::new(&card.device)?;
    let format = DXGI_FORMAT_R32G32B32A32_FLOAT;
    let plane = [32u32, 18];
    // Fine detail, from texel to texel.
    let texel = |x: u32, y: u32, c: u32| f64::from((x * 7 + y * 13 + c * 5 + x * y * 3) % 17) / 16.0;
    for (size, taps) in [(plane, None), ([26, 15], Some(5)), ([21, 12], Some(7)), ([16, 9], Some(9))] {
        let ratio = texels(plane, size);
        let kind = Layer::Scene.kind(ratio);
        assert_eq!(kind, taps.map_or(PassKind::Scene, PassKind::Shrunk), "{size:?}");
        let (scene, back) = (card.target(format, plane)?, card.target(format, size)?);
        let pipeline = pass.pipeline(&card.device, format, kind).unwrap();
        let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        let mut bytes = 0;
        // SAFETY: live resources through a list that has run before they go.
        let read = unsafe {
            card.device.GetCopyableFootprints(&back.GetDesc(), 0, 1, 0, Some(&mut footprint), None, None, Some(&mut bytes));
            let read = card.read_back(bytes)?;
            card.run(|list| {
                let rtv = card.rtvs.GetCPUDescriptorHandleForHeapStart();
                card.device.CreateRenderTargetView(&scene, None, rtv);
                for y in 0..plane[1] {
                    for x in 0..plane[0] {
                        let color = [0, 1, 2].map(|c| texel(x, y, c) as f32);
                        let at = RECT { left: x as i32, top: y as i32, right: x as i32 + 1, bottom: y as i32 + 1 };
                        list.ClearRenderTargetView(rtv, &[color[0], color[1], color[2], 1.0], Some(&[at]));
                    }
                }
                let (target, source) = (D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_SOURCE);
                list.ResourceBarrier(&[transition(&scene, target, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE)]);
                card.device.CreateRenderTargetView(&back, None, rtv);
                draw(&pass, &card.device, list, &pipeline, rtv, size, &scene, format, Layer::Scene, ratio, false);
                list.ResourceBarrier(&[transition(&back, target, source)]);
                let to = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&read),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
                };
                let from = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&back),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                };
                list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
            })?;
            read
        };
        let mut data = std::ptr::null_mut();
        // SAFETY: a read-back buffer of `bytes`, rows of the footprint's pitch.
        unsafe { read.Map(0, None, Some(&mut data))? };
        let pitch = footprint.Footprint.RowPitch as usize;
        for y in 0..size[1] {
            for x in 0..size[0] {
                // SAFETY: as above.
                let got = unsafe { *data.cast::<u8>().add(y as usize * pitch + x as usize * 16).cast::<[f32; 4]>() };
                for c in 0..3 {
                    let want = scaled(plane, size, [x, y], |x, y| texel(x, y, c)).max(0.0);
                    let want = if taps.is_some() { want } else { texel(x, y, c) };
                    assert!((f64::from(got[c as usize]) - want).abs() < 2e-4, "{size:?} at {x},{y}: {got:?}, channel {c}: {want}");
                }
                assert_eq!(got[3], 1.0);
            }
        }
    }
    Ok(())
}

/// What the filter costs the card, against the copy it stands for.
#[test]
#[ignore = "needs the card to itself"]
fn the_filters_time_on_the_card() -> windows::core::Result<()> {
    const TIMES: usize = 200;
    let card = Card::new(false)?;
    let pass = Pass::new(&card.device)?;
    let format = DXGI_FORMAT_R10G10B10A2_UNORM;
    let (plane, size) = ([1664, 936], [1366, 768]);
    let (scene, back, whole) = (card.target(format, plane)?, card.target(format, size)?, card.target(format, plane)?);
    let ratio = texels(plane, size);
    let pipeline = pass.pipeline(&card.device, format, Layer::Scene.kind(ratio)).unwrap();
    // SAFETY: live resources through a list that has run before they go.
    unsafe {
        let queries: ID3D12QueryHeap = {
            let mut made = None;
            let desc = D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: 3, NodeMask: 0 };
            card.device.CreateQueryHeap(&desc, &mut made)?;
            made.unwrap()
        };
        let read = card.read_back(24)?;
        card.run(|list| {
            let rtv = card.rtvs.GetCPUDescriptorHandleForHeapStart();
            card.device.CreateRenderTargetView(&scene, None, rtv);
            list.ClearRenderTargetView(rtv, &[0.3, 0.5, 0.7, 1.0], None);
            let (target, source, dest) =
                (D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COPY_DEST);
            list.ResourceBarrier(&[transition(&scene, target, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE)]);
            card.device.CreateRenderTargetView(&back, None, rtv);
            let wait = D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE_UAV, ..Default::default() };
            list.EndQuery(&queries, D3D12_QUERY_TYPE_TIMESTAMP, 0);
            for _ in 0..TIMES {
                draw(&pass, &card.device, list, &pipeline, rtv, size, &scene, format, Layer::Scene, ratio, false);
                list.ResourceBarrier(std::slice::from_ref(&wait));
            }
            list.EndQuery(&queries, D3D12_QUERY_TYPE_TIMESTAMP, 1);
            list.ResourceBarrier(&[transition(&scene, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE, source), transition(&whole, target, dest)]);
            for _ in 0..TIMES {
                list.CopyResource(&whole, &scene);
                list.ResourceBarrier(std::slice::from_ref(&wait));
            }
            list.EndQuery(&queries, D3D12_QUERY_TYPE_TIMESTAMP, 2);
            list.ResolveQueryData(&queries, D3D12_QUERY_TYPE_TIMESTAMP, 0, 3, &read, 0);
        })?;
        let mut data = std::ptr::null_mut();
        read.Map(0, None, Some(&mut data))?;
        let at = *data.cast::<[u64; 3]>();
        let ms = |a: u64, b: u64| (b - a) as f64 * 1e3 / card.queue.GetTimestampFrequency().unwrap() as f64 / TIMES as f64;
        println!("1664x936 to 1366x768: {:.3} ms a picture filtered; {:.3} ms the copy it stands for", ms(at[0], at[1]), ms(at[1], at[2]));
    }
    Ok(())
}

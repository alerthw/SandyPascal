use super::*;

fn camera() -> Camera {
    Camera {
        matrix: [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [-5123.25, 2210.5, 31.75, 1.0],
        ],
        near: 0.1,
        far: 10000.0,
        fov_degrees: 50.0,
        aspect: 1.7778,
    }
}

#[test]
fn a_camera_stands_still_unless_it_went_turned_or_zoomed() {
    let a = camera();
    let after = |change: &dyn Fn(&mut Camera)| {
        let mut b = a;
        change(&mut b);
        moved(&a, &b, 752)
    };
    assert_eq!(after(&|_| {}), 0.0);
    // The planes say nothing of where a thing is on the picture.
    assert_eq!(after(&|b| (b.near, b.far) = (0.2, 5000.0)), 0.0);
    // Noise of the numbers, some ten thousandths of a pixel.
    assert!(after(&|b| b.matrix[0][2] += 2e-7) < STILL / 10.0);
    // A turn of a tenth of a pixel, and the least step there is so far from the middle of the world.
    assert!(after(&|b| b.matrix[0][2] += 1.24e-4) > 0.09);
    assert!(after(&|b| b.matrix[3][0] = f32::from_bits(b.matrix[3][0].to_bits() + 1)) > STILL);
    // A centimetre, at ten metres: a thousandth of 806 pixels.
    assert!((after(&|b| b.matrix[3][2] -= 0.01) - 0.806).abs() < 0.01);
    assert!(after(&|b| b.fov_degrees += 0.01) > STILL);
    assert!(after(&|b| b.aspect = 1.6) > STILL);
    // (No number is not still.)
    assert!(!(after(&|b| b.matrix[1][1] = f32::NAN) <= STILL));
}

fn texture(format: DXGI_FORMAT, size: [u32; 2]) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(size[0]),
        Height: size[1],
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        ..Default::default()
    }
}

#[test]
fn textures_that_do_not_fit_are_left_alone() {
    let size = [1328, 752];
    let (vectors, depth) = (
        texture(DXGI_FORMAT_R16G16_FLOAT, size),
        texture(DXGI_FORMAT_R32G8X24_TYPELESS, size),
    );
    let fit = [
        DXGI_FORMAT_R16G16_FLOAT,
        DXGI_FORMAT_X32_TYPELESS_G8X24_UINT,
        DXGI_FORMAT_R16G16_FLOAT,
    ];
    assert_eq!(formats(&vectors, &depth, size), Ok(fit));
    assert_eq!(formats(&vectors, &depth, [640, 360]), Ok(fit));
    assert!(formats(&vectors, &depth, [1329, 752]).is_err());
    assert!(formats(&vectors, &texture(DXGI_FORMAT_R32_TYPELESS, size), size).is_err());
    assert!(formats(&texture(DXGI_FORMAT_R16G16_SNORM, size), &depth, size).is_err());
    let mut samples = depth;
    samples.SampleDesc.Count = 4;
    assert!(formats(&vectors, &samples, size).is_err());
}

#[test]
fn the_stencil_plane_is_read_only_in_a_layout_for_it() {
    use crate::barriers::{LAYOUT_COPY_DEST, LAYOUT_SHADER_RESOURCE};
    const LAYOUT_DEPTH_STENCIL_WRITE: u32 = 4;
    // The depth plane first, all its levels and slices, then the stencil's.
    let of = |shape, layouts: &[u32]| stencil(shape, |part| layouts.get(part as usize).copied());
    let read = LAYOUT_SHADER_RESOURCE;
    assert_eq!(of([1, 1, 2], &[read, read]), Some((1, None)));
    // What the title says of the depth it hands over does not hold for the other plane.
    for other in [LAYOUT_DEPTH_STENCIL_WRITE, LAYOUT_COPY_DEST] {
        assert_eq!(of([1, 1, 2], &[read, other]), Some((1, Some(other))));
        assert_eq!(of([1, 1, 2], &[other, read]), Some((1, None)));
    }
    let mut parts = [LAYOUT_DEPTH_STENCIL_WRITE; 12];
    parts[6] = read;
    assert_eq!(of([3, 2, 2], &parts), Some((6, None)));
    // No stencil, nothing in it, or nothing known of it.
    assert_eq!(of([1, 1, 1], &[read, read]), None);
    assert_eq!(of([1, 1, 2], &[read, LAYOUT_UNDEFINED]), None);
    assert_eq!(of([1, 1, 2], &[read]), None);
}

#[test]
fn frame_generation_gets_our_copy_only_where_it_fits_its_own() {
    let size = [1328, 752];
    let calm = texture(DXGI_FORMAT_R16G16_FLOAT, size);
    let taken = |format, size| stands_in(&calm, &texture(format, size));
    assert!(taken(DXGI_FORMAT_R16G16_FLOAT, size));
    assert!(taken(DXGI_FORMAT_R16G16_TYPELESS, size));
    assert!(!taken(DXGI_FORMAT_R16G16B16A16_FLOAT, size));
    assert!(!taken(DXGI_FORMAT_R32G32_FLOAT, size));
    assert!(!taken(DXGI_FORMAT_R16G16_FLOAT, [1328, 750]));
    let mut levels = calm;
    levels.MipLevels = 2;
    assert!(!stands_in(&calm, &levels));
    let fine = texture(DXGI_FORMAT_R32G32_FLOAT, size);
    assert!(stands_in(
        &fine,
        &texture(DXGI_FORMAT_R32G32_TYPELESS, size)
    ));
    assert!(!stands_in(&fine, &calm));
}

#[test]
fn both_shaders_compile() {
    let [plain, counting] = [false, true].map(|counting| compiled(counting).unwrap().len());
    assert!(counting > plain);
}

#[test]
fn the_report_gives_a_frame_of_those_since_the_last() {
    let mut before = [0; COUNTS];
    assert_eq!(said(&before, &before), None);
    // The counters go round.
    before[PIXELS + 3] = u32::MAX - 499;
    let mut now = before;
    now[0] = 2;
    now[PIXELS] = 4_000;
    now[PIXELS + 3] = 1_500;
    now[MOVING + 3] = 1_000;
    now[SPEEDS] = 600;
    now[COUNTS - 1] = 400;
    let text = said(&before, &now).unwrap();
    assert!(
        text.contains("in 2 of them: things 2.0 (0.0 moving), plants 1.0 (0.5 moving);"),
        "{text}"
    );
    assert!(text.ends_with(": 0.3, 0.0, 0.0, 0.0, 0.2"), "{text}");
}

/// Each stencil value in a column and each speed in a row: what is left out, what stays and what is counted, and what
/// a frame of the size played at takes of the card.
#[test]
#[ignore = "requires a D3D12 device"]
fn small_sway_is_left_out_of_what_sways_in_place() {
    use windows::Win32::Foundation::RECT;
    let host = crate::host::host().expect("D3D12 device");
    let device = &host.device;
    let pass = Pass::new(device).unwrap();
    const RENDER: [u32; 2] = [1328, 752];
    const MARKS: usize = 16;
    let scale = RENDER.map(|n| n as f32);
    let mark = |column: usize| (column as u8 & 7) | if column < 8 { 0 } else { 0x40 };
    let speeds = [0.0f32, 0.02, 0.04, 0.08, 0.15, 0.25, 1.0, 20.0];
    let (wide, high) = (
        RENDER[0] as usize / MARKS,
        RENDER[1] as usize / speeds.len(),
    );
    let vector = |speed: f32| [speed * 0.6 / scale[0], -speed * 0.8 / scale[1]];
    let rect = |x: usize, y: usize, w: usize, h: usize| RECT {
        left: x as i32,
        top: y as i32,
        right: (x + w) as i32,
        bottom: (y + h) as i32,
    };
    // SAFETY: resources, heaps and lists of the test's, which live until the fence says that the lists have run.
    unsafe {
        let make = |format, flags, state| {
            let desc = D3D12_RESOURCE_DESC {
                Flags: flags,
                ..texture(format, RENDER)
            };
            create(
                device,
                D3D12_HEAP_TYPE_DEFAULT,
                &desc,
                state,
                crate::hostmem::Pool::Diagnostics,
            )
            .unwrap()
        };
        let vectors = make(
            DXGI_FORMAT_R16G16_FLOAT,
            D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            D3D12_RESOURCE_STATE_RENDER_TARGET,
        );
        let depth = make(
            DXGI_FORMAT_R32G8X24_TYPELESS,
            D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
            D3D12_RESOURCE_STATE_DEPTH_WRITE,
        );
        let calm = make(
            DXGI_FORMAT_R16G16_FLOAT,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            REST,
        );
        // Frame generation's, made like the title's own.
        let copy = make(
            DXGI_FORMAT_R16G16_TYPELESS,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_COPY_DEST,
        );
        let heap = |kind| -> ID3D12DescriptorHeap {
            device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: kind,
                    NumDescriptors: 1,
                    ..Default::default()
                })
                .unwrap()
        };
        let (rtvs, dsvs) = (
            heap(D3D12_DESCRIPTOR_HEAP_TYPE_RTV),
            heap(D3D12_DESCRIPTOR_HEAP_TYPE_DSV),
        );
        let (rtv, dsv) = (
            rtvs.GetCPUDescriptorHandleForHeapStart(),
            dsvs.GetCPUDescriptorHandleForHeapStart(),
        );
        device.CreateRenderTargetView(&vectors, None, rtv);
        let view = D3D12_DEPTH_STENCIL_VIEW_DESC {
            Format: DXGI_FORMAT_D32_FLOAT_S8X24_UINT,
            ViewDimension: D3D12_DSV_DIMENSION_TEXTURE2D,
            ..Default::default()
        };
        device.CreateDepthStencilView(&depth, Some(&view), dsv);
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        let run = |value: u64, record: &dyn Fn(&ID3D12GraphicsCommandList)| {
            let allocator: ID3D12CommandAllocator = device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .unwrap();
            let list: ID3D12GraphicsCommandList = device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)
                .unwrap();
            record(&list);
            list.Close().unwrap();
            host.run_own(&list, &fence, value).unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while fence.GetCompletedValue() < value {
                assert!(std::time::Instant::now() < deadline);
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            device.GetDeviceRemovedReason().unwrap();
        };
        let given = Given {
            vectors: &vectors,
            depth: &depth,
            scale,
            render: RENDER,
            reset: false,
        };
        let formats = formats(&vectors.GetDesc(), &depth.GetDesc(), RENDER).unwrap();
        let back = Mutex::new(None);
        run(1, &|list| {
            for (row, &speed) in speeds.iter().enumerate() {
                let [x, y] = vector(speed);
                list.ClearRenderTargetView(
                    rtv,
                    &[x, y, 0.0, 0.0],
                    Some(&[rect(0, row * high, RENDER[0] as usize, high)]),
                );
            }
            for column in 0..MARKS {
                let both = D3D12_CLEAR_FLAG_DEPTH | D3D12_CLEAR_FLAG_STENCIL;
                list.ClearDepthStencilView(
                    dsv,
                    both,
                    0.5,
                    mark(column),
                    Some(&[rect(column * wide, 0, wide, RENDER[1] as usize)]),
                );
            }
            list.ResourceBarrier(&[
                transition(&vectors, D3D12_RESOURCE_STATE_RENDER_TARGET, REST),
                transition(&depth, D3D12_RESOURCE_STATE_DEPTH_WRITE, REST),
            ]);
            pass.record(device, list, &given, formats, &calm, true);
            // Read by way of frame generation's copy.
            assert!(share(list, &calm, &copy));
            list.ResourceBarrier(&[transition(
                &copy,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            *back.lock().unwrap() = crate::capture::read_back(device, list, &copy);
        });
        let (buffer, footprint) = back.lock().unwrap().take().unwrap();
        let mut at = std::ptr::null_mut();
        buffer.Map(0, None, Some(&mut at)).unwrap();
        let half = |bits: u16| {
            let (exponent, fraction) = (i32::from(bits >> 10 & 31), f32::from(bits & 1023));
            let size = if exponent == 0 {
                fraction * 2f32.powi(-24)
            } else {
                (1024.0 + fraction) * 2f32.powi(exponent - 25)
            };
            if bits >> 15 == 0 { size } else { -size }
        };
        let pixel = |x: usize, y: usize| {
            let at = at
                .cast::<u8>()
                .add(footprint.Offset as usize + y * footprint.Footprint.RowPitch as usize + x * 4)
                .cast::<[u16; 2]>();
            at.read_unaligned().map(half)
        };
        for column in 0..MARKS {
            let (kind, moves) = (mark(column) & 7, mark(column) & MOVES_BIT != 0);
            let sways = kind == 3 || (matches!(kind, 0 | 4 | 7) && !moves);
            for (row, &speed) in speeds.iter().enumerate() {
                let t = ((speed - LIMITS[0]) / (LIMITS[1] - LIMITS[0])).clamp(0.0, 1.0);
                let share = if sways { t * t * (3.0 - 2.0 * t) } else { 1.0 };
                let want = vector(speed).map(|v| v * share);
                // The corners of the field: no neighbour's value gets in.
                for (x, y) in [(0, 0), (wide - 1, high - 1), (wide / 2, high / 2)] {
                    let got = pixel(column * wide + x, row * high + y);
                    let off = (0..2)
                        .map(|i| (got[i] - want[i]).abs() * scale[i])
                        .fold(0.0, f32::max);
                    assert!(
                        off < 0.001 + speed * 0.002,
                        "mark {:#x}, {speed} pixels: {got:?} for {want:?}",
                        mark(column)
                    );
                }
            }
        }
        // What is at rest does not count as moving; five of the columns sway in place.
        let field = (wide * high) as u32;
        let mut want = [0; COUNTS];
        want[0] = 1;
        want[PIXELS..PIXELS + 8].fill(field * 2 * 8);
        want[MOVING..MOVING + 8].fill(field * 2 * 7);
        for (i, rows) in [2, 1, 1, 1, 2].into_iter().enumerate() {
            want[SPEEDS + i] = field * 5 * rows;
        }
        assert_eq!(pass.counted(), want);
        println!("{}", said(&[0; COUNTS], &want).unwrap());

        // What it takes, without and with the counting.
        const TIMES: u32 = 16;
        let mut stamps: Option<ID3D12QueryHeap> = None;
        device
            .CreateQueryHeap(
                &D3D12_QUERY_HEAP_DESC {
                    Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
                    Count: 3,
                    NodeMask: 0,
                },
                &mut stamps,
            )
            .unwrap();
        let stamps = stamps.unwrap();
        let ticks = buffer_of_ticks(device);
        run(2, &|list| {
            for _ in 0..4 {
                pass.record(device, list, &given, formats, &calm, false);
            }
            list.EndQuery(&stamps, D3D12_QUERY_TYPE_TIMESTAMP, 0);
            for counting in [false, true] {
                for _ in 0..TIMES {
                    pass.record(device, list, &given, formats, &calm, counting);
                }
                list.EndQuery(&stamps, D3D12_QUERY_TYPE_TIMESTAMP, 1 + u32::from(counting));
            }
            list.ResolveQueryData(&stamps, D3D12_QUERY_TYPE_TIMESTAMP, 0, 3, &ticks, 0);
        });
        let mut at = std::ptr::null_mut();
        ticks.Map(0, None, Some(&mut at)).unwrap();
        let t = at.cast::<[u64; 3]>().read_unaligned();
        let second = host.graphics_queue().GetTimestampFrequency().unwrap() as f64;
        let ms = |from: u64, to: u64| (to - from) as f64 / second * 1e3 / f64::from(TIMES);
        println!(
            "{}x{}: {:.3} ms, with the counting {:.3} ms",
            RENDER[0],
            RENDER[1],
            ms(t[0], t[1]),
            ms(t[1], t[2])
        );
        assert_eq!(pass.counted()[0], 1 + TIMES);
    }
}

/// `MOVES` in the shader.
const MOVES_BIT: u8 = 0x40;

fn buffer_of_ticks(device: &ID3D12Device) -> ID3D12Resource {
    buffer(
        device,
        D3D12_HEAP_TYPE_READBACK,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_COPY_DEST,
    )
    .unwrap()
}

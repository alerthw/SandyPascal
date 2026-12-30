use super::*;
use crate::live::{Live, set};
use std::sync::Mutex;

/// The values asked for are the program's: one test at a time.
static ALONE: Mutex<()> = Mutex::new(());

#[test]
fn a_text_sets_each_value_by_its_name() {
    let of = |text: &str| read(text.split(','));
    assert_eq!(of(""), ([None; 5], vec![]));
    let (asked, wrong) = of("velocity=0, Min_Disocclusion = 0.333,accumulation=0.5,accumulation=default");
    assert_eq!(asked, [Some(Some(0.0)), None, None, Some(None), Some(Some(0.333))]);
    assert!(wrong.is_empty());
    // Kept to what the runtime keeps them to.
    assert_eq!(of("velocity=3,min_disocclusion=-7,shading_change=12,accumulation=-1").0, [
        Some(Some(1.0)), None, Some(Some(12.0)), Some(Some(0.0)), Some(Some(-1.0))
    ]);
    let (asked, wrong) = of("speed=1,velocity=fast,velocity,reactiveness=nan,shading_change=inf");
    assert_eq!(asked, [None; 5]);
    assert_eq!(wrong, ["speed=1", "velocity=fast", "velocity", "reactiveness=nan", "shading_change=inf"]);
}

#[test]
fn only_what_is_asked_for_and_switched_on_differs_from_amds_own() {
    let _alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
    asked("all=1\nwaits=0\nset.trees=1\n");
    assert!(same(&wanted(), &OWN));
    asked("fsr.min_disocclusion=0.25\r\n fsr.velocity = 0\r\n# fsr.accumulation=1\n");
    assert!(same(&wanted(), &[0.0, 1.0, 1.0, OWN[3], 0.25]));
    set(Live::Tuning, false);
    assert!(same(&wanted(), &OWN));
    set(Live::Tuning, true);
    assert!(same(&wanted(), &[0.0, 1.0, 1.0, OWN[3], 0.25]));
    // A line taken away.
    asked("fsr.velocity=0\nfsr.min_disocclusion=default\n");
    assert!(same(&wanted(), &[0.0, 1.0, 1.0, OWN[3], OWN[4]]));
    asked("");
    assert!(same(&wanted(), &OWN));
}

/// A dozen frames of bright bars that sway before a dark ground, through a
/// context of its own: `before` is called with it before each dispatch. The
/// last frames' output, as it is.
fn picture(before: impl Fn(u64, &mut Upscaler)) -> Vec<u8> {
    use super::super::{CreateUpscale, DispatchUpscale, OUTPUT, create};
    use crate::host::transition;
    use windows::Win32::Foundation::{HANDLE, RECT};
    use windows::Win32::Graphics::{Direct3D12::*, Dxgi::Common::*};
    use windows::core::Interface;
    const RENDER: [u32; 2] = [320, 180];
    const UPSCALE: [u32; 2] = [400, 226];
    // As the title makes its own: high range, depth 1 at the near plane, and
    // an exposure the runtime finds itself.
    let desc = CreateUpscale {
        header: Header::new(ffx::CREATE_UPSCALE),
        flags: 0x29,
        max_render: RENDER,
        max_upscale: UPSCALE,
        message: None,
    };
    let (context, code) = create(std::ptr::from_ref(&desc).cast());
    assert_eq!(code, ffx::OK);
    let runtime = context.runtime.unwrap();
    let (host, api) = (crate::host::host().unwrap(), ffx::api().unwrap());
    let device = &host.device;
    let texture = |format, size: [u32; 2], flags, state| {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(size[0]),
            Height: size[1],
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: flags,
            ..Default::default()
        };
        crate::dlssfg::texture(&desc, state).unwrap()
    };
    let (target, read) = (D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
    let (write, source) = (D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE);
    let inputs = [DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_R32_FLOAT, DXGI_FORMAT_R16G16_FLOAT]
        .map(|format| texture(format, RENDER, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, target));
    let output = texture(DXGI_FORMAT_R16G16B16A16_FLOAT, UPSCALE, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, write);
    let mut last = Vec::new();
    // SAFETY: textures, views, context and lists of ours, which live until
    // the fence says that their list has run.
    unsafe {
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        let heap: ID3D12DescriptorHeap = device
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                NumDescriptors: 3,
                ..Default::default()
            })
            .unwrap();
        let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV) as usize;
        let start = heap.GetCPUDescriptorHandleForHeapStart().ptr;
        let views = [0, 1, 2].map(|i| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: start + i * step });
        for (texture, view) in inputs.iter().zip(views) {
            device.CreateRenderTargetView(texture, None, view);
        }
        for n in 0..12u64 {
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).unwrap();
            for (view, value) in views.into_iter().zip([[0.05; 4], [0.001; 4], [0.0; 4]]) {
                list.ClearRenderTargetView(view, &value, None);
            }
            let jitter = [(n * 5 % 12) as f32 / 12.0 - 0.45, (n * 7 % 12) as f32 / 12.0 - 0.45];
            for bar in 0..30u64 {
                let place = |n: f32| 10.0 + bar as f32 * 10.0 + 3.0 * (n * (0.35 + 0.02 * bar as f32) + bar as f32).sin();
                let (now, before) = (place(n as f32), place(n as f32 - 1.0));
                let left = (now + jitter[0]).round() as i32;
                let rect = RECT { left, top: 20 + bar as i32, right: left + 1 + bar as i32 % 3, bottom: 150 };
                for (view, value) in views.into_iter().zip([[2.0; 4], [0.01; 4], [(before - now) / RENDER[0] as f32, 0.0, 0.0, 0.0]]) {
                    list.ClearRenderTargetView(view, &value, Some(&[rect]));
                }
            }
            inputs.iter().for_each(|texture| list.ResourceBarrier(&[transition(texture, target, read)]));
            let mut resources = [ffx::Resource::NONE; 7];
            for (resource, texture) in resources.iter_mut().zip(&inputs) {
                *resource = ffx::resource(texture, ffx::STATE_COMPUTE_READ);
            }
            resources[OUTPUT] = ffx::resource(&output, ffx::STATE_UNORDERED_ACCESS);
            let mut dispatch = DispatchUpscale {
                header: Header::new(ffx::DISPATCH_UPSCALE),
                command_list: list.as_raw(),
                resources,
                jitter,
                vectors_scale: RENDER.map(|n| n as f32),
                render: RENDER,
                upscale: UPSCALE,
                sharpen: 0,
                sharpness: 0.0,
                frame_ms: 50.0,
                pre_exposure: 1.0,
                reset: 0,
                planes: [0.1, 1000.0],
                fov: 1.0,
                meters: 1.0,
                flags: 0,
            };
            let mut upscaler = runtime.context.lock().unwrap();
            before(n, &mut upscaler);
            let (code, _) = upscaler.record(n == 0, |handle, reset| {
                dispatch.reset = u8::from(reset);
                (api.dispatch)(handle, &dispatch.header)
            });
            drop(upscaler);
            assert_eq!(code, ffx::OK);
            inputs.iter().for_each(|texture| list.ResourceBarrier(&[transition(texture, read, target)]));
            list.ResourceBarrier(&[transition(&output, write, source)]);
            let (buffer, lies) = crate::capture::read_back(device, &list, &output).unwrap();
            list.ResourceBarrier(&[transition(&output, source, write)]);
            list.Close().unwrap();
            host.run_own(&list, &fence, n + 1).unwrap();
            fence.SetEventOnCompletion(n + 1, HANDLE::default()).unwrap();
            if n >= 9 {
                let mut bytes = std::ptr::null_mut();
                buffer.Map(0, None, Some(&mut bytes)).unwrap();
                for y in 0..UPSCALE[1] as usize {
                    let row = bytes.cast::<u8>().add(lies.Offset as usize + y * lies.Footprint.RowPitch as usize);
                    last.extend_from_slice(std::slice::from_raw_parts(row, UPSCALE[0] as usize * 8));
                }
                buffer.Unmap(0, None);
            }
        }
        device.GetDeviceRemovedReason().unwrap();
    }
    last
}

/// The installed runtime takes each value, from the address it is given, and
/// no other key; and AMD's own values are what a context has that was given
/// none, so that a switch turned off leaves nothing behind.
#[test]
#[ignore = "needs a graphics card and AMD's runtime under LARP_FSR_PATH"]
fn the_runtime_reads_each_value() {
    let _alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
    println!("{}", super::super::prepare().unwrap());
    let api = ffx::api().unwrap();
    let tuned = |text: &'static str| picture(move |n, upscaler| {
        if n == 0 {
            asked(text);
        }
        apply(api, upscaler);
    });
    let untouched = picture(|_, _| ());
    assert!(untouched == picture(|_, _| ()), "a run is not like the next");
    assert!(untouched == tuned(""), "nothing asked for changes nothing");

    // Each at its other end. (No mask is given that the second could scale.)
    for (text, changes) in [
        ("fsr.velocity=0", true),
        ("fsr.reactiveness=0", false),
        ("fsr.shading_change=0", true),
        ("fsr.accumulation=0.05", true),
        ("fsr.min_disocclusion=0.6", true),
    ] {
        let now = tuned(text);
        let differ = now.chunks(8).zip(untouched.chunks(8)).filter(|(a, b)| a != b).count();
        println!("{text}: {differ} of {} pixels differ from AMD's own", now.len() / 8);
        assert_eq!(differ != 0, changes, "{text}");
    }

    // One address with one value after the other: what stands there counts.
    let place = std::cell::Cell::new(0.0f32);
    let at_one_place = |value: f32| picture(|n, upscaler| {
        if n == 0 {
            place.set(value);
            // SAFETY: a plain number of ours that nothing changes meanwhile.
            assert_eq!(configure(api, &mut upscaler.handle, 4, unsafe { &*place.as_ptr() }), ffx::OK);
        }
    });
    let (low, high) = (at_one_place(OWN[4]), at_one_place(0.6));
    assert!(low == untouched && high == tuned("fsr.min_disocclusion=0.6") && low != high);

    // Away again: by the switch, by a line taken away, and in a new context.
    let all = "fsr.velocity=0\nfsr.reactiveness=3\nfsr.shading_change=4\nfsr.accumulation=0.9\nfsr.min_disocclusion=0.9";
    let back = picture(|n, upscaler| {
        if n == 0 {
            asked(all);
            apply(api, upscaler);
            assert!(same(&upscaler.tuned.has, &[0.0, 3.0, 4.0, 0.9, 0.9]));
            set(Live::Tuning, false);
        }
        apply(api, upscaler);
        assert!(same(&upscaler.tuned.has, &OWN));
    });
    set(Live::Tuning, true);
    assert!(untouched == back, "switched off, the values stay");
    let all_of_it = tuned(all);
    assert!(untouched != all_of_it && all_of_it == tuned(all), "a new context has them as well");
    assert!(untouched == tuned(""), "lines taken away");

    let refused = picture(|n, upscaler| {
        if n == 0 {
            for key in [5, 6, 99] {
                let result = configure(api, &mut upscaler.handle, key, &1.0);
                println!("key {key}: {result}");
                assert_ne!(result, ffx::OK);
            }
        }
    });
    assert!(untouched == refused);
}

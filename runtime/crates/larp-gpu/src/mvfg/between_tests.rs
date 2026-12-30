//! The last pass's second way (`BETWEEN` in the shader), beside the first: that it is chosen and made as it should be,
//! and what it does with pictures small enough for Windows' own renderer. What it is worth was measured on pictures of
//! the size and kind that are played, outside this repository.
use super::*;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter, IDXGIFactory4};
use windows::core::Interface;

/// The pictures' and inputs' width and height: a row of four-byte texels is then as long as a copy asks for.
const SIDE: usize = 64;
const TEXELS: usize = SIDE * SIDE;
const SIZE: [u32; 2] = [SIDE as u32; 2];
const FORMAT: DXGI_FORMAT = DXGI_FORMAT_R8G8B8A8_UNORM;

const READ: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
const WRITE: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
const COPY_FROM: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_COPY_SOURCE;
const COPY_TO: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_COPY_DEST;

type Picture = Vec<[u8; 4]>;

struct Bench {
    device: ID3D12Device,
    queue: ID3D12CommandQueue,
    fence: ID3D12Fence,
    shared: &'static Shared,
}

impl Bench {
    fn on(device: ID3D12Device, shared: &'static Shared) -> Bench {
        // SAFETY: plain creations.
        unsafe {
            Bench {
                queue: device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default()).unwrap(),
                fence: device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap(),
                device,
                shared,
            }
        }
    }

    /// On Windows' own renderer.
    fn new() -> windows::core::Result<Bench> {
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: plain creations.
        unsafe {
            let adapter = CreateDXGIFactory1::<IDXGIFactory4>()?.EnumWarpAdapter::<IDXGIAdapter>()?;
            D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut device)?;
        }
        let device = device.unwrap();
        let shared = Box::leak(Box::new(Shared::new(&device).unwrap()));
        Ok(Bench::on(device, shared))
    }

    fn resource(&self, kind: D3D12_HEAP_TYPE, desc: &D3D12_RESOURCE_DESC, state: D3D12_RESOURCE_STATES) -> ID3D12Resource {
        let heap = D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() };
        let mut made = None;
        // SAFETY: plain creation of a resource.
        unsafe { self.device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, desc, state, None, &mut made) }.unwrap();
        made.unwrap()
    }

    fn buffer(&self, kind: D3D12_HEAP_TYPE, bytes: usize, state: D3D12_RESOURCE_STATES) -> ID3D12Resource {
        let on_the_card = kind == D3D12_HEAP_TYPE_DEFAULT;
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: bytes as u64,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: if on_the_card { D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS } else { D3D12_RESOURCE_FLAG_NONE },
            ..Default::default()
        };
        self.resource(kind, &desc, state)
    }

    fn upload(&self, data: &[u8]) -> ID3D12Resource {
        let upload = self.buffer(D3D12_HEAP_TYPE_UPLOAD, data.len(), D3D12_RESOURCE_STATE_GENERIC_READ);
        let mut mapped = std::ptr::null_mut();
        // SAFETY: a mapped buffer as long as what is written.
        unsafe {
            upload.Map(0, None, Some(&mut mapped)).unwrap();
            std::ptr::copy_nonoverlapping(data.as_ptr(), mapped.cast(), data.len());
            upload.Unmap(0, None);
        }
        upload
    }

    /// A texture of `data`, filled by `list`, and the buffer it is filled from: to be kept until that has run.
    fn texture(
        &self,
        list: &ID3D12GraphicsCommandList,
        data: &[u8],
        format: DXGI_FORMAT,
        after: D3D12_RESOURCE_STATES,
    ) -> [ID3D12Resource; 2] {
        let desc = texture_desc(SIZE, format, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        let (upload, texture) = (self.upload(data), self.resource(D3D12_HEAP_TYPE_DEFAULT, &desc, COPY_TO));
        // SAFETY: an open list and live resources.
        unsafe {
            list.CopyTextureRegion(&place(&texture), 0, 0, 0, &rows(&upload, format, data.len() / SIDE), None);
            list.ResourceBarrier(&[transition(&texture, COPY_TO, after)]);
        }
        [texture, upload]
    }

    /// A generated picture's texture, and its way back to us.
    fn output(&self) -> [ID3D12Resource; 2] {
        let desc = texture_desc(SIZE, FORMAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        [self.resource(D3D12_HEAP_TYPE_DEFAULT, &desc, WRITE), self.buffer(D3D12_HEAP_TYPE_READBACK, TEXELS * 4, COPY_TO)]
    }

    /// Runs what `record` puts into a list, and waits for it. `record` gives back what has to live until then.
    fn run<T>(&self, record: impl FnOnce(&ID3D12GraphicsCommandList) -> T) -> T {
        let kind = D3D12_COMMAND_LIST_TYPE_DIRECT;
        // SAFETY: a list of ours, which has run before anything of it goes.
        unsafe {
            let allocator: ID3D12CommandAllocator = self.device.CreateCommandAllocator(kind).unwrap();
            let list: ID3D12GraphicsCommandList = self.device.CreateCommandList(0, kind, &allocator, None).unwrap();
            let kept = record(&list);
            list.Close().unwrap();
            self.queue.ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>().unwrap())]);
            let next = self.fence.GetCompletedValue() + 1;
            self.queue.Signal(&self.fence, next).unwrap();
            self.fence.SetEventOnCompletion(next, HANDLE::default()).unwrap();
            kept
        }
    }

    /// The last pass alone, `way`'s: the picture between `a` and `b` (B(p) = A(p + `motion`)) at time one half. `motion`
    /// is in whole texels; what the passes before would have found is laid out here.
    fn fill(&self, way: &ID3D12PipelineState, a: &Picture, b: &Picture, motion: usize, clock: Option<&Clock>) -> Picture {
        let [depth, vectors] = inputs(motion);
        let v = [HALF[motion], 0, 0x3400, 0x3c00].map(u16::to_le_bytes).concat().repeat(TEXELS);
        let slot = |at: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: self.shared.cpu + (at * self.shared.step) as usize };
        let [out, back] = self.output();
        let _kept = self.run(|list| {
            let read = [
                (a.as_flattened(), FORMAT),
                (b.as_flattened(), FORMAT),
                (&depth[..], DXGI_FORMAT_R32_FLOAT),
                (&vectors[..], DXGI_FORMAT_R16G16_FLOAT),
                (&depth[..], DXGI_FORMAT_R32_FLOAT),
                (&vectors[..], DXGI_FORMAT_R16G16_FLOAT),
            ];
            let mut kept = read.map(|(data, format)| self.texture(list, data, format, READ)).to_vec();
            // SAFETY: an open list, live resources, descriptors in the first table of the shared heap.
            unsafe {
                for (at, [texture, _]) in kept.iter().enumerate() {
                    self.device.CreateShaderResourceView(texture, None, slot(at as u32));
                }
                let levels = self.texture(list, &v, DXGI_FORMAT_R16G16B16A16_FLOAT, WRITE);
                for u in (SRVS..TABLE - 1).filter(|&u| u != SRVS + 1) {
                    self.device.CreateUnorderedAccessView(&levels[0], None::<&ID3D12Resource>, None, slot(u));
                }
                // Something came to every place: no gaps.
                let keys = [self.buffer(D3D12_HEAP_TYPE_DEFAULT, TEXELS * 4, COPY_TO), self.upload(&[1; TEXELS * 4])];
                list.CopyBufferRegion(&keys[0], 0, &keys[1], 0, TEXELS as u64 * 4);
                list.ResourceBarrier(&[transition(&keys[0], COPY_TO, WRITE)]);
                let view = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                    Format: DXGI_FORMAT_R32_UINT,
                    ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                    Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                        Buffer: D3D12_BUFFER_UAV { NumElements: TEXELS as u32, ..Default::default() },
                    },
                };
                self.device.CreateUnorderedAccessView(&keys[0], None::<&ID3D12Resource>, Some(&view), slot(SRVS + 1));
                self.device.CreateUnorderedAccessView(&out, None::<&ID3D12Resource>, None, slot(TABLE - 1));
                kept.extend([levels, keys]);
                let constants = Constants {
                    rsz: SIZE,
                    rsz_a: SIZE,
                    osz: SIZE,
                    vscale: [1.0; 2],
                    vscale_a: [1.0; 2],
                    t: 0.5,
                    flags: F_DEPTH_INVERTED,
                    near: 0.1,
                    far: 1e7,
                    ..Default::default()
                };
                list.SetDescriptorHeaps(&[Some(self.shared.views.clone())]);
                list.SetComputeRootSignature(&self.shared.root);
                list.SetPipelineState(way);
                list.SetComputeRoot32BitConstants(0, CONSTANTS, (&constants as *const Constants).cast(), 0);
                list.SetComputeRootDescriptorTable(1, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: self.shared.gpu });
                if let Some(clock) = clock {
                    clock.mark(list, false);
                }
                list.Dispatch(SIZE[0].div_ceil(8), SIZE[1].div_ceil(8), 1);
                if let Some(clock) = clock {
                    clock.mark(list, true);
                }
            }
            bring_back(list, &out, &back);
            kept
        });
        seen(&back)
    }

    /// The second way's program with or without `letters`, once it is there.
    fn second(&self, letters: bool) -> &'static ID3D12PipelineState {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(120);
        let made = &self.shared.between[usize::from(letters)];
        while made.get().is_none() && std::time::Instant::now() < until {
            let _ = self.shared.between(letters);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        made.get().and_then(Option::as_ref).expect("the second way was made")
    }
}

/// 0 to 12 as half floats.
const HALF: [u16; 13] =
    [0, 0x3c00, 0x4000, 0x4200, 0x4400, 0x4500, 0x4600, 0x4700, 0x4800, 0x4880, 0x4900, 0x4980, 0x4a00];

/// Depth and motion vectors: everything at one distance (0.25 where 1 is the near plane), moved alike.
fn inputs(motion: usize) -> [Vec<u8>; 2] {
    [0.25f32.to_le_bytes().repeat(TEXELS), [HALF[motion], 0].map(u16::to_le_bytes).concat().repeat(TEXELS)]
}

fn place(texture: &ID3D12Resource) -> D3D12_TEXTURE_COPY_LOCATION {
    D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: a borrowed interface pointer, live through the call it is for.
        pResource: unsafe { std::mem::transmute_copy(texture) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
    }
}

fn rows(buffer: &ID3D12Resource, format: DXGI_FORMAT, pitch: usize) -> D3D12_TEXTURE_COPY_LOCATION {
    let [width, height] = SIZE;
    let row = pitch as u32;
    let footprint = D3D12_SUBRESOURCE_FOOTPRINT { Format: format, Width: width, Height: height, Depth: 1, RowPitch: row };
    D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: as above.
        pResource: unsafe { std::mem::transmute_copy(buffer) },
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT { Offset: 0, Footprint: footprint },
        },
    }
}

fn bring_back(list: &ID3D12GraphicsCommandList, out: &ID3D12Resource, back: &ID3D12Resource) {
    // SAFETY: an open list and live resources, the picture in the state the pass left it in.
    unsafe {
        list.ResourceBarrier(&[transition(out, WRITE, COPY_FROM)]);
        list.CopyTextureRegion(&rows(back, FORMAT, SIDE * 4), 0, 0, 0, &place(out), None);
    }
}

fn seen(back: &ID3D12Resource) -> Picture {
    let mut mapped = std::ptr::null_mut();
    // SAFETY: a read-back buffer of a whole picture, whose copy has run.
    unsafe {
        back.Map(0, None, Some(&mut mapped)).unwrap();
        std::slice::from_raw_parts(mapped.cast::<[u8; 4]>(), TEXELS).to_vec()
    }
}

/// `at` of a picture that has moved `by` texels to the left.
fn moved(by: usize, at: impl Fn(usize, usize) -> u8) -> Picture {
    (0..TEXELS).map(|i| at(i % SIDE + by, i / SIDE)).map(|v| [v, v, v, 255]).collect()
}

/// Leaves, near enough: bright and dark from texel to texel, with no pattern.
fn leaves(x: usize, y: usize) -> u8 {
    let n = (x as u32).wrapping_mul(0x9e37_79b1) ^ (y as u32).wrapping_mul(0x85eb_ca77);
    40 + ((n ^ (n >> 13)).wrapping_mul(0xc2b2_ae35) >> 16) as u8 % 160
}

/// How much the greens differ from texel to texel across, away from the sides (where one picture has no such place).
fn detail(picture: &Picture) -> f64 {
    let inner = 8..SIDE - 8;
    let of = |x: usize, y: usize| f64::from(picture[y * SIDE + x][1]);
    inner.clone().flat_map(|y| inner.clone().map(move |x| (x, y))).map(|(x, y)| (of(x + 1, y) - of(x, y)).abs()).sum()
}

#[test]
fn the_second_way_is_for_eight_bit_pictures() {
    for format in [DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R8G8B8A8_TYPELESS] {
        assert!(between_takes(format), "format {}", format.0);
    }
    for format in [DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_FORMAT_R11G11B10_FLOAT] {
        assert!(!between_takes(format), "format {}", format.0);
    }
    // Its text is the first way's but for what stands before it, and names the switch only where that is on.
    assert!(between_source(false) == format!("#define PASS 6\n#define BETWEEN\n{SOURCE}"));
    assert!(between_source(true) == format!("#define PASS 6\n#define BETWEEN\n#define LETTERS\n{SOURCE}"));
}

#[test]
fn two_timestamps_of_one_picture_give_its_time() {
    assert_eq!(between_stamps([1_000, 28_000], 27_000_000), Some(1_000));
    // Never written, the wrong way round, of a card that was away, of no clock.
    let rate = 27_000_000;
    for (stamps, rate) in [([0, 0], rate), ([28_000, 1_000], rate), ([0, u64::MAX / 2], rate), ([1, 9], 0)] {
        assert_eq!(between_stamps(stamps, rate), None, "{stamps:?}");
    }
}

/// The first generated frame waits for no compiler, and both ways then make what they should.
#[test]
fn both_ways_fill_a_small_picture() -> windows::core::Result<()> {
    let bench = Bench::new()?;
    assert!(bench.shared.between(false).is_none(), "the second way was there at once");
    let ways = [&bench.shared.pipelines[RESOLVE], bench.second(false), bench.second(true)];
    let back = bench.buffer(D3D12_HEAP_TYPE_READBACK, 16, COPY_TO);
    // SAFETY: a live queue.
    let clock = Clock::new(&bench.device, Some(back), unsafe { bench.queue.GetTimestampFrequency() }.ok()).unwrap();
    let still = moved(0, leaves);
    for (n, way) in ways.into_iter().enumerate() {
        assert!(bench.fill(way, &still, &still, 0, None) == still, "way {n}: a picture that stands is left as it is");
        // Two texels from A to B: the picture between is one texel from both, and has nothing to lose. (The sides show
        // one picture alone. And where the two are alike by chance, a rule takes that for a thing that stands still.)
        let (made, right) = (bench.fill(way, &still, &moved(2, leaves), 2, None), moved(1, leaves));
        let inner = (0..TEXELS).filter(|i| (4..SIDE - 4).contains(&(i % SIDE)));
        let off = inner.filter(|&i| made[i][1].abs_diff(right[i][1]) > 2).count();
        assert!(off < TEXELS / 32, "way {n}: {off} texels are not what they should be");
        // (more than once: on a busy processor one may take too long to count)
        let mut timed = (0..5).map(|_| (bench.fill(way, &still, &still, 0, Some(&clock)), clock.read()).1);
        assert!(timed.any(|us| us.is_some()), "way {n}: no time of the pass");
    }
    // One texel: the picture between is half a texel from both, where the first way has the mean of two texels.
    let [first, second, lights] = ways.map(|way| detail(&bench.fill(way, &still, &moved(1, leaves), 1, None)));
    assert!(second > first * 1.15, "the second way kept {second} of the detail, the first {first}");
    assert!(lights > first * 1.15, "the second way kept {lights} of the detail with letters, the first {first}");
    for way in [ways[1], ways[2]] {
        // An edge moved so stays between its two sides: the sharper filter draws no lighter or darker line along it.
        let edge = |x: usize, _: usize| if x < SIDE / 2 { 60 } else { 190 };
        let made = bench.fill(way, &moved(0, edge), &moved(1, edge), 1, None);
        assert!(made.iter().all(|c| (60..=190).contains(&c[1])), "a line along the edge");
        // (here, not a test of its own: two of these at work at once can bring Windows' renderer down)
        a_light_that_passes_is_no_letter(&bench, way);
    }
    lights_and_letters_are_told_apart(&bench, ways[1], ways[2]);
    Ok(())
}

/// A lit line three texels wide moves by six over an even dark wall: where it is in between, both pictures show the wall,
/// and right beside that one of them the line. The rule for letters that stand on the screen took the wall for one, and
/// the line was torn. A stroke that does stand there, before leaves that move, is kept.
fn a_light_that_passes_is_no_letter(bench: &Bench, second: &ID3D12PipelineState) {
    let line = |x: usize, _: usize| if (30..33).contains(&x) { 230 } else { 12 };
    let (made, right) = (bench.fill(second, &moved(0, line), &moved(6, line), 6, None), moved(3, line));
    let inner = (0..TEXELS).filter(|i| (8..SIDE - 8).contains(&(i % SIDE)));
    let off = inner.filter(|&i| made[i][1].abs_diff(right[i][1]) > 2).count();
    assert_eq!(off, 0, "texels of the line between its two places");
    let letter = |by: usize| {
        let mut picture = moved(by, leaves);
        (8..SIDE - 8).for_each(|y| picture[y * SIDE + 30..y * SIDE + 33].fill([250, 250, 250, 255]));
        picture
    };
    let made = bench.fill(second, &letter(0), &letter(6), 6, None);
    let kept = (12..SIDE - 12).filter(|y| made[y * SIDE + 31][1] > 240).count();
    assert!(kept >= 36, "the stroke is there in {kept} of 40 rows");
}

/// What the switch "letters" is for. A lamp narrower than its way over an even dark wall is, in between, where both
/// pictures show the wall and nothing else near by: the rule for letters took it out of the picture. With the switch
/// it is there, whole; and what stands on the screen before the wall that moves still stands there alone.
fn lights_and_letters_are_told_apart(bench: &Bench, off: &ID3D12PipelineState, on: &ID3D12PipelineState) {
    let inner = |picture: &Picture, right: &Picture| {
        let of = (0..TEXELS).filter(|i| (16..SIDE - 16).contains(&(i % SIDE)));
        of.filter(|&i| picture[i][1].abs_diff(right[i][1]) > 2).count()
    };
    for (wide, by) in [(1, 6), (4, 12)] {
        let lamp = move |x: usize, y: usize| if (34..34 + wide).contains(&x) && (20..40).contains(&y) { 230 } else { 12 };
        let [without, with] = [off, on].map(|way| bench.fill(way, &moved(0, lamp), &moved(by, lamp), by, None));
        let right = moved(by / 2, lamp);
        assert!(inner(&without, &right) >= 16 * wide, "a lamp {wide} wide: this shows nothing of the rule");
        assert_eq!(inner(&with, &right), 0, "texels of a lamp {wide} wide");
    }
    for (wide, tall) in [(3, 40), (16, 16)] {
        let sign = moved(0, move |x, y| if (26..26 + wide).contains(&x) && (12..12 + tall).contains(&y) { 240 } else { 12 });
        for by in [6, 12] {
            let made = bench.fill(on, &sign, &sign, by, None);
            assert_eq!(inner(&made, &sign), 0, "a sign of {wide}x{tall} on the screen, the wall moves by {by}");
        }
    }
    // The strokes of a word or the ticks of a scale, as far apart as the wall moves: each finds the next in its place.
    for (wide, apart) in [(2, 6), (3, 10), (8, 12)] {
        let ticks = moved(0, move |x, _| if x % apart < wide { 240 } else { 12 });
        let made = bench.fill(on, &ticks, &ticks, apart, None);
        assert_eq!(inner(&made, &ticks), 0, "strokes {wide} wide, {apart} apart, and the wall moves by as much");
    }
}

/// The whole generator on the card, a frame at a time as the layer runs it, while the switches go on and off.
#[test]
#[ignore = "requires a hardware D3D12 adapter (LARP_D3D12_DEBUG=1 for its debug layer), and the process to itself"]
fn the_switch_may_flip_at_any_frame() {
    let host = crate::host::host().expect("a D3D12 host");
    let bench = Bench::on(host.device.clone(), shared(&host.device).unwrap());
    let context = Context::make(SIZE, FORMAT, SIZE).unwrap();
    let pictures = || [FIRST, BETWEEN].map(|way| FILLED[way][0].load(Relaxed));
    // Frame `n` of what is told by `at` and moves by so many texels a frame: how it was filled, and the generated picture.
    let frame = |n: usize, on: bool, letters: bool, (by, at): (usize, fn(usize, usize) -> u8)| {
        live::set(Live::Between, on);
        live::set(Live::Letters, letters);
        let ([depth, vectors], before) = (inputs(by), pictures());
        let [out, back] = bench.output();
        let _kept = bench.run(|list| {
            let picture = moved(n * by, at);
            let picture = bench.texture(list, picture.as_flattened(), FORMAT, READ);
            let depth = bench.texture(list, &depth, DXGI_FORMAT_R32_FLOAT, READ);
            let vectors = bench.texture(list, &vectors, DXGI_FORMAT_R16G16_FLOAT, READ);
            let of = Frame {
                depth: &depth[0],
                vectors: &vectors[0],
                picture: &picture[0],
                outputs: std::slice::from_ref(&out),
                size: SIZE,
                format: FORMAT,
                render: SIZE,
                vectors_scale: [1.0; 2],
                planes: [0.1, 1e7],
                depth_inverted: true,
                reset: false,
            };
            context.generate(list, &of).unwrap();
            bring_back(list, &out, &back);
            [picture, depth, vectors]
        });
        let made = seen(&back);
        if n == 0 {
            assert!(made == moved(0, leaves), "the first frame has none before it, and is shown");
            assert_eq!(pictures(), before, "it was not filled");
            return (None, made);
        }
        let way = pictures().iter().zip(before).position(|(now, then)| now - then == 1);
        (Some(way.expect("one picture was filled")), made)
    };
    let leaves: (usize, fn(usize, usize) -> u8) = (1, leaves);
    // The second way is asked for by the first frame that wants it, and is not waited for.
    frame(0, true, false, leaves);
    assert_eq!(frame(1, true, false, leaves).0, Some(FIRST), "the second way was there at once");
    bench.second(false);
    // Nor is its other program: until that is there this one goes on.
    assert_eq!(frame(2, true, true, leaves).0, Some(BETWEEN), "the second way stopped for its other program");
    bench.second(true);
    let (mut kept, mut detailed) = ([0.0; 2], [0u32; 2]);
    for n in 3..180 {
        let on = n * 7 % 11 < 5;
        let (way, made) = frame(n, on, n * 5 % 7 < 3, leaves);
        assert_eq!(way, Some(usize::from(on)), "frame {n}");
        kept[usize::from(on)] += detail(&made);
        detailed[usize::from(on)] += 1;
    }
    // A lit line one texel wide goes six a frame over an even wall: with `letters` every generated picture has it, without none.
    // (The first of these follows leaves. Of the two lines one is always away from the sides.)
    let line: (usize, fn(usize, usize) -> u8) = (6, |x, _| if x % 32 == 20 { 230 } else { 12 });
    frame(180, true, true, line);
    for n in 181..200 {
        let letters = n * 5 % 7 < 3;
        let lit = frame(n, true, letters, line).1.iter().filter(|c| c[1] > 120).count();
        assert!(if letters { lit >= SIDE - 8 } else { lit < 8 }, "frame {n}, letters {letters}: {lit} texels of the line");
    }
    let times = [FIRST, BETWEEN].map(|way| [1, 2].map(|i| FILLED[way][i].load(Relaxed)));
    let [first, second] = [FIRST, BETWEEN].map(|way| kept[way] / f64::from(detailed[way]));
    println!("filled {detailed:?}, detail {first:.0} and {second:.0}, timed (pictures, us) {times:?}");
    assert!(second > first * 1.15, "the second way kept {second} of the detail, the first {first}");
    assert!(times.iter().all(|[timed, us]| *timed > 0 && us >= timed), "{times:?}");
    filled_line();
    assert_eq!(pictures(), [0, 0], "the line begins anew");
    let Some(messages) = &host.messages else { return println!("(no debug layer)") };
    // SAFETY: each buffer is of the size asked for.
    let errors: Vec<String> = unsafe {
        let said = (0..messages.GetNumStoredMessages()).filter_map(|i| {
            let mut size = 0;
            messages.GetMessage(i, None, &mut size).unwrap();
            let mut buffer = vec![0u64; size.div_ceil(8)];
            let message = buffer.as_mut_ptr().cast::<D3D12_MESSAGE>();
            messages.GetMessage(i, Some(message), &mut size).unwrap();
            let text = std::slice::from_raw_parts((*message).pDescription, (*message).DescriptionByteLength);
            ((*message).Severity.0 <= D3D12_MESSAGE_SEVERITY_ERROR.0).then(|| String::from_utf8_lossy(text).into_owned())
        });
        said.collect()
    };
    assert!(errors.is_empty(), "the debug layer has errors: {errors:#?}");
    println!("debug layer: no errors");
}

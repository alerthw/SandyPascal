use super::*;
use windows::Win32::Graphics::Dxgi::Common::*;

#[test]
fn a_line_names_a_take_and_its_frames() {
    let of = |name: &str, inputs, screen, check| Ok(Request { name: name.into(), asked: Counts { inputs, screen, check } });
    assert_eq!(request("forest-1"), of("forest-1", 48, 24, 4));
    assert_eq!(request(" lake_2 , screen = 12, inputs=60"), of("lake_2", 60, 12, 4));
    assert_eq!(request("a,inputs=0,check=0,screen=8,"), of("a", 0, 8, 0));
    for wrong in ["", ",inputs=3", "../a", "a b", "a\\b", "C:x", ".a", "a,inputs=", "a,inputs=-1", "a,frames=3", "a,inputs=5000", "a,inputs=0,screen=0,check=0"] {
        assert!(request(wrong).is_err(), "{wrong}");
    }
    assert!(request(&"a".repeat(65)).is_err());
}

#[test]
fn only_a_name_not_seen_before_is_a_new_take() {
    let mut seen = Vec::new();
    let names = |new: Vec<(String, String)>| new.into_iter().map(|(name, _)| name).collect::<Vec<_>>();
    let text = "all=1\r\ntake=one,inputs=20\r\n# take=no\r\ntake = two\nset.take=3\ntake=\n";
    assert_eq!(new_ones(text, &mut seen), [("one".into(), "one,inputs=20".into()), ("two".into(), " two".into())]);
    assert!(new_ones(text, &mut seen).is_empty());
    assert_eq!(names(new_ones("take=one,inputs=8\ntake=three", &mut seen)), ["three"]);
}

/// What the title's textures take, about: 1328x752 to 1664x936, 1366x768.
fn sizes() -> Sizes {
    let mut each = [0; KINDS];
    each[0] = 4_050_944;
    each[1] = 4_050_944;
    each[2] = 4_050_944;
    each[4] = 1_159_168;
    each[OUTPUT] = 12_460_032;
    each[REAL] = 6_230_016;
    each[GENERATED] = 6_230_016;
    each[WINDOW] = 4_329_472;
    Sizes { each, windows: 2 }
}

#[test]
fn a_take_gets_shorter_where_memory_is_short() {
    let sizes = sizes();
    let asked = Counts::default();
    let all = sizes.bytes(asked);
    assert_eq!(all, 48 * 13_312_000 + 4 * 12_460_032 + 25 * 6_230_016 + 4 * 6_230_016 + 48 * 4_329_472);
    assert_eq!(fit(asked, &sizes, all), Some(asked));
    let mut before = asked;
    for room in [all - 1, 900_000_000, 700_000_000, 500_000_000, 400_000_000] {
        let now = fit(asked, &sizes, room).expect("still fits");
        assert!(sizes.bytes(now) <= room);
        assert!(now.inputs <= before.inputs && now.screen <= before.screen);
        assert!(now.inputs >= SETTLED && now.screen >= FEW && now.check == 2, "{now:?}");
        // Nothing is given away: one frame more of each would not fit.
        let more = Counts { inputs: now.inputs + 2, screen: now.screen + 2, check: 2 };
        assert!(sizes.bytes(more) > room, "{now:?} in {room}");
        before = now;
    }
    assert_eq!(fit(asked, &sizes, 200_000_000), None);
    // What is asked for in so many words is not made longer, and is kept where it fits.
    let few = Counts { inputs: 10, screen: 0, check: 0 };
    assert_eq!(fit(few, &sizes, 133_120_000), Some(few));
    assert_eq!(fit(few, &sizes, 133_119_999), None);
    assert_eq!(room(6_000_000_000), MOST_BYTES);
    assert_eq!(room(900_000_000), 300_000_000);
}

#[test]
fn all_kinds_end_at_the_same_frame() {
    let of = |inputs, screen, check| Counts { inputs, screen, check };
    assert_eq!(of(48, 24, 4).frames(), 48);
    assert_eq!(of(8, 24, 4).frames(), 25, "one frame more of the real pictures");
    assert_eq!(of(0, 0, 3).frames(), 3);
    assert_eq!(of(48, 24, 4).of(REAL), 25);
    // The motion of what is seen, too, where the upscaler's inputs are not asked for.
    assert_eq!([0, DEPTH, VECTORS, 4].map(|kind| of(0, 24, 4).of(kind)), [0, 25, 25, 0]);
    assert_eq!([0, DEPTH, VECTORS, 4].map(|kind| of(48, 24, 4).of(kind)), [48; 4]);
    assert_eq!(of(48, 0, 4).of(REAL), 0);
    assert_eq!(of(48, 2, 4).of(GENERATED), 2);
}

#[test]
fn pictures_lie_one_behind_the_other() {
    let sizes = sizes();
    let counts = Counts { inputs: 21, screen: 7, check: 2 };
    let (buffers, pools) = lay(counts, &sizes);
    assert_eq!(buffers.iter().sum::<u64>(), sizes.bytes(counts));
    assert!(buffers.iter().all(|&size| size <= BUFFER && size % PAGE == 0 && size > BUFFER - 13_000_000 || size == *buffers.last().unwrap()));
    let mut at = 0;
    for (kind, pool) in pools.iter().enumerate() {
        let count = if sizes.each[kind] == 0 { 0 } else { sizes.count(counts, kind) };
        assert_eq!(pool.spots.len(), count as usize);
        for spot in &pool.spots {
            assert_eq!(spot.at, at);
            assert_eq!(buffers[..spot.buffer].iter().sum::<u64>() + spot.offset, at);
            assert!(spot.offset + pool.bytes <= buffers[spot.buffer]);
            assert_eq!(spot.offset % 512, 0, "a copy's target");
            at += pool.bytes;
        }
    }
    // One larger than a buffer has one of its own.
    let mut large = Sizes { windows: 1, ..Default::default() };
    large.each[WINDOW] = 2 * BUFFER;
    let (buffers, _) = lay(Counts { inputs: 0, screen: 2, check: 0 }, &large);
    assert_eq!(buffers, [2 * BUFFER; 2]);
}

fn plain(bytes: u64) -> Option<Shape> {
    Some(Shape { format: 28, flags: 0, texture: [4, 4], size: [4, 4], rows: 28, pitch: 256, bytes })
}

/// A book of a take of `counts`, and a frame's way through it.
struct Frames {
    book: Book,
    began: Instant,
    at: Instant,
}

impl Frames {
    fn new(counts: Counts) -> Frames {
        let (_, pools) = lay(counts, &sizes());
        let began = Instant::now();
        Frames { book: Book::new(counts, pools), began, at: began }
    }

    fn step(&mut self, ms: u64) -> Instant {
        self.at += Duration::from_millis(ms);
        self.at
    }

    fn dispatch(&mut self, list: usize, mask: bool) -> Option<[Place; 7]> {
        let s = sizes().each;
        let given = [Some(plain(s[0])), Some(plain(s[1])), Some(plain(s[2])), None, mask.then_some(plain(s[4])), None, Some(plain(s[OUTPUT]))];
        let numbers = Numbers { frame_ms: list as f32, jitter: [0.1, -0.25], ..Default::default() };
        let fate = Fate::new();
        fate.sent(Step::Ran);
        let at = self.step(10);
        self.book.dispatched(at, list, numbers, None, given, &fate)
    }

    /// The present with a generated picture, both made for the window in the
    /// textures `keys`, and how many pictures were kept.
    fn present(&mut self, keys: [usize; 2]) -> usize {
        let at = self.step(20);
        self.book.present(at);
        let fate = Fate::new();
        fate.sent(Step::Ran);
        let s = sizes().each;
        let of = [Some(plain(s[REAL])), None, Some(plain(s[GENERATED]))];
        let kept = self.book.generated(at, Making { by: "MVFG", ..Default::default() }, of, &fate, false);
        let windows = [
            self.book.window(at, Kind::Generated, keys[0], plain(s[WINDOW]), &fate, false),
            self.book.window(at, Kind::Own, keys[1], plain(s[WINDOW]), &fate, false),
        ];
        kept.iter().chain(&windows).flatten().count()
    }

    fn show(&mut self, key: usize) {
        let at = self.step(5);
        self.book.shown(key, Shown { at, due: None, ready: None, result: 0 });
    }
}

#[test]
fn a_present_is_tied_to_the_dispatch_of_its_frame() {
    let mut f = Frames::new(Counts { inputs: 5, screen: 2, check: 1 });
    // What was presented before the take's first frame is none of it.
    assert_eq!(f.present([1, 2]), 0);
    assert!(f.book.presents.is_empty() && f.book.made.is_empty());
    // Two frames are on their way at once, and a recording is thrown away.
    assert!(f.dispatch(100, true).unwrap()[4].is_some());
    assert!(f.dispatch(101, false).unwrap()[4].is_none());
    f.book.submitted([7, 100].into_iter());
    assert_eq!(f.present([1, 2]), 0, "too early for the pictures of the present");
    f.book.submitted([101].into_iter());
    f.dispatch(102, false);
    f.book.discarded(102);
    assert_eq!(f.present([3, 4]), 0);
    // The list of the discarded one again: that is the fourth.
    assert!(f.dispatch(102, false).unwrap()[..3].iter().all(Option::is_some));
    f.book.submitted([102].into_iter());
    assert_eq!(f.book.current, Some(1));
    assert_eq!(f.present([5, 6]), 1 + 2, "the real picture and those of the window");
    assert_eq!(f.book.current, Some(3));
    f.show(5);
    f.show(6);
    let last = f.dispatch(103, false).unwrap();
    assert!(last[OUTPUT].is_some(), "the output of the last frame is there to check a replay");
    assert!(f.dispatch(104, false).is_none(), "the take has its frames");
    f.book.submitted([103, 104].into_iter());
    assert!(!f.book.finished(Duration::from_millis(400)));
    assert_eq!(f.present([7, 8]), 2 + 2);
    assert!(!f.book.finished(Duration::ZERO), "its pictures are not shown yet");
    f.show(7);
    // The one dropped from the line is known by its texture's next use.
    assert_eq!(f.present([8, 9]), 0);
    assert!(f.book.finished(Duration::ZERO));
    f.show(8);

    let lines = f.book.index(json!({ "name": "x" }), f.began);
    let of = |what: &str| lines.iter().filter(|l| l["line"] == what).cloned().collect::<Vec<_>>();
    assert_eq!(lines[0]["line"], "take");
    assert_eq!(lines[0]["frames"], 5);
    assert_eq!(lines[0]["masks_given"], true);
    assert_eq!(lines[0]["given"], json!({ "exposure": 0, "reactive": 1, "transparency": 0 }));
    // One dispatch never ran.
    assert_eq!(lines[0]["whole"], false);
    let dispatches = of("dispatch");
    assert_eq!(dispatches.iter().map(|d| d["submitted"].as_bool().unwrap()).collect::<Vec<_>>(), [true, true, false, true, true]);
    assert_eq!(dispatches[1]["reactive"], Value::Null);
    assert_eq!(dispatches[0]["reactive"]["kept"], true);
    // A number comes back as the very same one.
    assert_eq!(dispatches[0]["jitter"][0].as_f64().unwrap() as f32, 0.1);
    let kept: Vec<bool> = dispatches.iter().map(|d| d["output"]["kept"].as_bool().unwrap()).collect();
    assert_eq!(kept, [false, false, false, false, true]);
    let made = of("generation");
    assert_eq!(made.iter().map(|m| m["frame"].as_u64().unwrap()).collect::<Vec<_>>(), [3, 4]);
    assert_eq!(made[1]["generated"]["kept"], true);
    let windows = of("window");
    let told: Vec<_> = windows.iter().map(|w| (w["frame"].as_u64().unwrap(), w["kind"].as_str().unwrap(), w["shown_ms"].is_null())).collect();
    assert_eq!(told, [(3, "generated", false), (3, "own", false), (4, "generated", false), (4, "own", true)]);
    assert!(windows[0]["shown_ms"].as_f64() < windows[1]["shown_ms"].as_f64());
    // Every picture has bytes of its own.
    let mut at: Vec<(u64, u64)> = lines.iter().flat_map(|l| l.as_object().unwrap().values())
        .filter(|v| v["kept"] == true).map(|v| (v["at"].as_u64().unwrap(), v["bytes"].as_u64().unwrap())).collect();
    at.sort();
    assert!(at.windows(2).all(|w| w[0].0 + w[0].1 <= w[1].0));
}

#[test]
fn a_frame_without_the_upscaler_counts_as_the_one_before() {
    let mut f = Frames::new(Counts { inputs: 3, screen: 2, check: 0 });
    for frame in 0..3 {
        f.dispatch(frame, false);
        f.book.submitted([frame].into_iter());
        let kept = f.present([10 + 2 * frame, 11 + 2 * frame]);
        // The first has the real picture that the second's is generated from.
        assert_eq!(kept, if frame == 0 { 1 } else { 3 });
        if frame == 1 {
            assert_eq!(f.present([20, 21]), 0, "the room is the asked frames'");
        }
    }
    // But the index has them where they were seen.
    let frames: Vec<_> = f.book.windows.iter().map(|w| w.frame).collect();
    assert_eq!(frames, [Some(1), Some(1), None, None, Some(2), Some(2)]);
}

#[test]
fn a_picture_held_back_is_of_its_own_frame() {
    let mut f = Frames::new(Counts { inputs: 3, screen: 2, check: 0 });
    let s = sizes().each;
    let fate = Fate::new();
    fate.sent(Step::Ran);
    for present in 0..5 {
        if present < 3 {
            f.dispatch(present, false);
            f.book.submitted([present].into_iter());
        }
        let at = f.step(20);
        f.book.present(at);
        assert_eq!(f.book.finished(Duration::ZERO), present == 4, "the last frame's own picture is still to come");
        // The title is early: its present shows what the one before held back.
        let kept = f.book.window(at, Kind::Own, 10 + present, plain(s[WINDOW]), &fate, true);
        assert_eq!(kept.is_some(), matches!(present, 2 | 3), "the pictures of frames 1 and 2");
        f.show(10 + present);
        let of = [Some(plain(s[REAL])), None, None];
        let real = f.book.generated(at, Making::default(), of, &fate, true)[0];
        assert_eq!(real.is_some(), present < 3);
        if real.is_some() {
            let kept = f.book.window(at, Kind::Generated, 20 + present, plain(s[WINDOW]), &fate, false);
            assert_eq!(kept.is_some(), present > 0);
            f.show(20 + present);
        }
        assert_eq!(f.book.finished(Duration::ZERO), present >= 3);
    }
    let told: Vec<_> = f.book.windows.iter().map(|w| (w.frame.unwrap(), w.kind == Kind::Generated)).collect();
    assert_eq!(told, [(1, true), (1, false), (2, true), (2, false)]);
}

#[test]
fn a_list_that_is_let_go_never_ran() {
    let fate = Fate::new();
    assert!(!fate.settled());
    drop(Told(fate.clone()));
    assert!(fate.settled() && !fate.ran());
    let fate = Fate::new();
    Told(fate.clone()).sent(QueueFence { queue: 0, value: u64::MAX });
    assert!(fate.settled() && !fate.ran(), "its signal failed");
    let shape = plain(4096).unwrap();
    assert_eq!(Named::Kept(shape, 0).told(false)["kept"], false);
}

#[test]
fn a_list_not_sent_is_not_taken_for_the_next() {
    ON.store(true, Ordering::Relaxed);
    let fate = Fate::new();
    unsent(fate.clone());
    // The next one of this thread has no copies: what is told of it when it is
    // sent is not told of this one.
    opened();
    assert!(UNSENT.take().is_none());
    assert!(fate.settled() && !fate.ran());
}

/// What the debug layer has against it.
pub(crate) fn no_errors(host: &crate::host::Host) {
    let Some(messages) = &host.messages else { return println!("(no debug layer)") };
    let mut errors = Vec::new();
    // SAFETY: each buffer is of the size asked for.
    unsafe {
        for i in 0..messages.GetNumStoredMessages() {
            let mut size = 0;
            messages.GetMessage(i, None, &mut size).unwrap();
            let mut buffer = vec![0u64; size.div_ceil(8)];
            let message = buffer.as_mut_ptr().cast::<D3D12_MESSAGE>();
            messages.GetMessage(i, Some(message), &mut size).unwrap();
            if (*message).Severity.0 < D3D12_MESSAGE_SEVERITY_WARNING.0 {
                let text = std::slice::from_raw_parts((*message).pDescription, (*message).DescriptionByteLength);
                errors.push(String::from_utf8_lossy(text).into_owned());
            }
        }
        messages.ClearStoredMessages();
    }
    assert!(errors.is_empty(), "D3D12 ERROR: {}", errors.join("\n"));
    println!("debug layer: no errors");
}

/// Bytes that say of which frame and texture they are.
fn made_up(frame: u32, kind: usize, len: usize) -> Vec<u8> {
    let mut state = u64::from(frame) << 8 | kind as u64 | 1 << 40;
    (0..len).map(|_| {
        state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (state >> 56) as u8
    }).collect()
}

/// A made-up texture of the test's: its texel's bytes, and its state between
/// two lists.
struct Painted {
    texture: ID3D12Resource,
    size: [u32; 2],
    texel: usize,
    state: D3D12_RESOURCE_STATES,
}

impl Painted {
    fn new(format: DXGI_FORMAT, size: [u32; 2], texel: usize, flags: D3D12_RESOURCE_FLAGS, state: D3D12_RESOURCE_STATES) -> Painted {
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
        Painted { texture: crate::dlssfg::texture(&desc, state).unwrap(), size, texel, state }
    }

    fn bytes(&self, frame: u32, kind: usize) -> Vec<u8> {
        let mut bytes = made_up(frame, kind, self.size[0] as usize * self.size[1] as usize * self.texel);
        if kind == 1 {
            // (A depth is between 0 and 1.)
            bytes.chunks_exact_mut(4).for_each(|t| {
                let depth = f32::from(u16::from_le_bytes([t[0], t[1]])) / 65535.0;
                t.copy_from_slice(&depth.to_le_bytes());
            });
        }
        bytes
    }

    /// Fills it with a frame's bytes on `list`; what it is filled from has to
    /// live until the list has run.
    fn paint(&self, list: &ID3D12GraphicsCommandList, frame: u32, kind: usize) -> ID3D12Resource {
        let host = crate::host::host().unwrap();
        let shape = shape(&self.texture, None).unwrap();
        let (upload, mapped) = host.upload_buffer(crate::hostmem::Pool::Upload, shape.bytes).unwrap();
        let row = self.size[0] as usize * self.texel;
        for (y, bytes) in self.bytes(frame, kind).chunks(row).enumerate() {
            // SAFETY: the buffer has as many rows of the pitch.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), mapped.add(y * shape.pitch as usize), row) };
        }
        // SAFETY: an open list and the texture in its state between lists.
        unsafe {
            list.ResourceBarrier(&[transition(&self.texture, self.state, D3D12_RESOURCE_STATE_COPY_DEST)]);
            let from = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&upload),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: DXGI_FORMAT(shape.rows),
                            Width: self.size[0],
                            Height: self.size[1],
                            Depth: 1,
                            RowPitch: shape.pitch,
                        },
                    },
                },
            };
            let to = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&self.texture),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
            list.ResourceBarrier(&[transition(&self.texture, D3D12_RESOURCE_STATE_COPY_DEST, self.state)]);
        }
        upload
    }

    /// The bytes of a line of the index, without what fills its rows, against
    /// a frame's.
    fn check(&self, data: &[u8], told: &Value, frame: u32, kind: usize) {
        assert_eq!(told["kept"], true, "{told}");
        let number = |name: &str| told[name].as_u64().unwrap() as usize;
        let size = [0, 1].map(|i| told["size"][i].as_u64().unwrap() as usize);
        assert_eq!(told["texture"], json!(self.size));
        assert_eq!(number("at") % PAGE as usize, 0);
        let bytes = self.bytes(frame, kind);
        let (row, whole) = (size[0] * self.texel, self.size[0] as usize * self.texel);
        assert!(row <= number("pitch"));
        for y in 0..size[1] {
            let kept = &data[number("at") + y * number("pitch")..][..row];
            assert!(kept == &bytes[y * whole..][..row], "frame {frame}, kind {kind}, row {y}: other bytes");
        }
    }
}

/// A barrier of the title's kind, from one layout to another.
fn between(texture: &ID3D12Resource, layout: [u32; 2]) -> barriers::Texture {
    let [mut barrier, _] = barriers::around(texture, barriers::WHOLE, layout[0], ACCESS_COPY_SOURCE);
    barrier.sync = [barriers::SYNC_ALL; 2];
    barrier.access = layout.map(|layout| match layout {
        barriers::LAYOUT_UNORDERED_ACCESS => barriers::ACCESS_UNORDERED_ACCESS,
        _ => barriers::ACCESS_COMMON,
    });
    barrier.layout = layout;
    barrier
}

/// The title's side of a made-up frame: what its upscaler reads and writes.
pub(crate) struct TitleSide {
    textures: Vec<(usize, Painted, Arc<HostTexture>)>,
    lists: Vec<HostList>,
}

pub(crate) const RENDER: [u32; 2] = [61, 35];
const UPSCALED: [u32; 2] = [77, 45];

impl TitleSide {
    pub(crate) fn new() -> TitleSide {
        let none = D3D12_RESOURCE_FLAG_NONE;
        let written = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        let common = D3D12_RESOURCE_STATE_COMMON;
        let rest = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
        let of = [
            // (Larger than the frame's part of it.)
            (0, Painted::new(DXGI_FORMAT_R11G11B10_FLOAT, [80, 40], 4, none, common)),
            (1, Painted::new(DXGI_FORMAT_D32_FLOAT, [64, 40], 4, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, common)),
            // One of the layer's own, which the list brings back itself.
            (2, Painted::new(DXGI_FORMAT_R16G16_FLOAT, RENDER, 4, none, rest)),
            (4, Painted::new(DXGI_FORMAT_R8_UNORM, RENDER, 1, written, common)),
            (OUTPUT, Painted::new(DXGI_FORMAT_R16G16B16A16_FLOAT, UPSCALED, 8, written, common)),
        ];
        let textures = of.into_iter().map(|(kind, painted)| {
            let host = match kind {
                2 => HostTexture::own(painted.texture.clone(), rest.0 as u32),
                _ => HostTexture::new_for_test(painted.texture.clone(), barriers::LAYOUT_COMMON),
            };
            (kind, painted, Arc::new(host))
        });
        TitleSide { textures: textures.collect(), lists: Vec::new() }
    }

    /// Frame `n`'s dispatch, recorded and submitted as the title's are.
    pub(crate) fn frame(&mut self, n: u32) {
        let host = crate::host::host().unwrap();
        let list = host.new_list().unwrap();
        let mut sources: [Option<Source>; 7] = std::array::from_fn(|_| None);
        // One the layer has no texture of.
        sources[EXPOSURE] = Some((0x30 as This, None));
        // A mask as the pass of the title's that made it has left it, and the
        // output as the runtime has.
        let written = [barriers::LAYOUT_COMMON, barriers::LAYOUT_UNORDERED_ACCESS];
        let is_written = |kind: usize| matches!(kind, 4 | OUTPUT);
        for (kind, painted, copy) in &self.textures {
            list.hold(Box::new(painted.paint(&list.list, n, *kind)));
            sources[*kind] = Some(((0x100 + kind) as This, Some(copy.clone())));
            if is_written(*kind) {
                barriers::record_textures(&list.list, &[between(&painted.texture, written)]);
            }
            if *kind == 4 {
                list.stated(copy, barriers::WHOLE, barriers::LAYOUT_UNORDERED_ACCESS, true);
            }
        }
        let numbers = Numbers { render: RENDER, upscale: UPSCALED, frame_ms: n as f32, ..Default::default() };
        let key = 0x1000 + n as usize % 7;
        upscaled(&list, key, sources, numbers, None);
        // Back from where they were: the debug layer knows if they are not.
        for (_, painted, _) in self.textures.iter().filter(|(kind, ..)| is_written(*kind)) {
            barriers::record_textures(&list.list, &[between(&painted.texture, [written[1], written[0]])]);
        }
        list.close();
        submitted(&[key as This]);
        host.wait_for_test(&[&list]);
        // (As the title's: used again only later.)
        self.lists.push(list);
        if self.lists.len() > 3 {
            self.lists.remove(0);
        }
    }

    pub(crate) fn check(&self, data: &[u8], line: &Value) {
        let n = line["frame_ms"].as_f64().unwrap() as u32;
        for (kind, painted, _) in &self.textures {
            if *kind != OUTPUT || line["output"]["kept"] == true {
                painted.check(data, &line[UPSCALER[*kind]], n, *kind);
            }
        }
        assert_eq!(line["colour"]["size"], json!(RENDER));
        assert_eq!(line["depth"]["size"], json!([64, 40]), "a depth texture is copied whole");
        assert_eq!(line["exposure"]["kept"], false);
        assert_eq!(line["transparency"], Value::Null);
    }
}

/// A folder of this test's, empty, beside the program: that disk has room.
pub(crate) fn empty_folder(name: &str) -> PathBuf {
    let program = std::env::current_exe().unwrap();
    let folder = program.with_file_name(format!("larp-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    folder
}

/// A take of `asked` into `folder`, with `frame` called for each of the
/// title's frames meanwhile.
pub(crate) fn take(folder: &Path, asked: (u32, u32, u32), mut frame: impl FnMut(u32)) -> (Vec<Value>, Vec<u8>) {
    ON.store(true, Ordering::Relaxed);
    let request = Request { name: "test".into(), asked: Counts { inputs: asked.0, screen: asked.1, check: asked.2 } };
    let maker = std::thread::spawn({
        let folder = folder.to_owned();
        move || make(&request, &folder)
    });
    let mut n = 0;
    while !maker.is_finished() {
        frame(n);
        n += 1;
        assert!(n < 3000, "the take does not end");
    }
    maker.join().unwrap().unwrap();
    assert!(!armed());
    let lines = std::fs::read_to_string(folder.join("test.jsonl")).unwrap();
    (lines.lines().map(|l| serde_json::from_str(l).unwrap()).collect(), std::fs::read(folder.join("test.bin")).unwrap())
}

/// Frames of made-up bytes through the hooks, as the title's go: every byte
/// is in the files, where the index says, and every texture back in the state
/// it was in (each is painted anew from there).
#[test]
#[ignore = "needs a graphics card; writes a few MB beside the test program"]
fn a_take_has_every_byte_of_its_frames() {
    let host = crate::host::host().unwrap();
    if let Some(messages) = &host.messages {
        // SAFETY: a live queue.
        unsafe { messages.ClearStoredMessages() };
    }
    let mut title = TitleSide::new();
    let picture = |state| Painted::new(DXGI_FORMAT_R8G8B8A8_UNORM, UPSCALED, 4, D3D12_RESOURCE_FLAG_NONE, state);
    let rests = D3D12_RESOURCE_STATE_COPY_SOURCE | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
    let [real, bare, made] = [picture(rests), picture(D3D12_RESOURCE_STATE_COPY_DEST), picture(rests)];
    let windows: Vec<Painted> = (0..6).map(|_| {
        Painted::new(DXGI_FORMAT_R8G8B8A8_UNORM, [63, 37], 4, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_STATE_PRESENT)
    }).collect();
    // SAFETY: plain creation.
    let fence: ID3D12Fence = unsafe { host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.unwrap();
    let folder = empty_folder("a-take");
    let (lines, data) = take(&folder, (9, 4, 2), |n| {
        title.frame(n);
        present();
        let pair = [&windows[n as usize * 2 % 6], &windows[(n as usize * 2 + 1) % 6]];
        // SAFETY: lists of ours, waited for before their parts go.
        unsafe {
            let allocator: ID3D12CommandAllocator = host.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let list: ID3D12GraphicsCommandList = host.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).unwrap();
            let mut from = vec![real.paint(&list, n, REAL), made.paint(&list, n, GENERATED), pair[0].paint(&list, n, WINDOW), pair[1].paint(&list, n, WINDOW + 1)];
            // (That one is a copy's target between lists already.)
            let bare_shape = bare.paint_target(&list, n, BARE);
            from.push(bare_shape);
            generated(&list, &Generation {
                real: &real.texture,
                bare: Some(&bare.texture),
                made: Some(&made.texture),
                windows: Some([&pair[0].texture, &pair[1].texture]),
                numbers: Making { by: "MVFG", render: RENDER, ..Default::default() },
            });
            list.Close().unwrap();
            host.run_own(&list, &fence, u64::from(n) + 1).unwrap();
            sent(&fence, u64::from(n) + 1);
            fence.SetEventOnCompletion(u64::from(n) + 1, windows::Win32::Foundation::HANDLE::default()).unwrap();
        }
        for window in pair {
            shown(&window.texture, Instant::now(), None, None, 0);
        }
        std::thread::sleep(Duration::from_millis(5));
    });
    no_errors(host);
    println!("{}", lines[0]);
    assert_eq!(lines[0]["whole"], true);
    assert_eq!(lines[0]["bytes"].as_u64().unwrap() as usize, data.len());
    assert_eq!(lines[0]["given"], json!({ "exposure": 9, "reactive": 9, "transparency": 0 }));
    let of = |what: &str| lines.iter().filter(|l| l["line"] == what).collect::<Vec<_>>();
    let dispatches = of("dispatch");
    assert_eq!(dispatches.len(), 9);
    dispatches.iter().for_each(|line| title.check(&data, line));
    assert_eq!(dispatches.iter().filter(|d| d["output"]["kept"] == true).count(), 2);
    // The frame a present is tied to is the one its pictures were painted for.
    let number = |line: &Value| dispatches[line["frame"].as_u64().unwrap() as usize]["frame_ms"].as_f64().unwrap() as u32;
    let made_lines = of("generation");
    assert_eq!(made_lines.len(), 5);
    for (i, line) in made_lines.iter().enumerate() {
        real.check(&data, &line["real"], number(line), REAL);
        bare.check(&data, &line["without_interface"], number(line), BARE);
        if i >= 3 {
            made.check(&data, &line["generated"], number(line), GENERATED);
        }
    }
    let window_lines = of("window");
    assert_eq!(window_lines.len(), 8);
    for line in window_lines {
        let second = line["kind"] == "own";
        assert!(!line["shown_ms"].is_null());
        windows[0].check(&data, &line["picture"], number(line), WINDOW + usize::from(second));
    }
    let _ = std::fs::remove_dir_all(&folder);
}

impl Painted {
    /// [`Painted::paint`] of a texture that rests as a copy's target.
    fn paint_target(&self, list: &ID3D12GraphicsCommandList, frame: u32, kind: usize) -> ID3D12Resource {
        let away = Painted { texture: self.texture.clone(), size: self.size, texel: self.texel, state: D3D12_RESOURCE_STATE_COPY_SOURCE };
        // SAFETY: an open list; there and back.
        unsafe {
            list.ResourceBarrier(&[transition(&self.texture, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            let upload = away.paint(list, frame, kind);
            list.ResourceBarrier(&[transition(&self.texture, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COPY_DEST)]);
            upload
        }
    }
}

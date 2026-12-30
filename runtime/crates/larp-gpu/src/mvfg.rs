//! The layer's own frame generation from the title's motion vectors and depth: the third of [`crate::dlssfg`]'s
//! generators, beside NVIDIA's and AMD's. It needs neither vendor's runtime, so it runs on any card, and it generates
//! one to five frames to each of the title's (2x to 6x).
//!
//! Ported from the frame generator written for the PS5 version of the same title (`mvfg.hlsl` says where from). Its
//! rules were tuned there against real frames: B's texels are carried to the time being generated (the nearest wins a
//! place), the gaps that leaves get their motion from a pyramid fill checked against A's own motion, and each pixel of
//! the generated frame is taken from A and B where both see it, from the one that does where only one does, and from
//! the same place in both where the title's motion does not describe what is shown (shading that stays in place on
//! screen, text outside the interface plane).
//!
//! It is given what FSR's generation is given ([`Frame`]) and keeps the rest itself: the frame before's picture,
//! depth and motion vectors, copied at the end of each generation into textures of its own. The first frame after it
//! is made, or after a reset, has no frame before: the generated frames are the title's picture.
//!
//! The passes are recorded on [`crate::dlssfg`]'s list, with a root signature, pipelines and a shader-visible heap of
//! their own; the shaders are compiled by `D3DCompile` when the first context is made (`crate::host::compile`,
//! cs_5_1). A failure there makes no context, and [`crate::dlssfg`] says why.
//!
//! The last pass took half of the card's time for all of it. It has a second program for the usual case alone
//! ([`PLAIN`], `Live::CardWork`), which gives the same picture in half the time.
//!
//! [`interface`] is a pass of the same shader for any generator given the title's picture without its interface
//! ([`crate::hudless`]): it puts the interface back, unmoved, over the frames generated from such pictures.
//!
//! The pass that fills the generated picture has a second way to do it (`BETWEEN` in the shader, told there;
//! [`Live::Between`]): sharper and steadier beside the real pictures. It is compiled apart from the others
//! ([`Shared::between`]), and [`filled_line`] says how the pictures were filled and what that took of the card. It has
//! two programs: in one its rule for letters that stand on the screen gives way to lights that move with the scene
//! (`LETTERS` in the shader, [`Live::Letters`]).

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use crate::host::transition;
use crate::live::{self, Live};

const SOURCE: &str = include_str!("mvfg.hlsl");

#[cfg(test)]
mod tests;

/// The most frames generated to one of the title's.
pub(crate) const MOST: u32 = 5;

/// Pyramid levels below the render size (7 textures in all).
const LEVELS: usize = 6;

/// Descriptors in one generated frame's table: t0-t5, then u0 (dilated motion), u1 (keys), u2-u8 (the levels),
/// u9 (the output).
const TABLE: u32 = 16;
const SRVS: u32 = 6;

/// Tables in our heap, used as a ring: each lasts until its list has run.
const TABLES: u32 = 96;
type OutputTables = smallvec::SmallVec<[D3D12_GPU_DESCRIPTOR_HANDLE; 8]>;

#[test]
fn output_tables_stay_inline_and_keep_order() {
    let mut t = OutputTables::new();
    for ptr in 0..u64::from(MOST) {
        t.push(D3D12_GPU_DESCRIPTOR_HANDLE { ptr });
    }
    assert!(!t.spilled());
    assert!(t.iter().map(|h| h.ptr).eq(0..u64::from(MOST)));
}

/// The constants' 32-bit values (`Constants` in the shader).
const CONSTANTS: u32 = 16;

/// The passes, by the shader's PASS number.
const CLEAR: usize = 0;
const PREP: usize = 1;
const KEYS: usize = 2;
const SCATTER: usize = 3;
const DOWN: usize = 4;
const UP: usize = 5;
const RESOLVE: usize = 6;
const INTERFACE: usize = 7;
const PASSES: usize = 8;
/// [`RESOLVE`]'s program for the usual case alone (`PLAIN` in the shader), behind the passes' own.
const PLAIN: usize = PASSES;

// The shader's flags.
const F_DEPTH_INVERTED: u32 = 1;
const F_HDR: u32 = 2;
const F_SHOW_B: u32 = 4;
const F_MVFLIP: u32 = 256;

/// The rules turned off for comparing, as the shader's flag bits: `LARP_MVFG_OFF`, names separated by commas
/// (nogap, noedge, noshade, nocore, noboth, nofringe), and `mvflip` for vectors that point the other way.
fn switches() -> u32 {
    static FLAGS: OnceLock<u32> = OnceLock::new();
    *FLAGS.get_or_init(|| {
        let Ok(list) = std::env::var("LARP_MVFG_OFF") else { return 0 };
        let mut flags = 0;
        for name in list.split(',').map(str::trim) {
            flags |= match name {
                "nogap" => 8,
                "noedge" => 16,
                "noshade" => 32,
                "nocore" => 64,
                "noboth" => 128,
                "mvflip" => F_MVFLIP,
                "nofringe" => 0x8000_0000,
                _ => 0,
            };
        }
        if flags != 0 {
            tracing::info!(flags = format_args!("{flags:#x}"), "MVFG frame generation: rules off by LARP_MVFG_OFF={list}");
        }
        flags
    })
}

/// The last pass's text with its second way in place of the first; with `letters`, its rule for letters that stand on
/// the screen gives way to lights that move with the scene.
fn between_source(letters: bool) -> String {
    let letters = if letters { "#define LETTERS\n" } else { "" };
    format!("#define PASS {RESOLVE}\n#define BETWEEN\n{letters}{SOURCE}")
}

/// Whether the second way fills pictures of `format`: the 8-bit ones it was measured with. It knows no other encoding.
fn between_takes(format: DXGI_FORMAT) -> bool {
    matches!(read_format(format), DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM)
}

/// Compiles `source` and makes its pipeline.
fn pipeline(device: &ID3D12Device, root: &ID3D12RootSignature, source: &str) -> Result<ID3D12PipelineState, String> {
    let code = crate::host::compile(source, windows::core::s!("main"), windows::core::s!("cs_5_1"))
        .map_err(|e| format!("did not compile ({e})"))?;
    // SAFETY: the description points at the live code and root signature through the call.
    unsafe {
        device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(root),
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
            ..Default::default()
        })
    }
    .map_err(|e| format!("has no pipeline ({e})"))
}

/// The program that makes the generated picture, of `format`, under the shader's `flags`: with `Live::CardWork` on
/// (`plain`) the usual case's where the case is that, an 8-bit picture with every rule on, else the one for all cases.
fn resolve_program(plain: bool, format: DXGI_FORMAT, flags: u32) -> usize {
    let eight_bit = matches!(read_format(format), DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM);
    if plain && eight_bit && flags & !(F_DEPTH_INVERTED | F_SHOW_B | F_MVFLIP) == 0 { PLAIN } else { RESOLVE }
}

/// The shader's text for `program`: a pass's, or [`PLAIN`].
fn source(program: usize) -> String {
    let (pass, plain) = if program == PLAIN { (RESOLVE, "#define PLAIN\n") } else { (program, "") };
    format!("#define PASS {pass}\n{plain}{SOURCE}")
}

/// Pictures generated since the last [`line`], by the program of the last pass: the usual case's, the one for all.
static RESOLVED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Beside the card's times (`LARP_CARD_TIMES`), which show what these passes take as "layer: frame generation".
pub(crate) fn line(frames: f64) {
    let [plain, all] = [0, 1].map(|i| RESOLVED[i].swap(0, Relaxed));
    if plain + all > 0 {
        tracing::info!(
            "MVFG frame generation (LARP_CARD_TIMES), pictures a frame by the last pass's program: {:.2} by the usual \
             case's own (LARP_SMOOTH_CARD_WORK), {:.2} by the one for every case",
            plain as f64 / frames,
            all as f64 / frames
        );
    }
}

/// `Constants` in the shader.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Constants {
    rsz: [u32; 2],
    rsz_a: [u32; 2],
    osz: [u32; 2],
    vscale: [f32; 2],
    vscale_a: [f32; 2],
    t: f32,
    level: u32,
    flags: u32,
    near: f32,
    far: f32,
    pad: u32,
}
const _: () = assert!(size_of::<Constants>() == CONSTANTS as usize * 4);

/// What one generation is given.
pub(crate) struct Frame<'a> {
    /// Our copies of the frame's depth and motion vectors, in the state of a shader's read outside the pixel stage.
    pub depth: &'a ID3D12Resource,
    pub vectors: &'a ID3D12Resource,
    /// The title's picture, in the same state; and the generated ones' textures, in the state of unordered access.
    /// Each is left as it was.
    pub picture: &'a ID3D12Resource,
    pub outputs: &'a [ID3D12Resource],
    pub size: [u32; 2],
    pub format: DXGI_FORMAT,
    /// The part of the depth and motion vectors in use, and the vectors' scale to its pixels.
    pub render: [u32; 2],
    pub vectors_scale: [f32; 2],
    /// The two plane distances, in the title's order.
    pub planes: [f32; 2],
    pub depth_inverted: bool,
    pub reset: bool,
}

/// The root signature, the pipelines and the heap, made once for the run.
struct Shared {
    root: ID3D12RootSignature,
    /// By pass, and [`PLAIN`]'s last if it could be made.
    pipelines: Vec<ID3D12PipelineState>,
    /// The last pass's second way once it is there, none if it could not be made, and whether it was asked for: without
    /// `LETTERS`, and with.
    between: [OnceLock<Option<ID3D12PipelineState>>; 2],
    between_asked: [AtomicBool; 2],
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    next: AtomicU32,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Shared {}
// SAFETY: as above.
unsafe impl Sync for Shared {}

fn shared(device: &ID3D12Device) -> Result<&'static Shared, String> {
    static SHARED: OnceLock<Result<Shared, String>> = OnceLock::new();
    SHARED.get_or_init(|| Shared::new(device)).as_ref().map_err(Clone::clone)
}

impl Shared {
    fn new(device: &ID3D12Device) -> Result<Shared, String> {
        let range = |kind, count, at| D3D12_DESCRIPTOR_RANGE {
            RangeType: kind,
            NumDescriptors: count,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: at,
        };
        let ranges = [
            range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, SRVS, 0),
            range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, TABLE - SRVS, SRVS),
        ];
        let params = [
            crate::host::root_param_constants(0, CONSTANTS),
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                        NumDescriptorRanges: ranges.len() as u32,
                        pDescriptorRanges: ranges.as_ptr(),
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
        ];
        let sampler = D3D12_STATIC_SAMPLER_DESC {
            Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
            MaxLOD: f32::MAX,
            ShaderRegister: 0,
            RegisterSpace: 0,
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            ..Default::default()
        };
        let desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: params.len() as u32,
            pParameters: params.as_ptr(),
            NumStaticSamplers: 1,
            pStaticSamplers: &sampler,
            Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
        };
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        // SAFETY: the description points at the live parameters, ranges and sampler; the blob's bytes are used
        // before it is dropped; plain heap creation and queries.
        let (root, views) = unsafe {
            let mut blob: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
            D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)
                .map_err(|e| format!("its root signature ({e})"))?;
            let blob = blob.ok_or("its root signature (no blob)")?;
            let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            let root: ID3D12RootSignature =
                device.CreateRootSignature(0, bytes).map_err(|e| format!("its root signature ({e})"))?;
            let views: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: kind,
                    NumDescriptors: TABLE * TABLES,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .map_err(|e| format!("its heap ({e})"))?;
            (root, views)
        };
        let started = std::time::Instant::now();
        let code = |program| {
            crate::host::compile(&source(program), windows::core::s!("main"), windows::core::s!("cs_5_1"))
                .map_err(|e| format!("its pass {program} did not compile ({e})"))
        };
        let pipeline = |program: usize, code: &[u8]| {
            // SAFETY: the description points at the live code and root signature through the call.
            unsafe {
                device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                    ..Default::default()
                })
            }
            .map_err(|e| format!("its pass {program}'s pipeline ({e})"))
        };
        let mut pipelines: Vec<ID3D12PipelineState> = Vec::with_capacity(PASSES + 1);
        // The last pass's second program beside the others: they take twice as long as it, so the first generated
        // frame waits no longer for it.
        let plain = std::thread::scope(|threads| {
            let plain = std::thread::Builder::new().name("larp-mvfg-plain".into()).spawn_scoped(threads, || code(PLAIN));
            for pass in 0..PASSES {
                pipelines.push(pipeline(pass, &code(pass)?)?);
            }
            Ok::<_, String>(plain.map_err(|e| e.to_string()).and_then(|t| t.join().unwrap_or_else(|_| Err("a panic".into()))))
        })?;
        match plain.and_then(|code| pipeline(PLAIN, &code)) {
            Ok(plain) => pipelines.push(plain),
            Err(e) => tracing::warn!("MVFG frame generation: the usual case is resolved as every other: {e}"),
        }
        tracing::info!(ms = started.elapsed().as_millis() as u64, "MVFG frame generation: {PASSES} passes compiled");
        // SAFETY: plain queries of a live heap and device.
        unsafe {
            Ok(Shared {
                cpu: views.GetCPUDescriptorHandleForHeapStart().ptr,
                gpu: views.GetGPUDescriptorHandleForHeapStart().ptr,
                step: device.GetDescriptorHandleIncrementSize(kind),
                views,
                root,
                pipelines,
                between: [const { OnceLock::new() }; 2],
                between_asked: [const { AtomicBool::new(false) }; 2],
                next: AtomicU32::new(0),
            })
        }
    }

    /// The last pass's second way, the program with or without `letters` ([`between_source`]). The first call for one
    /// has it made, on a thread of its own: the compiler takes about as long over it as over all the passes together,
    /// half a second, and the first generated frame waits for those already. Until it is there the other one fills the
    /// pictures if that was made, else the first way, and for good if it cannot be made.
    fn between(&'static self, letters: bool) -> Option<&'static ID3D12PipelineState> {
        let program = usize::from(letters);
        if let Some(Some(made)) = self.between[program].get() {
            return Some(made);
        }
        if !self.between_asked[program].swap(true, Relaxed) {
            let make = move || {
                // SAFETY: lowers this thread alone, so the compiler takes no processor from the title.
                unsafe {
                    use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
                    let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
                }
                let started = std::time::Instant::now();
                let mut device: Option<ID3D12Device> = None;
                // SAFETY: a live object, and an out pointer of ours.
                let got = unsafe { self.root.GetDevice(&mut device) };
                let made = match (got, &device) {
                    (Ok(()), Some(device)) => pipeline(device, &self.root, &between_source(letters)),
                    (got, _) => Err(format!("has no device ({got:?})")),
                };
                match &made {
                    Ok(_) => tracing::info!(
                        ms = started.elapsed().as_millis() as u64,
                        letters,
                        "MVFG frame generation: the last pass's second way compiled (LARP_LIVE_BETWEEN, LARP_LIVE_LETTERS)"
                    ),
                    Err(why) => tracing::warn!("MVFG frame generation: the last pass's second way {why}; the first is used"),
                }
                let _ = self.between[program].set(made.ok());
            };
            if let Err(error) = std::thread::Builder::new().name("larp-mvfg-between".into()).spawn(make) {
                tracing::warn!(%error, "MVFG frame generation: no thread for the last pass's second way; the first is used");
                let _ = self.between[program].set(None);
            }
        }
        self.between[usize::from(!letters)].get()?.as_ref()
    }
}

/// The ways to fill a generated picture, as [`FILLED`] counts them.
const FIRST: usize = 0;
const BETWEEN: usize = 1;

/// Since the last [`filled_line`], by way: the pictures filled, how many of them were timed on the card, and the microseconds
/// those took.
static FILLED: [[AtomicU64; 3]; 2] = [const { [const { AtomicU64::new(0) }; 3] }; 2];

/// The report's line: how the pictures generated since the last one were filled, and what the last pass takes of the
/// card, so a test that flips the switch sees what each way costs where it is played.
pub(crate) fn filled_line() {
    let [first, between] = [FIRST, BETWEEN].map(|way| {
        let [pictures, timed, us] = FILLED[way].each_ref().map(|n| n.swap(0, Relaxed));
        let took = if timed > 0 { format!(" ({:.2} ms of the card each)", us as f64 / 1e3 / timed as f64) } else { String::new() };
        (pictures, took)
    });
    if first.0 + between.0 > 0 {
        tracing::info!(
            on = live::on(Live::Between),
            letters = live::on(Live::Letters),
            "MVFG frame generation since the last line: {} pictures filled the second way{}, {} the first way{}",
            between.0,
            between.1,
            first.0,
            first.1
        );
    }
}

/// One generation in so many has its last pass timed.
const TIMED_EVERY: u32 = 16;

/// The card's clock around the last pass: two timestamps in one generation of [`TIMED_EVERY`], read at the next one
/// that is timed. By then its list has long run (the tables' ring counts on the same).
struct Clock {
    stamps: ID3D12QueryHeap,
    back: ID3D12Resource,
    /// Timestamps a second.
    rate: u64,
    generations: u32,
    /// How the picture timed last was filled.
    timed: Option<usize>,
}

/// The microseconds between two timestamps; none if they are not two of one picture's.
fn between_stamps([start, end]: [u64; 2], rate: u64) -> Option<u64> {
    let us = end.checked_sub(start)?.checked_mul(1_000_000)?.checked_div(rate)?;
    (1..100_000).contains(&us).then_some(us)
}

impl Clock {
    /// `back`: a read-back buffer of two timestamps. `rate`: those of the queue that runs the lists.
    fn new(device: &ID3D12Device, back: Option<ID3D12Resource>, rate: Option<u64>) -> Option<Clock> {
        let desc = D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: 2, NodeMask: 0 };
        let mut stamps = None;
        // SAFETY: plain creation of a query heap.
        unsafe { device.CreateQueryHeap(&desc, &mut stamps) }.ok()?;
        Some(Clock { stamps: stamps?, back: back?, rate: rate?, generations: 0, timed: None })
    }

    /// Whether to time this generation, whose picture is filled `way`; counts what the one timed before it took.
    fn next(&mut self, way: usize) -> bool {
        self.generations = self.generations.wrapping_add(1);
        if !self.generations.is_multiple_of(TIMED_EVERY) {
            return false;
        }
        if let Some(way) = self.timed.replace(way)
            && let Some(us) = self.read()
        {
            FILLED[way][1].fetch_add(1, Relaxed);
            FILLED[way][2].fetch_add(us, Relaxed);
        }
        true
    }

    fn read(&self) -> Option<u64> {
        let mut data = std::ptr::null_mut();
        // SAFETY: a read-back buffer of two timestamps, which nothing writes now (see [`Clock`]).
        let stamps = unsafe {
            self.back.Map(0, Some(&D3D12_RANGE { Begin: 0, End: 16 }), Some(&mut data)).ok()?;
            let stamps = (!data.is_null()).then(|| data.cast::<[u64; 2]>().read_unaligned());
            self.back.Unmap(0, Some(&D3D12_RANGE::default()));
            stamps?
        };
        between_stamps(stamps, self.rate)
    }

    /// # Safety
    /// An open list for the graphics queue, which has run before this clock's next timed generation.
    unsafe fn mark(&self, list: &ID3D12GraphicsCommandList, end: bool) {
        // SAFETY: the caller's.
        unsafe {
            list.EndQuery(&self.stamps, D3D12_QUERY_TYPE_TIMESTAMP, u32::from(end));
            if end {
                list.ResolveQueryData(&self.stamps, D3D12_QUERY_TYPE_TIMESTAMP, 0, 2, &self.back, 0);
            }
        }
    }
}

/// The frame before: our copies of its picture, depth and motion vectors, the part of the latter in use and their
/// scale; `valid` once a generation has copied them. And the clock, which goes from one generation to the next too.
struct History {
    picture: ID3D12Resource,
    depth: Option<ID3D12Resource>,
    vectors: Option<ID3D12Resource>,
    render: [u32; 2],
    vectors_scale: [f32; 2],
    valid: bool,
    clock: Option<Clock>,
}

/// A frame generation context: for pictures of one size and format, and inputs of one render size at most.
pub(crate) struct Context {
    size: [u32; 2],
    format: DXGI_FORMAT,
    render: [u32; 2],
    dilated: ID3D12Resource,
    keys: ID3D12Resource,
    levels: Vec<ID3D12Resource>,
    level_size: Vec<[u32; 2]>,
    history: Mutex<History>,
    /// The card memory it took, in bytes.
    pub(crate) memory: u64,
}

// SAFETY: D3D12 objects are free-threaded; the history is behind its lock.
unsafe impl Send for Context {}
// SAFETY: as above.
unsafe impl Sync for Context {}

fn heap_default() -> D3D12_HEAP_PROPERTIES {
    D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() }
}

fn make_resource(desc: &D3D12_RESOURCE_DESC, state: D3D12_RESOURCE_STATES, what: &str) -> Result<ID3D12Resource, String> {
    let host = crate::host::host().ok_or("no host device")?;
    let heap = heap_default();
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creation of a resource.
    unsafe { host.device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, desc, state, None, &mut made) }
        .map_err(|e| format!("{what} could not be made ({e})"))?;
    let made = made.ok_or_else(|| format!("{what} could not be made"))?;
    crate::hostmem::committed(crate::hostmem::Pool::FrameGen, &heap, &made);
    Ok(made)
}

fn texture_desc(size: [u32; 2], format: DXGI_FORMAT, flags: D3D12_RESOURCE_FLAGS) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(size[0].max(1)),
        Height: size[1].max(1),
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Flags: flags,
        ..Default::default()
    }
}

/// The state our history copies rest in: a shader's read outside the pixel stage, as the inputs.
const HISTORY_REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;

/// A format a shader can read a texture of `format` through: depth formats and typeless ones by their data.
fn read_format(format: DXGI_FORMAT) -> DXGI_FORMAT {
    match format {
        DXGI_FORMAT_D32_FLOAT | DXGI_FORMAT_R32_TYPELESS => DXGI_FORMAT_R32_FLOAT,
        DXGI_FORMAT_D32_FLOAT_S8X24_UINT | DXGI_FORMAT_R32G8X24_TYPELESS => DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS,
        DXGI_FORMAT_D24_UNORM_S8_UINT | DXGI_FORMAT_R24G8_TYPELESS => DXGI_FORMAT_R24_UNORM_X8_TYPELESS,
        DXGI_FORMAT_D16_UNORM | DXGI_FORMAT_R16_TYPELESS => DXGI_FORMAT_R16_UNORM,
        DXGI_FORMAT_R16G16_TYPELESS => DXGI_FORMAT_R16G16_FLOAT,
        DXGI_FORMAT_R32G32_TYPELESS => DXGI_FORMAT_R32G32_FLOAT,
        DXGI_FORMAT_R16G16B16A16_TYPELESS => DXGI_FORMAT_R16G16B16A16_FLOAT,
        DXGI_FORMAT_R8G8B8A8_TYPELESS => DXGI_FORMAT_R8G8B8A8_UNORM,
        DXGI_FORMAT_B8G8R8A8_TYPELESS => DXGI_FORMAT_B8G8R8A8_UNORM,
        DXGI_FORMAT_R10G10B10A2_TYPELESS => DXGI_FORMAT_R10G10B10A2_UNORM,
        other => other,
    }
}

/// A format the generated pictures can be written through (no sRGB storage).
fn write_format(format: DXGI_FORMAT) -> DXGI_FORMAT {
    match read_format(format) {
        DXGI_FORMAT_R8G8B8A8_UNORM_SRGB => DXGI_FORMAT_R8G8B8A8_UNORM,
        DXGI_FORMAT_B8G8R8A8_UNORM_SRGB => DXGI_FORMAT_B8G8R8A8_UNORM,
        other => other,
    }
}

impl Context {
    /// A context for pictures of `size` and `format`, from inputs of `render` at most.
    pub(crate) fn make(size: [u32; 2], format: DXGI_FORMAT, render: [u32; 2]) -> Result<Context, String> {
        let host = crate::host::host().ok_or("no host device")?;
        shared(&host.device)?;
        let uav = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        let state = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        let dilated = make_resource(&texture_desc(render, DXGI_FORMAT_R16G16B16A16_FLOAT, uav), state, "the dilated motion")?;
        let elements = u64::from(render[0].max(1)) * u64::from(render[1].max(1));
        let keys_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: elements * 4,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_UNKNOWN,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: uav,
            ..Default::default()
        };
        let keys = make_resource(&keys_desc, state, "the scatter keys")?;
        let mut levels = Vec::with_capacity(LEVELS + 1);
        let mut level_size = Vec::with_capacity(LEVELS + 1);
        let mut s = render;
        for l in 0..=LEVELS {
            if l > 0 {
                s = [s[0].div_ceil(2).max(1), s[1].div_ceil(2).max(1)];
            }
            levels.push(make_resource(&texture_desc(s, DXGI_FORMAT_R16G16B16A16_FLOAT, uav), state, "a motion level")?);
            level_size.push(s);
        }
        let picture = make_resource(&texture_desc(size, format, D3D12_RESOURCE_FLAG_NONE), HISTORY_REST, "the picture before")?;
        let memory = 8 * u64::from(render[0]) * u64::from(render[1]) * 2 + elements * 4 + 4 * u64::from(size[0]) * u64::from(size[1]);
        Ok(Context {
            size,
            format,
            render,
            dilated,
            keys,
            levels,
            level_size,
            history: Mutex::new(History {
                picture,
                depth: None,
                vectors: None,
                render: [0, 0],
                vectors_scale: [0.0, 0.0],
                valid: false,
                clock: Clock::new(
                    &host.device,
                    host.read_back_buffer(crate::hostmem::Pool::ReadBack, 16),
                    host.graphics_timestamp_frequency(),
                ),
            }),
            memory,
        })
    }

    /// Records the generation of `f.outputs.len()` frames between the frame before and `f`'s picture on `list`,
    /// at even steps; Err: what failed.
    pub(crate) fn generate(&self, list: &ID3D12GraphicsCommandList, f: &Frame) -> Result<(), String> {
        let host = crate::host::host().ok_or("no host device")?;
        let device = &host.device;
        let shared = shared(device)?;
        if f.size != self.size || f.format != self.format || f.render[0] > self.render[0] || f.render[1] > self.render[1] {
            return Err(format!(
                "the frame ({}x{} format {}, render {}x{}) does not fit the context",
                f.size[0], f.size[1], f.format.0, f.render[0], f.render[1]
            ));
        }
        let count = f.outputs.len().min(MOST as usize);
        if count == 0 {
            return Ok(());
        }
        let mut history = self.history.lock().unwrap_or_else(|e| e.into_inner());
        // Our copies of the frame's depth and motion vectors for the next generation: like the inputs, made again
        // when theirs change.
        let like = |r: &ID3D12Resource| {
            // SAFETY: a live resource.
            let mut d = unsafe { r.GetDesc() };
            d.Alignment = 0;
            d.Flags &= D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL;
            d
        };
        let fits = |ours: &Option<ID3D12Resource>, theirs: &ID3D12Resource| {
            ours.as_ref().is_some_and(|o| {
                // SAFETY: live resources.
                let (a, b) = unsafe { (o.GetDesc(), theirs.GetDesc()) };
                (a.Width, a.Height, a.Format) == (b.Width, b.Height, b.Format)
            })
        };
        if !fits(&history.depth, f.depth) || !fits(&history.vectors, f.vectors) {
            history.depth = Some(make_resource(&like(f.depth), HISTORY_REST, "the depth before")?);
            history.vectors = Some(make_resource(&like(f.vectors), HISTORY_REST, "the motion vectors before")?);
            history.valid = false;
        }
        // The last pass's way: the first until the second is compiled, which the first frame asks for.
        let between = (live::on(Live::Between) && between_takes(f.format) && switches() & !F_MVFLIP == 0)
            .then(|| shared.between(live::on(Live::Letters)))
            .flatten();
        let way = if between.is_some() { BETWEEN } else { FIRST };
        // (what follows no frame is the title's picture, whichever way: neither counted nor timed)
        let filled = history.valid && !f.reset;
        let timed = filled && history.clock.as_mut().is_some_and(|clock| clock.next(way));
        let (Some(depth_a), Some(vectors_a)) = (history.depth.as_ref(), history.vectors.as_ref()) else {
            return Err("no copies of the frame before".to_owned());
        };
        let show_b = !history.valid || f.reset;
        let mut flags = switches();
        if f.depth_inverted {
            flags |= F_DEPTH_INVERTED;
        }
        if read_format(f.format) == DXGI_FORMAT_R16G16B16A16_FLOAT {
            flags |= F_HDR;
        }
        if show_b {
            flags |= F_SHOW_B;
        }
        let a_render = if history.valid { history.render } else { f.render };
        let a_scale = if history.valid { history.vectors_scale } else { f.vectors_scale };
        let base = Constants {
            rsz: [f.render[0].max(1), f.render[1].max(1)],
            rsz_a: [a_render[0].max(1), a_render[1].max(1)],
            osz: f.size,
            vscale: f.vectors_scale,
            vscale_a: a_scale,
            t: 0.5,
            level: 0,
            flags,
            near: f.planes[0],
            far: f.planes[1],
            pad: 0,
        };

        // The tables: one per generated frame, alike but for the output.
        let first = shared.next.fetch_add(count as u32, Relaxed);
        let srv = |resource: &ID3D12Resource, format: DXGI_FORMAT, at: D3D12_CPU_DESCRIPTOR_HANDLE| {
            let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: read_format(format),
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, ..Default::default() },
                },
            };
            // SAFETY: a live resource and a slot of our heap.
            unsafe { device.CreateShaderResourceView(resource, Some(&desc), at) };
        };
        let uav_tex = |resource: &ID3D12Resource, format: DXGI_FORMAT, at: D3D12_CPU_DESCRIPTOR_HANDLE| {
            let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: format,
                ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 } },
            };
            // SAFETY: a live resource and a slot of our heap.
            unsafe { device.CreateUnorderedAccessView(resource, None::<&ID3D12Resource>, Some(&desc), at) };
        };
        let format_of = |r: &ID3D12Resource| {
            // SAFETY: a live resource.
            unsafe { r.GetDesc() }.Format
        };
        // Current and history resources are identical for all interpolation phases.
        let formats = [
            format_of(f.depth),
            format_of(f.vectors),
            format_of(depth_a),
            format_of(vectors_a),
        ];
        let mut tables = OutputTables::new();
        for k in 0..count {
            let slot = (first + k as u32) % TABLES * TABLE;
            let cpu = |at: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: shared.cpu + ((slot + at) * shared.step) as usize };
            srv(&history.picture, f.format, cpu(0));
            srv(f.picture, f.format, cpu(1));
            srv(f.depth, formats[0], cpu(2));
            srv(f.vectors, formats[1], cpu(3));
            srv(depth_a, formats[2], cpu(4));
            srv(vectors_a, formats[3], cpu(5));
            uav_tex(&self.dilated, DXGI_FORMAT_R16G16B16A16_FLOAT, cpu(6));
            let keys = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R32_UINT,
                ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_UAV {
                        FirstElement: 0,
                        NumElements: self.render[0].max(1) * self.render[1].max(1),
                        ..Default::default()
                    },
                },
            };
            // SAFETY: a live buffer and a slot of our heap.
            unsafe { device.CreateUnorderedAccessView(&self.keys, None::<&ID3D12Resource>, Some(&keys), cpu(7)) };
            for (l, level) in self.levels.iter().enumerate() {
                uav_tex(level, DXGI_FORMAT_R16G16B16A16_FLOAT, cpu(8 + l as u32));
            }
            uav_tex(&f.outputs[k], write_format(f.format), cpu(15));
            tables.push(D3D12_GPU_DESCRIPTOR_HANDLE { ptr: shared.gpu + u64::from(slot * shared.step) });
        }

        let resolve = resolve_program(live::on(Live::CardWork) && shared.pipelines.len() > PLAIN, f.format, flags);
        RESOLVED[usize::from(resolve != PLAIN)].fetch_add(count as u64, Relaxed);
        let groups = |s: [u32; 2]| (s[0].div_ceil(8), s[1].div_ceil(8));
        let all_uav = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER { pResource: std::mem::ManuallyDrop::new(None) }),
            },
        };
        // SAFETY: an open list; our heap, root signature and pipelines, live for the run; tables written above;
        // resources that live at least as long as the list (the context's, kept by the caller until its lists have
        // run; the caller's inputs and pictures, likewise).
        unsafe {
            let dispatch = |pass: usize, table: D3D12_GPU_DESCRIPTOR_HANDLE, c: &Constants, size: [u32; 2]| {
                list.SetPipelineState(between.filter(|_| pass == resolve).unwrap_or(&shared.pipelines[pass]));
                list.SetComputeRoot32BitConstants(0, CONSTANTS, (c as *const Constants).cast(), 0);
                list.SetComputeRootDescriptorTable(1, table);
                let (x, y) = groups(size);
                list.Dispatch(x, y, 1);
                list.ResourceBarrier(std::slice::from_ref(&all_uav));
            };
            list.SetDescriptorHeaps(&[Some(shared.views.clone())]);
            list.SetComputeRootSignature(&shared.root);
            if !show_b {
                dispatch(PREP, tables[0], &base, f.render);
            }
            for (k, &table) in tables.iter().enumerate() {
                let mut c = base;
                c.t = (k + 1) as f32 / (count + 1) as f32;
                if !show_b {
                    dispatch(CLEAR, table, &c, f.render);
                    dispatch(KEYS, table, &c, f.render);
                    dispatch(SCATTER, table, &c, f.render);
                    for l in 0..LEVELS {
                        c.level = l as u32;
                        dispatch(DOWN, table, &c, self.level_size[l + 1]);
                    }
                    for l in (0..LEVELS).rev() {
                        c.level = l as u32;
                        dispatch(UP, table, &c, self.level_size[l]);
                    }
                    c.level = 0;
                }
                let clock = history.clock.as_ref().filter(|_| timed && k == 0);
                if let Some(clock) = clock {
                    clock.mark(list, false);
                }
                dispatch(resolve, table, &c, f.size);
                if let Some(clock) = clock {
                    clock.mark(list, true);
                }
            }
            // This frame becomes the frame before.
            let copy = |from: &ID3D12Resource, to: &ID3D12Resource| {
                list.ResourceBarrier(&[
                    transition(from, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COPY_SOURCE),
                    transition(to, HISTORY_REST, D3D12_RESOURCE_STATE_COPY_DEST),
                ]);
                list.CopyResource(to, from);
                list.ResourceBarrier(&[
                    transition(from, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                    transition(to, D3D12_RESOURCE_STATE_COPY_DEST, HISTORY_REST),
                ]);
            };
            copy(f.picture, &history.picture);
            copy(f.depth, depth_a);
            copy(f.vectors, vectors_a);
        }
        if filled {
            FILLED[way][0].fetch_add(count as u64, Relaxed);
        }
        history.render = f.render;
        history.vectors_scale = f.vectors_scale;
        history.valid = true;
        Ok(())
    }
}

/// Whether [`interface`] can run: its shader compiled (the first call compiles it).
pub(crate) fn interface_ready() -> bool {
    crate::host::host().is_some_and(|host| shared(&host.device).is_ok())
}

/// Records on `list` the title's interface put back over `outputs`, frames generated from its pictures without it:
/// where `picture` (the title's) and `hudless` (the same before the interface was drawn, [`crate::hudless`]) differ,
/// `picture`'s, unmoved, so the interface does not move with the scene. `picture` and `hudless` of `size` and
/// `format`, in the state of a shader's read outside the pixel stage; the outputs in that of unordered access; each
/// left as it was. Err: what failed.
pub(crate) fn interface(
    list: &ID3D12GraphicsCommandList,
    picture: &ID3D12Resource,
    hudless: &ID3D12Resource,
    outputs: &[ID3D12Resource],
    size: [u32; 2],
    format: DXGI_FORMAT,
) -> Result<(), String> {
    let host = crate::host::host().ok_or("no host device")?;
    let device = &host.device;
    let shared = shared(device)?;
    // SAFETY: live resources.
    let (a, b) = unsafe { (picture.GetDesc(), hudless.GetDesc()) };
    if (a.Width, a.Height) != (b.Width, b.Height) || read_format(a.Format) != read_format(b.Format) {
        return Err(format!(
            "the picture ({}x{} format {}) and the one without the interface ({}x{} format {}) differ",
            a.Width, a.Height, a.Format.0, b.Width, b.Height, b.Format.0
        ));
    }
    if outputs.is_empty() {
        return Ok(());
    }
    let mut flags = 0;
    if read_format(format) == DXGI_FORMAT_R16G16B16A16_FLOAT {
        flags |= F_HDR;
    }
    let constants = Constants { osz: size, flags, ..Default::default() };
    // One table a frame: t0 the picture, t1 the one without the interface, u9 the frame; the pass reads no other.
    let first = shared.next.fetch_add(outputs.len() as u32, Relaxed);
    let srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: read_format(format),
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, ..Default::default() },
        },
    };
    let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: write_format(format),
        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 } },
    };
    let mut tables = OutputTables::new();
    for (k, output) in outputs.iter().enumerate() {
        let slot = (first + k as u32) % TABLES * TABLE;
        let cpu = |at: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: shared.cpu + ((slot + at) * shared.step) as usize };
        // SAFETY: live resources and slots of our heap.
        unsafe {
            device.CreateShaderResourceView(picture, Some(&srv), cpu(0));
            device.CreateShaderResourceView(hudless, Some(&srv), cpu(1));
            device.CreateUnorderedAccessView(output, None::<&ID3D12Resource>, Some(&uav), cpu(15));
        }
        tables.push(D3D12_GPU_DESCRIPTOR_HANDLE { ptr: shared.gpu + u64::from(slot * shared.step) });
    }
    let all_uav = D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER { pResource: std::mem::ManuallyDrop::new(None) }),
        },
    };
    // SAFETY: an open list; our heap, root signature and pipeline, live for the run; tables written above; the
    // caller's resources live until the list has run.
    unsafe {
        // (the generator's writes to the frames finished before they are read here)
        list.ResourceBarrier(std::slice::from_ref(&all_uav));
        list.SetDescriptorHeaps(&[Some(shared.views.clone())]);
        list.SetComputeRootSignature(&shared.root);
        list.SetPipelineState(&shared.pipelines[INTERFACE]);
        list.SetComputeRoot32BitConstants(0, CONSTANTS, (&constants as *const Constants).cast(), 0);
        for table in tables {
            list.SetComputeRootDescriptorTable(1, table);
            list.Dispatch(size[0].div_ceil(8), size[1].div_ceil(8), 1);
        }
        list.ResourceBarrier(std::slice::from_ref(&all_uav));
    }
    Ok(())
}

#[cfg(test)]
mod between_tests;

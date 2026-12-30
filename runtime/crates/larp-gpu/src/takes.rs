//! Takes: a few frames in a row written down byte for byte, for tests.
//!
//! What flickers can only be told from pictures, and a change of the
//! upscaler's tuning or of the generated pictures can only be compared on
//! the same frames. So with `LARP_TAKES=<folder>` a line of
//! `take=<name>` in the file of the live switches (`crate::live`), with a
//! name not seen before, keeps of the next frames
//!
//! * at the upscaler's dispatch (`crate::fsr`) every texture the title hands
//!   it, the output, and all numbers of the dispatch;
//! * at the present (`crate::dlssfg`, `crate::host`) the real picture as
//!   frame generation reads it, the one without the interface where one is
//!   read, the generated one, and every picture handed to the window, scaled
//!   as the window has it, with the time it was presented.
//!
//! `take=<name>,inputs=48,screen=24,check=4` says how many frames of each:
//! the upscaler's inputs, the pictures of the present, and what can be worked
//! out again from those and is only there to check that (the upscaler's
//! output, the generated picture at its full size). All end at the same
//! frame. Depth and motion vectors are kept for either of the first two. A
//! take takes at most 1.2 GB and a third of the free RAM, and gets shorter
//! where that is too little ([`fit`]).
//!
//! The bytes go to `<name>.bin`, one picture behind the other, and what they
//! are to `<name>.jsonl`: a line of the take, then one for each dispatch,
//! generation and picture of the window.
//!
//! The copies are recorded into the lists that already name the textures,
//! right behind their use, and leave every texture in the layout it was in.
//! What they go to is made before the first of them, by a thread of low
//! priority, which also writes the files once the take is over: no frame waits
//! for either. Without `LARP_TAKES` nothing here is ever armed, and each of
//! the places that ask costs one load.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, mpsc};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::Interface;
use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_LOWEST, THREAD_PRIORITY_NORMAL};

use crate::barriers::{self, ACCESS_COPY_SOURCE};
use crate::dlssfg::Camera;
use crate::host::{HostList, QueueFence, transition};
use crate::object::This;
use crate::resource::HostTexture;
use crate::screen::Kind;

/// The most a take may hold of the PC's memory.
const MOST_BYTES: u64 = 1_200_000_000;
/// What stays free on the disk whatever is asked for. Not less than the store
/// of decoded textures wants: with under 16 GB free it deletes its own at the
/// next start (`LARP_KEEP_MIN_FREE_MB`), and they take long to make again.
const DISK_LEAST: u64 = 20 << 30;
/// Most of a buffer the pictures go to: small enough that making one holds
/// nobody up.
const BUFFER: u64 = 32 << 20;
/// Each picture begins at a page: a file written past the system's cache is
/// written in whole sectors, and pages can be mapped where it is read.
const PAGE: u64 = 4096;
/// Frames of input after which the upscaler's history is what it would be
/// without the reset a replay begins with. Fewer are only kept if asked for.
const SETTLED: u32 = 16;
/// The fewest frames of the window's pictures a take is cut down to.
const FEW: u32 = 6;
const MOST_FRAMES: u32 = 1000;

/// The kinds of pictures in a take. The first seven stand where the
/// upscaler's dispatch has them.
const KINDS: usize = 11;
const DEPTH: usize = 1;
const VECTORS: usize = 2;
const EXPOSURE: usize = 3;
const OUTPUT: usize = 6;
const REAL: usize = 7;
const BARE: usize = 8;
const GENERATED: usize = 9;
const WINDOW: usize = 10;
const UPSCALER: [&str; 7] = ["colour", "depth", "vectors", "exposure", "reactive", "transparency", "output"];

/// How many of the take's last frames are kept of each group.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Counts {
    /// What the upscaler reads.
    inputs: u32,
    /// The pictures of the present.
    screen: u32,
    /// What can be worked out again: the upscaler's output and the generated
    /// picture before it is scaled.
    check: u32,
}

impl Default for Counts {
    fn default() -> Counts {
        Counts { inputs: 48, screen: 24, check: 4 }
    }
}

impl Counts {
    /// A generated picture is made of two real ones, so there is one frame
    /// more of those.
    fn real(self) -> u32 {
        if self.screen == 0 { 0 } else { self.screen + 1 }
    }

    fn frames(self) -> u32 {
        self.inputs.max(self.real()).max(self.check)
    }

    /// Of how many of the last frames a picture of `kind` is kept.
    fn of(self, kind: usize) -> u32 {
        match kind {
            // Frame generation reads these two as well, and what only moved
            // is told from what flickers by them.
            DEPTH | VECTORS => self.inputs.max(self.real()),
            0..OUTPUT => self.inputs,
            OUTPUT => self.check,
            REAL | BARE => self.real(),
            GENERATED => self.check.min(self.screen),
            _ => self.screen,
        }
    }

    fn told(self) -> Value {
        json!({ "inputs": self.inputs, "screen": self.screen, "check": self.check })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Request {
    name: String,
    asked: Counts,
}

/// What stands behind `take=`.
fn request(value: &str) -> Result<Request, String> {
    let mut parts = value.split(',').map(str::trim);
    let name = parts.next().unwrap_or_default();
    // (It names two files.)
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
    if name.is_empty() || name.len() > 64 || name.starts_with('.') || !name.chars().all(plain) {
        return Err("a name has letters, digits, - _ and . only, and at most 64 of them".into());
    }
    let mut asked = Counts::default();
    for part in parts.filter(|part| !part.is_empty()) {
        let number = part.split_once('=').and_then(|(what, n)| Some((what.trim(), n.trim().parse::<u32>().ok()?)));
        match number {
            Some(("inputs", n)) if n <= MOST_FRAMES => asked.inputs = n,
            Some(("screen", n)) if n <= MOST_FRAMES => asked.screen = n,
            Some(("check", n)) if n <= MOST_FRAMES => asked.check = n,
            _ => return Err(format!("\"{part}\" is none of inputs=, screen= and check= with a number up to {MOST_FRAMES}")),
        }
    }
    if asked.frames() == 0 {
        return Err("nothing is asked for".into());
    }
    Ok(Request { name: name.to_owned(), asked })
}

/// A picture's kind, and how it lies in the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Shape {
    /// The texture's own format, flags and size.
    format: i32,
    flags: i32,
    texture: [u32; 2],
    /// The part of it that is kept, and the format its rows are in.
    size: [u32; 2],
    rows: i32,
    pitch: u32,
    /// With what fills its last page.
    bytes: u64,
}

/// How subresource 0 of `texture` is kept: all of it, or only its first
/// `part`, which is as much as the frame uses. None if it is no plain texture.
fn shape(texture: &ID3D12Resource, part: Option<[u32; 2]>) -> Option<Shape> {
    let host = crate::host::host()?;
    // SAFETY: a plain query of a live resource.
    let mut desc = unsafe { texture.GetDesc() };
    if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D || desc.SampleDesc.Count != 1 {
        return None;
    }
    let whole = [u32::try_from(desc.Width).ok()?, desc.Height];
    // (A depth texture is copied whole or not at all.)
    let depth = desc.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL);
    let size = match part {
        Some([w, h]) if !depth && w != 0 && h != 0 && w <= whole[0] && h <= whole[1] => [w, h],
        _ => whole,
    };
    (desc.Width, desc.Height) = (u64::from(size[0]), size[1]);
    (desc.MipLevels, desc.DepthOrArraySize, desc.Alignment) = (1, 1, 0);
    let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
    let mut total = 0;
    // SAFETY: a description of a texture of one level; outputs for one subresource.
    unsafe { host.device.GetCopyableFootprints(&desc, 0, 1, 0, Some(&mut footprint), None, None, Some(&mut total)) };
    let of = footprint.Footprint;
    if total == u64::MAX || of.RowPitch == 0 {
        return None;
    }
    Some(Shape {
        format: desc.Format.0,
        flags: desc.Flags.0,
        texture: whole,
        size,
        rows: of.Format.0,
        pitch: of.RowPitch,
        bytes: total.next_multiple_of(PAGE),
    })
}

/// The bytes of one picture of each kind (0: there is none), and how many
/// pictures the window gets of each real frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Sizes {
    each: [u64; KINDS],
    windows: u32,
}

impl Sizes {
    fn count(&self, of: Counts, kind: usize) -> u32 {
        of.of(kind) * if kind == WINDOW { self.windows } else { 1 }
    }

    fn bytes(&self, of: Counts) -> u64 {
        (0..KINDS).map(|kind| u64::from(self.count(of, kind)) * self.each[kind]).sum()
    }
}

/// What of `asked` has room in `room` bytes. Where all of it has not, all
/// groups get shorter by the same part, but the upscaler's inputs not below
/// what its history needs to settle: those kept above that are what a replay
/// can be judged by.
fn fit(asked: Counts, sizes: &Sizes, room: u64) -> Option<Counts> {
    if sizes.bytes(asked) <= room {
        return Some(asked);
    }
    let part = |n: u32, percent: u32, least: u32| (n * percent).div_ceil(100).max(least.min(n));
    (1..=100).rev().map(|percent| Counts {
        inputs: part(asked.inputs, percent, SETTLED),
        screen: part(asked.screen, percent, FEW),
        check: asked.check.min(2),
    }).find(|&now| sizes.bytes(now) <= room)
}

/// How much a take may hold with `free` bytes of the PC's memory free.
fn room(free: u64) -> u64 {
    MOST_BYTES.min(free / 3)
}

/// A picture's place: in one of the take's buffers, and in the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Spot {
    buffer: usize,
    offset: u64,
    at: u64,
}

/// The places for the pictures of one kind.
#[derive(Default)]
struct Pool {
    bytes: u64,
    spots: Vec<Spot>,
    used: usize,
}

impl Pool {
    fn spot(&mut self, shape: &Shape) -> Result<Spot, &'static str> {
        if shape.bytes > self.bytes {
            return Err("larger than when the take was planned, or not there then");
        }
        let spot = self.spots.get(self.used).copied().ok_or("the take has no room left for one of its kind")?;
        self.used += 1;
        Ok(spot)
    }
}

/// The buffers' sizes and the pictures' places in them, kind behind kind.
/// The file is the buffers one behind the other, so nothing is left between
/// two pictures.
fn lay(of: Counts, sizes: &Sizes) -> (Vec<u64>, [Pool; KINDS]) {
    let mut buffers: Vec<u64> = Vec::new();
    let mut at = 0;
    let pools = std::array::from_fn(|kind| {
        let bytes = sizes.each[kind];
        let count = if bytes == 0 { 0 } else { sizes.count(of, kind) };
        let spots = (0..count).map(|_| {
            if !buffers.last().is_some_and(|used| used + bytes <= BUFFER) {
                buffers.push(0);
            }
            let buffer = buffers.len() - 1;
            let spot = Spot { buffer, offset: buffers[buffer], at };
            buffers[buffer] += bytes;
            at += bytes;
            spot
        });
        Pool { bytes, spots: spots.collect(), used: 0 }
    });
    (buffers, pools)
}

/// What became of the list a copy was recorded into.
enum Step {
    Recorded,
    /// Sent to a queue of the title's lists.
    Queue(QueueFence),
    /// Sent with a fence of the presenter's behind it.
    Own(ID3D12Fence, u64),
    Ran,
    Lost,
}

struct Fate(Mutex<Step>);

impl Fate {
    fn new() -> Arc<Fate> {
        Arc::new(Fate(Mutex::new(Step::Recorded)))
    }

    fn sent(&self, behind: Step) {
        *held(&self.0) = behind;
    }

    /// Whether it is known by now whether the card has made the copies.
    fn settled(&self) -> bool {
        let mut step = held(&self.0);
        let ran = match &*step {
            Step::Recorded => return false,
            Step::Ran | Step::Lost => return true,
            Step::Queue(fence) => fence.is_complete(),
            // SAFETY: a live fence.
            Step::Own(fence, value) => (unsafe { fence.GetCompletedValue() }) >= *value,
        };
        if ran {
            *step = if crate::ffx::device_removed() { Step::Lost } else { Step::Ran };
        }
        ran
    }

    fn ran(&self) -> bool {
        matches!(*held(&self.0), Step::Ran)
    }
}

/// The fate of a list of the title's, told once it is sent; a list reset or
/// let go without that never runs.
struct Told(Arc<Fate>);

impl Told {
    fn sent(self, fence: QueueFence) {
        self.0.sent(if fence.value == u64::MAX { Step::Lost } else { Step::Queue(fence) });
    }
}

impl Drop for Told {
    fn drop(&mut self) {
        let mut step = held(&self.0.0);
        if matches!(*step, Step::Recorded) {
            *step = Step::Lost;
        }
    }
}

/// The numbers of a dispatch, as the runtime was given them.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Numbers {
    pub(crate) jitter: [f32; 2],
    pub(crate) vectors_scale: [f32; 2],
    pub(crate) render: [u32; 2],
    pub(crate) upscale: [u32; 2],
    pub(crate) sharpness: f32,
    pub(crate) frame_ms: f32,
    pub(crate) pre_exposure: f32,
    /// The title asked for a reset; the runtime was given one.
    pub(crate) reset_asked: bool,
    pub(crate) reset: bool,
    pub(crate) planes: [f32; 2],
    pub(crate) fov: f32,
    pub(crate) meters: f32,
    pub(crate) flags: u32,
    /// The states the title says its textures are in.
    pub(crate) states: [u32; 7],
    /// Of the context: an address that tells it from another, its flags and
    /// sizes.
    pub(crate) context: u64,
    pub(crate) context_flags: u32,
    pub(crate) max_render: [u32; 2],
    pub(crate) max_upscale: [u32; 2],
    /// The tuning values the context has.
    pub(crate) tuning: crate::fsr::tuning::Values,
}

/// A dispatch of the title's to its upscaler: its textures in the
/// description's order.
pub(crate) struct Upscaled {
    pub(crate) named: [This; 7],
    pub(crate) numbers: Numbers,
}

/// What frame generation made of a frame, with its textures as they rest
/// between uses: the real and the generated picture readable by a copy, the
/// one without the interface as a copy's target, those for the window as a
/// buffer of the swap chain does.
pub(crate) struct Generation<'a> {
    pub(crate) real: &'a ID3D12Resource,
    pub(crate) bare: Option<&'a ID3D12Resource>,
    pub(crate) made: Option<&'a ID3D12Resource>,
    /// The generated and the real picture as the window gets them.
    pub(crate) windows: Option<[&'a ID3D12Resource; 2]>,
    pub(crate) numbers: Making,
}

/// The numbers of a [`Generation`].
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Making {
    pub(crate) by: &'static str,
    pub(crate) reset: bool,
    pub(crate) render: [u32; 2],
    pub(crate) vectors_scale: [f32; 2],
    pub(crate) planes: [f32; 2],
    pub(crate) depth_inverted: bool,
    /// The format the pictures are read in.
    pub(crate) format: i32,
    /// How many of the title's planes lie over the picture in the window.
    pub(crate) over: usize,
}

/// A picture as a line of the index has it.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Named {
    /// None was given.
    No,
    /// One that has no texture on the card, or none that can be copied.
    Unknown,
    Kept(Shape, u64),
    Left(Shape, &'static str),
}

fn format_name(format: i32) -> &'static str {
    match format {
        2 => "R32G32B32A32_FLOAT",
        9 => "R16G16B16A16_TYPELESS",
        10 => "R16G16B16A16_FLOAT",
        16 => "R32G32_FLOAT",
        19 => "R32G8X24_TYPELESS",
        20 => "D32_FLOAT_S8X24_UINT",
        23 => "R10G10B10A2_TYPELESS",
        24 => "R10G10B10A2_UNORM",
        26 => "R11G11B10_FLOAT",
        27 => "R8G8B8A8_TYPELESS",
        28 => "R8G8B8A8_UNORM",
        29 => "R8G8B8A8_UNORM_SRGB",
        33 => "R16G16_TYPELESS",
        34 => "R16G16_FLOAT",
        35 => "R16G16_UNORM",
        37 => "R16G16_SNORM",
        39 => "R32_TYPELESS",
        40 => "D32_FLOAT",
        41 => "R32_FLOAT",
        44 => "R24G8_TYPELESS",
        45 => "D24_UNORM_S8_UINT",
        53 => "R16_TYPELESS",
        54 => "R16_FLOAT",
        55 => "D16_UNORM",
        56 => "R16_UNORM",
        60 => "R8_TYPELESS",
        61 => "R8_UNORM",
        87 => "B8G8R8A8_UNORM",
        _ => "?",
    }
}

impl Named {
    /// `ran`: the card has made the copies of its list.
    fn told(&self, ran: bool) -> Value {
        let of = |shape: &Shape| json!({
            "format": shape.format,
            "format_name": format_name(shape.format),
            "flags": shape.flags,
            "texture": shape.texture,
            "size": shape.size,
        });
        match self {
            Named::No => Value::Null,
            Named::Unknown => json!({ "kept": false, "why": "no texture on the card that can be copied" }),
            Named::Left(shape, why) => {
                let mut told = of(shape);
                (told["kept"], told["why"]) = (json!(false), json!(why));
                told
            }
            Named::Kept(shape, _) if !ran => {
                let mut told = of(shape);
                (told["kept"], told["why"]) = (json!(false), json!("the list with its copy did not run"));
                told
            }
            Named::Kept(shape, at) => {
                let mut told = of(shape);
                told["kept"] = json!(true);
                told["rows_format"] = json!(shape.rows);
                told["pitch"] = json!(shape.pitch);
                told["at"] = json!(at);
                told["bytes"] = json!(shape.bytes);
                told
            }
        }
    }
}

struct Dispatch {
    at: Instant,
    numbers: Numbers,
    camera: Option<Camera>,
    textures: [Named; 7],
    submitted: bool,
    fate: Arc<Fate>,
}

struct Made {
    frame: Option<usize>,
    at: Instant,
    of: Making,
    real: Named,
    bare: Named,
    made: Named,
    fate: Arc<Fate>,
}

/// When a picture of the window was presented, and what for.
#[derive(Clone, Copy)]
struct Shown {
    at: Instant,
    due: Option<Instant>,
    ready: Option<Instant>,
    result: i32,
}

struct Window {
    frame: Option<usize>,
    kind: Kind,
    /// The texture's address while it is this picture that it holds.
    key: usize,
    at: Instant,
    picture: Named,
    shown: Option<Shown>,
    fate: Arc<Fate>,
}

/// A copy to record, if one is: what of the texture, and where to.
type Place = Option<(Shape, Spot)>;

/// What a take has of the frames so far, without anything of the card's.
struct Book {
    counts: Counts,
    pools: [Pool; KINDS],
    dispatches: Vec<Dispatch>,
    made: Vec<Made>,
    windows: Vec<Window>,
    /// The dispatches of lists not submitted yet, by the list.
    pending: Vec<(usize, usize)>,
    /// The last one submitted since the last present: the next one's.
    submitted: Option<usize>,
    /// The dispatch of the present under way, if it has one.
    current: Option<usize>,
    /// That of the last present that had one.
    reached: Option<usize>,
    /// The frame whose real picture frame generation has, with the frames the
    /// take had left at it. Without the line (`crate::live::Live::Presents`)
    /// the window gets that picture later, at times from the next present.
    holds: Option<(Option<usize>, u32)>,
    /// The window is still to get it, and the take asks for it.
    waits: bool,
    /// Presents since the first with a dispatch.
    presents: Vec<(Instant, Option<usize>)>,
    /// When the last thing came that the take waits for.
    heard: Instant,
}

impl Book {
    fn new(counts: Counts, pools: [Pool; KINDS]) -> Book {
        Book {
            counts,
            pools,
            dispatches: Vec::new(),
            made: Vec::new(),
            windows: Vec::new(),
            pending: Vec::new(),
            submitted: None,
            current: None,
            reached: None,
            holds: None,
            waits: false,
            presents: Vec::new(),
            heard: Instant::now(),
        }
    }

    fn frames(&self) -> usize {
        self.counts.frames() as usize
    }

    /// The picture of `kind` of `frame`, which has `left` frames of the take
    /// to go, itself among them.
    fn keep(&mut self, kind: usize, frame: Option<usize>, left: u32, shape: Option<Shape>) -> (Named, Place) {
        let Some(shape) = shape else { return (Named::Unknown, None) };
        if left > self.counts.of(kind) {
            return (Named::Left(shape, "not asked for of this frame"), None);
        }
        // (The room is for the frames asked for: one in between takes none.)
        if frame.is_none() {
            return (Named::Left(shape, "of a frame without an upscaler dispatch"), None);
        }
        match self.pools[kind].spot(&shape) {
            Ok(spot) => (Named::Kept(shape, spot.at), Some((shape, spot))),
            Err(why) => (Named::Left(shape, why), None),
        }
    }

    /// A dispatch recorded into the list known as `key`; `given`: each of its
    /// textures, if the title gave one, and its shape, if it can be copied.
    /// None once the take has all its frames.
    fn dispatched(
        &mut self,
        at: Instant,
        key: usize,
        numbers: Numbers,
        camera: Option<Camera>,
        given: [Option<Option<Shape>>; 7],
        fate: &Arc<Fate>,
    ) -> Option<[Place; 7]> {
        let frame = self.dispatches.len();
        let left = self.frames().checked_sub(frame).filter(|&left| left != 0)? as u32;
        let mut copies = [None; 7];
        let mut textures = [Named::No; 7];
        for (kind, shape) in given.into_iter().enumerate() {
            if let Some(shape) = shape {
                (textures[kind], copies[kind]) = self.keep(kind, Some(frame), left, shape);
            }
        }
        self.pending.retain(|(k, _)| *k != key);
        self.pending.push((key, frame));
        self.dispatches.push(Dispatch { at, numbers, camera, textures, submitted: false, fate: fate.clone() });
        self.heard = at;
        Some(copies)
    }

    fn submitted(&mut self, lists: impl Iterator<Item = usize>) {
        for list in lists {
            if let Some(i) = self.pending.iter().position(|(key, _)| *key == list) {
                let frame = self.pending.remove(i).1;
                self.dispatches[frame].submitted = true;
                self.submitted = Some(frame);
            }
        }
    }

    fn discarded(&mut self, list: usize) {
        self.pending.retain(|(key, _)| *key != list);
    }

    fn present(&mut self, at: Instant) {
        self.current = self.submitted.take();
        self.reached = self.current.or(self.reached);
        if self.reached.is_some() {
            self.presents.push((at, self.current));
        }
        if self.current.is_some() {
            self.heard = at;
        }
    }

    /// The frames the take has left at the present under way, its own among
    /// them; None before its first and after its last. A present without a
    /// dispatch (a frame the title drew without the upscaler) counts as the
    /// one before.
    fn left(&self) -> Option<u32> {
        let left = self.frames() - self.reached?;
        (left > 1 || self.current.is_some()).then_some(left as u32)
    }

    /// `later`: the window gets the frame's pictures one by one, each made for
    /// it when it is due.
    fn generated(
        &mut self,
        at: Instant,
        of: Making,
        [real, bare, made]: [Option<Option<Shape>>; 3],
        fate: &Arc<Fate>,
        later: bool,
    ) -> [Place; 3] {
        let (frame, left) = (self.current, self.left());
        self.holds = left.map(|left| (frame, left));
        self.waits = later && left.is_some_and(|left| left <= self.counts.of(WINDOW));
        let Some(left) = left.filter(|&left| left <= self.counts.of(REAL)) else { return [None; 3] };
        let mut keep = |kind, shape: Option<Option<Shape>>| shape.map_or((Named::No, None), |s| self.keep(kind, frame, left, s));
        let (real, bare, made) = (keep(REAL, real), keep(BARE, bare), keep(GENERATED, made));
        self.made.push(Made { frame, at, of, real: real.0, bare: bare.0, made: made.0, fate: fate.clone() });
        [real.1, bare.1, made.1]
    }

    /// A picture for the window, in the texture at address `key`: of the frame
    /// under way, or (`held`) the real one that frame generation has.
    fn window(&mut self, at: Instant, kind: Kind, key: usize, shape: Option<Shape>, fate: &Arc<Fate>, held: bool) -> Place {
        // Whatever it held before was never shown.
        self.windows.iter_mut().filter(|w| w.key == key).for_each(|w| w.key = 0);
        self.waits &= !held;
        let (frame, left) = if held { self.holds? } else { (self.current, self.left()?) };
        if left > self.counts.of(WINDOW) {
            return None;
        }
        let (picture, copy) = self.keep(WINDOW, frame, left, shape);
        self.windows.push(Window { frame, kind, key, at, picture, shown: None, fate: fate.clone() });
        copy
    }

    fn shown(&mut self, key: usize, shown: Shown) {
        if let Some(window) = self.windows.iter_mut().rev().find(|w| w.key == key) {
            (window.shown, window.key) = (Some(shown), 0);
            self.heard = shown.at;
        }
    }

    /// Whether everything has come that is going to, with nothing heard for
    /// `quiet`.
    fn finished(&self, quiet: Duration) -> bool {
        let last = self.reached == Some(self.frames() - 1);
        // The present of the last frame is over once there is another.
        let behind = self.presents.last().is_some_and(|(_, frame)| frame.is_none());
        let shown = !self.waits && self.windows.iter().all(|w| w.key == 0);
        last && (shown && (behind || quiet > Duration::from_millis(300)) || quiet > Duration::from_millis(1500))
    }

    /// The mean time between the take's presents and the longest, in ms.
    fn spacing(&self) -> [f64; 2] {
        let times: Vec<Instant> = self.presents.iter().filter(|p| p.1.is_some()).map(|p| p.0).collect();
        let gaps: Vec<f64> = times.windows(2).map(|w| w[1].duration_since(w[0]).as_secs_f64() * 1000.0).collect();
        let sum: f64 = gaps.iter().sum();
        [sum / gaps.len().max(1) as f64, gaps.iter().copied().fold(0.0, f64::max)]
    }

    /// How many dispatches gave one of the textures the upscaler can do without.
    fn given(&self, kind: usize) -> usize {
        self.dispatches.iter().filter(|d| d.textures[kind] != Named::No).count()
    }

    /// Nothing asked for is missing.
    fn whole(&self) -> bool {
        self.dispatches.len() == self.frames()
            && self.dispatches.iter().all(|d| d.submitted && d.fate.ran())
            && self.made.iter().all(|m| m.fate.ran())
            && self.windows.iter().all(|w| w.fate.ran())
            && self.pools.iter().all(|pool| pool.used == pool.spots.len())
    }

    /// The index: `head`'s line, with what is known of the take as a whole,
    /// then one for each dispatch, generation and picture of the window.
    fn index(&self, mut head: Value, began: Instant) -> Vec<Value> {
        let ms = |at: Instant| match at.checked_duration_since(began) {
            Some(after) => after.as_secs_f64() * 1000.0,
            None => -began.duration_since(at).as_secs_f64() * 1000.0,
        };
        let [mean, longest] = self.spacing();
        let given = [EXPOSURE, 4, 5].map(|kind| self.given(kind));
        head["line"] = json!("take");
        head["version"] = json!(1);
        head["frames"] = json!(self.dispatches.len());
        head["kept"] = self.counts.told();
        head["whole"] = json!(self.whole());
        // Whether the title marks what its motion vectors do not tell of.
        head["masks_given"] = json!(given[1] + given[2] != 0);
        head["given"] = json!({ "exposure": given[0], "reactive": given[1], "transparency": given[2] });
        head["ms_a_frame"] = json!({ "mean": mean, "longest": longest });
        let mut lines = vec![head];
        for (frame, d) in self.dispatches.iter().enumerate() {
            let n = &d.numbers;
            let mut line = json!({
                "line": "dispatch",
                "frame": frame,
                "ms": ms(d.at),
                "submitted": d.submitted,
                "jitter": n.jitter,
                "vectors_scale": n.vectors_scale,
                "render": n.render,
                "upscale": n.upscale,
                "sharpness": n.sharpness,
                "frame_ms": n.frame_ms,
                "pre_exposure": n.pre_exposure,
                "reset_asked": n.reset_asked,
                "reset": n.reset,
                "planes": n.planes,
                "fov": n.fov,
                "meters": n.meters,
                "flags": n.flags,
                "states": n.states,
                "context": n.context,
                "context_flags": n.context_flags,
                "max_render": n.max_render,
                "max_upscale": n.max_upscale,
            });
            let tuning = crate::fsr::tuning::KEYS.iter().zip(n.tuning).map(|(key, value)| (key.name.to_owned(), json!(value)));
            line["tuning"] = Value::Object(tuning.collect());
            line["camera"] = d.camera.map_or(Value::Null, |c| json!({
                "matrix": c.matrix, "near": c.near, "far": c.far, "fov_degrees": c.fov_degrees, "aspect": c.aspect,
            }));
            for (name, texture) in UPSCALER.iter().zip(&d.textures) {
                line[*name] = texture.told(d.fate.ran());
            }
            lines.push(line);
        }
        for m in &self.made {
            let ran = m.fate.ran();
            lines.push(json!({
                "line": "generation",
                "frame": m.frame,
                "ms": ms(m.at),
                "by": m.of.by,
                "reset": m.of.reset,
                "render": m.of.render,
                "vectors_scale": m.of.vectors_scale,
                "planes": m.of.planes,
                "depth_inverted": m.of.depth_inverted,
                "read_as": m.of.format,
                "planes_over": m.of.over,
                "real": m.real.told(ran),
                "without_interface": m.bare.told(ran),
                "generated": m.made.told(ran),
            }));
        }
        for (order, w) in self.windows.iter().enumerate() {
            lines.push(json!({
                "line": "window",
                "order": order,
                "frame": w.frame,
                "kind": match w.kind { Kind::Generated => "generated", Kind::Own => "own", Kind::Plain => "plain" },
                "made_ms": ms(w.at),
                "shown_ms": w.shown.map(|s| ms(s.at)),
                "due_ms": w.shown.and_then(|s| s.due).map(ms),
                "ready_ms": w.shown.and_then(|s| s.ready).map(ms),
                "result": w.shown.map(|s| s.result),
                "picture": w.picture.told(w.fate.ran()),
            }));
        }
        lines
    }
}

/// What the frames before a take look like: its buffers are made for that.
#[derive(Default)]
struct Look {
    dispatches: u32,
    presents: u32,
    shapes: [Option<Shape>; KINDS],
}

impl Look {
    fn saw(&mut self, kind: usize, shape: Option<Shape>) {
        let more = |s: &Shape| self.shapes[kind].is_none_or(|before| s.bytes > before.bytes);
        if let Some(shape) = shape.filter(more) {
            self.shapes[kind] = Some(shape);
        }
    }

    fn sizes(&self) -> Sizes {
        Sizes {
            each: self.shapes.map(|shape| shape.map_or(0, |s| s.bytes)),
            windows: if self.shapes[GENERATED].is_some() { 2 } else { 1 },
        }
    }
}

/// A buffer the card copies to, mapped for as long as it is there.
struct Buffer {
    resource: ID3D12Resource,
    bytes: *mut u8,
    size: usize,
}

// SAFETY: a free-threaded object and its own memory, read by whoever has it.
unsafe impl Send for Buffer {}

impl Buffer {
    fn new(size: u64) -> Option<Buffer> {
        let host = crate::host::host()?;
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut made: Option<ID3D12Resource> = None;
        let mut bytes = std::ptr::null_mut();
        // SAFETY: plain creation, and the mapping of what was made, which
        // stands until it goes.
        unsafe {
            host.device
                .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut made)
                .ok()?;
            let made = made.as_ref()?;
            crate::hostmem::committed(crate::hostmem::Pool::Diagnostics, &heap, made);
            made.Map(0, None, Some(&mut bytes)).ok()?;
        }
        Some(Buffer { resource: made?, bytes: bytes.cast(), size: size as usize })
    }

    /// What the card has copied here. Only once no list still writes it.
    fn read(&self) -> &[u8] {
        // SAFETY: the mapping, as long as the buffer.
        unsafe { std::slice::from_raw_parts(self.bytes, self.size) }
    }
}

struct Take {
    book: Book,
    buffers: Vec<Buffer>,
    began: Instant,
}

enum Stage {
    Idle,
    Look(Look),
    Take(Box<Take>),
}

static NOW: Mutex<Stage> = Mutex::new(Stage::Idle);
/// [`NOW`] is not idle: the one load every hook begins with.
static ARMED: AtomicBool = AtomicBool::new(false);
/// A take was asked for in this run ([`on`]).
static ON: AtomicBool = AtomicBool::new(false);

thread_local! {
    /// The fate of the copies in the presenter's list that this thread has
    /// open: it records and sends one at a time.
    static UNSENT: std::cell::Cell<Option<Arc<Fate>>> = const { std::cell::Cell::new(None) };
}

fn held<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether the hooks have anything to do.
#[inline]
pub(crate) fn armed() -> bool {
    ARMED.load(Ordering::Relaxed)
}

/// Whether this run ever makes a take: lists then say when they were sent.
#[inline]
pub(crate) fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

/// `LARP_TAKES`: the folder, if there is one.
fn folder() -> Option<&'static Path> {
    static FOLDER: LazyLock<Option<PathBuf>> = LazyLock::new(|| {
        std::env::var("LARP_TAKES").ok().map(|v| v.trim().to_owned()).filter(|v| !v.is_empty()).map(PathBuf::from)
    });
    FOLDER.as_deref()
}

/// The names in `text`, the live switches' file, that stand behind a `take=`
/// and are not among `seen`, with their whole lines.
fn new_ones(text: &str, seen: &mut Vec<String>) -> Vec<(String, String)> {
    let mut new = Vec::new();
    for line in text.lines() {
        let Some((what, value)) = line.split_once('=') else { continue };
        let name = value.split(',').next().unwrap_or_default().trim();
        if what.trim().eq_ignore_ascii_case("take") && !name.is_empty() && !seen.iter().any(|s| s == name) {
            seen.push(name.to_owned());
            new.push((name.to_owned(), value.to_owned()));
        }
    }
    new
}

/// The live switches' file was read again.
pub(crate) fn asked(text: &str) {
    static SEEN: Mutex<Vec<String>> = Mutex::new(Vec::new());
    static KEEPER: LazyLock<Option<mpsc::Sender<Request>>> = LazyLock::new(|| {
        let (ask, asked) = mpsc::channel();
        let keeper = std::thread::Builder::new().name("larp-takes".into()).spawn(move || keeper(&asked));
        keeper.inspect_err(|e| tracing::warn!(error = %e, "takes: no thread for them")).ok().map(|_| ask)
    });
    let new = new_ones(text, &mut held(&SEEN));
    if new.is_empty() {
        return;
    }
    if folder().is_none() {
        tracing::warn!("takes: \"{}\" could not be made: LARP_TAKES=<folder> was not set when the program started", new[0].0);
        return;
    }
    for (name, value) in new {
        match request(&value) {
            Ok(request) => {
                ON.store(true, Ordering::Relaxed);
                if let Some(keeper) = KEEPER.as_ref() {
                    let _ = keeper.send(request);
                }
            }
            Err(why) => tracing::warn!("takes: \"{name}\" could not be made: {why}"),
        }
    }
}

/// The thread that makes the takes has the lowest priority, for the buffers
/// and the files. While this stands it counts as much as any other: a frame's
/// hooks may have to wait for a lock that it holds, and one that is not let
/// run would hold it for long.
struct Usual;

impl Usual {
    fn priority() -> Usual {
        set_priority(THREAD_PRIORITY_NORMAL);
        Usual
    }
}

impl Drop for Usual {
    fn drop(&mut self) {
        set_priority(THREAD_PRIORITY_LOWEST);
    }
}

fn set_priority(priority: i32) {
    // SAFETY: only this thread's priority.
    unsafe { SetThreadPriority(GetCurrentThread(), priority) };
}

/// Makes the takes asked for, one behind the other.
fn keeper(asked: &mpsc::Receiver<Request>) {
    set_priority(THREAD_PRIORITY_LOWEST);
    let Some(folder) = folder() else { return };
    for request in asked {
        if let Err(why) = make(&request, folder) {
            let _usual = Usual::priority();
            stage(Stage::Idle);
            tracing::warn!("takes: \"{}\" could not be made: {why}", request.name);
        }
    }
}

fn stage(next: Stage) -> Stage {
    let mut now = held(&NOW);
    ARMED.store(!matches!(next, Stage::Idle), Ordering::Relaxed);
    std::mem::replace(&mut *now, next)
}

fn mb(bytes: u64) -> u64 {
    bytes / 1_000_000
}

/// The free bytes of the disk `folder` is on.
fn disk_free(folder: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide: Vec<u16> = folder.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut free = 0;
    // SAFETY: a terminated path and one output.
    let known = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut()) };
    (known != 0).then_some(free)
}

fn disk_holds(folder: &Path, bytes: u64) -> Result<(), String> {
    let free = disk_free(folder).ok_or_else(|| format!("the free space of {} is not known", folder.display()))?;
    if free < DISK_LEAST + bytes {
        return Err(format!("the disk has {} GB free, and {} GB have to stay so", free >> 30, DISK_LEAST >> 30));
    }
    Ok(())
}

/// One take from its line to its files. Err: why there is none.
fn make(request: &Request, folder: &Path) -> Result<(), String> {
    let name = &request.name;
    let [index, data] = ["jsonl", "bin"].map(|end| folder.join(format!("{name}.{end}")));
    // (The file with the line outlives the run it was written for.)
    if index.exists() || data.exists() {
        return Err(format!("{} has one of this name", folder.display()));
    }
    std::fs::create_dir_all(folder).map_err(|e| format!("no folder {}: {e}", folder.display()))?;
    disk_holds(folder, 0)?;

    let usual = Usual::priority();
    stage(Stage::Look(Look::default()));
    let look = {
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            std::thread::sleep(Duration::from_millis(5));
            let enough = matches!(&*held(&NOW), Stage::Look(look) if look.dispatches >= 4 && look.presents >= 4);
            if enough || Instant::now() > until {
                break;
            }
        }
        match stage(Stage::Idle) {
            Stage::Look(look) if look.dispatches != 0 && look.presents != 0 => look,
            Stage::Look(look) => {
                let (dispatches, presents) = (look.dispatches, look.presents);
                return Err(format!("no frame came for 10 s ({dispatches} upscaler dispatches, {presents} presents)"));
            }
            _ => return Err("another one began".into()),
        }
    };
    drop(usual);
    let sizes = look.sizes();
    let memory = crate::ram::memory().ok_or("the free memory is not known")?;
    let free = memory.free.min(memory.commit_free);
    let room = room(free);
    let counts = fit(request.asked, &sizes, room).ok_or_else(|| {
        let least = Counts {
            inputs: request.asked.inputs.min(SETTLED),
            screen: request.asked.screen.min(FEW),
            check: request.asked.check.min(1),
        };
        format!(
            "with {} MB of memory free it may take {} MB; inputs={},screen={} would take {} MB",
            mb(free), mb(room), least.inputs, least.screen, mb(sizes.bytes(least))
        )
    })?;
    let bytes = sizes.bytes(counts);
    disk_holds(folder, bytes)?;
    let (buffers, pools) = lay(counts, &sizes);
    let started = Instant::now();
    let buffers = buffers.into_iter().map(|size| {
        // (The system clears the memory: a rest between two, for the others.)
        std::thread::sleep(Duration::from_millis(5));
        Buffer::new(size).ok_or_else(|| format!("no memory for {} MB the card can write to", mb(bytes)))
    }).collect::<Result<Vec<_>, _>>()?;
    let made_ms = started.elapsed().as_millis() as u64;

    let given = |kind: usize| if look.shapes[kind].is_some() { "yes" } else { "no" };
    tracing::info!(
        "takes: \"{name}\" begins: the upscaler's inputs of {} frames, the window's pictures of the last {}, to check \
         {} (asked {}, {}, {}); {} MB of {} free, made in {made_ms} ms; given to the upscaler: exposure {}, reactive \
         mask {}, transparency mask {}",
        counts.inputs, counts.screen, counts.check, request.asked.inputs, request.asked.screen, request.asked.check,
        mb(bytes), mb(free), given(EXPOSURE), given(4), given(5)
    );
    let usual = Usual::priority();
    stage(Stage::Take(Box::new(Take { book: Book::new(counts, pools), buffers, began: Instant::now() })));
    let take = loop {
        std::thread::sleep(Duration::from_millis(5));
        let mut now = held(&NOW);
        let Stage::Take(take) = &*now else { return Err("another one began".into()) };
        let quiet = take.book.heard.elapsed();
        if take.book.finished(quiet) || quiet > Duration::from_secs(3) || take.began.elapsed() > Duration::from_secs(180) {
            ARMED.store(false, Ordering::Relaxed);
            let Stage::Take(take) = std::mem::replace(&mut *now, Stage::Idle) else { unreachable!() };
            break take;
        }
    };
    if take.book.dispatches.is_empty() {
        return Err("no frame came for 3 s once its memory was made".into());
    }
    // The card is done with all of it, or never will be.
    let fates = || {
        let book = &take.book;
        let made = book.made.iter().map(|m| &m.fate).chain(book.windows.iter().map(|w| &w.fate));
        book.dispatches.iter().map(|d| &d.fate).chain(made)
    };
    let until = Instant::now() + Duration::from_secs(5);
    while !fates().all(|fate| fate.settled()) && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(5));
    }
    drop(usual);
    // (A list of the title's keeps the buffers it names. One of the
    // presenter's runs at once: what it has not finished by now hangs.)
    let hangs = fates().any(|fate| matches!(*held(&fate.0), Step::Own(..)));
    let [mean, longest] = take.book.spacing();
    let whole = take.book.whole();
    tracing::info!(
        "takes: \"{name}\" ends after {} frames in {:.1} s, {mean:.1} ms from one to the next, {longest:.0} at most{}; it \
         is being written",
        take.book.dispatches.len(),
        take.began.elapsed().as_secs_f64(),
        if whole { "" } else { "; not all that was asked for came (the index says what is missing)" }
    );
    let head = json!({
        "name": name,
        "data": format!("{name}.bin"),
        "bytes": bytes,
        "asked": request.asked.told(),
        "free_mb": mb(free),
        "written": std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |t| t.as_millis() as u64),
        "upscaler": crate::fsr::version(),
        "generator": crate::dlssfg::running().map(|g| g.name()),
    });
    let lines = take.book.index(head, take.began);
    let started = Instant::now();
    let Take { buffers, .. } = *take;
    if hangs {
        std::mem::forget(buffers);
        return Err("the card did not finish its copies within 5 s".into());
    }
    disk_holds(folder, bytes)?;
    write(&data, buffers).map_err(|e| format!("{} was not written: {e}", data.display()))?;
    // Last: a take with an index is a whole one.
    let text = lines.iter().map(|line| format!("{line}\n")).collect::<String>();
    std::fs::write(&index, text).map_err(|e| format!("{} was not written: {e}", index.display()))?;
    tracing::info!(
        "takes: \"{name}\" is on disk: {} and {}, {} MB in {:.1} s",
        index.display(), data.display(), mb(bytes), started.elapsed().as_secs_f64()
    );
    Ok(())
}

/// Writes the buffers one behind the other, and lets go of each once it is
/// written. Past the system's cache, which would hold them a second time
/// where memory is short already; with the cache if the disk refuses that.
fn write(path: &Path, buffers: Vec<Buffer>) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::windows::fs::OpenOptionsExt;
    const NO_BUFFERING: u32 = 0x2000_0000;
    let part = path.with_extension("part");
    let open = |flags| std::fs::OpenOptions::new().write(true).create(true).truncate(true).custom_flags(flags).open(&part);
    let first = buffers.first().map_or(&[][..], |buffer| &buffer.read()[..PAGE as usize]);
    let mut file = open(NO_BUFFERING)?;
    if file.write_all(first).is_err() {
        file = open(0)?;
        file.write_all(first)?;
    }
    let mut from = first.len();
    for buffer in buffers {
        for piece in buffer.read()[std::mem::take(&mut from)..].chunks(4 << 20) {
            file.write_all(piece)?;
            // The title reads from this disk.
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    drop(file);
    std::fs::rename(&part, path)
}

/// Records the copy of what `shape` is of `texture`, in a state or layout
/// that holds a copy's read, to its place in the take's `buffer`.
///
/// # Safety
/// An open list, and both alive until it has run.
unsafe fn copy(list: &ID3D12GraphicsCommandList, texture: &ID3D12Resource, shape: &Shape, buffer: &ID3D12Resource, offset: u64) {
    let [width, height] = shape.size;
    let footprint = D3D12_SUBRESOURCE_FOOTPRINT {
        Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(shape.rows),
        Width: width,
        Height: height,
        Depth: 1,
        RowPitch: shape.pitch,
    };
    let part = D3D12_BOX { left: 0, top: 0, front: 0, right: width, bottom: height, back: 1 };
    let part = (shape.size != shape.texture).then_some(std::ptr::from_ref(&part));
    // SAFETY: as the caller says. (The locations borrow the two.)
    unsafe {
        let to = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(buffer),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT { Offset: offset, Footprint: footprint },
            },
        };
        let from = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(texture),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        };
        list.CopyTextureRegion(&to, 0, 0, 0, &from, part);
    }
}

/// What a hook does with the take under way, if one is. The copies it
/// returns come with their buffers: the take may be over before they are
/// recorded.
fn with_take<const N: usize>(ask: impl FnOnce(&mut Book) -> [Place; N]) -> Option<[Option<(Shape, ID3D12Resource, u64)>; N]> {
    let mut now = held(&NOW);
    let Stage::Take(take) = &mut *now else { return None };
    let copies = ask(&mut take.book);
    Some(copies.map(|copy| copy.map(|(shape, spot)| (shape, take.buffers[spot.buffer].resource.clone(), spot.offset))))
}

/// A look at the frames before a take, if one is taken.
fn looked(saw: impl FnOnce(&mut Look)) -> bool {
    match &mut *held(&NOW) {
        Stage::Look(look) => {
            saw(look);
            true
        }
        _ => false,
    }
}

/// The title's upscaler dispatch was recorded into `list`, the host side of
/// `title_list`, and all is as the title left it.
pub(crate) fn dispatched(list: &HostList, title_list: This, of: &Upscaled) {
    if !armed() {
        return;
    }
    let sources = of.named.map(|this| (!this.is_null()).then(|| (this, crate::resource::host_copy(this))));
    upscaled(list, crate::list::submitted_as(title_list) as usize, sources, of.numbers, crate::dlssfg::title_camera());
}

/// A texture as the title names it, with its host copy.
type Source = (This, Option<Arc<HostTexture>>);

fn upscaled(list: &HostList, key: usize, sources: [Option<Source>; 7], numbers: Numbers, camera: Option<Camera>) {
    /// The motion vectors have the output's size.
    const VECTORS_AT_OUTPUT: u32 = 1 << 1;
    let given: [_; 7] = std::array::from_fn(|kind| {
        let (_, texture) = sources[kind].as_ref()?;
        // The frame's part of a texture that is larger.
        let part = match kind {
            EXPOSURE => None,
            OUTPUT => Some(numbers.upscale),
            VECTORS if numbers.context_flags & VECTORS_AT_OUTPUT != 0 => Some(numbers.upscale),
            _ => Some(numbers.render),
        };
        Some(texture.as_ref().and_then(|texture| shape(&texture.texture, part)))
    });
    if looked(|look| {
        look.dispatches += 1;
        given.iter().enumerate().for_each(|(kind, shape)| look.saw(kind, shape.flatten()));
    }) {
        return;
    }
    let fate = Fate::new();
    let copies = with_take(|book| {
        book.dispatched(Instant::now(), key, numbers, camera, given, &fate).unwrap_or_default()
    });
    let copies: Vec<_> = copies.into_iter().flatten().enumerate()
        .filter_map(|(kind, copy)| Some((kind, copy?, sources[kind].as_ref()?.1.as_ref()?, sources[kind].as_ref()?.0)))
        .collect();
    let told = Told(fate);
    if !copies.is_empty() {
        crate::cardzones::own(list, "layer: a take's copies");
        let (mut there, mut back) = (Vec::new(), Vec::new());
        let mut moved: Vec<&ID3D12Resource> = Vec::new();
        for (kind, _, source, this) in &copies {
            if source.rest().is_some() {
                // One of the layer's own: the list keeps its state.
                list.uses(*this, source, ACCESS_COPY_SOURCE);
                continue;
            }
            // Where the runtime found it: readable by a program, or, the
            // output, written by one (`HostList::layout_behind`).
            let bound = if *kind == OUTPUT { crate::rrraw::Binding::Write } else { crate::rrraw::Binding::Read };
            let layout = list.layout_behind(source, bound).unwrap_or(barriers::LAYOUT_GENERIC_READ);
            if !barriers::holds(layout, ACCESS_COPY_SOURCE) && !moved.contains(&&source.texture) {
                moved.push(&source.texture);
                let [to, from] = barriers::around(&source.texture, [0; 6], layout, ACCESS_COPY_SOURCE);
                there.push(to);
                back.push(from);
            }
        }
        // (Sends what barriers wait for company, too.)
        list.note_gpu_work();
        barriers::record_textures(&list.list, &there);
        for (_, (shape, buffer, offset), source, _) in &copies {
            // SAFETY: an open list; the texture, which the dispatch names, is
            // in a layout that holds the copy's read; the list keeps both.
            unsafe { copy(&list.list, &source.texture, shape, buffer, *offset) };
            list.keep(buffer);
        }
        barriers::record_textures(&list.list, &back);
    }
    list.after_signal(move |fence| told.sent(fence));
}

/// The title submits `lists`, in this order (as `crate::dlssfg::submitted`).
pub(crate) fn submitted(lists: &[This]) {
    if armed() {
        let _ = with_take(|book| {
            book.submitted(lists.iter().map(|&list| list as usize));
            []
        });
    }
}

/// A recording that never reaches [`submitted`].
pub(crate) fn discard_recording(list: This) {
    if armed() && let Stage::Take(take) = &mut *held(&NOW) {
        take.book.discarded(list as usize);
    }
}

/// The title presents: what was submitted last is this frame's.
pub(crate) fn present() {
    if armed() && !looked(|look| look.presents += 1) {
        let _ = with_take(|book| {
            book.present(Instant::now());
            []
        });
    }
}

/// This thread opens a list. One before it that has copies and was not sent
/// (its picture came too late to be shown) never runs.
pub(crate) fn opened() {
    if on() && let Some(before) = UNSENT.take() {
        before.sent(Step::Lost);
    }
}

/// The list this thread has open has copies whose `fate` it is. One before it
/// that was not sent never runs.
fn unsent(fate: Arc<Fate>) {
    if let Some(before) = UNSENT.replace(Some(fate)) {
        before.sent(Step::Lost);
    }
}

/// Behind all that frame generation recorded into `list` for a frame.
pub(crate) fn generated(list: &ID3D12GraphicsCommandList, of: &Generation) {
    if !armed() {
        return;
    }
    let shape = |texture: &ID3D12Resource| shape(texture, None);
    let given = [Some(shape(of.real)), of.bare.map(shape), of.made.map(shape)];
    let windows = of.windows.map(|pair| pair.map(shape));
    if looked(|look| {
        [REAL, BARE, GENERATED].into_iter().zip(given).for_each(|(kind, shape)| look.saw(kind, shape.flatten()));
        windows.iter().flatten().for_each(|shape| look.saw(WINDOW, *shape));
    }) {
        return;
    }
    let fate = Fate::new();
    let now = Instant::now();
    let copies = with_take(|book| {
        let [real, bare, made] = book.generated(now, of.numbers, given, &fate, of.windows.is_none());
        let mut window = |i: usize, kind| {
            // (Without a generated picture that one's texture has nothing in it.)
            of.made.filter(|_| i == 0).or((i == 1).then_some(of.real))?;
            book.window(now, kind, of.windows?[i].as_raw() as usize, windows?[i], &fate, false)
        };
        let windows = [window(0, Kind::Generated), window(1, Kind::Own)];
        [real, bare, made, windows[0], windows[1]]
    });
    let Some([real, bare, made, first, second]) = copies else { return };
    unsent(fate);
    let one = |texture: &ID3D12Resource, to: Option<(Shape, ID3D12Resource, u64)>, rests: D3D12_RESOURCE_STATES| {
        if let Some((shape, buffer, offset)) = to {
            // SAFETY: the presenter's open list, with textures it names; the
            // take keeps the buffer until the list has run.
            unsafe { copy_from(list, texture, rests, &shape, &buffer, offset) };
        }
    };
    one(of.real, real, D3D12_RESOURCE_STATE_COPY_SOURCE);
    if let Some(texture) = of.bare {
        one(texture, bare, D3D12_RESOURCE_STATE_COPY_DEST);
    }
    if let Some(texture) = of.made {
        one(texture, made, D3D12_RESOURCE_STATE_COPY_SOURCE);
    }
    if let Some([generated, own]) = of.windows {
        one(generated, first, D3D12_RESOURCE_STATE_PRESENT);
        one(own, second, D3D12_RESOURCE_STATE_PRESENT);
    }
}

/// [`copy`] of a texture of ours in `state`, which it is left in.
///
/// # Safety
/// As for [`copy`].
unsafe fn copy_from(
    list: &ID3D12GraphicsCommandList,
    texture: &ID3D12Resource,
    state: D3D12_RESOURCE_STATES,
    shape: &Shape,
    buffer: &ID3D12Resource,
    offset: u64,
) {
    let source = D3D12_RESOURCE_STATE_COPY_SOURCE;
    // SAFETY: as the caller says.
    unsafe {
        if state != source {
            list.ResourceBarrier(&[transition(texture, state, source)]);
        }
        copy(list, texture, shape, buffer, offset);
        if state != source {
            list.ResourceBarrier(&[transition(texture, source, state)]);
        }
    }
}

/// `texture`, in `state`, has what the window gets of this frame, or (`held`)
/// the real picture that frame generation has, which may be the last frame's:
/// recorded into `list`, outside of [`generated`] or without it.
pub(crate) fn window(list: &ID3D12GraphicsCommandList, texture: &ID3D12Resource, state: D3D12_RESOURCE_STATES, kind: Kind, held: bool) {
    if !armed() {
        return;
    }
    let shape = shape(texture, None);
    if looked(|look| look.saw(WINDOW, shape)) {
        return;
    }
    let fate = Fate::new();
    let copies = with_take(|book| [book.window(Instant::now(), kind, texture.as_raw() as usize, shape, &fate, held)]);
    let Some([Some((shape, buffer, offset))]) = copies else { return };
    unsent(fate);
    // SAFETY: an open list that names the texture; the take keeps the buffer
    // until the list has run.
    unsafe { copy_from(list, texture, state, &shape, &buffer, offset) };
}

/// This thread sent the list it had open, and `fence` reaches `value` behind it.
pub(crate) fn sent(fence: &ID3D12Fence, value: u64) {
    if on() && let Some(fate) = UNSENT.take() {
        fate.sent(Step::Own(fence.clone(), value));
    }
}

/// As [`sent`], before `list` is sent: it says itself when it is.
pub(crate) fn sent_with(list: &HostList) {
    if on() && let Some(fate) = UNSENT.take() {
        let told = Told(fate);
        list.after_signal(move |fence| told.sent(fence));
    }
}

/// The picture in `texture` was presented at `at`.
pub(crate) fn shown(texture: &ID3D12Resource, at: Instant, due: Option<Instant>, ready: Option<Instant>, result: i32) {
    if armed() {
        let key = texture.as_raw() as usize;
        let _ = with_take(|book| {
            book.shown(key, Shown { at, due, ready, result });
            []
        });
    }
}

#[cfg(test)]
pub(crate) mod tests;

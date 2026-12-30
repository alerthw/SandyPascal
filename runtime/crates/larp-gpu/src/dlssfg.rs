//! Frame generation between the title's presented frames, by one of two
//! generators: NVIDIA's DLSS frame generation, through NVIDIA Streamline
//! ([`crate::streamline`]), or AMD's FSR frame generation
//! ([`crate::fsrfg`]). How many frames are generated to each of
//! the title's (none, or one, two or three: 2x to 4x) and by which
//! generator are asked for at any time ([`ask`], [`ask_generator`], from the
//! layer's settings: at the start and from its menu), within what the
//! generator offers ([`offered`]: DLSS up to three, FSR one); off until
//! asked. Unless one is named, DLSS generates where Streamline is loaded
//! and offers it, else FSR where AMD's runtime does. Either generator works
//! with either of the layer's upscalers: both answer the title's upscaler
//! dispatch, which gives frame generation its inputs.
//!
//! The two differ in who shows the frames. With DLSS, Streamline does: the
//! swap chain is its proxy, a frame's camera and inputs are given to it
//! ([`streamline_frame`]) and the title's present, made as it always is,
//! becomes the generated frames and the title's own, each shown at its time
//! by Streamline's pacing. With FSR the layer does: the context is made and
//! driven through AMD's runtime ([`crate::ffx`]), it writes into pictures of
//! ours, and a thread of ours shows them (below). Both need the same three
//! things of each of the title's frames:
//!
//! - its depth and motion vectors, which the title names in its upscaler
//!   dispatch and may write again before its present: [`dispatched`] copies
//!   them, in the title's list where the dispatch stands, into textures of
//!   ours;
//! - its camera, read from the title's viewport record at the same point
//!   (through what `apps/larp` set with [`set_camera_source`]);
//! - its final picture, which is what the title presents: [`present`].
//!
//! The title records a frame's dispatch, submits its lists and presents on
//! different threads, and it records the next frame while this one is still
//! to be presented; so what [`dispatched`] gathers waits by title list until
//! that list is submitted ([`submitted`], on the thread that also presents).
//!
//! With FSR, at a present the frames between the last picture and this one
//! are generated on a list of ours and the first is shown at once; the others
//! and the title's own picture, kept in a texture of ours, are shown at
//! even steps of the title's frame time by a thread of ours ([`pacer`]).
//! The title's present call never waits for any of it.
//!
//! Where the title presents more planes than its picture (`crate::planes`:
//! its interface, of another size), frames are generated from the picture
//! alone, at its own size. The other planes are copied into textures of
//! ours at the present, since the title draws into its own again before
//! the last of the frame's pictures is shown, and every picture shown is
//! drawn over the window with those copies blended over it: the generated
//! ones carry the interface of the frame they lead up to, and no interface
//! goes through the generation.
//!
//! A count asked for is taken at the title's next present ([`switch`]),
//! the one point where nothing of ours is between two of its frames but
//! what still waits to be shown of the last, which every present catches
//! up with:
//!
//! - FSR on: the presenting side ([`Presenting`]) is made there and the
//!   pacer started; inputs gathered before are let go, so the first frame
//!   generated to is one whose dispatch was copied after; the context is
//!   made at the first frame with inputs;
//! - FSR off: what waits of the last frame is caught up with, our lists are
//!   waited for, and the presenting side, the context, our pictures and
//!   input copies are released; the title's presents go the plain way, as
//!   in a run that never had frame generation;
//! - DLSS on, off, or from one count to another: Streamline is given the
//!   new options ([`crate::streamline::dlssg`]); it keeps its resources
//!   while off;
//! - from one generator to the other: the one before goes off first, then
//!   the other comes on as above; the generation starts anew.
//!
//! FSR given up after failures ([`give_up`]) goes off at the next
//! present and stays off: a count asked of it later is not taken, and
//! [`offered`] says why. A context AMD's runtime refuses to make is not
//! asked of it again for the same picture, render size and flags; FSR
//! steps aside meanwhile, and DLSS does not take over.

use std::collections::VecDeque;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Once, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_FENCE_FLAG_NONE, D3D12_HEAP_FLAG_NONE, D3D12_HEAP_PROPERTIES,
    D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_TEXTURE2D,
    D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_FLAG_NONE,
    D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE,
    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
    D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_RENDER_TARGET,
    D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATES, ID3D12CommandAllocator, ID3D12Fence,
    ID3D12GraphicsCommandList, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::IDXGISwapChain3;
use windows::core::Interface;

use crate::host::{Host, HostList, transition};
use crate::object::This;

/// The most frames generated to one of the title's (a 4x rate).
const MOST_GENERATED: u32 = 3;

/// The state our input copies are in between the lists that use them.
const INPUT_REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;

/// The state our pictures (the kept frame and the generated ones) are in
/// between the lists that use them: `COMMON` allows legal cross-queue handoff
/// from `GRAPHICS` (generation) to the dedicated `PRESENT_QUEUE` (implicit
/// read-only promotion to `COPY_SOURCE` / `PIXEL_SHADER_RESOURCE` with automatic
/// decay back to `COMMON` at `ExecuteCommandLists`).
const PICTURE_REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_COMMON;

/// The state our copies of the planes over the picture are in between the
/// lists that use them (`COMMON` for legal cross-queue handoff).
const OVER_REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_COMMON;

/// Triple-buffered ring of `Pictures` sets: 1 slot being paced on
/// `PRESENT_QUEUE`, 1 slot in flight on `GRAPHICS` (`staged_batches`), and
/// 1 slot being recorded ahead (`LARP_SUBMIT_AHEAD=1`). Must stay >= 3 so
/// `staged_batches` never evicts an in-flight frame before `GRAPHICS` finishes.
const PICTURES_RING: usize = 3;
const _: () = assert!(PICTURES_RING >= 3);

/// Evaluations that fail in a row before a generator is given up for the
/// run.
const FAILURES_TO_GIVE_UP: u32 = 8;

/// The frames FSR generates to one of the title's: the one between two of
/// them (`frame-interpolation.md`).
const FSR_MOST: u32 = 1;

/// What generates the frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Generator {
    /// NVIDIA's, through Streamline ([`crate::streamline`]), which also
    /// shows the frames.
    Dlss,
    /// AMD's, through its FidelityFX runtime ([`crate::fsrfg`]).
    Fsr,
    Mvfg,
}

impl Generator {
    const ALL: [Generator; 3] = [Generator::Dlss, Generator::Fsr, Generator::Mvfg];

    fn index(self) -> usize {
        self as usize
    }

    pub fn name(self) -> &'static str {
        match self {
            Generator::Dlss => "DLSS",
            Generator::Fsr => "FSR",
            Generator::Mvfg => "MVFG",
        }
    }
}

/// The count last given to [`ask`].
static ASKED: AtomicU32 = AtomicU32::new(0);

/// The generator last given to [`ask_generator`]: 1 DLSS, 2 FSR, 3 XeSS,
/// 0 the default.
static ASKED_GENERATOR: AtomicU32 = AtomicU32::new(0);

/// [`prepare`]'s findings by generator: the most frames it generates to one
/// of the title's, or why it is not there.
static OFFERED: [OnceLock<Result<u32, String>>; 3] = [const { OnceLock::new() }; 3];

/// The versions of FSR frame generation AMD's runtime offers on the card,
/// newest first; and the one it runs for the last context made.
static FSR_VERSIONS: OnceLock<Vec<String>> = OnceLock::new();
static FSR_RUNS: Mutex<Option<String>> = Mutex::new(None);

/// Why a generator was given up for the run, once it was.
static GAVE_UP: [OnceLock<String>; 3] = [const { OnceLock::new() }; 3];

/// Frame generation does without [`prepare`] only where the layer does not
/// answer the title's upscaler.
const NO_UPSCALER: &str =
    "the layer does not answer the title's upscaler, and the frame's depth and motion vectors come from its dispatch";

const NO_CAMERA_HOOK: &str = "no hook for this build (the title's viewport records): no camera";

/// `generator` can generate in this run.
fn can(generator: Generator) -> bool {
    GAVE_UP[generator.index()].get().is_none() && matches!(OFFERED[generator.index()].get(), Some(Ok(_)))
}

/// The most frames `generator` can generate to one of the title's, or why
/// it cannot in this run.
fn offered_by(generator: Generator) -> Result<u32, String> {
    if let Some(why) = GAVE_UP[generator.index()].get() {
        return Err(format!("given up for the rest of the run: {why}"));
    }
    OFFERED[generator.index()]
        .get()
        .cloned()
        .unwrap_or_else(|| Err(NO_UPSCALER.to_owned()))
        .map(|most| most_now(generator, most))
}

/// The most frames DLSS generates to one of the title's, the highest
/// Streamline has said with its frame generation on (0: not said yet).
/// [`prepare`] asks before the swap chain is made, when Streamline may not
/// know. Only ever raised ([`raise_most`]), while an explicit driver step-down
/// cap (`streamline::stepped_down_max`) acts as a hard ceiling.
static DLSS_MOST: AtomicU32 = AtomicU32::new(0);

/// Takes `most`, a count Streamline just said, into `known` only where it
/// is more: a transient 1 (or 0) on resume or on a first poll never lowers
/// a 4x it said before.
fn raise_most(known: &AtomicU32, most: u32) {
    known.fetch_max(most, Relaxed);
}

/// `offered`, what [`prepare`] found for `generator`, or for DLSS what
/// Streamline has said since (capped only if Streamline explicitly stepped down).
fn most_now(generator: Generator, offered: u32) -> u32 {
    let base = most_for(generator, offered, DLSS_MOST.load(Relaxed));
    match (generator, crate::streamline::stepped_down_max()) {
        (Generator::Dlss, Some(cap)) => base.min(cap),
        _ => base,
    }
}

/// For DLSS the more of `offered` and `said` (what Streamline has said,
/// 0 not yet), held to [`MOST_GENERATED`]: a later lower report never takes
/// back an offered multiplier. For FSR `offered`.
fn most_for(generator: Generator, offered: u32, said: u32) -> u32 {
    match generator {
        Generator::Dlss => offered.max(said).min(MOST_GENERATED),
        Generator::Fsr | Generator::Mvfg => offered,
    }
}

/// The generator [`ask_generator`] named; unless it named one, DLSS where it
/// can generate, else MVFG (much lighter on Pascal/non-DLSS GPUs and supports
/// 2x-4x), else FSR. When XeSS (`3`) is requested without `libxess_fg.dll`,
/// fall back to MVFG instead of silently dropping to heavier FSR 2x.
fn chosen() -> Generator {
    match ASKED_GENERATOR.load(Relaxed) {
        1 => Generator::Dlss,
        2 => Generator::Fsr,
        3 if can(Generator::Mvfg) => Generator::Mvfg,
        3 if can(Generator::Fsr) => Generator::Fsr,
        4 => Generator::Mvfg,
        _ if !can(Generator::Dlss) && can(Generator::Mvfg) => Generator::Mvfg,
        _ if !can(Generator::Dlss) && can(Generator::Fsr) => Generator::Fsr,
        _ => Generator::Dlss,
    }
}

/// The generator that generates when frames are asked for, and the most
/// frames it can generate to one of the title's (DLSS 1 to 3, FSR 1); or
/// why there is no frame generation in this run (no upscaler of the
/// layer's, no camera hook, no Streamline, no AMD runtime, given up after
/// failures, ...).
pub fn offered() -> Result<(Generator, u32), String> {
    let generator = chosen();
    offered_by(generator).map(|most| (generator, most)).map_err(|why| {
        if ASKED_GENERATOR.load(Relaxed) == 0 {
            let fsr = offered_by(Generator::Fsr).err().unwrap_or_default();
            format!("DLSS: {why}; FSR: {fsr}")
        } else {
            format!("{}: {why}", generator.name())
        }
    })
}

/// Asks for `count` frames generated to each of the title's (0: off), from
/// any thread at any time; taken at the title's next present. What will be
/// generated: `count` within what [`offered`] says, 0 where it offers none.
pub fn ask(count: u32) -> u32 {
    ASKED.store(count.min(MOST_GENERATED), Relaxed);
    wanted().1
}

/// Asks for a generator (1 DLSS, 2 FSR, 3 XeSS; `None`: the default, DLSS
/// where it can generate, else FSR), from any thread at any time; taken at the
/// title's next present (XeSS is picked up at startup by [`crate::xefg`]).
pub fn ask_generator(which: Option<u32>) {
    ASKED_GENERATOR.store(
        match which {
            Some(n @ (1..=4)) => n,
            _ => 0,
        },
        Relaxed,
    );
}

/// Multiplier (`2..=4`) requested via `settings.ini` when `frame_generator = xess`
/// (`3`) and `frame_generation` is non-zero (`1..=3` generated frames), else `0`.
pub(crate) fn asked_xess_multiplier() -> u32 {
    if ASKED_GENERATOR.load(Relaxed) != 3 {
        return 0;
    }
    let generated = ASKED.load(Relaxed);
    if (1..=3).contains(&generated) { generated + 1 } else { 0 }
}

/// For the settings menu: how frame generation stands against what was
/// asked for, and which generator generates; empty while none is asked for.
pub fn status() -> String {
    if crate::xefg::presents() {
        let cap_note = match crate::xefg::capped() {
            Some((req, cap)) => format!(" ({req}x requested; Intel caps XeSS FG at {cap}x on non-Intel GPUs — 3x/4x require Intel Arc)"),
            None => String::new(),
        };
        return match crate::xefg::status() {
            Some((version, shown)) => {
                format!("Intel XeSS {version} {shown}x generates (chosen at startup){cap_note}; these entries count in a run without it.")
            }
            None => format!("Intel XeSS frame generation is on (chosen at startup){cap_note}, waiting for the upscaler's frames; these entries count in a run without it."),
        };
    }
    let asked = asked();
    if asked == 0 {
        return String::new();
    }
    let (generator, most) = match offered() {
        Ok(found) => found,
        Err(why) => return format!("Not there: {why}."),
    };
    // The layer's upscaler, whose dispatch gives the inputs: as the title
    // was last told, without fixing what it is told first.
    if !crate::dlss::on() && generator != Generator::Mvfg {
        return "Needs the layer's upscaler (DLSS or FSR) on.".to_owned();
    }
    let count = asked.min(most);
    let mut said = if (running(), generated_each()) != (Some(generator), count) {
        format!("{}: taken at the title's next present.", generator.name())
    } else {
        match generator {
            Generator::Dlss => format!("DLSS generates {count} to each frame ({}x); Streamline shows and paces them.", count + 1),
            Generator::Mvfg => format!("MVFG generates {count} to each frame ({}x).", count + 1),
            Generator::Fsr => format!("FSR generates {count} to each frame ({}x), by {}.", count + 1, fsr_version()),
        }
    };
    if ASKED_GENERATOR.load(Relaxed) == 3 {
        said.insert_str(0, "XeSS FG is not installed (missing xess\\libxess_fg.dll); ");
    }
    if asked > most {
        said.push_str(&format!(" Its most is {}x.", most + 1));
    }
    said
}

/// The version of FSR frame generation that runs: the one AMD's runtime
/// named for the last context made, else the newest it offers, which it
/// makes unless told otherwise.
fn fsr_version() -> String {
    held(&FSR_RUNS).clone().unwrap_or_else(|| {
        FSR_VERSIONS.get().and_then(|v| v.first()).map_or_else(|| "?".to_owned(), |v| format!("{v} (offered)"))
    })
}

/// What was asked for.
fn asked() -> u32 {
    ASKED.load(Relaxed)
}

/// The generator asked for, and the count asked for within what it offers.
fn wanted() -> (Generator, u32) {
    let generator = chosen();
    match OFFERED[generator.index()].get() {
        Some(Ok(most)) if can(generator) => (generator, asked().min(most_now(generator, *most))),
        _ => (generator, 0),
    }
}

/// Whether DLSS Frame Generation through Streamline is currently requested.
pub(crate) fn dlss_wanted() -> bool {
    !crate::xefg::on() && {
        let (generator, count) = wanted();
        generator == Generator::Dlss && count != 0
    }
}

/// The frames generated to each of the title's as of its last present (0:
/// off), and the generator (its index and one; 0: off); changed only by
/// [`switch`], under the lock of [`PRESENTING`], which holds a presenting
/// side exactly while they are not 0.
static GENERATED_EACH: AtomicU32 = AtomicU32::new(0);
static RUNNING: AtomicU32 = AtomicU32::new(0);

/// The frames generated to each of the title's now (0: off).
pub fn generated_each() -> u32 {
    GENERATED_EACH.load(Relaxed)
}

/// Whether FSR frame generation uses HUD-less capture + UI recomposite
/// (`LARP_FSR_HUDLESS`, default ON). Keeps baked HUD/minimap out of FSR's
/// optical flow so generated frames stop flickering around static UI.
fn fsr_hudless_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !std::env::var("LARP_FSR_HUDLESS")
            .is_ok_and(|v| matches!(v.trim(), "0" | "off" | "false" | "no"))
    })
}

/// Whether the frame-generation pacer uses the high-resolution Windows waitable
/// timer (`LARP_FSR_PACER_TIMER`, default ON).
fn fsr_pacer_timer_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !std::env::var("LARP_FSR_PACER_TIMER")
            .is_ok_and(|v| matches!(v.trim(), "0" | "off" | "false" | "no"))
    })
}

/// The generator that generates now.
pub(crate) fn wants_native_inputs() -> bool {
    generated_each() != 0 && running() == Some(Generator::Mvfg)
}

/// Whether `crate::hudless` should capture the pre-HUD frame colour.
pub(crate) fn wants_hudless() -> bool {
    generated_each() != 0
        && match running() {
            Some(Generator::Mvfg) => true,
            Some(Generator::Fsr) => fsr_hudless_on(),
            _ => false,
        }
}

pub fn running() -> Option<Generator> {
    Generator::ALL.into_iter().find(|g| g.index() as u32 + 1 == RUNNING.load(Relaxed))
}

fn held<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// The title's camera for the frame it is drawing: its camera matrix (rows
/// right, up, back and position in the world; a point of the camera's
/// space times the matrix is the point in the world) and its projection's
/// near and far distance, vertical field of view in degrees and aspect.
#[derive(Clone, Copy, Debug)]
pub struct Camera {
    pub matrix: [[f32; 4]; 4],
    pub near: f32,
    pub far: f32,
    pub fov_degrees: f32,
    pub aspect: f32,
}

static CAMERA_SOURCE: OnceLock<fn() -> Option<Camera>> = OnceLock::new();

/// Sets what reads the title's camera on the thread that records its
/// upscaler dispatch. Without one no frame is generated.
pub fn set_camera_source(source: fn() -> Option<Camera>) {
    let _ = CAMERA_SOURCE.set(source);
}

/// Asks each generator whether it is there, and keeps the answers for
/// [`offered`]: Streamline, set up when the host device was made, and AMD's
/// runtime, once [`crate::ffx::prepare`] loaded it. The lines to print:
/// each generator's answer, and what frame generation starts with.
pub fn prepare() -> Vec<String> {
    let mut lines = Vec::new();
    for generator in Generator::ALL {
        let found = OFFERED[generator.index()]
            .get_or_init(|| match generator {
                Generator::Dlss => available_dlss(),
                Generator::Fsr => available_fsr(),
                Generator::Mvfg => Ok(crate::mvfg::MOST.min(MOST_GENERATED)),
            })
            .clone();
        let name = generator.name();
        lines.push(match found {
            Ok(most) => format!(
                "frame generation by {name} available: at most {most} generated to each frame of the title ({}x){}",
                most + 1,
                match generator {
                    Generator::Dlss | Generator::Mvfg => String::new(),
                    Generator::Fsr => format!("; versions {}", FSR_VERSIONS.get().map_or(String::new(), |v| v.join(", "))),
                }
            ),
            Err(why) => format!("frame generation by {name} not there: {why}"),
        });
    }
    let ((generator, start), asked) = (wanted(), asked());
    let name = generator.name();
    lines.push(format!(
        "frame generation {}; changed in the layer's menu, made at the first present it is on for",
        match start {
            0 => "off at the start".to_owned(),
            n if n < asked => format!("by {name} at the start, {n} generated to each frame ({}x; asked {}x)", n + 1, asked + 1),
            n => format!("by {name} at the start, {n} generated to each frame ({}x)", n + 1),
        },
    ));
    lines
}

/// The most frames DLSS generates to one of the title's, or why it is not
/// there: Streamline with its frame generation, which it loads only on a
/// card and driver that support it.
fn available_dlss() -> Result<u32, String> {
    if !crate::streamline::active() {
        return Err(crate::streamline::status().unwrap_or_else(|| "Streamline is not set up".to_owned()));
    }
    if CAMERA_SOURCE.get().is_none() {
        return Err(NO_CAMERA_HOOK.to_owned());
    }
    // The MFG Unlocker generates up to 4x whatever Streamline reports (#198).
    if crate::streamline::mfg_unlocker_loaded() {
        return Ok(MOST_GENERATED);
    }
    // One until Streamline says more ([`DLSS_MOST`]).
    Ok(crate::streamline::dlssg_state().map_or(1, |(_, _, most)| most.clamp(1, MOST_GENERATED)))
}

/// The most frames FSR generates to one of the title's, or why it is not
/// there: AMD's runtime, and a version of its frame generation for the card.
fn available_fsr() -> Result<u32, String> {
    crate::ffx::prepare().map_err(|why| format!("AMD's FidelityFX runtime is not there: {why}"))?;
    if CAMERA_SOURCE.get().is_none() {
        return Err(NO_CAMERA_HOOK.to_owned());
    }
    let versions: Vec<String> = crate::ffx::versions(crate::ffx::CREATE_FRAMEGENERATION).into_iter().map(|(_, name)| name).collect();
    if versions.is_empty() {
        return Err("AMD's FidelityFX runtime offers no frame generation on this card".to_owned());
    }
    let _ = FSR_VERSIONS.set(versions);
    Ok(FSR_MOST)
}

/// What the layer's answer to the title's upscaler dispatch (DLSS's or
/// FSR's) knows of the frame.
pub(crate) struct Dispatched {
    /// The title's depth and motion vector textures.
    pub depth: This,
    pub vectors: This,
    pub render: [u32; 2],
    pub upscale: [u32; 2],
    pub vectors_scale: [f32; 2],
    /// As passed to the upscaler, in render pixels.
    pub jitter: [f32; 2],
    pub reset: bool,
    /// The two plane distances of the description (the title swaps them
    /// when its depth is inverted) and its vertical field of view, radians.
    pub planes: [f32; 2],
    pub fov: f32,
    pub depth_inverted: bool,
    pub vectors_jittered: bool,
    pub vectors_at_output: bool,
}

/// Our copies of a frame's depth and motion vectors. Whoever names them in
/// a list holds a share until the list has run.
struct InputCopies {
    depth: ID3D12Resource,
    vectors: ID3D12Resource,
    made_for: [D3D12_RESOURCE_DESC; 2],
}

/// A frame's inputs, from its dispatch to its present.
struct Inputs {
    copies: Arc<InputCopies>,
    render: [u32; 2],
    /// The part of the motion vector texture the frame uses.
    vectors_size: [u32; 2],
    vectors_scale: [f32; 2],
    jitter: [f32; 2],
    reset: bool,
    planes: [f32; 2],
    fov: f32,
    depth_inverted: bool,
    vectors_jittered: bool,
    vectors_at_output: bool,
    camera: Option<Camera>,
    consumed: crate::framewarp::ConsumedInput,
}

/// A slot with no references outside the pool is safe to write again.
/// Sized with headroom for record-ahead lists, submitted inputs, and pacer/SL holds.
const COPY_SLOTS: usize = 12;
static COPIES: Mutex<Vec<Arc<InputCopies>>> = Mutex::new(Vec::new());

#[derive(Debug, PartialEq, Eq)]
enum CopySlot {
    Reuse(usize),
    Replace(usize),
    New,
}

fn copy_slot<T>(pool: &[Arc<T>], fits: impl Fn(&T) -> bool) -> Option<CopySlot> {
    let mut idle = None;
    for (index, copies) in pool.iter().enumerate() {
        if Arc::strong_count(copies) == 1 {
            if fits(copies) {
                return Some(CopySlot::Reuse(index));
            }
            idle = Some(index);
        }
    }
    idle.map(CopySlot::Replace).or_else(|| (pool.len() < COPY_SLOTS).then_some(CopySlot::New))
}

/// Inputs by title list until submission, or `None` for a dispatch whose
/// inputs could not be copied.
static PENDING: Mutex<Vec<(usize, Option<Inputs>)>> = Mutex::new(Vec::new());
static PENDING_ANY: AtomicBool = AtomicBool::new(false);

/// The inputs of the dispatch last submitted, until a present takes them.
static SUBMITTED: Mutex<Option<Inputs>> = Mutex::new(None);

// Since the last report.
/// By generator ([`Generator::index`]).
static GENERATED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
static PRESENTED: AtomicU64 = AtomicU64::new(0);
static TITLE_FRAMES: AtomicU64 = AtomicU64::new(0);
/// By generator.
static FAILED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
static NO_INPUTS: AtomicU64 = AtomicU64::new(0);
static NO_CAMERA: AtomicU64 = AtomicU64::new(0);
static STEPPED_ASIDE: AtomicU64 = AtomicU64::new(0);
static RESETS: AtomicU64 = AtomicU64::new(0);
static LATE: AtomicU64 = AtomicU64::new(0);
static DROPPED: AtomicU64 = AtomicU64::new(0);
static COPIED: AtomicU64 = AtomicU64::new(0);
static UNSUBMITTED: AtomicU64 = AtomicU64::new(0);
/// Since the start; by generator.
static FEATURES: AtomicU64 = AtomicU64::new(0);
static COPIES_MADE: AtomicU64 = AtomicU64::new(0);

fn describe(texture: &ID3D12Resource) -> (D3D12_RESOURCE_DESC, (u64, u32, i32)) {
    // SAFETY: a live resource.
    let desc = unsafe { texture.GetDesc() };
    (desc, (desc.Width, desc.Height, desc.Format.0))
}

/// A texture of ours like `desc`, in `state`.
pub(crate) fn texture(desc: &D3D12_RESOURCE_DESC, state: D3D12_RESOURCE_STATES) -> Option<ID3D12Resource> {
    let host = crate::host::host()?;
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creation of a texture.
    match unsafe { host.device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, desc, state, None, &mut made) } {
        Ok(()) => made.inspect(|t| crate::hostmem::committed(crate::hostmem::Pool::FrameGen, &heap, t)),
        Err(e) => {
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                tracing::warn!(
                    error = %e,
                    width = desc.Width,
                    height = desc.Height,
                    format = desc.Format.0,
                    "frame generation: a texture of ours could not be made (said once)"
                );
            }
            None
        }
    }
}

/// Reuses idle copies of the same shape, or makes a pair in a free slot.
/// If all six are held by lists or presents, this frame skips generation.
fn native_mv_scale(render: [u32; 2]) -> [f32; 2] {
    #[derive(Clone, Copy)]
    enum Mode {
        Uv([f32; 2]),
        Px([f32; 2]),
    }
    static MODE: OnceLock<Mode> = OnceLock::new();
    let mode = *MODE.get_or_init(|| {
        if let Ok(raw) = std::env::var("LARP_MVFG_SCALE") {
            let s = raw.trim();
            let (is_px, rest) = match s.strip_prefix("px:") {
                Some(r) => (true, r),
                None => (false, s),
            };
            let mut parts = rest.split(',').filter_map(|p| p.trim().parse::<f32>().ok());
            if let (Some(x), Some(y)) = (parts.next(), parts.next()) {
                tracing::info!(raw = s, "MVFG native motion vector scale override via LARP_MVFG_SCALE");
                return if is_px { Mode::Px([x, y]) } else { Mode::Uv([x, y]) };
            }
        }
        // RAGE velocity buffer (`SRV(1,80)`, R16G16_FLOAT) already stores motion vectors
        // directly in render pixels pointing from B (current) to A (previous): `A(p + m) = B(p)`
        // (verified via `LARP_MVFG_PROBE=1` against camera reprojection: raw=(-18.92,2.92) vs exp=(-18.99,2.93)).
        Mode::Px([1.0, 1.0])
    });
    match mode {
        Mode::Uv([sx, sy]) => [sx * render[0] as f32, sy * render[1] as f32],
        Mode::Px([sx, sy]) => [sx, sy],
    }
}

/// Detects camera scene cuts between consecutive native `CS_TAA2_Resolve` dispatches.
fn native_scene_cut(cam: &Camera, render: [u32; 2]) -> bool {
    static LAST: Mutex<Option<(Camera, [u32; 2])>> = Mutex::new(None);
    let mut guard = held(&LAST);
    let prev = guard.replace((*cam, render));
    let Some((p, prev_render)) = prev else {
        return true;
    };
    if prev_render != render {
        return true;
    }
    if (cam.fov_degrees - p.fov_degrees).abs() > 2.5 {
        return true;
    }
    let dot3 = |a: [f32; 4], b: [f32; 4]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let right_dot = dot3(cam.matrix[0], p.matrix[0]);
    let up_dot = dot3(cam.matrix[1], p.matrix[1]);
    let back_dot = dot3(cam.matrix[2], p.matrix[2]);
    if right_dot < 0.75 || up_dot < 0.75 || back_dot < 0.75 {
        return true;
    }
    let dx = cam.matrix[3][0] - p.matrix[3][0];
    let dy = cam.matrix[3][1] - p.matrix[3][1];
    let dz = cam.matrix[3][2] - p.matrix[3][2];
    let dist_sq = dx * dx + dy * dy + dz * dz;
    // Fast driving at 10-15 FPS can travel 5-8m/frame; only treat as cut above 15m,
    // or >3m combined with an abrupt >20deg camera snap (shot/reverse-shot dialogue cuts).
    dist_sq > 225.0 || (dist_sq > 9.0 && back_dot < 0.94)
}

/// Captures real scene depth, motion vectors, and camera directly from RAGE's
/// `CS_TAA2_Resolve` compute dispatch so MVFG works natively without DLSS/FSR.
pub(crate) fn dispatched_native(
    list: &HostList,
    title_list: This,
    depth: This,
    vectors: This,
    render: [u32; 2],
    upscale: [u32; 2],
) {
    if !wants_native_inputs() {
        return;
    }
    let Some(cam) = CAMERA_SOURCE.get().and_then(|read| read()) else {
        return;
    };
    let reset = native_scene_cut(&cam, render);
    let vectors_scale = native_mv_scale(render);
    {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::info!(
                render = format_args!("{}x{}", render[0], render[1]),
                upscale = format_args!("{}x{}", upscale[0], upscale[1]),
                vectors_scale = format_args!("{:.1},{:.1}", vectors_scale[0], vectors_scale[1]),
                near = cam.near,
                far = cam.far,
                fov_deg = cam.fov_degrees,
                "native MVFG: first CS_TAA2_Resolve capture"
            );
        }
    }
    dispatched(
        list,
        title_list,
        &Dispatched {
            depth,
            vectors,
            render,
            upscale,
            vectors_scale,
            jitter: [0.0, 0.0],
            reset,
            planes: [cam.far, cam.near],
            fov: cam.fov_degrees.to_radians(),
            depth_inverted: true,
            vectors_jittered: false,
            vectors_at_output: false,
        },
    );
}

fn input_copies(depth: &ID3D12Resource, vectors: &ID3D12Resource) -> Option<Arc<InputCopies>> {
    let (depth_desc, depth_key) = describe(depth);
    let (vectors_desc, vectors_key) = describe(vectors);
    // As the title's, less what only its own use needs: a copy is written
    // by copies and read by the feature.
    let like = |mut desc: D3D12_RESOURCE_DESC| {
        desc.Alignment = 0;
        desc.Flags &= D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL;
        desc
    };
    let made_for = [like(depth_desc), like(vectors_desc)];
    let mut pool = held(&COPIES);
    let replace = match copy_slot(&pool, |copies| copies.made_for == made_for)? {
        CopySlot::Reuse(index) => return Some(pool[index].clone()),
        CopySlot::Replace(index) => Some(index),
        CopySlot::New => None,
    };
    let made = Arc::new(InputCopies {
        depth: texture(&made_for[0], INPUT_REST)?,
        vectors: texture(&made_for[1], INPUT_REST)?,
        made_for,
    });
    COPIES_MADE.fetch_add(1, Relaxed);
    tracing::debug!(
        depth = format_args!("{}x{} format {}", depth_key.0, depth_key.1, depth_key.2),
        motion_vectors = format_args!("{}x{} format {}", vectors_key.0, vectors_key.1, vectors_key.2),
        "frame generation: copies of the frame's depth and motion vectors made"
    );
    if let Some(index) = replace {
        pool[index] = made.clone();
    } else {
        pool.push(made.clone());
    }
    Some(made)
}

/// The title's upscaler dispatch was answered on `list`, the host side of
/// `title_list`: the frame's depth and motion vectors are copied where the
/// dispatch stands, and its camera is read.
pub(crate) fn dispatched(list: &HostList, title_list: This, d: &Dispatched) {
    if generated_each() == 0 && !crate::xefg::presents() && !crate::framewarp::wants_inputs() {
        return;
    }
    let _zone = larp_tracy::zone!("frame generation: copy the frame's inputs");
    let (Some(depth), Some(vectors)) = (crate::resource::host_resource(d.depth), crate::resource::host_resource(d.vectors)) else {
        pending_input(title_list, None);
        return;
    };
    let Some(copies) = input_copies(depth, vectors) else {
        pending_input(title_list, None);
        return;
    };
    const COPY_SOURCE: u32 = 0x800;
    crate::list::uses(list, d.depth, COPY_SOURCE);
    crate::list::uses(list, d.vectors, COPY_SOURCE);
    // SAFETY: an open host list; the title's two textures in the layouts
    // it hands them to its upscaler in, which shaders read and so a copy
    // may (`crate::barriers`); our two, which every list leaves in their
    // state of rest.
    unsafe {
        list.list.ResourceBarrier(&[
            transition(&copies.depth, INPUT_REST, D3D12_RESOURCE_STATE_COPY_DEST),
            transition(&copies.vectors, INPUT_REST, D3D12_RESOURCE_STATE_COPY_DEST),
        ]);
        list.list.CopyResource(&copies.depth, depth);
        list.list.CopyResource(&copies.vectors, vectors);
        list.list.ResourceBarrier(&[
            transition(&copies.depth, D3D12_RESOURCE_STATE_COPY_DEST, INPUT_REST),
            transition(&copies.vectors, D3D12_RESOURCE_STATE_COPY_DEST, INPUT_REST),
        ]);
    }
    list.hold(Box::new(copies.clone()));
    COPIED.fetch_add(1, Relaxed);
    let camera = CAMERA_SOURCE.get().and_then(|read| read());
    let pose = camera
        .as_ref()
        .and_then(|c| View::validated(c, d.planes, d.fov, d.depth_inverted))
        .map(|v| v.pose());
    let frame = crate::frame::current();
    let before = held(&LAST_DISPATCH).replace((frame, pose));
    let inputs = Inputs {
        copies,
        render: d.render,
        vectors_size: if d.vectors_at_output { d.upscale } else { d.render },
        vectors_scale: sanitize_fg_scale(d.vectors_scale),
        jitter: sanitize_fg_jitter(d.jitter),
        reset: kept_reset(d.reset, before, frame, pose),
        planes: d.planes,
        fov: d.fov,
        depth_inverted: d.depth_inverted,
        vectors_jittered: d.vectors_jittered,
        vectors_at_output: d.vectors_at_output,
        camera,
        consumed: crate::framewarp::snapshot_consumed(),
    };
    if crate::framewarp::active() {
        let view = inputs.camera.as_ref().filter(|_| !inputs.reset).and_then(|c| View::of(c, &inputs));
        crate::framewarp::publish_view(view, inputs.consumed);
    }
    pending_input(title_list, Some(inputs));
}

/// Replaces non-finite jitter components with `0.0` before passing them to FG.
fn sanitize_fg_jitter(jitter: [f32; 2]) -> [f32; 2] {
    jitter.map(|v| if v.is_finite() { v } else { 0.0 })
}

/// Replaces non-finite or zero motion-vector scales with `1.0` before FG.
fn sanitize_fg_scale(scale: [f32; 2]) -> [f32; 2] {
    scale.map(|v| if !v.is_finite() || v == 0.0 { 1.0 } else { v })
}

/// Where a camera stands, its back axis and its vertical field of view
/// (radians): compared for discontinuous camera cuts.
type Pose = ([f64; 3], [f64; 3], f64);

/// Detects discontinuous camera cuts (teleports, huge rotation jumps, or abrupt FOV changes).
fn is_camera_cut(
    prev_pos: [f64; 3],
    cur_pos: [f64; 3],
    prev_fwd: [f64; 3],
    cur_fwd: [f64; 3],
    prev_fov: f64,
    cur_fov: f64,
) -> bool {
    let dx = cur_pos[0] - prev_pos[0];
    let dy = cur_pos[1] - prev_pos[1];
    let dz = cur_pos[2] - prev_pos[2];
    if dx * dx + dy * dy + dz * dz > 25.0 * 25.0 {
        return true;
    }
    let cos_angle = prev_fwd[0] * cur_fwd[0] + prev_fwd[1] * cur_fwd[1] + prev_fwd[2] * cur_fwd[2];
    if cos_angle < 0.707 {
        return true;
    }
    (cur_fov - prev_fov).abs() > 0.25 * prev_fov
}

/// The title's frame (`crate::frame::current`) and camera at its last
/// upscaler dispatch whose inputs were copied (`kept_reset`).
static LAST_DISPATCH: Mutex<Option<(u64, Option<Pose>)>> = Mutex::new(None);

/// Whether frame generation takes the reset the title asked with its
/// upscaler dispatch. The title asks one with most of its upscales, cut or
/// not, so it stands only where a cut is not ruled out: no dispatch the
/// frame before, a camera not known, or a cut since that dispatch.
fn kept_reset(asked: bool, before: Option<(u64, Option<Pose>)>, frame: u64, now: Option<Pose>) -> bool {
    let (Some((then, Some(a))), Some(b)) = (before, now) else {
        return asked;
    };
    asked && (frame > then.saturating_add(1) || is_camera_cut(a.0, b.0, a.1, b.1, a.2, b.2))
}

fn pending_input(title_list: This, inputs: Option<Inputs>) {
    // (The list the submission will name: with calls written down, not the
    // title's, `crate::list::thin`.)
    let key = crate::list::submitted_as(title_list) as usize;
    let mut pending = held(&PENDING);
    // A list recorded again without having been submitted, and lists the
    // title threw away.
    pending.retain(|(k, _)| *k != key);
    if pending.len() >= 8 {
        pending.remove(0);
        UNSUBMITTED.fetch_add(1, Relaxed);
    }
    pending.push((key, inputs));
    PENDING_ANY.store(true, Relaxed);
}

/// The title submits `lists`, in this order, on the thread that presents:
/// on the card's queue now, or held by their queue and run by the next
/// present at the latest (`crate::queue::release_held`).
pub(crate) fn submitted(lists: &[This]) {
    if !PENDING_ANY.load(Relaxed) {
        return;
    }
    let mut pending = held(&PENDING);
    for &list in lists {
        if let Some(i) = pending.iter().position(|(k, _)| *k == list as usize) {
            let (_, mut inputs) = pending.remove(i);
            let mut submitted = held(&SUBMITTED);
            // A dispatch no present took: its reset still counts.
            if let Some(inputs) = &mut inputs {
                inputs.reset |= submitted.as_ref().is_some_and(|earlier| earlier.reset);
            }
            *submitted = inputs;
        }
    }
    PENDING_ANY.store(!pending.is_empty(), Relaxed);
}

/// What XeSS frame generation ([`crate::xefg`]) takes of the frame the title presents next.
pub(crate) struct XefgInputs {
    pub(crate) depth: ID3D12Resource,
    pub(crate) vectors: ID3D12Resource,
    pub(crate) vectors_size: [u32; 2],
    pub(crate) vectors_scale: [f32; 2],
    pub(crate) jitter: [f32; 2],
    pub(crate) reset: bool,
    pub(crate) depth_inverted: bool,
    pub(crate) vectors_jittered: bool,
    pub(crate) vectors_at_output: bool,
    pub(crate) camera: Option<([[f32; 4]; 4], [[f32; 4]; 4])>,
}

/// The inputs of the last frame submitted, taken. Our copies rest in [`INPUT_REST`] between lists.
pub(crate) fn take_for_xefg() -> Option<XefgInputs> {
    let i = held(&SUBMITTED).take()?;
    let camera = i
        .camera
        .as_ref()
        .and_then(|c| View::of(c, &i))
        .map(|v| (single(&v.from_world), single(&v.to_clip)));
    Some(XefgInputs {
        depth: i.copies.depth.clone(),
        vectors: i.copies.vectors.clone(),
        vectors_size: i.vectors_size,
        vectors_scale: i.vectors_scale,
        jitter: i.jitter,
        reset: i.reset,
        depth_inverted: i.depth_inverted,
        vectors_jittered: i.vectors_jittered,
        vectors_at_output: i.vectors_at_output,
        camera,
    })
}

/// Takes the submitted upscaler depth + camera inputs for Reflex 2 Frame Warp
/// when frame generation is not consuming them.
pub(crate) fn take_for_framewarp() -> Option<crate::framewarp::WarpFrameInputs> {
    let i = held(&SUBMITTED).take()?;
    let view = i.camera.as_ref().and_then(|c| View::of(c, &i))?;
    Some(crate::framewarp::WarpFrameInputs {
        depth: i.copies.depth.clone(),
        depth_size: i.render,
        depth_inverted: i.depth_inverted,
        reset: i.reset,
        view,
        consumed: i.consumed,
    })
}

/// Warped HUDless texture produced inside `streamline_frame` when Frame Warp is
/// active alongside DLSS FG / MFG-Unlocker, consumed immediately by `host::present`
/// so Streamline's `HUDLessColor` tag and the swapchain backbuffer stay identical.
static SL_WARPED: Mutex<Option<ID3D12Resource>> = Mutex::new(None);

pub(crate) fn take_streamline_warped() -> Option<ID3D12Resource> {
    held(&SL_WARPED).take()
}

/// The state our input copies rest in between lists.
pub(crate) const XEFG_INPUT_STATE: D3D12_RESOURCE_STATES = INPUT_REST;

type M4 = [[f64; 4]; 4];

fn mul(a: &M4, b: &M4) -> M4 {
    let mut out = [[0.0; 4]; 4];
    for (i, row) in out.iter_mut().enumerate() {
        for (j, v) in row.iter_mut().enumerate() {
            *v = (0..4).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    out
}

fn single(m: &M4) -> [[f32; 4]; 4] {
    m.map(|row| row.map(|v| v as f32))
}

/// A camera as the feature wants it. Vectors are rows and a matrix stands
/// to their right, as in the title: translation in the fourth row.
#[derive(Clone, Copy)]
pub(crate) struct View {
    /// Camera space to the world, and back.
    pub(crate) to_world: M4,
    pub(crate) from_world: M4,
    /// Camera space to clip space without jitter, and back.
    pub(crate) to_clip: M4,
    pub(crate) from_clip: M4,
    pub(crate) near: f32,
    pub(crate) far: f32,
    /// Radians.
    pub(crate) fov: f32,
    pub(crate) aspect: f32,
}

impl View {
    /// From the title's camera, if it is one: finite, its axes of length
    /// one and at right angles, and its projection the one the dispatch
    /// names.
    fn of(camera: &Camera, inputs: &Inputs) -> Option<View> {
        Self::validated(camera, inputs.planes, inputs.fov, inputs.depth_inverted)
    }

    fn validated(camera: &Camera, planes: [f32; 2], dispatch_fov: f32, depth_inverted: bool) -> Option<View> {
        let m = camera.matrix;
        let axis = |i: usize| [f64::from(m[i][0]), f64::from(m[i][1]), f64::from(m[i][2])];
        let (right, up, back, at) = (axis(0), axis(1), axis(2), axis(3));
        let dot = |a: [f64; 3], b: [f64; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        let all = [right, up, back, at];
        if !all.iter().flatten().all(|v| v.is_finite()) {
            return None;
        }
        let unit = |a: [f64; 3]| (dot(a, a) - 1.0).abs() < 0.02;
        let square = |a: [f64; 3], b: [f64; 3]| dot(a, b).abs() < 0.02;
        if !(unit(right) && unit(up) && unit(back) && square(right, up) && square(up, back) && square(back, right)) {
            return None;
        }
        // Whichever way round the record has them (the title swaps the
        // dispatch's two when its depth is inverted).
        let (near, far) = (f64::from(camera.near.min(camera.far)), f64::from(camera.near.max(camera.far)));
        let fov = f64::from(camera.fov_degrees).to_radians();
        let aspect = f64::from(camera.aspect);
        if !(near > 0.0 && far > near && far.is_finite() && fov > 0.01 && fov < 3.1 && aspect > 0.1 && aspect < 10.0) {
            return None;
        }
        // The dispatch's planes and field of view come from this record.
        let (least, most) = (f64::from(planes[0].min(planes[1])), f64::from(planes[0].max(planes[1])));
        let close = |a: f64, b: f64| (a - b).abs() <= 1e-3 * a.abs().max(b.abs());
        if !(close(near, least) && close(far, most) && close(fov, f64::from(dispatch_fov))) {
            return None;
        }
        let to_world = [
            [right[0], right[1], right[2], 0.0],
            [up[0], up[1], up[2], 0.0],
            [back[0], back[1], back[2], 0.0],
            [at[0], at[1], at[2], 1.0],
        ];
        // The inverse of a rotation and a translation.
        let from_world = [
            [right[0], up[0], back[0], 0.0],
            [right[1], up[1], back[1], 0.0],
            [right[2], up[2], back[2], 0.0],
            [-dot(at, right), -dot(at, up), -dot(at, back), 1.0],
        ];
        // The camera looks down its negative third axis; depth runs from 0
        // at the near plane to 1 at the far one, or the other way round.
        let (sx, sy) = (1.0 / ((fov / 2.0).tan() * aspect), 1.0 / (fov / 2.0).tan());
        let (a, b) = if depth_inverted {
            (near / (far - near), near * far / (far - near))
        } else {
            (far / (near - far), near * far / (near - far))
        };
        let to_clip = [[sx, 0.0, 0.0, 0.0], [0.0, sy, 0.0, 0.0], [0.0, 0.0, a, -1.0], [0.0, 0.0, b, 0.0]];
        let from_clip = [[1.0 / sx, 0.0, 0.0, 0.0], [0.0, 1.0 / sy, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0 / b], [0.0, 0.0, -1.0, a / b]];
        Some(View { to_world, from_world, to_clip, from_clip, near: near as f32, far: far as f32, fov: fov as f32, aspect: aspect as f32 })
    }

    /// This camera's clip space to `other`'s.
    pub(crate) fn clip_to_clip_of(&self, other: &View) -> M4 {
        mul(&mul(&mul(&self.from_clip, &self.to_world), &other.from_world), &other.to_clip)
    }

    /// The camera in the world: its right, up and forward axes and its
    /// position.
    fn axes(&self) -> [[f32; 3]; 4] {
        let row = |i: usize, sign: f64| [0, 1, 2].map(|j| (self.to_world[i][j] * sign) as f32);
        [row(0, 1.0), row(1, 1.0), row(2, -1.0), row(3, 1.0)]
    }

    fn pose(&self) -> Pose {
        let row = |i: usize| [self.to_world[i][0], self.to_world[i][1], self.to_world[i][2]];
        (row(3), row(2), f64::from(self.fov))
    }
}

/// A list of ours and its allocator, and our fence's value behind its
/// last run.
struct OwnList {
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    sent: u64,
}

/// The pictures of ours a frame goes through: the title's own, kept until
/// it is shown, and the generated ones; and our copies of the planes the
/// title lays over its picture, each with the format it is read in.
struct Pictures {
    kept: ID3D12Resource,
    generated: Vec<ID3D12Resource>,
    over: Vec<(ID3D12Resource, DXGI_FORMAT)>,
    made_for: (u32, u32, i32),
    /// Width, height and format of each of the title's planes over it.
    over_for: Vec<(u64, u32, i32)>,
}

/// What FSR's context is made for: one is made again when any of it
/// changes.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Made {
    generator: Generator,
    /// The pictures' width, height and format.
    picture: (u32, u32, i32),
    render: [u32; 2],
    /// FSR's creation flags ([`crate::fsrfg::flags`]).
    flags: u32,
}

/// FSR's context, AMD's runtime's, and what it was made for.
enum Context {
    Fsr(crate::fsrfg::Context),
    Mvfg(crate::mvfg::Context),
}

struct Feature {
    context: Context,
    made_for: Made,
}

/// One of our pictures to show.
#[derive(Clone, Copy, PartialEq)]
enum Shown {
    Generated(usize),
    Kept,
}

/// A picture scheduled for presentation at a wall-clock instant, carrying its
/// own `Pictures` ring reference and the `GRAPHICS` generation fence value.
struct WaitingItem {
    at: Instant,
    pictures: Arc<Pictures>,
    slot: usize,
    gen_val: u64,
    shown: Shown,
}

/// A generated frame in flight on `GRAPHICS`, awaiting GPU completion before
/// the pacer starts its even display cadence on `PRESENT_QUEUE`.
struct StagedBatch {
    gen_val: u64,
    pictures: Arc<Pictures>,
    slot: usize,
    each: u32,
}

/// Everything the presenting side has, under one lock: the thread that
/// presents the title's frames and [`pacer`] take turns.
struct Presenting {
    swap_chain: IDXGISwapChain3,
    /// The size and format of the swap chain's buffers.
    window: ([u32; 2], DXGI_FORMAT),
    /// Generation fence / lists / retirement on `GRAPHICS`.
    fence: ID3D12Fence,
    sent: u64,
    lists: Vec<OwnList>,
    /// Presentation fence / lists / retirement on `PRESENT_QUEUE` (or `GRAPHICS` fallback).
    present_fence: ID3D12Fence,
    present_sent: u64,
    present_lists: Vec<OwnList>,
    present_retiring: Vec<(u64, Box<dyn std::any::Any + Send>)>,
    /// Rotating ring of `Pictures` sets and the last `present_fence` value reading each slot.
    pictures_ring: [Option<Arc<Pictures>>; PICTURES_RING],
    pictures_slot: usize,
    slot_present_fence: [u64; PICTURES_RING],
    feature: Option<Arc<Feature>>,
    /// What a feature that could not be made was asked for: not asked again.
    refused: Option<Made>,
    /// Things generation lists name, each until `fence` passes its value.
    retiring: Vec<(u64, Box<dyn std::any::Any + Send>)>,
    /// The pictures ready to show, with their target presentation times.
    waiting: VecDeque<WaitingItem>,
    /// Batches submitted on `GRAPHICS` awaiting GPU completion (dedicated present queue mode).
    staged_batches: VecDeque<StagedBatch>,
    /// The title's last CPU present, and the time between its presents.
    last: Option<Instant>,
    interval: Duration,
    /// True GPU-to-GPU completion timing measured when `fence` completes in `pacer()`.
    gpu_last_ready: Option<Instant>,
    gpu_interval: Duration,
    gpu_step_ring: [Duration; 5],
    gpu_step_count: u8,
    gpu_step_pos: usize,
    /// The last frame's camera, if the frame before this one was generated to.
    earlier: Option<View>,
    /// The next evaluation starts anew: the frame before it was not given
    /// to the feature.
    anew: bool,
    /// The time between the title's last two presents.
    step: Duration,
    /// 5-sample ring buffer of recent title frame intervals for outlier-immune
    /// median MVFG frame pacing (prevents single-frame hitches from causing sawtooth).
    step_ring: [Duration; 5],
    step_count: u8,
    step_pos: usize,
    fg_clock: Option<crate::cardzones::PresentTimes>,
    fg_clock_tried: bool,
    fg_tick: u32,
    /// EMA of MVFG GPU execution time in microseconds (0 until first timestamp sample).
    fg_gpu_us: u64,
    failures: u32,
}

// SAFETY: host objects that are free-threaded (a swap chain, a fence, lists
// used by whoever holds the lock) and plain values.
unsafe impl Send for Presenting {}

static PRESENTING: Mutex<Option<Presenting>> = Mutex::new(None);

/// Serializes swap-chain back-buffer recording (`GetCurrentBackBufferIndex` + copy)
/// and `IDXGISwapChain::Present` so `PRESENTING` is never held across `Present()`.
/// Lock order is strictly `SWAPCHAIN_PRESENT_LOCK` -> `PRESENTING` (never reversed).
static SWAPCHAIN_PRESENT_LOCK: Mutex<()> = Mutex::new(());

/// Told when [`Presenting::waiting`] gains a picture.
static WAITING: Condvar = Condvar::new();

impl Presenting {
    fn new(host: &Host, swap_chain: &IDXGISwapChain3, window: ([u32; 2], DXGI_FORMAT)) -> Option<Presenting> {
        // SAFETY: plain object creation.
        let fence = unsafe { host.device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) }.ok()?;
        let present_fence = unsafe { host.device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) }.ok()?;
        Some(Presenting {
            swap_chain: swap_chain.clone(),
            window,
            fence,
            sent: 0,
            lists: Vec::new(),
            present_fence,
            present_sent: 0,
            present_lists: Vec::new(),
            present_retiring: Vec::new(),
            pictures_ring: [const { None }; PICTURES_RING],
            pictures_slot: 0,
            slot_present_fence: [0; PICTURES_RING],
            feature: None,
            refused: None,
            retiring: Vec::new(),
            waiting: VecDeque::new(),
            staged_batches: VecDeque::new(),
            last: None,
            interval: Duration::from_micros(33_333),
            gpu_last_ready: None,
            gpu_interval: Duration::from_micros(33_333),
            gpu_step_ring: [Duration::from_micros(33_333); 5],
            gpu_step_count: 0,
            gpu_step_pos: 0,
            earlier: None,
            anew: true,
            step: Duration::from_micros(33_333),
            step_ring: [Duration::from_micros(33_333); 5],
            step_count: 0,
            step_pos: 0,
            fg_clock: None, fg_clock_tried: false, fg_tick: 0,
            fg_gpu_us: 0,
            failures: 0,
        })
    }

    fn reap(&mut self) -> u64 {
        // SAFETY: our fence.
        let finished = unsafe { self.fence.GetCompletedValue() };
        self.retiring.retain(|(value, _)| *value > finished);
        finished
    }

    fn reap_present(&mut self) -> u64 {
        // SAFETY: our present fence.
        let finished = unsafe { self.present_fence.GetCompletedValue() };
        self.present_retiring.retain(|(value, _)| *value > finished);
        finished
    }

    /// Records with `record` into a list of ours whose last run has
    /// finished (a new one if none has), runs it on the graphics queue and
    /// signals our fence behind it. False if there was no list or it did
    /// not run.
    fn run(&mut self, host: &Host, record: impl FnOnce(&ID3D12GraphicsCommandList)) -> bool {
        let finished = self.reap();
        let index = match self.lists.iter().position(|l| l.sent <= finished) {
            Some(i) => i,
            None => {
                // SAFETY: plain object creation.
                let made = unsafe {
                    (|| -> windows::core::Result<OwnList> {
                        let allocator: ID3D12CommandAllocator = host.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
                        let list: ID3D12GraphicsCommandList =
                            host.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
                        list.Close()?;
                        Ok(OwnList { allocator, list, sent: 0 })
                    })()
                };
                match made {
                    Ok(list) => {
                        self.lists.push(list);
                        self.lists.len() - 1
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "frame generation: no host list");
                        return false;
                    }
                }
            }
        };
        let own = &mut self.lists[index];
        // SAFETY: the list's last run has finished and `record` records into an open list.
        let recorded = unsafe {
            (|| -> windows::core::Result<()> {
                own.allocator.Reset()?;
                own.list.Reset(&own.allocator, None)?;
                record(&own.list);
                own.list.Close()
            })()
        };
        if let Err(error) = recorded {
            tracing::warn!(%error, "frame generation: a list of ours did not record");
            return false;
        }
        // The queue may have accepted the list before signaling failed.
        // Its resources cannot be reclaimed without a completion fence.
        if let Err(error) = host.run_own(&own.list, &self.fence, self.sent + 1) {
            crate::host::fail(format_args!("frame generation: a submitted list could not be tracked ({error})"));
        }
        self.sent += 1;
        own.sent = self.sent;
        true
    }

    /// Keeps `thing` until the generation list run last has finished.
    fn retire(&mut self, thing: Box<dyn std::any::Any + Send>) {
        self.retiring.push((self.sent, thing));
    }

    /// Keeps `thing` until the presentation list run last has finished.
    fn retire_present(&mut self, thing: Box<dyn std::any::Any + Send>) {
        self.present_retiring.push((self.present_sent, thing));
    }

    /// Records and executes a lightweight presentation copy/overlay list on
    /// `PRESENT_QUEUE` (or `GRAPHICS` fallback), waiting on `gen_val` if needed.
    fn run_present_list(
        &mut self,
        host: &Host,
        wait_gen: u64,
        record: impl FnOnce(&ID3D12GraphicsCommandList),
    ) -> bool {
        let finished = self.reap_present();
        let index = match self.present_lists.iter().position(|l| l.sent <= finished) {
            Some(i) => i,
            None => {
                // SAFETY: plain object creation.
                let made = unsafe {
                    (|| -> windows::core::Result<OwnList> {
                        let allocator: ID3D12CommandAllocator =
                            host.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
                        let list: ID3D12GraphicsCommandList =
                            host.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
                        list.Close()?;
                        Ok(OwnList { allocator, list, sent: 0 })
                    })()
                };
                match made {
                    Ok(list) => {
                        self.present_lists.push(list);
                        self.present_lists.len() - 1
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "frame generation: no present list");
                        return false;
                    }
                }
            }
        };
        let own = &mut self.present_lists[index];
        // SAFETY: the list's last run has finished and `record` records into an open list.
        let recorded = unsafe {
            (|| -> windows::core::Result<()> {
                own.allocator.Reset()?;
                own.list.Reset(&own.allocator, None)?;
                record(&own.list);
                own.list.Close()
            })()
        };
        if let Err(error) = recorded {
            tracing::warn!(%error, "frame generation: present list did not record");
            return false;
        }
        let wait = (wait_gen != 0).then_some((&self.fence, wait_gen));
        if let Err(error) = host.run_present(&own.list, wait, &self.present_fence, self.present_sent + 1) {
            crate::host::fail(format_args!(
                "frame generation: a submitted present list could not be tracked ({error})"
            ));
        }
        self.present_sent += 1;
        own.sent = self.present_sent;
        true
    }

    /// Records one of our pictures into the swap chain's current back buffer on
    /// `PRESENT_QUEUE`, with the planes over it, and returns the swap chain to
    /// present after releasing `PRESENTING`.
    fn record_show_from(
        &mut self,
        host: &Host,
        pictures: &Arc<Pictures>,
        slot: usize,
        gen_val: u64,
        shown: Shown,
    ) -> Option<IDXGISwapChain3> {
        let source = match shown {
            Shown::Kept => &pictures.kept,
            Shown::Generated(i) => &pictures.generated[i],
        };
        // SAFETY: our swap chain.
        let back = unsafe {
            let index = self.swap_chain.GetCurrentBackBufferIndex();
            self.swap_chain.GetBuffer::<ID3D12Resource>(index)
        };
        let Ok(back) = back else { return None };
        let (size, format) = self.window;
        // Copied where it has the window's size, drawn stretched where not.
        let whole = [pictures.made_for.0, pictures.made_for.1] == size;
        // The layer's panel over the picture, if one shows: its buffer.
        let mut panel = None;
        let ran = self.run_present_list(host, gen_val, |list| {
            let mut state = D3D12_RESOURCE_STATE_PRESENT;
            let to = |state: &mut D3D12_RESOURCE_STATES, next: D3D12_RESOURCE_STATES| {
                if *state != next {
                    // SAFETY: an open list of ours and the swap chain's
                    // current buffer, in the state the list left it in.
                    unsafe { list.ResourceBarrier(&[transition(&back, *state, next)]) };
                    *state = next;
                }
            };
            // SAFETY: an open list of ours, the swap chain's current buffer
            // and textures of ours in `COMMON` (implicit read-only promotion).
            unsafe {
                if whole {
                    to(&mut state, D3D12_RESOURCE_STATE_COPY_DEST);
                    list.CopyResource(&back, source);
                }
                if !whole || !pictures.over.is_empty() {
                    to(&mut state, D3D12_RESOURCE_STATE_RENDER_TARGET);
                    if !whole {
                        crate::planes::record(host, list, &back, size, format, source, DXGI_FORMAT(pictures.made_for.2), false);
                    }
                    for (plane, viewed) in &pictures.over {
                        crate::planes::record(host, list, &back, size, format, plane, *viewed, true);
                    }
                }
                if crate::overlay::shown() {
                    to(&mut state, D3D12_RESOURCE_STATE_COPY_DEST);
                    panel = crate::overlay::record(host, list, &back, format, size[0], size[1]);
                }
                to(&mut state, D3D12_RESOURCE_STATE_PRESENT);
            }
        });
        if ran {
            if slot < PICTURES_RING {
                self.slot_present_fence[slot] = self.present_sent;
            }
            self.retire_present(Box::new(pictures.clone()));
            if let Some(panel) = panel {
                self.retire_present(Box::new(panel));
            }
            Some(self.swap_chain.clone())
        } else {
            None
        }
    }

    /// Drains any unshown pictures of the previous frame, letting generated
    /// pictures go and returning the previous frame's `Kept` item if it still
    /// needs to be shown late.
    fn drain_waiting_for_catch_up(&mut self) -> Option<WaitingItem> {
        let mut waiting = std::mem::take(&mut self.waiting);
        let mut kept: Option<WaitingItem> = None;
        if !waiting.is_empty() {
            wake_pacer();
        }
        for item in waiting.drain(..) {
            match item.shown {
                Shown::Generated(_) => {
                    crate::hybrid18::DROPS.fetch_add(1, Relaxed);
                    DROPPED.fetch_add(1, Relaxed);
                }
                Shown::Kept => {
                    LATE.fetch_add(1, Relaxed);
                    crate::hybrid18::LATE.fetch_add(1, Relaxed);
                    kept = Some(item);
                }
            }
        }
        self.waiting = waiting;
        kept
    }

    /// Waits until every generation and presentation list of ours has run
    /// (bounded: a removed device never signals).
    fn wait(&self) {
        let until = Instant::now() + Duration::from_secs(2);
        // SAFETY: our fences.
        while (unsafe { self.fence.GetCompletedValue() } < self.sent
            || unsafe { self.present_fence.GetCompletedValue() } < self.present_sent)
            && Instant::now() < until
        {
            std::thread::sleep(Duration::from_micros(200));
        }
    }

    /// Our pictures for a frame of this size and format, with `count`
    /// generated ones, and our copies for the planes `over` it, rotating
    /// through the 3-slot ring so `GRAPHICS` never overwrites a slot currently
    /// being paced on `PRESENT_QUEUE`.
    fn pictures_for(
        &mut self,
        host: &Host,
        size: [u32; 2],
        format: DXGI_FORMAT,
        count: usize,
        over: &[Over],
    ) -> Option<(Arc<Pictures>, usize)> {
        let slot = if host.has_present_queue() {
            let next = (self.pictures_slot + 1) % PICTURES_RING;
            self.pictures_slot = next;
            let busy_until = self.slot_present_fence[next];
            if busy_until > self.reap_present() {
                host.graphics_wait_fence(&self.present_fence, busy_until);
            }
            next
        } else {
            0
        };
        let key = (size[0], size[1], format.0);
        let (over_descs, over_for): (Vec<_>, Vec<_>) = over.iter().map(|plane| describe(&plane.0.texture)).unzip();
        if let Some(p) = self.pictures_ring[slot]
            .as_ref()
            .filter(|p| p.made_for == key && p.generated.len() == count && p.over_for == over_for)
        {
            return Some((p.clone(), slot));
        }
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(size[0]),
            Height: size[1],
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let kept = texture(&desc, PICTURE_REST)?;
        let generated = (0..count).map(|_| texture(&desc, PICTURE_REST)).collect::<Option<Vec<_>>>()?;
        // As the title's, less what only its own use needs: a copy is
        // written by copies and read by the draw.
        let over = over_descs
            .into_iter()
            .zip(over)
            .map(|(mut desc, plane)| {
                desc.Alignment = 0;
                desc.Flags = D3D12_RESOURCE_FLAG_NONE;
                Some((texture(&desc, OVER_REST)?, plane.1))
            })
            .collect::<Option<Vec<_>>>()?;
        let made = Arc::new(Pictures { kept, generated, over, made_for: key, over_for });
        if let Some(old) = self.pictures_ring[slot].replace(made.clone()) {
            self.retire(Box::new(old.clone()));
            self.retire_present(Box::new(old));
        }
        Some((made, slot))
    }
}

/// Makes FSR's context for `made`.
fn make_feature(made: Made) -> Option<Feature> {
    let _zone = larp_tracy::zone!("frame generation: make the feature");
    let (picture, render) = (made.picture, made.render);
    // (What the context takes of the card is in no pool of the account:
    // the system's figures around its making say it.)
    let memory = |when| {
        if let Some(host) = crate::host::host() {
            host.log_video_memory(when);
        }
    };
    memory("right before the frame generation feature is made");
    if made.generator == Generator::Mvfg {
        return match crate::mvfg::Context::make([picture.0, picture.1], DXGI_FORMAT(picture.2), render) {
            Ok(ctx) => {
                tracing::info!(render = ?render, size = ?picture, memory_mb = ctx.memory >> 20, "MVFG context ready");
                Some(Feature { context: Context::Mvfg(ctx), made_for: made })
            },
            Err(error) => { tracing::warn!(%error, "MVFG context refused"); None }
        };
    }
    let context = crate::fsrfg::Context::make([picture.0, picture.1], DXGI_FORMAT(picture.2), render, made.flags);
    memory("right after the frame generation feature is made");
    let context = match context {
        Ok(context) => context,
        Err(why) => {
            tracing::error!(
                picture = format_args!("{}x{} format {}", picture.0, picture.1, picture.2),
                render = format_args!("{}x{}", render[0], render[1]),
                flags = format_args!("{:#x}", made.flags),
                "FSR frame generation: {why}; the title's frames are presented as they are"
            );
            return None;
        }
    };
    FEATURES.fetch_add(1, Relaxed);
    *held(&FSR_RUNS) = Some(context.provider.clone());
    tracing::info!(
        picture = format_args!("{}x{} format {}", picture.0, picture.1, picture.2),
        render = format_args!("{}x{}", render[0], render[1]),
        flags = format_args!("{:#x}", made.flags),
        version = %context.provider,
        card_memory_mb = context.memory / (1 << 20),
        "FSR frame generation: context made"
    );
    Some(Feature { context: Context::Fsr(context), made_for: made })
}

/// A plane the title lays over its picture (a title texture's host copy)
/// and the format it is read in.
pub(crate) type Over<'a> = (&'a crate::resource::HostTexture, DXGI_FORMAT);

/// `generator` goes off at the title's next present ([`switch`]) and stays
/// off: what failed would fail again.
fn give_up(generator: Generator, why: std::fmt::Arguments) {
    if GAVE_UP[generator.index()].set(why.to_string()).is_ok() {
        let after = if ASKED_GENERATOR.load(Relaxed) == 0 {
            "the other generator takes over where it can"
        } else {
            "the title's frames are presented as they are"
        };
        tracing::error!("{} frame generation is off for the rest of the run: {why}; {after}", generator.name());
    }
}

/// Inputs gathered so far are let go: no present takes them.
fn forget_inputs() {
    {
        let mut pending = held(&PENDING);
        pending.clear();
        PENDING_ANY.store(false, Relaxed);
        *held(&SUBMITTED) = None;
    }
    held(&COPIES).retain(|copies| Arc::strong_count(copies) > 1);
}

/// Releases stopped FSR state only after its last submitted list finishes.
fn drop_finished(presenting: &mut Option<Presenting>) {
    if presenting
        .as_mut()
        .is_some_and(|p| p.reap() >= p.sent && p.reap_present() >= p.present_sent)
    {
        *presenting = None;
    }
}

fn present_swap_chain(swap_chain: &IDXGISwapChain3) {
    let _zone = larp_tracy::zone!("frame generation: swap chain Present");
    let (sync_interval, flags) = crate::host::present_params();
    // SAFETY: our swap chain, whose current buffer a list on the queue writes.
    crate::host::presented(unsafe { swap_chain.Present(sync_interval, flags) });
    PRESENTED.fetch_add(1, Relaxed);
}

/// Shows `item` without holding `PRESENTING` across `SwapChain::Present`,
/// strictly preserving `SWAPCHAIN_PRESENT_LOCK -> PRESENTING` lock order.
fn show_item_unlocked(
    presenting: std::sync::MutexGuard<'static, Option<Presenting>>,
    host: &Host,
    pictures: &Arc<Pictures>,
    slot: usize,
    gen_val: u64,
    shown: Shown,
) -> std::sync::MutexGuard<'static, Option<Presenting>> {
    drop(presenting);
    let _sc_lock = held(&SWAPCHAIN_PRESENT_LOCK);
    let mut guard = held(&PRESENTING);
    let sc = guard
        .as_mut()
        .and_then(|p| p.record_show_from(host, pictures, slot, gen_val, shown));
    drop(guard);
    if let Some(sc) = sc {
        present_swap_chain(&sc);
    }
    drop(_sc_lock);
    held(&PRESENTING)
}

fn catch_up_unlocked(
    mut presenting: std::sync::MutexGuard<'static, Option<Presenting>>,
    host: &Host,
) -> (std::sync::MutexGuard<'static, Option<Presenting>>, bool) {
    let mut kept = presenting.as_mut().and_then(Presenting::drain_waiting_for_catch_up);
    if let Some(p) = presenting.as_mut()
        && !p.staged_batches.is_empty()
    {
        while let Some(b) = p.staged_batches.pop_front() {
            if b.each != 0 {
                DROPPED.fetch_add(u64::from(b.each), Relaxed);
                crate::hybrid18::DROPS.fetch_add(u64::from(b.each), Relaxed);
            }
            kept = Some(WaitingItem {
                at: Instant::now(),
                pictures: b.pictures,
                slot: b.slot,
                gen_val: b.gen_val,
                shown: Shown::Kept,
            });
        }
        wake_pacer();
    }
    if let Some(item) = kept {
        presenting = show_item_unlocked(
            presenting,
            host,
            &item.pictures,
            item.slot,
            item.gen_val,
            Shown::Kept,
        );
        return (presenting, true);
    }
    (presenting, false)
}

/// Takes up `wanted`, the generator and count asked for, at this present
/// of the title's where they are not the ones in use (the module's comment
/// says what each change does); the count in use after.
fn switch(
    mut presenting: std::sync::MutexGuard<'static, Option<Presenting>>,
    host: &Host,
    swap_chain: &IDXGISwapChain3,
    window: ([u32; 2], DXGI_FORMAT),
    (generator, wanted): (Generator, u32),
) -> (std::sync::MutexGuard<'static, Option<Presenting>>, u32) {
    let current = generated_each();
    if wanted == current && (wanted == 0 || running() == Some(generator)) {
        return (presenting, current);
    }
    if wanted == 0 {
        // Show the last frame's own picture before the caller presents this one.
        (presenting, _) = catch_up_unlocked(presenting, host);
        drop_finished(&mut presenting);
        forget_inputs();
        GENERATED_EACH.store(0, Relaxed);
        RUNNING.store(0, Relaxed);
        tracing::info!("frame generation: off; the title's frames are presented as they are");
        return (presenting, 0);
    }
    match presenting.as_mut() {
        Some(p) => {
            p.anew = true;
            p.earlier = None;
            p.failures = 0;
        }
        None => {
            // Of frames before it was on, and maybe of one long before.
            forget_inputs();
            let Some(made) = Presenting::new(host, swap_chain, window) else {
                give_up(generator, format_args!("no fence"));
                return (presenting, 0);
            };
            *presenting = Some(made);
            static PACER: Once = Once::new();
            PACER.call_once(|| {
                let _ = std::thread::Builder::new().name("larp-frame-pacer".into()).spawn(pacer);
            });
        }
    }
    GENERATED_EACH.store(wanted, Relaxed);
    RUNNING.store(generator.index() as u32 + 1, Relaxed);
    tracing::info!(
        generated_each = wanted,
        "{} frame generation: on, {wanted} generated to each frame of the title ({}x)",
        generator.name(),
        wanted + 1
    );
    (presenting, wanted)
}

/// The title presents `shown` (a title texture's host copy of `size`)
/// with the planes `over` it, in a window of `window`; `format` is the
/// swap chain's, which fits `shown`. True: its picture is shown by us,
/// after the frames generated before it. False: the caller presents it as
/// it always did (`plain`: it has to, the frame is read back at once), and
/// nothing of ours waits to be shown.
pub(crate) fn present(
    host: &Host,
    swap_chain: &IDXGISwapChain3,
    shown: &crate::resource::HostTexture,
    over: &[Over],
    size: [u32; 2],
    window: [u32; 2],
    format: DXGI_FORMAT,
    plain: bool,
) -> bool {
    let presented = present_inner(host, swap_chain, shown, over, size, window, format, plain);
    if !presented {
        // Hybrid 34.2: `pacer()` releases `PRESENTING` before `SwapChain::Present`,
        // holding only `SWAPCHAIN_PRESENT_LOCK`. Wait for any in-flight `pacer()`
        // `Present()` to finish before handing `swap_chain` back to `host.rs`
        // (which immediately calls `GetCurrentBackBufferIndex` + `Present`).
        let _sc_lock = held(&SWAPCHAIN_PRESENT_LOCK);
    }
    presented
}

#[allow(clippy::too_many_arguments)]
fn present_inner(
    host: &Host,
    swap_chain: &IDXGISwapChain3,
    shown: &crate::resource::HostTexture,
    over: &[Over],
    size: [u32; 2],
    window: [u32; 2],
    format: DXGI_FORMAT,
    plain: bool,
) -> bool {
    if crate::xefg::presents() {
        // Intel's swap chain generates (`crate::xefg`): one generator at a time.
        return false;
    }
    let target = wanted();
    let want_hudless = (target.0 == Generator::Mvfg || (target.0 == Generator::Fsr && fsr_hudless_on()))
        && target.1 != 0
        && over.is_empty();
    let hudless = crate::hudless::presented(&shown.texture, want_hudless);
    // DLSS: Streamline generates, presents and paces.
    if target.0 == Generator::Dlss {
        {
            // The layer's own generation (FSR's) goes off first.
            let mut presenting = held(&PRESENTING);
            if matches!(running(), Some(Generator::Fsr | Generator::Mvfg)) {
                let _ = switch(presenting, host, swap_chain, (window, format), (Generator::Fsr, 0));
            } else {
                drop_finished(&mut presenting);
            }
        }
        let _sc_lock = held(&SWAPCHAIN_PRESENT_LOCK);
        drop(_sc_lock);
        return streamline_frame(host, swap_chain, shown, over, size, window, format, plain, target.1);
    }
    // FSR, shown by the layer; Streamline's goes off first.
    if SL_EACH.load(Relaxed) != 0 {
        streamline_off();
    } else if crate::streamline::active() && let Some(side) = held(&SL_SIDE).as_mut() {
        side.reap();
    }
    let mut presenting = held(&PRESENTING);
    if target.1 == 0 && generated_each() == 0 {
        drop_finished(&mut presenting);
        return false;
    }
    let _zone = larp_tracy::zone!("frame generation: present");
    let (mut presenting, each) = switch(presenting, host, swap_chain, (window, format), target);
    if each == 0 {
        return false;
    }
    let generator = target.0;
    if let Some(p) = presenting.as_mut()
        && p.swap_chain != *swap_chain
    {
        p.swap_chain = swap_chain.clone();
    }
    let gpu_paced = host.has_present_queue();
    // On single-queue fallback, drain waiting pictures before recording the next
    // frame into the shared slot. On dedicated `PRESENT_QUEUE`, leave the active
    // frame pacing smoothly in its own ring slot while `GRAPHICS` generates the next.
    let (mut presenting, was_late) = if gpu_paced {
        (presenting, false)
    } else {
        catch_up_unlocked(presenting, host)
    };
    let Some(p) = presenting.as_mut() else { return false };
    // Even a present with no captured inputs must free finished slots.
    p.reap();
    p.reap_present();
    p.window = (window, format);
    TITLE_FRAMES.fetch_add(1, Relaxed);
    let now = Instant::now();
    if let Some(last) = p.last.replace(now) {
        p.step = now.duration_since(last);
        // Smooth interval estimate so a single-frame spike does not double the
        // next frame's pacing steps and trigger catch-up sawtooth oscillation.
        let upper_ms = if matches!(generator, Generator::Mvfg | Generator::Fsr) { 160 } else { 100 };
        let step = p.step.clamp(Duration::from_millis(4), Duration::from_millis(upper_ms));
        static SMOOTH: OnceLock<bool> = OnceLock::new();
        let smooth = *SMOOTH.get_or_init(|| {
            !std::env::var("LARP_MVFG_PACER_SMOOTH")
                .is_ok_and(|v| matches!(v.trim(), "0" | "off" | "false"))
        });
        p.step_ring[p.step_pos] = step;
        p.step_pos = (p.step_pos + 1) % p.step_ring.len();
        if (p.step_count as usize) < p.step_ring.len() {
            p.step_count += 1;
        }
        p.interval = if matches!(generator, Generator::Mvfg | Generator::Fsr) && smooth {
            let med = median_step(&p.step_ring, p.step_count as usize);
            pace_interval(p.interval, med, step)
        } else {
            (p.interval + step) / 2
        };
    }
    let inputs = held(&SUBMITTED).take();
    // Why this frame is presented as it is, if it is. When stepping aside to
    // plain present, drop any unshown queued/staged FG frames so an old
    // generated frame cannot flip over the upcoming plain frame — WITHOUT
    // forcing a synchronous extra `SwapChain::Present` or a 2-second CPU
    // `p.wait()` GPU drain (since `host.rs` immediately presents the newer
    // frame on `PRESENT_QUEUE` after `SWAPCHAIN_PRESENT_LOCK`, and
    // `p.retiring`/`p.present_retiring` keep in-flight `Pictures` alive).
    let aside = |mut guard: MutexGuard<'static, Option<Presenting>>, counter: &AtomicU64| {
        counter.fetch_add(1, Relaxed);
        if let Some(p) = guard.as_mut() {
            let dropped_waiting = p.drain_waiting_for_catch_up().is_some();
            let mut dropped_staged = false;
            while let Some(b) = p.staged_batches.pop_front() {
                dropped_staged = true;
                if b.each != 0 {
                    DROPPED.fetch_add(u64::from(b.each), Relaxed);
                    crate::hybrid18::DROPS.fetch_add(u64::from(b.each), Relaxed);
                }
            }
            if dropped_waiting || dropped_staged {
                wake_pacer();
            }
            p.anew = true;
            p.earlier = None;
            if gpu_paced {
                p.gpu_last_ready = None;
                // GPU-side fence wait (0.00 ms CPU) if `host.rs` ever falls back
                // to `GRAPHICS` while a `PRESENT_QUEUE` list is still finishing.
                if p.present_sent > p.reap_present() {
                    host.graphics_wait_fence(&p.present_fence, p.present_sent);
                }
            }
        }
        false
    };
    if plain {
        return aside(presenting, &STEPPED_ASIDE);
    }
    let Some(inputs) = inputs else { return aside(presenting, &NO_INPUTS) };
    let Some(view) = inputs.camera.as_ref().and_then(|camera| View::of(camera, &inputs)) else {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!(
                camera = ?inputs.camera,
                planes = ?inputs.planes,
                fov = inputs.fov,
                "frame generation: the title's viewport record is not the camera of its upscaler dispatch (no \
                 record, axes not of length one and at right angles, or other planes or field of view); such frames \
                 are presented as they are (said once; counted)"
            );
        }
        return aside(presenting, &NO_CAMERA);
    };
    {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::debug!(
                camera = ?inputs.camera,
                render = format_args!("{}x{}", inputs.render[0], inputs.render[1]),
                motion_vectors = format_args!("{}x{} scale {} {}", inputs.vectors_size[0], inputs.vectors_size[1], inputs.vectors_scale[0], inputs.vectors_scale[1]),
                jitter = format_args!("{} {}", inputs.jitter[0], inputs.jitter[1]),
                depth_inverted = inputs.depth_inverted,
                picture = format_args!("{}x{} format {}", size[0], size[1], format.0),
                window = format_args!("{}x{}", window[0], window[1]),
                planes_over = over.len(),
                "frame generation: the first frame with inputs"
            );
        }
    }
    let failed = &FAILED[generator.index()];
    let picture = (size[0], size[1], format.0);
    let wanted = Made {
        generator,
        picture,
        render: if generator == Generator::Mvfg {inputs.vectors_size} else {inputs.render},
        flags: crate::fsrfg::flags(inputs.depth_inverted, inputs.vectors_jittered, inputs.vectors_at_output, format),
    };
    if p.refused == Some(wanted) {
        return aside(presenting, failed);
    }
    let Some((pictures, slot)) = p.pictures_for(host, size, format, each as usize, over) else {
        give_up(generator, format_args!("no textures for the generated frames"));
        return aside(presenting, failed);
    };
    let reset = p.anew || inputs.reset || p.earlier.is_none();
    let mut feature = p.feature.clone().filter(|f| f.made_for == wanted);
    let mut made = None;
    // Why the generation failed, if it did.
    let mut failure: Option<String> = None;
    let swap_chain = p.swap_chain.as_raw();
    let frame_ms = p.step.as_secs_f32() * 1000.0;
    p.fg_tick = p.fg_tick.wrapping_add(1);
    if generator == Generator::Mvfg && !p.fg_clock_tried {
        p.fg_clock_tried = true;
        p.fg_clock = crate::cardzones::PresentTimes::new(host);
    }
    let finished_fg = p.reap();
    let mut fg_clock = p.fg_clock.take();
    if let Some(clock) = &mut fg_clock
        && let Some(us) = clock.poll(finished_fg)
    {
        let sample = us.min(50_000);
        p.fg_gpu_us = if p.fg_gpu_us == 0 { sample } else { (p.fg_gpu_us * 3 + sample) / 4 };
    }
    let measure = fg_clock.as_ref().filter(|c| {
        c.pending.is_none()
            && (p.fg_gpu_us == 0 || p.fg_tick % 8 == 0)
            && !reset
            && generator == Generator::Mvfg
            && feature.is_some()
    });
    let mut gpu_frame_slot: Option<usize> = None;
    let ran = p.run(host, |list| {
        gpu_frame_slot = crate::cardzones::frame_gpu_mark_end(list);
        if let Some(clock) = measure { clock.mark(list, false); }
        if feature.is_none() {
            made = Some(make_feature(wanted).map(Arc::new));
            feature = made.clone().flatten();
        }
        // SAFETY: an open list of ours; the title's textures, read where
        // the layouts they have hold a copy's read or bracketed to where
        // one does (`crate::barriers::bracket`); our pictures and copies in
        // their states of rest, which they are left in.
        unsafe {
            let (mut read, mut unread) = crate::barriers::bracket(shown, crate::barriers::ACCESS_COPY_SOURCE);
            for plane in over {
                let (there, from) = crate::barriers::bracket(plane.0, crate::barriers::ACCESS_COPY_SOURCE);
                read.extend(there);
                unread.extend(from);
            }
            crate::barriers::record_textures(list, &read);
            list.ResourceBarrier(&[transition(&pictures.kept, PICTURE_REST, D3D12_RESOURCE_STATE_COPY_DEST)]);
            list.CopyResource(&pictures.kept, &shown.texture);
            for ((ours, _), plane) in pictures.over.iter().zip(over) {
                list.ResourceBarrier(&[transition(ours, OVER_REST, D3D12_RESOURCE_STATE_COPY_DEST)]);
                list.CopyResource(ours, &plane.0.texture);
                list.ResourceBarrier(&[transition(ours, D3D12_RESOURCE_STATE_COPY_DEST, OVER_REST)]);
            }
            crate::barriers::record_textures(list, &unread);
            list.ResourceBarrier(&[transition(
                &pictures.kept,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            )]);
            if let Some(feature) = &feature {
                let to_write: Vec<_> = pictures
                    .generated
                    .iter()
                    .map(|g| transition(g, PICTURE_REST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS))
                    .collect();
                list.ResourceBarrier(&to_write);
                let [right, up, forward, position] = view.axes();
                let frame = crate::fsrfg::Frame {
                    swap_chain,
                    depth: &inputs.copies.depth,
                    vectors: &inputs.copies.vectors,
                    picture: &pictures.kept,
                    output: &pictures.generated[0],
                    size,
                    format,
                    render: inputs.render,
                    jitter: inputs.jitter,
                    vectors_scale: inputs.vectors_scale,
                    planes: inputs.planes,
                    fov: inputs.fov,
                    frame_ms,
                    reset,
                    position,
                    up,
                    right,
                    forward,
                };
                failure = match &feature.context {
                    Context::Fsr(context) => {
                        let bare = if fsr_hudless_on() {
                            hudless.as_ref().filter(|h| {
                                let (a, b) = (h.GetDesc(), pictures.kept.GetDesc());
                                (a.Width, a.Height, a.Format) == (b.Width, b.Height, b.Format) && crate::mvfg::interface_ready()
                            })
                        } else {
                            None
                        };
                        if let Some(bare) = bare {
                            list.ResourceBarrier(&[transition(bare, D3D12_RESOURCE_STATE_COPY_DEST, INPUT_REST)]);
                        }
                        let fsr_frame = crate::fsrfg::Frame {
                            picture: bare.unwrap_or(frame.picture),
                            ..frame
                        };
                        let result = context.generate(list, &fsr_frame);
                        if let Some(bare) = bare {
                            let result = result.and_then(|()| crate::mvfg::interface(list, frame.picture, bare, &pictures.generated, size, format, true));
                            list.ResourceBarrier(&[transition(bare, INPUT_REST, D3D12_RESOURCE_STATE_COPY_DEST)]);
                            result
                        } else {
                            result
                        }
                    }
                    Context::Mvfg(context) => {
                        let bare = hudless.as_ref().filter(|h| {
                            let (a,b) = (h.GetDesc(), pictures.kept.GetDesc());
                            (a.Width,a.Height,a.Format) == (b.Width,b.Height,b.Format) && crate::mvfg::interface_ready()
                        });
                        if let Some(bare) = bare {
                            list.ResourceBarrier(&[transition(bare, D3D12_RESOURCE_STATE_COPY_DEST, INPUT_REST)]);
                        }
                        let result = context.generate(list, &crate::mvfg::Frame {
                            depth: frame.depth, vectors: frame.vectors, picture: bare.unwrap_or(frame.picture),
                            outputs: &pictures.generated, size, format, render: inputs.vectors_size,
                            vectors_scale: inputs.vectors_scale, planes: inputs.planes,
                            depth_inverted: inputs.depth_inverted, reset,
                        });
                        if let Some(bare) = bare {
                            let result = result.and_then(|()| crate::mvfg::interface(list, frame.picture, bare, &pictures.generated, size, format, false));
                            list.ResourceBarrier(&[transition(bare, INPUT_REST, D3D12_RESOURCE_STATE_COPY_DEST)]);
                            result
                        } else { result }
                    }
                }.err();
                let to_show: Vec<_> = pictures
                    .generated
                    .iter()
                    .map(|g| transition(g, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, PICTURE_REST))
                    .collect();
                list.ResourceBarrier(&to_show);
            }
            list.ResourceBarrier(&[transition(&pictures.kept, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, PICTURE_REST)]);
        }
        if let Some(clock) = measure { clock.mark(list, true); }
    });
    if ran && measure.is_some() && let Some(clock) = &mut fg_clock { clock.pending = Some(p.sent); }
    if let Some(slot) = gpu_frame_slot {
        if ran {
            crate::cardzones::frame_gpu_commit_end(slot, p.fence.clone(), p.sent);
        } else {
            crate::cardzones::frame_gpu_abandon_active();
        }
    }
    p.fg_clock = fg_clock;
    // What the list names, until it has run.
    p.retire(Box::new((pictures.clone(), inputs.copies.clone(), feature.clone(), hudless.clone())));
    match made {
        Some(Some(new)) => {
            if let Some(old) = p.feature.replace(new) {
                p.retire(Box::new(old));
            }
        }
        Some(None) => p.refused = Some(wanted),
        None => {}
    }
    if !ran {
        // Nothing of ours ran: the caller's copy shows the frame.
        give_up(generator, format_args!("a list of ours did not run"));
        return aside(presenting, failed);
    }
    let gen_val = p.sent;
    if feature.is_none() || failure.is_some() {
        failed.fetch_add(1, Relaxed);
        if let Some(why) = failure {
            static SAID: [AtomicBool; 3] = [const { AtomicBool::new(false) }; 3];
            if !SAID[generator.index()].swap(true, Relaxed) {
                tracing::error!(
                    "{} frame generation: {why}; the frame is presented as it is (said once; counted)",
                    generator.name()
                );
            }
            p.failures += 1;
            if p.failures >= FAILURES_TO_GIVE_UP {
                give_up(generator, format_args!("{FAILURES_TO_GIVE_UP} generations failed in a row, the last: {why}"));
            }
        }
        // The title's picture is in ours: shown from there, once.
        p.anew = true;
        p.earlier = None;
        if gpu_paced {
            p.staged_batches.push_back(StagedBatch { gen_val, pictures, slot, each: 0 });
            drop(presenting);
            wake_pacer();
        } else {
            let _presenting = show_item_unlocked(presenting, host, &pictures, slot, gen_val, Shown::Kept);
        }
        return true;
    }
    p.failures = 0;
    p.anew = false;
    p.earlier = Some(view);
    RESETS.fetch_add(u64::from(reset), Relaxed);
    GENERATED[generator.index()].fetch_add(u64::from(each), Relaxed);
    if gpu_paced {
        // Hand the freshly submitted GPU batch to `pacer()`. The pacer sleeps on
        // `p.fence` (`SetEventOnCompletion`) and begins evenly pacing Gen(0..each)
        // + Kept on the dedicated high-priority `PRESENT_QUEUE` the instant this
        // frame actually finishes on `GRAPHICS` — completely decoupled from the
        // next 50 ms title frame rendering on `GRAPHICS`.
        while p.staged_batches.len() >= PICTURES_RING - 1 {
            if let Some(old) = p.staged_batches.pop_front()
                && old.each != 0
            {
                DROPPED.fetch_add(u64::from(old.each), Relaxed);
                crate::hybrid18::DROPS.fetch_add(u64::from(old.each), Relaxed);
            }
        }
        p.staged_batches.push_back(StagedBatch { gen_val, pictures, slot, each });
        drop(presenting);
        wake_pacer();
        return true;
    }
    // Single-queue fallback (Arc / Legacy / LARP_DEDICATED_PRESENT_QUEUE=0).
    let dedicated_present = crate::submitahead::dedicated_present_on();
    let pace_target = if matches!(generator, Generator::Mvfg | Generator::Fsr) && p.step_count >= 3 {
        recent_floor(&p.step_ring, p.step_count as usize, p.interval).min(p.interval)
    } else {
        p.interval
    };
    let (step_normal, fg_offset, queue_first) = schedule_fg_frames(
        pace_target,
        each,
        p.fg_gpu_us,
        generator == Generator::Mvfg,
        was_late,
    );
    let mk = |at: Instant, shown: Shown| WaitingItem {
        at,
        pictures: pictures.clone(),
        slot,
        gen_val,
        shown,
    };
    if was_late {
        // Uniform spacing after catch-up Kept (no asymmetric -late_offset sawtooth).
        for k in 0..each {
            p.waiting.push_back(mk(now + step_normal * (k + 1), Shown::Generated(k as usize)));
        }
        p.waiting.push_back(mk(now + step_normal * (each + 1), Shown::Kept));
        drop(presenting);
    } else if dedicated_present {
        if queue_first {
            p.waiting.push_back(mk(now, Shown::Generated(0)));
        }
        let origin = now + fg_offset;
        for k in 1..each {
            p.waiting.push_back(mk(origin + step_normal * k, Shown::Generated(k as usize)));
        }
        p.waiting.push_back(mk(origin + step_normal * each, Shown::Kept));
        drop(presenting);
    } else {
        let mut presenting = show_item_unlocked(presenting, host, &pictures, slot, gen_val, Shown::Generated(0));
        if let Some(p) = presenting.as_mut() {
            let origin = now + fg_offset;
            for k in 1..each {
                p.waiting.push_back(mk(origin + step_normal * k, Shown::Generated(k as usize)));
            }
            p.waiting.push_back(mk(origin + step_normal * each, Shown::Kept));
        }
        drop(presenting);
    }
    wake_pacer();
    true
}

/// DLSS, through Streamline: the frames generated to each of the title's
/// as last given to it (0: off); the camera of the last frame given to
/// DLSS-G; our lists (and the HUD-less picture) for the tags, which are not
/// shown by us and start no pacer.
static SL_EACH: AtomicU32 = AtomicU32::new(0);
static SL_EARLIER: Mutex<Option<View>> = Mutex::new(None);
static SL_SIDE: Mutex<Option<Presenting>> = Mutex::new(None);

/// Streamline's frame generation off, its resources kept.
fn streamline_off() {
    crate::streamline::dlssg(false, 1);
    SL_EACH.store(0, Relaxed);
    GENERATED_EACH.store(0, Relaxed);
    RUNNING.store(0, Relaxed);
    if let Some(side) = held(&SL_SIDE).as_mut() {
        side.reap();
    }
    forget_inputs();
    *held(&SL_EARLIER) = None;
    tracing::info!("DLSS frame generation: off; the title's frames are presented as they are");
}

/// The HUD-less picture for Streamline where the title's picture is
/// stretched to the window: a render target of the window's size and
/// format, in [`PICTURE_REST`] between uses, made again when either changes.
fn sl_stretched(side: &mut Presenting, window: [u32; 2], format: DXGI_FORMAT) -> Option<ID3D12Resource> {
    static MADE: Mutex<Option<(ID3D12Resource, [u32; 2], i32)>> = Mutex::new(None);
    let mut made = held(&MADE);
    if let Some((t, w, f)) = made.as_ref()
        && *w == window
        && *f == format.0
    {
        return Some(t.clone());
    }
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(window[0]),
        Height: window[1],
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Flags: windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
        ..Default::default()
    };
    let t = texture(&desc, PICTURE_REST)?;
    // The one made before may still be read by lists in flight.
    if let Some((old, _, _)) = made.replace((t.clone(), window, format.0)) {
        side.retire(Box::new(old));
    }
    Some(t)
}

/// The title presents a frame with DLSS chosen, `count` frames to be
/// generated to each (0: off): its camera and inputs are given to Streamline
/// for the present the caller then makes as it always does (false: the
/// caller presents), which Streamline turns into the generated frames and
/// this one, each shown at its time. A frame without inputs (a menu, the
/// loading screen, one read back at once) has DLSS-G off for its present.
#[allow(clippy::too_many_arguments)]
fn streamline_frame(
    host: &Host,
    swap_chain: &IDXGISwapChain3,
    shown: &crate::resource::HostTexture,
    _over: &[Over],
    size: [u32; 2],
    window: [u32; 2],
    format: DXGI_FORMAT,
    plain: bool,
    count: u32,
) -> bool {
    let _zone = larp_tracy::zone!("frame generation: Streamline's inputs");
    if count != SL_EACH.load(Relaxed) {
        if count == 0 {
            streamline_off();
            return false;
        }
        SL_EACH.store(count, Relaxed);
        GENERATED_EACH.store(count, Relaxed);
        RUNNING.store(Generator::Dlss.index() as u32 + 1, Relaxed);
        tracing::info!(
            generated_each = count,
            "DLSS frame generation: on, {count} generated to each frame of the title ({}x); Streamline presents \
             and paces",
            count + 1
        );
    }
    if count == 0 {
        return false;
    }
    TITLE_FRAMES.fetch_add(1, Relaxed);
    let inputs = held(&SUBMITTED).take();
    let frame = crate::reflex::presenting_frame();
    let mut earlier = held(&SL_EARLIER);
    let mut side = held(&SL_SIDE);
    if let Some(p) = side.as_mut() {
        p.reap();
    }
    static SL_WAS_ON: AtomicBool = AtomicBool::new(false);
    let off = |earlier: &mut Option<View>, counter: &AtomicU64, reason: &'static str| {
        counter.fetch_add(1, Relaxed);
        *earlier = None;
        if SL_WAS_ON.swap(false, Relaxed) {
            tracing::info!(reason, "DLSS frame generation: paused for frame");
            crate::host::settle_for_sync();
        }
        crate::streamline::dlssg(false, count);
        false
    };
    if plain {
        return off(&mut earlier, &STEPPED_ASIDE, "plain");
    }
    let Some(inputs) = inputs else { return off(&mut earlier, &NO_INPUTS, "no_inputs") };
    let Some(view) = inputs.camera.as_ref().and_then(|camera| View::of(camera, &inputs)) else {
        return off(&mut earlier, &NO_CAMERA, "no_camera");
    };
    if frame == 0 {
        // No Reflex marker carries this present: its constants would
        // match none.
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!("DLSS frame generation: a present without a Reflex frame; such frames are not generated to (said once)");
        }
        return off(&mut earlier, &FAILED[Generator::Dlss.index()], "no_reflex");
    }
    // Track window focus so Alt-Tabbing never permanently exhausts SL_STUCK_TRIES
    // and regaining focus immediately re-arms Streamline DLSS-G.
    let focused = unsafe {
        swap_chain.GetHwnd().ok().is_none_or(|hwnd| {
            let fg = windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow();
            fg.0.is_null() || fg == hwnd
        })
    };
    static WAS_FOCUSED: AtomicBool = AtomicBool::new(true);
    let focus_regained = focused && !WAS_FOCUSED.swap(true, Relaxed);
    if !focused {
        WAS_FOCUSED.store(false, Relaxed);
    }
    if focus_regained {
        *earlier = None;
    }
    let reset = inputs.reset || earlier.is_none();
    let before = earlier.unwrap_or(view);
    let [right, up, forward, position] = view.axes();
    let scale = |v: f32| if !v.is_finite() || v == 0.0 { 1.0 } else { v };
    let mut constants = crate::streamline::Constants::default();
    constants.view_to_clip = single(&view.to_clip);
    constants.clip_to_view = single(&view.from_clip);
    constants.clip_to_prev_clip = single(&view.clip_to_clip_of(&before));
    constants.prev_clip_to_clip = single(&before.clip_to_clip_of(&view));
    constants.jitter = inputs.jitter;
    // Streamline wants the vectors normalised (a screen's width is 1): the
    // upscaler's scale (to pixels of the vectors' texture) over that size,
    // as Darner gives it.
    constants.mvec_scale = [
        scale(inputs.vectors_scale[0]) / inputs.vectors_size[0].max(1) as f32,
        scale(inputs.vectors_scale[1]) / inputs.vectors_size[1].max(1) as f32,
    ];
    constants.position = position;
    constants.up = up;
    constants.right = right;
    constants.forward = forward;
    constants.near = view.near;
    constants.far = view.far;
    constants.fov = view.fov;
    constants.aspect = view.aspect;
    constants.depth_inverted = u8::from(inputs.depth_inverted);
    constants.camera_motion_included = 1;
    constants.motion_vectors_3d = 0;
    constants.reset = u8::from(reset);
    constants.motion_vectors_jittered = u8::from(inputs.vectors_jittered);
    if !crate::streamline::set_constants(frame, &constants) {
        return off(&mut earlier, &FAILED[Generator::Dlss.index()], "set_constants");
    }
    if side.is_none() {
        *side = Presenting::new(host, swap_chain, (window, format));
    }
    let Some(p) = side.as_mut() else { return off(&mut earlier, &FAILED[Generator::Dlss.index()], "presenting_new") };
    // The HUD-less colour, at the back buffer's size: the title's picture
    // before its interface planes and our panel go over it (a copy where it
    // has the window's size, drawn stretched where not). With it DLSS-G
    // leaves the interface and the panel out of what it moves.
    let hudless: Option<ID3D12Resource> = if size == window {
        p.pictures_for(host, size, format, 0, &[]).map(|(pictures, _)| pictures.kept.clone())
    } else {
        sl_stretched(p, window, format)
    };
    let stretch = size != window;
    let mut tagged = false;
    let mut warped_for_present: Option<ID3D12Resource> = None;
    let ran = p.run(host, |list| {
        // SAFETY: an open list of ours; the title's picture read where its
        // layout holds a copy's read or bracketed to where one does; our
        // picture and input copies in their states of rest, left in them.
        unsafe {
            if let Some(kept) = &hudless {
                if stretch {
                    let (read, unread) = crate::barriers::bracket(shown, crate::barriers::ACCESS_SHADER_RESOURCE);
                    crate::barriers::record_textures(list, &read);
                    list.ResourceBarrier(&[transition(kept, PICTURE_REST, D3D12_RESOURCE_STATE_RENDER_TARGET)]);
                    crate::planes::record(host, list, kept, window, format, &shown.texture, format, false);
                    list.ResourceBarrier(&[transition(kept, D3D12_RESOURCE_STATE_RENDER_TARGET, PICTURE_REST)]);
                    crate::barriers::record_textures(list, &unread);
                } else {
                    let (read, unread) = crate::barriers::bracket(shown, crate::barriers::ACCESS_COPY_SOURCE);
                    crate::barriers::record_textures(list, &read);
                    let fw_src = if crate::framewarp::with_fg_active() {
                        let fw_in = crate::framewarp::WarpFrameInputs {
                            depth: inputs.copies.depth.clone(),
                            depth_size: inputs.render,
                            depth_inverted: inputs.depth_inverted,
                            reset: inputs.reset,
                            view,
                            consumed: inputs.consumed,
                        };
                        crate::framewarp::record_warp(
                            host,
                            list,
                            &shown.texture,
                            D3D12_RESOURCE_STATE_COPY_SOURCE,
                            window,
                            format,
                            &fw_in,
                            true,
                        )
                    } else {
                        None
                    };
                    let copy_from = fw_src.as_ref().unwrap_or(&shown.texture);
                    list.ResourceBarrier(&[transition(kept, PICTURE_REST, D3D12_RESOURCE_STATE_COPY_DEST)]);
                    list.CopyResource(kept, copy_from);
                    list.ResourceBarrier(&[transition(kept, D3D12_RESOURCE_STATE_COPY_DEST, PICTURE_REST)]);
                    crate::barriers::record_textures(list, &unread);
                    if fw_src.is_some() {
                        warped_for_present = Some(kept.clone());
                    }
                }
            }
        }
        let extent = |w: u32, h: u32| crate::streamline::Extent { top: 0, left: 0, width: w, height: h };
        tagged = crate::streamline::tag(
            frame,
            list,
            crate::streamline::Tag {
                texture: &inputs.copies.depth,
                state: INPUT_REST.0 as u32,
                extent: extent(inputs.render[0], inputs.render[1]),
            },
            crate::streamline::Tag {
                texture: &inputs.copies.vectors,
                state: INPUT_REST.0 as u32,
                extent: extent(inputs.vectors_size[0], inputs.vectors_size[1]),
            },
            hudless.as_ref().map(|kept| crate::streamline::Tag {
                texture: kept,
                state: PICTURE_REST.0 as u32,
                extent: extent(window[0], window[1]),
            }),
        );
    });
    p.retire(Box::new((hudless.clone(), inputs.copies.clone())));
    if !ran || !tagged {
        *held(&SL_WARPED) = None;
        return off(&mut earlier, &FAILED[Generator::Dlss.index()], "tag_failed");
    }
    *held(&SL_WARPED) = warped_for_present;
    static REARM_GRACE: AtomicU32 = AtomicU32::new(0);
    const POST_REARM_GRACE: u32 = 5;
    let rearm = |requested, grace| {
        let result = crate::streamline::dlssg_rearm(requested);
        // Only allow estimated presentations after a successful off call.
        REARM_GRACE.store(if result.is_some() { grace } else { 0 }, Relaxed);
        result
    };
    let active_count = if focus_regained {
        let Some(rearmed) = rearm(count, POST_REARM_GRACE) else {
            // Focus recovery already cleared the previous view and tried Off.
            // Do not send a second slDLSSGSetOptions on this frame (#227).
            FAILED[Generator::Dlss.index()].fetch_add(1, Relaxed);
            SL_WAS_ON.store(false, Relaxed);
            tracing::warn!(
                requested = count,
                "DLSS frame generation: window focus regained; re-arm failed, will retry on the next eligible present"
            );
            return false;
        };
        tracing::info!(
            generated_each = rearmed,
            "DLSS frame generation: window focus regained; DLSS-G re-enable scheduled"
        );
        rearmed
    } else {
        let Some(active) = crate::streamline::dlssg(true, count) else {
            return off(&mut earlier, &FAILED[Generator::Dlss.index()], "dlssg_on_failed");
        };
        active
    };
    SL_WAS_ON.store(true, Relaxed);
    if active_count != count {
        SL_EACH.store(active_count, Relaxed);
        GENERATED_EACH.store(active_count, Relaxed);
    }
    *earlier = Some(view);
    RESETS.fetch_add(u64::from(reset), Relaxed);
    GENERATED[Generator::Dlss.index()].fetch_add(u64::from(active_count), Relaxed);
    // How DLSS-G stands (as of the last present), each frame: a change of
    // status is said at once, the rest every ten seconds or so. As Darner
    // does: on, asked for 2 or more, yet showing one frame a present for
    // SL_STUCK_AFTER presents in a row, it is switched off (on again at the
    // next frame), at most SL_STUCK_TRIES times until it shows more again.
    let state = crate::streamline::dlssg_state();
    let (status, presented) = if let Some((status, presented, most)) = state {
        // The panel's shown rate (F9) counts only the frames Streamline actually
        // generated. Allow a brief post-rearm grace window (5 presents) so
        // Alt-Tab recovery does not flicker to 1x, but never fabricate generated
        // frames when DLSS-G has genuinely stopped (#157).
        let grace = REARM_GRACE.fetch_update(Relaxed, Relaxed, |n| Some(n.saturating_sub(1))).unwrap_or(0);
        let extra = if presented >= 2 {
            REARM_GRACE.store(0, Relaxed);
            presented - 1
        } else if status == 0 && focused && grace > 0 {
            active_count
        } else {
            0
        };
        crate::overlay::perf::presented_more(u64::from(extra));
        // What the menu offers and a count asked for is held to (monotonic: a
        // transient 1 on resume never downgrades an offered 4x).
        raise_most(&DLSS_MOST, most);
        static STATUS: AtomicU32 = AtomicU32::new(0);
        if STATUS.swap(status, Relaxed) != status {
            tracing::warn!(
                status = format_args!("{status:#x}"),
                "DLSS frame generation: DLSS-G status changed (0 fine; bits: 1 resolution too low, \
                 2 Reflex not seen, 4 HDR format, 8 constants invalid, 16 GetCurrentBackBufferIndex not called)"
            );
        }
        static LAST: Mutex<Option<Instant>> = Mutex::new(None);
        let mut last = held(&LAST);
        if last.is_none_or(|t| t.elapsed() >= Duration::from_secs(10)) {
            *last = Some(Instant::now());
            tracing::info!(
                status = format_args!("{status:#x}"),
                presented_each = presented,
                most_generated = most,
                hudless = hudless.is_some(),
                "DLSS frame generation: running"
            );
        }
        (status, presented)
    } else {
        // Issue #205: persistent slDLSSGGetState failures must still feed stuck-FG recovery
        // rather than silently bypassing it.
        (u32::MAX, 1)
    };
    static STUCK: AtomicU32 = AtomicU32::new(0);
    static TRIES: AtomicU32 = AtomicU32::new(0);
    static LAST_RETRY: Mutex<Option<Instant>> = Mutex::new(None);
    const SL_STUCK_AFTER: u32 = 90;
    const SL_STUCK_TRIES: u32 = 3;
    const SL_RETRY_COOLDOWN: Duration = Duration::from_secs(15);
    if focus_regained || presented >= 2 {
        STUCK.store(0, Relaxed);
        TRIES.store(0, Relaxed);
        *held(&LAST_RETRY) = None;
    } else if !focused {
        // While Alt-Tabbed / unfocused, DWM pauses DLSS-G frame pacing;
        // never burn retry attempts while unfocused.
        STUCK.store(0, Relaxed);
    } else if TRIES.load(Relaxed) < SL_STUCK_TRIES {
        let stuck = STUCK.fetch_add(1, Relaxed) + 1;
        if stuck >= SL_STUCK_AFTER {
            STUCK.store(0, Relaxed);
            let tries = TRIES.fetch_add(1, Relaxed) + 1;
            *held(&LAST_RETRY) = Some(Instant::now());
            // During stuck retries keep reporting only observed presentations.
            let outcome = if rearm(active_count, 0).is_some() {
                "DLSS-G re-enable scheduled"
            } else {
                "DLSS-G re-arm failed"
            };
            tracing::warn!(
                presents = SL_STUCK_AFTER,
                tries,
                state_ok = state.is_some(),
                status = format_args!("{status:#x}"),
                "DLSS frame generation: showed one frame per present; {outcome}"
            );
        }
    } else {
        // Issue #67 / #205: 30-fps pause/map screens or transient SDK errors can exhaust
        // SL_STUCK_TRIES while the window stays focused. After a cooldown, re-arm automatically
        // so gameplay recovers FG without needing an Alt-Tab cycle.
        let ready_to_rearm = held(&LAST_RETRY).is_some_and(|t| t.elapsed() >= SL_RETRY_COOLDOWN);
        if ready_to_rearm {
            STUCK.store(0, Relaxed);
            TRIES.store(0, Relaxed);
            *held(&LAST_RETRY) = Some(Instant::now());
            *earlier = None;
            match rearm(active_count, POST_REARM_GRACE) {
                Some(rearmed) => tracing::info!(
                    generated_each = rearmed,
                    state_ok = state.is_some(),
                    status = format_args!("{status:#x}"),
                    "DLSS frame generation: cooldown elapsed after stuck retries; DLSS-G re-enable scheduled"
                ),
                None => tracing::warn!(
                    requested = active_count,
                    state_ok = state.is_some(),
                    status = format_args!("{status:#x}"),
                    "DLSS frame generation: cooldown re-arm failed; Streamline unavailable or refused slDLSSGSetOptions"
                ),
            }
        }
    }
    false
}

/// The swap chain's buffers are about to be made again: nothing of ours
/// waits to be shown, and no list of ours that names a buffer still runs.
pub(crate) fn before_resize() {
    if crate::streamline::active() && SL_EACH.load(Relaxed) != 0 {
        // Off for the resize (DLSS-G presents on a thread of its own while
        // on); the next frame with inputs turns it on again.
        crate::streamline::resizing();
        *held(&SL_EARLIER) = None;
        if let Some(p) = held(&SL_SIDE).as_ref() {
            p.wait();
        }
    }
    // Hybrid 34.2: serialize against any in-flight `pacer()` `SwapChain::Present`
    // in strict `SWAPCHAIN_PRESENT_LOCK -> PRESENTING` order before `ResizeBuffers`.
    let _sc_lock = held(&SWAPCHAIN_PRESENT_LOCK);
    let mut presenting = held(&PRESENTING);
    let Some(p) = presenting.as_mut() else { return };
    DROPPED.fetch_add(p.waiting.len() as u64, Relaxed);
    if !p.waiting.is_empty() || !p.staged_batches.is_empty() {
        p.waiting.clear();
        p.staged_batches.clear();
        wake_pacer();
    }
    p.anew = true;
    p.earlier = None;
    p.gpu_last_ready = None;
    p.wait();
}

const DEFAULT_FG_SPIN_US: u64 = 300;
const MAX_FG_SPIN_US: u64 = 3000;

fn parse_fg_spin_us(raw: Option<&str>) -> u64 {
    raw.and_then(|v| v.trim().parse::<u64>().ok())
        .map_or(DEFAULT_FG_SPIN_US, |us| us.min(MAX_FG_SPIN_US))
}

fn fg_spin_margin() -> Duration {
    static MARGIN: OnceLock<Duration> = OnceLock::new();
    *MARGIN.get_or_init(|| {
        let raw = std::env::var("LARP_FG_SPIN_US").ok();
        let us = parse_fg_spin_us(raw.as_deref());
        if raw.is_some() {
            tracing::info!(spin_us = us, "frame generation pacer: spin tail configured (LARP_FG_SPIN_US)");
        }
        Duration::from_micros(us)
    })
}

static PACER_TIMER: OnceLock<Option<PacerTimer>> = OnceLock::new();

fn wake_pacer() {
    if let Some(Some(timer)) = PACER_TIMER.get() {
        timer.wake();
    }
    WAITING.notify_one();
}

struct PacerTimer {
    timer: OwnedHandle,
    wake: OwnedHandle,
    gen_event: OwnedHandle,
}

impl PacerTimer {
    fn new() -> Option<Self> {
        use windows_sys::Win32::System::Threading::*;
        // SAFETY: unnamed auto-reset objects, each fresh handle owned once.
        unsafe {
            let raw = CreateWaitableTimerExW(
                std::ptr::null(),
                std::ptr::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_MODIFY_STATE | SYNCHRONIZATION_SYNCHRONIZE,
            );
            if raw.is_null() {
                return None;
            }
            let timer = OwnedHandle::from_raw_handle(raw);
            let raw_wake = CreateEventW(std::ptr::null(), 0, 0, std::ptr::null());
            if raw_wake.is_null() {
                return None;
            }
            let wake = OwnedHandle::from_raw_handle(raw_wake);
            let raw_gen = CreateEventW(std::ptr::null(), 0, 0, std::ptr::null());
            if raw_gen.is_null() {
                return None;
            }
            Some(Self { timer, wake, gen_event: OwnedHandle::from_raw_handle(raw_gen) })
        }
    }

    fn wake(&self) {
        // SAFETY: the owned event stays live for the call. Auto-reset also
        // covers a wake between dropping PRESENTING and entering the wait.
        unsafe { windows_sys::Win32::System::Threading::SetEvent(self.wake.as_raw_handle()) };
    }

    fn gen_event_handle(&self) -> HANDLE {
        HANDLE(self.gen_event.as_raw_handle())
    }

    #[cfg(test)]
    fn wait_until(&self, at: Instant) -> bool {
        self.wait_until_or_fence(Some(at), false)
    }

    fn wait_until_or_fence(&self, at: Option<Instant>, armed_fence: bool) -> bool {
        use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
        use windows_sys::Win32::System::Threading::{INFINITE, SetWaitableTimer, WaitForMultipleObjects};
        match at {
            Some(deadline) => {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return true;
                }
                let ticks = -(left.as_nanos().div_ceil(100) as i64);
                let timeout = (left.as_millis().min(u128::from(u32::MAX - 50)) as u32) + 50;
                let handles = [
                    self.timer.as_raw_handle(),
                    self.wake.as_raw_handle(),
                    self.gen_event.as_raw_handle(),
                ];
                let count = if armed_fence { 3 } else { 2 };
                // SAFETY: handles outlive the synchronous wait and only the pacer arms them.
                unsafe {
                    if SetWaitableTimer(handles[0], &ticks, 0, None, std::ptr::null(), 0) == 0 {
                        return false;
                    }
                    let result = WaitForMultipleObjects(count, handles.as_ptr(), 0, timeout);
                    result >= WAIT_OBJECT_0 && result < WAIT_OBJECT_0 + count
                }
            }
            None => {
                let handles = [self.wake.as_raw_handle(), self.gen_event.as_raw_handle()];
                let count = if armed_fence { 2 } else { 1 };
                // SAFETY: handles outlive the synchronous wait.
                unsafe {
                    let result = WaitForMultipleObjects(count, handles.as_ptr(), 0, INFINITE);
                    result >= WAIT_OBJECT_0 && result < WAIT_OBJECT_0 + count
                }
            }
        }
    }
}

/// Uniform display step when pacing from true GPU frame completion on `PRESENT_QUEUE`:
/// zero `fg_offset` is needed because `Gen(0..each)` are already 100% finished in VRAM.
fn schedule_gpu_anchored_step(interval: Duration, each: u32, was_late: bool) -> Duration {
    if was_late {
        return interval / (each + 2);
    }
    let budget = (interval * 24 / 25).max(interval.saturating_sub(Duration::from_millis(4)));
    budget / (each + 1)
}

/// The thread that shows the pictures that wait, each at its time.
fn pacer() {
    // Hybrid 34.1 / v1.0.8: run lightweight pacer at HIGHEST (priority 10),
    // strictly above all render/game/RAGE threads while NEVER preempting
    // TIME_CRITICAL (priority 15) + Pro Audio real-time audio mixer / DSP.
    crate::host::disable_thread_power_throttling();
    let Some(host) = crate::host::host() else { return };
    // SAFETY: only adjust this worker's priority.
    unsafe {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST};
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    }
    let mut timer = if fsr_pacer_timer_on() {
        PACER_TIMER.get_or_init(PacerTimer::new).as_ref()
    } else {
        None
    };
    let spin = fg_spin_margin();
    let mut armed_fence_val = 0u64;
    let mut presenting = held(&PRESENTING);
    loop {
        // 1. Promote any `GRAPHICS`-generated batch that has now completed on GPU.
        if let Some(p) = presenting.as_mut() {
            p.reap();
            p.reap_present();
            if !p.staged_batches.is_empty() {
                // SAFETY: live generation fence.
                let completed = unsafe { p.fence.GetCompletedValue() };
                let mut freshest: Option<StagedBatch> = None;
                while p.staged_batches.front().is_some_and(|b| b.gen_val <= completed) {
                    if let Some(prev) = freshest.replace(p.staged_batches.pop_front().unwrap())
                        && prev.each != 0
                    {
                        DROPPED.fetch_add(u64::from(prev.each), Relaxed);
                        crate::hybrid18::DROPS.fetch_add(u64::from(prev.each), Relaxed);
                    }
                }
                if let Some(batch) = freshest {
                    let gpu_now = Instant::now();
                    if let Some(last) = p.gpu_last_ready.replace(gpu_now) {
                        let raw_dt = gpu_now.duration_since(last).clamp(
                            Duration::from_millis(4),
                            Duration::from_millis(160),
                        );
                        p.gpu_step_ring[p.gpu_step_pos] = raw_dt;
                        p.gpu_step_pos = (p.gpu_step_pos + 1) % p.gpu_step_ring.len();
                        if (p.gpu_step_count as usize) < p.gpu_step_ring.len() {
                            p.gpu_step_count += 1;
                        }
                        let med = median_step(&p.gpu_step_ring, p.gpu_step_count as usize);
                        p.gpu_interval = pace_interval(p.gpu_interval, med, raw_dt);
                    } else {
                        p.gpu_interval = p.interval;
                    }
                    let catchup_kept = p.drain_waiting_for_catch_up();
                    let was_late = catchup_kept.is_some();
                    if let Some(mut kept_item) = catchup_kept {
                        kept_item.at = gpu_now;
                        p.waiting.push_back(kept_item);
                    }
                    if batch.each == 0 {
                        p.waiting.push_back(WaitingItem {
                            at: gpu_now,
                            pictures: batch.pictures,
                            slot: batch.slot,
                            gen_val: batch.gen_val,
                            shown: Shown::Kept,
                        });
                    } else {
                        let pace_target = if p.gpu_step_count >= 3 {
                            recent_floor(&p.gpu_step_ring, p.gpu_step_count as usize, p.gpu_interval)
                                .min(p.gpu_interval)
                        } else {
                            p.gpu_interval
                        };
                        let step = schedule_gpu_anchored_step(pace_target, batch.each, was_late);
                        let mk = |at: Instant, shown: Shown| WaitingItem {
                            at,
                            pictures: batch.pictures.clone(),
                            slot: batch.slot,
                            gen_val: batch.gen_val,
                            shown,
                        };
                        if was_late {
                            for k in 0..batch.each {
                                p.waiting.push_back(mk(gpu_now + step * (k + 1), Shown::Generated(k as usize)));
                            }
                            p.waiting.push_back(mk(gpu_now + step * (batch.each + 1), Shown::Kept));
                        } else {
                            for k in 0..batch.each {
                                p.waiting.push_back(mk(gpu_now + step * k, Shown::Generated(k as usize)));
                            }
                            p.waiting.push_back(mk(gpu_now + step * batch.each, Shown::Kept));
                        }
                    }
                }
            }
        }

        // 2. Inspect next due picture and next staged GPU fence.
        let next_due = presenting.as_ref().and_then(|p| p.waiting.front().map(|w| w.at));
        let next_staged = presenting
            .as_ref()
            .and_then(|p| p.staged_batches.front().map(|b| (p.fence.clone(), b.gen_val)));

        if next_due.is_none() && next_staged.is_none() {
            presenting = WAITING.wait(presenting).unwrap_or_else(|e| e.into_inner());
            continue;
        }

        let now = Instant::now();
        let due_now = next_due.is_some_and(|at| now >= at);
        if !due_now {
            // Arm GPU fence event if a batch is in flight on `GRAPHICS`.
            let mut armed = false;
            if let Some((ref fence, val)) = next_staged {
                if let Some(clock) = timer {
                    if armed_fence_val != val {
                        // SAFETY: live fence and owned Win32 event handle.
                        if unsafe { fence.SetEventOnCompletion(val, clock.gen_event_handle()) }.is_ok() {
                            armed_fence_val = val;
                        }
                    }
                    armed = armed_fence_val == val;
                }
                // SAFETY: live fence check avoids sleeping past an already-completed batch.
                if unsafe { fence.GetCompletedValue() } >= val {
                    continue;
                }
            }
            match next_due {
                Some(at) => {
                    let sleep = at.saturating_duration_since(now).saturating_sub(spin);
                    if sleep.is_zero() {
                        drop(presenting);
                        while Instant::now() < at {
                            std::hint::spin_loop();
                        }
                    } else if let Some(clock) = timer {
                        drop(presenting);
                        if !clock.wait_until_or_fence(Some(now + sleep), armed) {
                            timer = None;
                        }
                    } else {
                        presenting = WAITING.wait_timeout(presenting, sleep).unwrap_or_else(|e| e.into_inner()).0;
                        continue;
                    }
                }
                None => {
                    if let Some(clock) = timer {
                        drop(presenting);
                        let _ = clock.wait_until_or_fence(None, armed);
                    } else {
                        drop(presenting);
                        std::thread::sleep(Duration::from_micros(500));
                    }
                }
            }
            presenting = held(&PRESENTING);
            continue;
        }

        // 3. Present the due picture on `PRESENT_QUEUE` without holding `PRESENTING`
        // across `SwapChain::Present` (strict `SWAPCHAIN_PRESENT_LOCK -> PRESENTING`).
        drop(presenting);
        let _sc_lock = held(&SWAPCHAIN_PRESENT_LOCK);
        presenting = held(&PRESENTING);
        let sc = if let Some(p) = presenting.as_mut()
            && p.waiting.front().is_some_and(|w| w.at <= Instant::now())
            && let Some(item) = p.waiting.pop_front()
        {
            if Instant::now().saturating_duration_since(item.at) > Duration::from_millis(3) {
                crate::hybrid18::TARDY.fetch_add(1, Relaxed);
            }
            let _zone = larp_tracy::zone!("frame generation: show a waiting picture");
            p.record_show_from(host, &item.pictures, item.slot, item.gen_val, item.shown)
        } else {
            None
        };
        drop(presenting);
        if let Some(sc) = sc {
            present_swap_chain(&sc);
        }
        drop(_sc_lock);
        presenting = held(&PRESENTING);
    }
}

/// The report's line (diagnostics builds): what was counted since the last;
/// none for a stretch it was off all through.
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let seconds = held(&LAST).replace(Instant::now()).map_or(0.0, |last| last.elapsed().as_secs_f64());
    if generated_each() == 0 && TITLE_FRAMES.load(Relaxed) == 0 {
        return;
    }
    let take = |v: &AtomicU64| v.swap(0, Relaxed) as f64;
    let per_second = |v: f64| if seconds > 0.0 { v / seconds } else { 0.0 };
    let [dlss, fsr] = [Generator::Dlss, Generator::Fsr].map(|g| g.index());
    let mvfg = Generator::Mvfg.index();
    let (presented, title) = (take(&PRESENTED), take(&TITLE_FRAMES));
    let mv_frames = take(&GENERATED[mvfg]);
    let mv_failed = take(&FAILED[mvfg]);
    if running() == Some(Generator::Mvfg) && seconds > 0.0 {
        tracing::info!("MVFG: title_fps={:.1} presented_fps={:.1} generated_fps={:.1} failed={mv_failed}", per_second(title), per_second(presented), per_second(mv_frames));
    }
    tracing::debug!(
        "  frame generation {}: per second {:.1} frames generated by DLSS and {:.1} by FSR, {:.1} presented by \
         it, {:.1} of the title's frames; per frame of the title {:.2} input copies, {:.2} presented as they are \
         for no submitted dispatch, {:.2} for no camera, {:.2} read back at once, {:.2} failed with DLSS and \
         {:.2} with FSR (generation, feature or list), {:.2} resets, {:.2} of its own pictures shown late (the \
         next frame was there), {:.2} generated pictures let go; {} inputs of lists never submitted; since the \
         start {} FSR contexts made, {} input copy pairs",
        match (running(), generated_each()) {
            (Some(generator), n) if n != 0 => format!("{} {}x", generator.name(), n + 1),
            _ => "off".to_owned(),
        },
        per_second(take(&GENERATED[dlss])),
        per_second(take(&GENERATED[fsr])),
        per_second(presented),
        per_second(title),
        take(&COPIED) / frames,
        take(&NO_INPUTS) / frames,
        take(&NO_CAMERA) / frames,
        take(&STEPPED_ASIDE) / frames,
        take(&FAILED[dlss]) / frames,
        take(&FAILED[fsr]) / frames,
        take(&RESETS) / frames,
        take(&LATE) / frames,
        take(&DROPPED) / frames,
        UNSUBMITTED.swap(0, Relaxed),
        FEATURES.load(Relaxed),
        COPIES_MADE.load(Relaxed),
    );
}

fn median_step(ring: &[Duration; 5], count: usize) -> Duration {
    let n = count.clamp(1, ring.len());
    let mut buf = [Duration::ZERO; 5];
    buf[..n].copy_from_slice(&ring[..n]);
    buf[..n].sort_unstable();
    buf[n / 2]
}

/// 25th-percentile floor of recent real frame intervals, clamped to
/// `[median * 4/5, median]`: absorbs natural -15..20% fast-frame jitter
/// (e.g. 53 ms after 65 ms) so `Kept` lands before the next real frame
/// without collapsing cadence on a single 8 ms catch-up artifact.
fn recent_floor(ring: &[Duration; 5], count: usize, median: Duration) -> Duration {
    let n = count.clamp(1, ring.len());
    let mut buf = [Duration::ZERO; 5];
    buf[..n].copy_from_slice(&ring[..n]);
    buf[..n].sort_unstable();
    let q25 = buf[n / 4];
    q25.clamp(median * 4 / 5, median)
}

#[cfg(test)]
mod tests {
    use super::{Arc, COPY_SLOTS, CopySlot, Duration, copy_slot, median_step};

    #[test]
    fn mvfg_median_step_ignores_single_frame_hitch_spike() {
        let mut ring = [
            Duration::from_millis(45),
            Duration::from_millis(48),
            Duration::from_millis(160), // single hitch outlier
            Duration::from_millis(47),
            Duration::from_millis(46),
        ];
        assert_eq!(median_step(&ring, 5), Duration::from_millis(47));
        ring[0] = Duration::from_millis(8); // short catch-up burst
        assert_eq!(median_step(&ring, 5), Duration::from_millis(47));
    }

    #[test]
    fn mvfg_recent_floor_absorbs_jitter_without_collapsing_on_outlier() {
        let d = Duration::from_millis;
        let ring = [d(53), d(65), d(73), d(56), d(68)];
        let med = median_step(&ring, 5);
        assert_eq!(med, d(65));
        assert_eq!(super::recent_floor(&ring, 5, med), d(56));
        // A single 8 ms catch-up artifact must not collapse floor below 80% of median.
        let glitch = [d(8), d(65), d(66), d(67), d(64)];
        assert_eq!(super::recent_floor(&glitch, 5, d(65)), d(64));
    }

    #[test]
    fn input_copy_pool_uses_only_idle_slots() {
        let pool: Vec<_> = (0..COPY_SLOTS).map(Arc::new).collect();
        let mut in_flight = pool.clone();
        assert_eq!(copy_slot(&pool[..COPY_SLOTS - 1], |_| true), Some(CopySlot::New));
        assert_eq!(copy_slot(&pool, |_| true), None);

        let last = COPY_SLOTS - 1;
        in_flight.pop();
        assert_eq!(copy_slot(&pool, |&key| key == last), Some(CopySlot::Reuse(last)));
        assert_eq!(copy_slot(&pool, |&key| key == 0), Some(CopySlot::Replace(last)));
    }

    #[test]
    fn pacer_timer_waits_and_consumes_one_wake_even_before_arming() {
        use super::{Instant, PacerTimer};
        let Some(timer) = PacerTimer::new() else { return };
        timer.wake();
        let distant = Instant::now() + Duration::from_secs(5);
        assert!(timer.wait_until(distant));
        assert!(Instant::now() < distant);
        let due = Instant::now() + Duration::from_millis(5);
        assert!(timer.wait_until(due));
        assert!(Instant::now() >= due);
    }

    #[test]
    fn pacer_timer_shutdown_interrupts_outstanding_wait() {
        use super::{Instant, PacerTimer};
        let Some(timer) = PacerTimer::new() else { return };
        std::thread::scope(|scope| {
            let (ready, start) = std::sync::mpsc::channel();
            let timer = &timer;
            let worker = scope.spawn(move || {
                let due = Instant::now() + Duration::from_secs(5);
                ready.send(()).unwrap();
                assert!(timer.wait_until(due));
                assert!(Instant::now() < due);
            });
            start.recv().unwrap();
            timer.wake();
            worker.join().unwrap();
        });
    }

    #[test]
    fn pacer_spin_is_bounded_and_can_be_disabled() {
        use super::parse_fg_spin_us;
        assert_eq!(parse_fg_spin_us(None), 300);
        assert_eq!(parse_fg_spin_us(Some("bad")), 300);
        assert_eq!(parse_fg_spin_us(Some("0")), 0);
        assert_eq!(parse_fg_spin_us(Some(" 1200 ")), 1200);
        assert_eq!(parse_fg_spin_us(Some("9999")), 3000);
    }

    #[test]
    fn the_titles_reset_stands_only_where_a_cut_is_not_ruled_out() {
        use super::{Pose, kept_reset};
        let at = |x: f64| -> Pose { ([x, 0.0, 0.0], [0.0, 0.0, 1.0], 1.0) };
        assert!(!kept_reset(true, Some((10, Some(at(0.0)))), 11, Some(at(0.5))));
        assert!(!kept_reset(false, Some((10, Some(at(0.0)))), 11, Some(at(50.0))));
        assert!(kept_reset(true, Some((10, Some(at(0.0)))), 11, Some(at(50.0))));
        assert!(kept_reset(true, Some((10, Some(at(0.0)))), 12, Some(at(0.5))));
        assert!(kept_reset(true, Some((10, None)), 11, Some(at(0.5))));
        assert!(kept_reset(true, Some((10, Some(at(0.0)))), 11, None));
        assert!(kept_reset(true, None, 11, Some(at(0.5))));
        let turned: Pose = ([0.0; 3], [0.0, 0.0, -1.0], 1.0);
        assert!(kept_reset(true, Some((10, Some(at(0.0)))), 11, Some(turned)));
        let zoomed: Pose = ([0.0; 3], [0.0, 0.0, 1.0], 1.3);
        assert!(kept_reset(true, Some((10, Some(at(0.0)))), 11, Some(zoomed)));
    }

    #[test]
    fn fg_input_sanitizers_guard_non_finite_jitter_and_motion_scale() {
        use super::{sanitize_fg_jitter, sanitize_fg_scale};
        assert_eq!(sanitize_fg_jitter([0.25, -0.5]), [0.25, -0.5]);
        assert_eq!(sanitize_fg_jitter([f32::NAN, f32::INFINITY]), [0.0, 0.0]);
        assert_eq!(sanitize_fg_scale([-1280.0, 720.0]), [-1280.0, 720.0]);
        assert_eq!(sanitize_fg_scale([0.0, f32::NAN]), [1.0, 1.0]);
        assert_eq!(sanitize_fg_scale([f32::NEG_INFINITY, 1.0]), [1.0, 1.0]);
    }
}

fn mvfg_gpu_offset(fg_gpu_us: u64, each: u32, step: Duration) -> Duration {
    let us = if fg_gpu_us > 0 {
        fg_gpu_us
    } else if each >= 2 {
        12_000
    } else {
        7_000
    };
    Duration::from_micros(us).min(step * 7 / 10)
}

/// Computes `(step, fg_offset, queue_first)` for the frame-generation pacer.
/// - On `was_late`: returns strictly uniform `interval / (each + 2)` with zero
///   offset so catch-up frames never exhibit `step-offset / step+offset` sawtooth.
/// - On normal frames: clamps `fg_offset` so `Kept` always keeps >= `headroom`
///   before `now + interval`, reducing `catch_up_unlocked` drops under frame jitter.
fn schedule_fg_frames(
    interval: Duration,
    each: u32,
    fg_gpu_us: u64,
    is_mvfg: bool,
    was_late: bool,
) -> (Duration, Duration, bool) {
    if was_late {
        return (interval / (each + 2), Duration::ZERO, false);
    }
    // Pace against 92% of the median frame interval so natural -8..-12% real-frame
    // jitter never arrives before `Kept` flips (eliminates continuous `MVFG LATE`
    // catch-up drops while keeping Gen(0)..Kept evenly spaced).
    let budget = (interval * 23 / 25).max(interval.saturating_sub(Duration::from_millis(6)));
    let step = budget / (each + 1);
    let raw = if is_mvfg {
        mvfg_gpu_offset(fg_gpu_us, each, step)
    } else {
        Duration::ZERO
    };
    let headroom = Duration::from_millis(4).min(step / 3);
    let max_offset = budget.saturating_sub(step * each + headroom);
    (step, raw.min(max_offset), true)
}

// A short real frame can invalidate the old prediction before the median
// catches up. Never stretch the following interval to repay a single hitch.
fn pace_interval(previous: Duration, median: Duration, actual: Duration) -> Duration {
    let estimate = if median > previous { (previous + median) / 2 }
        else { (previous + median * 3) / 4 };
    estimate.min((actual * 5 / 4).max(previous * 3 / 4))
}

#[test]
fn hybrid18_pacer_ignores_spikes_and_recovers() {
    let d = Duration::from_millis;
    assert_eq!(pace_interval(d(60), d(60), d(160)), d(60));
    assert_eq!(pace_interval(d(60), d(60), d(60)), d(60));
    assert_eq!(pace_interval(d(80), d(80), d(40)), d(60));
    assert!(pace_interval(d(80), d(45), d(45)) <= d(55));
}

#[test]
fn mvfg_gpu_offset_eliminates_sawtooth_and_bounds_deadline() {
    let step = Duration::from_millis(20); // 60 ms real frame, MVFG 3x (each = 2)
    let offset = mvfg_gpu_offset(13_000, 2, step);
    assert_eq!(offset, Duration::from_millis(13));
    // Monitor flip times: Gen(0) at 13 ms, Gen(1) at 33 ms, Kept at 53 ms, next Gen(0) at 73 ms -> even 20 ms!
    let gen0_flip = offset;
    let gen1_flip = offset + step;
    let kept_flip = offset + step * 2;
    let next_gen0_flip = Duration::from_millis(60) + offset;
    assert_eq!(gen1_flip - gen0_flip, step);
    assert_eq!(kept_flip - gen1_flip, step);
    assert_eq!(next_gen0_flip - kept_flip, step);
    // Kept finishes strictly before the next title frame even when GPU cost exceeds step.
    let clamped = mvfg_gpu_offset(40_000, 2, step);
    assert_eq!(clamped, Duration::from_millis(14));
    assert!(clamped + step * 2 < Duration::from_millis(60));
    // Before first timestamp sample arrives, sensible per-multiplier defaults apply.
    assert_eq!(mvfg_gpu_offset(0, 2, step), Duration::from_millis(12));
    assert_eq!(mvfg_gpu_offset(0, 1, Duration::from_millis(30)), Duration::from_millis(7));
}

#[test]
fn schedule_fg_frames_keeps_uniform_late_and_headroom() {
    let d = Duration::from_millis;
    // Catch-up: zero offset, strictly uniform intervals.
    let (step_l, off_l, _) = schedule_fg_frames(d(60), 2, 13_000, true, true);
    assert_eq!(step_l, d(15));
    assert_eq!(off_l, Duration::ZERO);
    // Normal MVFG 3x with 2.6 ms GPU cost leaves >=2 ms headroom before next frame.
    let (step_n, off_n, first) = schedule_fg_frames(d(53), 2, 2_610, true, false);
    assert!(first);
    assert!(off_n + step_n * 2 <= d(53) - d(2));
    // Heavy GPU cost clamps offset to preserve headroom.
    let (step_c, off_c, _) = schedule_fg_frames(d(53), 2, 40_000, true, false);
    assert!(off_c + step_c * 2 <= d(53) - d(2));
}

#[test]
fn gpu_anchored_schedule_spaces_even_without_fg_offset() {
    let d = Duration::from_millis;
    // Normal 3x on a 56 ms GPU frame: Gen(0) at 0 ms, Gen(1) at ~17.9 ms, Kept at ~35.8 ms
    // — leaving ~20 ms clean margin before the next GPU completion at 56 ms.
    let step3 = schedule_gpu_anchored_step(d(56), 2, false);
    assert!(step3 >= d(17) && step3 <= d(19), "unexpected 3x step: {step3:?}");
    assert!(step3 * 2 <= d(56) - d(16));
    // Normal 4x on a 56 ms GPU frame: evenly spaced ~13.4 ms steps.
    let step4 = schedule_gpu_anchored_step(d(56), 3, false);
    assert!(step4 >= d(12) && step4 <= d(15), "unexpected 4x step: {step4:?}");
    assert!(step4 * 3 <= d(56) - d(12));
    // Late catch-up divides into `each + 2` uniform slots.
    assert_eq!(schedule_gpu_anchored_step(d(60), 2, true), d(15));
}

#[test]
fn swapchain_present_lock_drains_inflight_pacer_before_handback() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let done = Arc::new(AtomicBool::new(false));
    let guard = held(&SWAPCHAIN_PRESENT_LOCK);
    let done_bg = done.clone();
    let t = std::thread::spawn(move || {
        let _sc = held(&SWAPCHAIN_PRESENT_LOCK);
        done_bg.store(true, Ordering::Release);
    });
    std::thread::sleep(Duration::from_millis(10));
    assert!(!done.load(Ordering::Acquire));
    drop(guard);
    t.join().unwrap();
    assert!(done.load(Ordering::Acquire));
}

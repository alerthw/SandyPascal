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
//! With FSR, at a present the frame between the last picture and this one
//! is generated on a list of ours, which also puts it and the title's own
//! picture together as the window shows them ([`compose`]). The title goes
//! on at once. A thread of ours ([`pacer`]) shows both, from the moment the
//! card has made them, at even steps ([`line::Line`]), through the window's
//! own queue ([`crate::windowqueue`]).
//!
//! With `LARP_SMOOTH_PRESENTS=0` ([`crate::live::Live::Presents`]), and where
//! the window has no queue of its own ([`smooth`]), it is as it was before:
//! the generated picture is shown at the title's present, its own half a
//! frame later by that thread, both behind all that the graphics queue has
//! been given. An early next present waits for the picture kept before it
//! reuses its textures, and goes without a generated one.
//!
//! Where the title presents more planes than its picture (`crate::planes`:
//! its interface, of another size), frames are generated from the picture
//! alone, at its own size. The other planes are blended over both pictures
//! where these are put together (before: copied into textures of ours and
//! blended when each is shown), since the title draws into its own again
//! before the last of the frame's pictures is shown: the generated one
//! carries the interface of the frame it leads up to, and no interface goes
//! through the generation.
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
//!   retired as their fences complete, and the presenting side, our pictures and
//!   input copies are released; the title's presents go the plain way, as
//!   in a run that never had frame generation;
//! - DLSS on, off, or from one count to another: Streamline is given the
//!   new options ([`crate::streamline::dlssg`]). Only temporary pauses,
//!   re-arms and resizes keep resources while off;
//! - from one generator to the other: the one before goes off first, then
//!   the other comes on as above; the generation starts anew.
//!
//! FSR given up after failures ([`give_up`]) goes off at the next
//! present and stays off: a count asked of it later is not taken, and
//! [`offered`] says why. A context AMD's runtime refuses to make is not
//! asked of it again for the same picture, render size and flags; FSR
//! steps aside meanwhile, and DLSS does not take over.

use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::{Acquire, Relaxed, Release}};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_FENCE_FLAG_NONE, D3D12_HEAP_FLAG_NONE, D3D12_HEAP_PROPERTIES,
    D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_TEXTURE2D,
    D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_FLAG_NONE,
    D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
    D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_RENDER_TARGET,
    D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATES, ID3D12CommandAllocator, ID3D12Fence,
    ID3D12GraphicsCommandList, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{DXGI_ERROR_DEVICE_REMOVED, IDXGISwapChain3};
use windows::core::Interface;

use crate::host::{Host, HostList, transition};
use crate::object::This;
use crate::windowqueue::{Picture, Target, Window};

mod line;
mod live;
#[cfg(test)]
mod window_tests;
pub use live::{Backend, Blocked, Cap, DlssStack, Live, live};
pub(crate) use live::OBSERVED;
use live::Refusal;

/// The most frames generated to one of the title's (a 4x rate).
const MOST_GENERATED: u32 = 3;

/// The state our input copies are in between the lists that use them.
const INPUT_REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;

/// The state our pictures (the kept frame and the generated ones) are in
/// between the lists that use them: the two they are shown from, a copy
/// where a picture has the window's size and nothing lies over it, a draw
/// where not.
const PICTURE_REST: D3D12_RESOURCE_STATES =
    D3D12_RESOURCE_STATES(D3D12_RESOURCE_STATE_COPY_SOURCE.0 | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE.0);

/// The state our copies of the planes over the picture are in between the
/// lists that use them: the one they are drawn from.
const OVER_REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;

/// Frames in a row that go through the line with nothing generated to them;
/// from then on the title's frames are presented as they are.
const PASSED_ON: u32 = 8;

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
    /// The layer's own, from the title's motion vectors ([`crate::mvfg`]),
    /// on any card, up to 6x (GTX 10 pack port).
    Mvfg,
}

impl Generator {
    const BOTH: [Generator; 3] = [Generator::Dlss, Generator::Fsr, Generator::Mvfg];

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
/// 4 MVFG, 0 the default.
static ASKED_GENERATOR: AtomicU32 = AtomicU32::new(0);

/// Settings are loaded before the gameplay device is created. Only Auto
/// and DLSS can use Streamline for the initial frame generation request.
pub(crate) fn dlss_asked_at_start() -> bool {
    ASKED.load(Relaxed) != 0 && matches!(ASKED_GENERATOR.load(Relaxed), 0 | 1)
}

/// [`prepare`]'s findings by generator: the most frames it generates to one
/// of the title's, or why it is not there.
static OFFERED: [OnceLock<Result<u32, Refusal>>; 3] = [const { OnceLock::new() }; 3];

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
        .map_or_else(|| Err(NO_UPSCALER.to_owned()), |found| found.clone().map_err(|refusal| refusal.why))
        .map(|most| most_now(generator, most))
}

/// The most frames DLSS generates to one of the title's, the highest
/// Streamline has said with its frame generation on (0: not said yet).
/// [`prepare`] asks before the swap chain is made, when Streamline may not
/// know. Only ever raised ([`raise_most`]), while an explicit driver step-down
/// cap (`streamline::stepped_down_max`) acts as a hard ceiling.
static DLSS_MOST: AtomicU32 = AtomicU32::new(0);

/// [`DLSS_MOST`] was said with frames generated, so it is the card's answer
/// and not the 1 Streamline can say before it has started.
static DLSS_MOST_SETTLED: AtomicBool = AtomicBool::new(false);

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
/// can generate, else MVFG (up to 4x on any card, lighter on Pascal), else FSR.
/// When XeSS (`3`) is requested without `libxess_fg.dll`, fall back to MVFG.
fn chosen() -> Generator {
    match ASKED_GENERATOR.load(Relaxed) {
        1 => Generator::Dlss,
        2 => Generator::Fsr,
        3 if can(Generator::Mvfg) => Generator::Mvfg,
        4 => Generator::Mvfg,
        _ => default_generator(),
    }
}

/// The generator Auto would choose, even while a specific one is requested.
pub fn default_generator() -> Generator {
    if !can(Generator::Dlss) {
        if can(Generator::Mvfg) {
            return Generator::Mvfg;
        }
        if can(Generator::Fsr) {
            return Generator::Fsr;
        }
    }
    Generator::Dlss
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

/// The largest multiplier (generated + 1) the chosen generator can show on
/// this PC, once the generators have answered ([`prepare`]); `None` before.
/// MVFG and FSR show at most one generated picture to each of the title's
/// ([`OWN_PACED_MOST`]): 2x, whatever is asked.
pub fn most_multiplier() -> Option<u32> {
    // XeSS is no [`Generator`]: its swap chain presents, at the multiplier
    // it started with.
    if let Some(each) = crate::xefg::multiplier() {
        return each;
    }
    let generator = chosen();
    match OFFERED[generator.index()].get() {
        Some(Ok(most)) => Some(most_now(generator, *most).min(MOST_GENERATED) + 1),
        Some(Err(_)) => Some(1),
        None => None,
    }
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

/// XeSS presents in this run. The swap chain settles that when it is made.
pub fn xess_presents() -> bool {
    crate::xefg::presents()
}

/// XeSS is the generator asked for, whether or not it could start.
pub fn xess_asked() -> bool {
    ASKED_GENERATOR.load(Relaxed) == 3
}

fn unavailable_status(why: &str) -> String {
    if let Some(reason) = why
        .strip_prefix("DLSS: ")
        .and_then(|s| s.strip_prefix(crate::streamline::SUPPORT_RESULT))
    {
        return format!("DLSS error {reason}.");
    }
    format!("Not there: {why}.")
}

/// For the settings menu: how frame generation stands against what was
/// asked for, and which generator generates; empty while none is asked for.
pub fn status() -> String {
    if crate::xefg::presents() {
        let cap_note = match crate::xefg::capped() {
            Some((req, cap)) => format!(" ({req}x requested; Intel caps XeSS FG at {cap}x on non-Intel GPUs â€” 3x/4x require Intel Arc)"),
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
    if ASKED_GENERATOR.load(Relaxed) == 3 {
        return "XeSS frame generation is unavailable. Enable it at startup with libxess_fg.dll and libxell.dll installed.".to_owned();
    }
    let (generator, most) = match offered() {
        Ok(found) => found,
        Err(why) => return unavailable_status(&why),
    };
    // MVFG can capture motion vectors and depth natively from CS_TAA2_Resolve
    // even when the title's own TAAU (`upscaler = off`) is active.
    if generator != Generator::Mvfg && !crate::dlss::on() {
        return "Needs the layer's upscaler (DLSS or FSR) on.".to_owned();
    }
    let count = asked.min(most);
    let active = (running(), generated_each()) == (Some(generator), count);
    if generator == Generator::Dlss {
        return dlss_status(asked, most, active.then(|| SL_PRESENTS.load(Relaxed)));
    }
    let mut said = match generator {
        Generator::Dlss => format!("DLSS generates {count} to each frame ({}x); Streamline shows and paces them.", count + 1),
        Generator::Fsr => format!("FSR generates {count} to each frame ({}x), by {}.", count + 1, fsr_version()),
        Generator::Mvfg if active => format!("MVFG generates {count} to each frame ({}x).", count + 1),
        Generator::Mvfg => format!("MVFG generates {count} to each frame ({}x).", count + 1),
    };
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
pub(crate) fn asked() -> u32 {
    ASKED.load(Relaxed)
}

/// The generator asked for, and the count asked for within what it offers.
/// For XeSS, 0 (FSR's, which turns the layer's generation off): that is
/// Intel's swap chain (`crate::xefg`), taken at startup, and the layer's
/// own generators never stand in for it.
fn wanted() -> (Generator, u32) {
    if ASKED_GENERATOR.load(Relaxed) == 3 {
        return (Generator::Fsr, 0);
    }
    let generator = chosen();
    match OFFERED[generator.index()].get() {
        Some(Ok(most)) if can(generator) && crate::live::on(crate::live::Live::Generation) => {
            (generator, asked().min(most_now(generator, *most)))
        }
        _ => (generator, 0),
    }
}

/// Whether DLSS Frame Generation through Streamline is currently requested.
pub(crate) fn dlss_wanted() -> bool {
    dlss_wanted_count() != 0
}

/// Whether the layer's own frame generation (FSR's, or PascalVODKA's MVFG,
/// which shares FSR's presenter and pacer) is asked for and can run, also
/// before the present that starts it.
pub(crate) fn fsr_wanted() -> bool {
    matches!(selected(wanted()), Some(Generator::Fsr | Generator::Mvfg))
}

/// Requested DLSS frames per real frame, limited to what the runtime offers.
pub(crate) fn dlss_wanted_count() -> u32 {
    if crate::xefg::on() {
        return 0;
    }
    match wanted() {
        (Generator::Dlss, count) => count,
        (Generator::Fsr | Generator::Mvfg, _) => 0,
    }
}

/// The frames generated to each of the title's as of its last present (0:
/// off), and the generator (its index and one; 0: off). A stopped side
/// can still own in-flight submissions.
static GENERATED_EACH: AtomicU32 = AtomicU32::new(0);
static RUNNING: AtomicU32 = AtomicU32::new(0);

/// The frames generated to each of the title's now (0: off).
pub fn generated_each() -> u32 {
    GENERATED_EACH.load(Relaxed)
}

// GENERATED_EACH is the configured count, published before creation can
// fail. Publish headroom only after FSR generation or a healthy DLSS-G status.
static RESERVED_EACH: AtomicU32 = AtomicU32::new(0);

/// Whether the layer's own MVFG is the only frame generator: its pictures
/// are in the pools' count, unlike DLSS-G and FSR-FG, whose runtimes hold
/// card memory no pool names. (From deVIant-2 by DanShag, GPL-3.0.)
pub(crate) fn mvfg_only() -> bool {
    if crate::xefg::on() {
        return false;
    }
    match running() {
        Some(Generator::Mvfg) => true,
        Some(Generator::Dlss | Generator::Fsr) => false,
        None => chosen() == Generator::Mvfg && asked() > 0,
    }
}

/// Generated frames of an outside runtime (DLSS-G, FSR-FG); 0 under MVFG alone.
pub(crate) fn external_sdk_generated_each() -> u32 {
    if mvfg_only() { 0 } else { generated_each() }
}

/// Reserved generated frames of an outside runtime; 0 under MVFG alone.
pub(crate) fn external_sdk_reserved_generated_each() -> u32 {
    if mvfg_only() { 0 } else { reserved_generated_each() }
}

pub(crate) fn reserved_generated_each() -> u32 {
    RESERVED_EACH.load(Relaxed)
}

/// The generated frames the card's memory keeps burst room for
/// (`crate::cardmem`). None with MVFG: it makes its pictures when it starts
/// and they are in the pools' count, so nothing comes on top of the use. (On
/// a 6 GB card the room, 384 MB, thinned the far textures for nothing.)
pub(crate) fn burst_each() -> u32 {
    burst_of(running(), generated_each())
}

fn burst_of(running: Option<Generator>, each: u32) -> u32 {
    if running == Some(Generator::Mvfg) { 0 } else { each }
}

/// Whether 2x-or-more MVFG was asked for at start (`wanted`), for the swap
/// chain's waitable frame latency, which is fixed when the chain is made.
pub(crate) fn mvfg_selected_at_start() -> bool {
    let (generator, count) = wanted();
    generator == Generator::Mvfg && count != 0
}

/// The generator that generates now.
pub fn running() -> Option<Generator> {
    Generator::BOTH.into_iter().find(|g| g.index() as u32 + 1 == RUNNING.load(Relaxed))
}

/// Whether a layer-managed generator (DLSS or FSR) is currently running or
/// actually available to run (including across temporary pauses). Blocked or
/// restart-pending requests, or requests while the layer upscaler is off,
/// return `false` so native pacing stays eligible.
pub(crate) fn generator_effective() -> bool {
    running().is_some() || (wanted().1 != 0 && (wanted().0 == Generator::Mvfg || crate::dlss::on()))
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

/// What a dispatch of the title's reads besides its description, taken as the
/// title makes the call, for one that is recorded later on another thread
/// (`crate::list::defer_rr_evaluate`).
#[derive(Clone, Copy)]
pub(crate) struct TitleFrameInputs {
    camera: Option<Camera>,
    consumed: crate::framewarp::ConsumedInput,
}

thread_local! {
    static TITLE_FRAME_INPUTS: std::cell::Cell<Option<TitleFrameInputs>> = const { std::cell::Cell::new(None) };
}

impl TitleFrameInputs {
    pub(crate) fn capture() -> Self {
        Self { camera: title_camera(), consumed: consumed_input() }
    }

    /// Runs `run` with these in place of what the title has now.
    pub(crate) fn replay<T>(self, run: impl FnOnce() -> T) -> T {
        let before = TITLE_FRAME_INPUTS.replace(Some(self));
        let result = run();
        TITLE_FRAME_INPUTS.set(before);
        result
    }
}

/// The title's camera, on the thread that records its upscaler dispatch: the source selects a
/// viewport using TLS.
pub(crate) fn title_camera() -> Option<Camera> {
    match TITLE_FRAME_INPUTS.get() {
        Some(inputs) => inputs.camera,
        None => CAMERA_SOURCE.get().and_then(|read| read()),
    }
}

fn consumed_input() -> crate::framewarp::ConsumedInput {
    TITLE_FRAME_INPUTS.get().map_or_else(crate::framewarp::snapshot_consumed, |inputs| inputs.consumed)
}

/// Asks each generator whether it is there, and keeps the answers for
/// [`offered`]: Streamline, set up when the host device was made, and AMD's
/// runtime, once [`crate::ffx::prepare`] loaded it. The lines to print:
/// each generator's answer, and what frame generation starts with.
pub fn prepare() -> Vec<String> {
    let mut lines = Vec::new();
    for generator in Generator::BOTH {
        let found = OFFERED[generator.index()]
            .get_or_init(|| match generator {
                Generator::Dlss => available_dlss(),
                Generator::Fsr => available_fsr(),
                Generator::Mvfg => available_mvfg(),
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
            Err(refusal) => format!("frame generation by {name} not there: {}", refusal.why),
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
fn available_dlss() -> Result<u32, Refusal> {
    if !crate::streamline::active() {
        let why = crate::streamline::status().unwrap_or_else(|| "Streamline is not set up".to_owned());
        return Err(Refusal { blocked: live::dlss_blocked(), why });
    }
    if CAMERA_SOURCE.get().is_none() {
        return Err(Refusal { blocked: Blocked::GameBuild, why: NO_CAMERA_HOOK.to_owned() });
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
fn available_fsr() -> Result<u32, Refusal> {
    crate::ffx::prepare().map_err(|why| Refusal {
        blocked: Blocked::NotInstalled,
        why: format!("AMD's FidelityFX runtime is not there: {why}"),
    })?;
    if CAMERA_SOURCE.get().is_none() {
        return Err(Refusal { blocked: Blocked::GameBuild, why: NO_CAMERA_HOOK.to_owned() });
    }
    let versions: Vec<String> = crate::ffx::versions(crate::ffx::CREATE_FRAMEGENERATION).into_iter().map(|(_, name)| name).collect();
    if versions.is_empty() {
        return Err(Refusal {
            blocked: Blocked::Unsupported("FSR frame generation is not supported on this GPU."),
            why: "AMD's FidelityFX runtime offers no frame generation on this card".to_owned(),
        });
    }
    let _ = FSR_VERSIONS.set(versions);
    Ok(FSR_MOST)
}

/// The most frames MVFG generates to one of the title's, or why it is not
/// there: it needs only the title's camera. Supports 2x, 3x, and 4x (`1..=3`
/// generated pictures per title frame, paced via `WindowQueue` `Line` or `Cadence`).
fn available_mvfg() -> Result<u32, Refusal> {
    if CAMERA_SOURCE.get().is_none() {
        return Err(Refusal { blocked: Blocked::GameBuild, why: NO_CAMERA_HOOK.to_owned() });
    }
    Ok(crate::mvfg::MOST.min(MOST_GENERATED))
}

/// `LARP_FG_NO_TEARING`: suppress `DXGI_PRESENT_ALLOW_TEARING` during MVFG/FSR
/// presents to prevent tearing on MVFG + XeSS (GitHub Issue #17).
/// `auto` (default): tear-free when XeSS upscaling is active with MVFG;
/// `1`/`on`/`true`: always tear-free on MVFG/FSR; `0`/`off`/`false`: allow tearing.
fn fg_no_tearing() -> bool {
    static MODE: OnceLock<u8> = OnceLock::new();
    let mode = *MODE.get_or_init(|| {
        match std::env::var("LARP_FG_NO_TEARING")
            .ok()
            .as_deref()
            .map(|s| s.trim().to_ascii_lowercase())
            .as_deref()
        {
            Some("1" | "on" | "true") => 2,
            Some("0" | "off" | "false") => 0,
            _ => 1, // auto
        }
    });
    match mode {
        2 => true,
        1 => running() == Some(Generator::Mvfg) && crate::dlss::upscaler() == 3,
        _ => false,
    }
}

/// Optional `LARP_MVFG_SCALE` override (`x,y` or single float) for MVFG motion vector scaling.
fn mvfg_scale_override() -> Option<[f32; 2]> {
    static OVERRIDE: OnceLock<Option<[f32; 2]>> = OnceLock::new();
    *OVERRIDE.get_or_init(|| {
        let raw = std::env::var("LARP_MVFG_SCALE").ok()?;
        let s = raw.trim().strip_prefix("px:").unwrap_or(raw.trim());
        let pair = if let Some((a, b)) = s.split_once(',') {
            [a.trim().parse::<f32>().ok()?, b.trim().parse::<f32>().ok()?]
        } else {
            let v = s.parse::<f32>().ok()?;
            [v, v]
        };
        if pair[0].is_finite() && pair[1].is_finite() {
            tracing::info!(scale = ?pair, "MVFG motion vector scale override via LARP_MVFG_SCALE");
            Some(pair)
        } else {
            None
        }
    })
}

/// What the layer's answer to the title's upscaler dispatch (DLSS's or
/// FSR's) knows of the frame.
pub(crate) struct Dispatched {
    /// The title's depth and motion vector textures.
    pub depth: This,
    pub vectors: This,
    /// The copy of the vectors the upscaler was given in their place, if it was ([`crate::foliage`]): what is
    /// generated from its pictures follows the same.
    pub calm: Option<ID3D12Resource>,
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
    // An NR activation and its dispatch. Zero means NR was inactive.
    serial: u64,
    nr_epoch: u64,
}

/// A slot with no references outside the pool is safe to write again.
/// Sized with headroom for record-ahead lists, submitted inputs, and pacer/SL holds.
const COPY_SLOTS: usize = 12;
static COPIES: Mutex<Vec<Arc<InputCopies>>> = Mutex::new(Vec::new());

pub(crate) fn input_counts() -> Option<[usize; 2]> {
    let pool = COPIES.try_lock().ok()?;
    let idle = pool.iter().filter(|pair| Arc::strong_count(pair) == 1).count();
    Some([idle, pool.len() - idle])
}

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

/// Inputs by title list until submission, or `None` if the upscale or
/// the input copy failed.
static PENDING: Mutex<Vec<(usize, Option<Inputs>)>> = Mutex::new(Vec::new());
static PENDING_ANY: AtomicBool = AtomicBool::new(false);

// Deferred retirement and capture epochs adapted from @fantastic-candy, #2918.
// PENDING serializes queue changes and pose publication, in that order.
// COPIES never nests with PENDING. A recorder may outlive a generator switch.
static INPUT_EPOCH: AtomicU64 = AtomicU64::new(0);
static CAPTURE_DIRTY: AtomicBool = AtomicBool::new(false);
static TRIM: AtomicBool = AtomicBool::new(false);

fn current_inputs<'a, T>(lock: &'a Mutex<T>, epoch: &AtomicU64, captured: u64) -> Option<MutexGuard<'a, T>> {
    let guard = held(lock);
    (epoch.load(Acquire) == captured).then_some(guard)
}

/// The last submitted dispatch, until present. Some(None) is an explicit
/// miss: a recovery before that same present cannot reuse pre-miss history.
static SUBMITTED: Mutex<Option<Option<Inputs>>> = Mutex::new(None);

fn take_submitted() -> Option<Inputs> {
    let submitted = held(&SUBMITTED).take();
    if matches!(submitted, Some(None)) && crate::framewarp::active() {
        crate::framewarp::missed_present();
    }
    submitted.flatten()
}

/// `None` means no earlier dispatch. A failed copy, like an explicit cut,
/// breaks continuity even if a later dispatch supplies usable resources.
fn carry_reset<T>(
    previous: Option<&mut Option<T>>,
    next: &mut Option<T>,
    reset: impl Fn(&mut T) -> &mut bool,
) {
    if let (Some(prior), Some(input)) = (previous, next) {
        *reset(input) |= prior.as_mut().is_none_or(|earlier| *reset(earlier));
    }
}

// Since the last report.
/// By generator ([`Generator::index`]).
static GENERATED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
static GENERATED_PRESENTED: AtomicU64 = AtomicU64::new(0);
static ATTEMPTS: AtomicU64 = AtomicU64::new(0);
static STATUS: AtomicU64 = AtomicU64::new(0);
static ERRORS: AtomicU64 = AtomicU64::new(0);
static CANCELED: AtomicU64 = AtomicU64::new(0);
static UNDELIVERED: AtomicU64 = AtomicU64::new(0);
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
/// If all slots are held by lists or presents, this frame skips generation.
fn input_copies(epoch: u64, depth: &ID3D12Resource, vectors: &ID3D12Resource) -> Option<Arc<InputCopies>> {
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
    let mut pool = current_inputs(&COPIES, &INPUT_EPOCH, epoch)?;
    if !wants_inputs() {
        return None;
    }
    // Arm before allocation, including reuse and failed or stale recordings.
    TRIM.store(true, Release);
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
        let old = std::mem::replace(&mut pool[index], made.clone());
        drop(pool);
        drop(old);
    } else {
        pool.push(made.clone());
    }
    Some(made)
}

fn wants_inputs() -> bool {
    generated_each() != 0 || shared_inputs()
}

pub(crate) fn wants_native_inputs() -> bool {
    generated_each() != 0 && running() == Some(Generator::Mvfg)
}

fn native_mv_scale(render: [u32; 2]) -> [f32; 2] {
    if let Some(scale) = mvfg_scale_override() {
        return scale;
    }
    let _ = render;
    // RAGE velocity buffer (`SRV(1,80)`, R16G16_FLOAT) already stores motion vectors
    // directly in render pixels pointing from B (current) to A (previous): `A(p + m) = B(p)`.
    [1.0, 1.0]
}

/// Detects camera scene cuts between consecutive native `CS_TAA2_Resolve` dispatches.
fn native_scene_cut(cam: &Camera, render: [u32; 2]) -> bool {
    static LAST: Mutex<Option<(Camera, [u32; 2])>> = Mutex::new(None);
    let mut guard = held(&LAST);
    let prev = guard.replace((*cam, render));
    let Some((p, prev_render)) = prev else {
        return true;
    };
    if prev_render != render || (cam.fov_degrees - p.fov_degrees).abs() > 2.5 {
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
            calm: None,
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

fn shared_inputs() -> bool {
    crate::xefg::presents() || crate::framewarp::wants_inputs() || crate::dlss::nr::epoch() != 0
}

fn capture_epoch() -> Option<u64> {
    let epoch = INPUT_EPOCH.load(Acquire);
    if !wants_inputs() {
        return None;
    }
    CAPTURE_DIRTY.store(true, Release);
    Some(epoch)
}

// CopyResource reads every mip, slice and plane. The submitted layout alone
// can be stale at this dispatch, even when it covers the whole texture.
fn guide_transitions(
    [mips, slices, planes]: [u32; 3],
    mut layout_now: impl FnMut(u32) -> Option<u32>,
    mut transition: impl FnMut([u32; 6], u32),
) -> Option<()> {
    for index in 0..mips.checked_mul(slices)?.checked_mul(planes)? {
        let layout = layout_now(index)?;
        if !crate::barriers::holds(layout, crate::barriers::ACCESS_COPY_SOURCE) {
            transition([index, 0, 0, 0, 0, 0], layout);
        }
    }
    Some(())
}

/// The title's upscaler dispatch was answered on `list`, the host side of
/// `title_list`: the frame's depth and motion vectors are copied where the
/// dispatch stands, and its camera is read.
pub(crate) fn dispatched(list: &HostList, title_list: This, d: &Dispatched) {
    let Some(epoch) = capture_epoch() else { return };
    let _zone = larp_tracy::zone!("frame generation: copy the frame's inputs");
    let (Some(depth), Some(vectors)) = (crate::resource::host_copy(d.depth), crate::resource::host_copy(d.vectors)) else {
        missed_upscale_for(epoch, Some(title_list));
        return;
    };
    let Some(copies) = input_copies(epoch, &depth.texture, &vectors.texture) else {
        missed_upscale_for(epoch, Some(title_list));
        return;
    };
    use crate::barriers::{ACCESS_COPY_SOURCE, ACCESS_SHADER_RESOURCE, around, holds, record_textures};
    let (mut read, mut restore) = (Vec::new(), Vec::new());
    let distinct_vectors = (depth.texture != vectors.texture).then_some(&vectors);
    for source in std::iter::once(&depth).chain(distinct_vectors) {
        // HostList::uses manages legacy states for layer-owned resources.
        if source.rest().is_some() {
            continue;
        }
        let result = guide_transitions(source.shape(), |i| list.layout_of_now(source, i), |sub, layout| {
            let [mut to, mut back] = around(&source.texture, sub, layout, ACCESS_COPY_SOURCE);
            if holds(layout, ACCESS_SHADER_RESOURCE) {
                to.access[0] = ACCESS_SHADER_RESOURCE;
                back.access[1] = ACCESS_SHADER_RESOURCE;
            }
            read.push(to);
            restore.push(back);
        });
        if result.is_none() {
            missed_upscale_for(epoch, Some(title_list));
            return;
        }
    }
    list.uses(d.depth, &depth, ACCESS_COPY_SOURCE);
    list.uses(d.vectors, &vectors, ACCESS_COPY_SOURCE);
    list.flush_pending_barriers();
    record_textures(&list.list, &read);
    // SAFETY: both guides are copy-readable here. Every list returns our
    // destinations to their resting state and restores the guides below.
    unsafe {
        list.list.ResourceBarrier(&[
            transition(&copies.depth, INPUT_REST, D3D12_RESOURCE_STATE_COPY_DEST),
            transition(&copies.vectors, INPUT_REST, D3D12_RESOURCE_STATE_COPY_DEST),
        ]);
        list.list.CopyResource(&copies.depth, &depth.texture);
        if !d.calm.as_ref().is_some_and(|calm| crate::foliage::share(&list.list, calm, &copies.vectors)) {
            list.list.CopyResource(&copies.vectors, &vectors.texture);
        }
        list.list.ResourceBarrier(&[
            transition(&copies.depth, D3D12_RESOURCE_STATE_COPY_DEST, INPUT_REST),
            transition(&copies.vectors, D3D12_RESOURCE_STATE_COPY_DEST, INPUT_REST),
        ]);
    }
    record_textures(&list.list, &restore);
    list.hold(Box::new(copies.clone()));
    COPIED.fetch_add(1, Relaxed);
    // COPIED resets at each diagnostics report and cannot identify a frame.
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    let nr_epoch = crate::dlss::nr::epoch();
    let serial = if nr_epoch == 0 { 0 } else { SERIAL.fetch_add(1, Relaxed) + 1 };
    let inputs = Inputs {
        copies,
        render: d.render,
        vectors_size: if d.vectors_at_output { d.upscale } else { d.render },
        vectors_scale: finite_scale(d.vectors_scale),
        jitter: finite_jitter(d.jitter),
        reset: d.reset,
        planes: d.planes,
        fov: d.fov,
        depth_inverted: d.depth_inverted,
        vectors_jittered: d.vectors_jittered,
        vectors_at_output: d.vectors_at_output,
        camera: title_camera(),
        consumed: consumed_input(),
        serial,
        nr_epoch,
    };
    let warp = crate::framewarp::active().then(|| {
        let view = inputs.camera.as_ref().filter(|_| !inputs.reset).and_then(|c| View::of(c, &inputs));
        (view, inputs.consumed)
    });
    pending_input(epoch, Some(title_list), Some(inputs), warp);
}

/// Jitter for frame generation: a component that is not finite counts as none.
/// This and [`finite_scale`] after deVIant-2 (GPL-3.0-or-later).
fn finite_jitter(jitter: [f32; 2]) -> [f32; 2] {
    jitter.map(|v| if v.is_finite() { v } else { 0.0 })
}

/// Motion vector scale for frame generation: 1 where it is zero or not finite.
fn finite_scale(scale: [f32; 2]) -> [f32; 2] {
    scale.map(|v| if !v.is_finite() || v == 0.0 { 1.0 } else { v })
}

/// A miss replaces only this recording. An abandoned list cannot erase
/// a previous submission, and a missing list publishes no queue entry.
pub(crate) fn missed_upscale(title_list: Option<This>) {
    if let Some(epoch) = capture_epoch() {
        missed_upscale_for(epoch, title_list);
    }
}

fn missed_upscale_for(epoch: u64, title_list: Option<This>) {
    let warp = crate::framewarp::active().then(|| (None, consumed_input()));
    pending_input(epoch, title_list, None, warp);
}

#[derive(Debug, PartialEq, Eq)]
enum Publication {
    Stale,
    Accepted { cut: bool },
}

fn pending_input(
    epoch: u64,
    title_list: Option<This>,
    mut inputs: Option<Inputs>,
    warp: Option<(Option<View>, crate::framewarp::ConsumedInput)>,
) -> Publication {
    let key = title_list.filter(|list| !list.is_null()).map_or(0, |list| crate::list::submitted_as(list) as usize);
    publish_current(&PENDING, &INPUT_EPOCH, epoch, wants_inputs, |pending| {
        CAPTURE_DIRTY.store(true, Release);
        let cut = if key == 0 {
            true
        } else {
            let prior = pending.iter_mut().find(|(k, _)| *k == key).map(|(_, item)| item);
            carry_reset(prior, &mut inputs, |i| &mut i.reset);
            let cut = inputs.as_ref().is_none_or(|i| i.reset);
            record_pending(pending, key, inputs);
            PENDING_ANY.store(true, Relaxed);
            cut
        };
        if let Some((view, consumed)) = warp {
            crate::framewarp::publish_view(view.filter(|_| !cut), consumed);
        }
        cut
    })
}

fn publish_current<T>(
    lock: &Mutex<T>,
    epoch: &AtomicU64,
    captured: u64,
    demand: impl FnOnce() -> bool,
    publish: impl FnOnce(&mut T) -> bool,
) -> Publication {
    let Some(mut pending) = current_inputs(lock, epoch, captured) else {
        return Publication::Stale;
    };
    if !demand() {
        return Publication::Stale;
    }
    let cut = publish(&mut pending);
    Publication::Accepted { cut }
}

fn discard_pending<T>(pending: &mut Vec<(usize, Option<T>)>, key: usize) {
    pending.retain(|(k, _)| *k != key);
}

/// A discarded recording never reaches submitted(). Its pointer can be
/// reused for a list with no upscale at all, including a recycled back list.
pub(crate) fn discard_recording(list: This) {
    crate::takes::discard_recording(list);
    if PENDING_ANY.load(Relaxed) {
        let mut pending = held(&PENDING);
        let before = pending.len();
        discard_pending(&mut pending, list as usize);
        if pending.len() < before {
            UNSUBMITTED.fetch_add(1, Relaxed);
        }
        PENDING_ANY.store(!pending.is_empty(), Relaxed);
    }
}

fn record_pending<T>(pending: &mut Vec<(usize, Option<T>)>, key: usize, inputs: Option<T>) {
    // One entry per live recording, removed at submit, list reset or drop.
    // The copy pool limits the GPU resources. Misses still need their list
    // identity, since other recordings can be submitted first or abandoned.
    discard_pending(pending, key);
    pending.push((key, inputs));
}

/// The title submits `lists`, in this order, on the thread that presents:
/// on the card's queue now, or held by their queue and run by the next
/// present at the latest (`crate::queue::release_held`).
pub(crate) fn submitted(lists: &[This]) {
    crate::takes::submitted(lists);
    if !PENDING_ANY.load(Relaxed) {
        return;
    }
    let mut pending = held(&PENDING);
    submit_pending(&mut pending, lists, |mut inputs| {
        let mut submitted = held(&SUBMITTED);
        // A dispatch no present took: its reset still counts.
        carry_reset(submitted.as_mut(), &mut inputs, |i| &mut i.reset);
        *submitted = Some(inputs);
    });
    PENDING_ANY.store(!pending.is_empty(), Relaxed);
}

fn submit_pending<T>(pending: &mut Vec<(usize, Option<T>)>, lists: &[This], mut submit: impl FnMut(Option<T>)) {
    for &list in lists {
        if let Some(i) = pending.iter().position(|(k, _)| *k == list as usize) {
            submit(pending.remove(i).1);
        }
    }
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

/// What neural rendering ([`crate::dlss::nr`]) reads of the frame the title
/// presents next.
pub(crate) struct NrInputs {
    pub(crate) depth: ID3D12Resource,
    pub(crate) vectors: ID3D12Resource,
    /// The part of the depth texture the frame uses.
    pub(crate) render: [u32; 2],
    /// The part of the motion vector texture the frame uses.
    pub(crate) vectors_size: [u32; 2],
    pub(crate) vectors_scale: [f32; 2],
    pub(crate) reset: bool,
    pub(crate) depth_inverted: bool,
    /// Which dispatch they are of ([`Inputs::serial`]).
    pub(crate) serial: u64,
    /// The share of the copies: kept until the list that names them has
    /// run, or the pool writes them again.
    pub(crate) hold: Box<dyn std::any::Any + Send>,
}

/// The inputs of the last frame submitted, for neural rendering, which
/// runs at the present before any generator or Frame Warp: left where they
/// are, for the generator or warp that takes them at the same present, and
/// taken where none will (so a reset no present took is not counted
/// twice). Our copies rest in [`INPUT_REST`] between lists.
pub(crate) fn peek_for_nr(epoch: u64) -> Option<NrInputs> {
    let taken_later = crate::xefg::presents()
        || wanted().1 != 0
        || generated_each() != 0
        || crate::framewarp::active();
    read_nr(&mut held(&SUBMITTED), taken_later, |i| {
        if i.nr_epoch != epoch {
            return None;
        }
        Some(NrInputs {
            depth: i.copies.depth.clone(),
            vectors: i.copies.vectors.clone(),
            render: i.render,
            vectors_size: i.vectors_size,
            vectors_scale: i.vectors_scale,
            reset: i.reset,
            depth_inverted: i.depth_inverted,
            serial: i.serial,
            hold: Box::new(i.copies.clone()),
        })
    })
}

// Preserve both the input and an explicit miss for a later consumer.
// In particular take_submitted must still notify Frame Warp on a miss.
fn read_nr<T, R>(submitted: &mut Option<Option<T>>, shared: bool, read: impl FnOnce(&T) -> Option<R>) -> Option<R> {
    let result = submitted.as_ref().and_then(Option::as_ref).and_then(read);
    if !shared {
        *submitted = None;
    }
    result
}

pub(crate) fn release_nr_inputs() {
    TRIM.store(true, Release);
    clean_idle_inputs();
}

/// The inputs of the last frame submitted, taken. Our copies rest in [`INPUT_REST`] between lists.
pub(crate) fn take_for_xefg() -> Option<XefgInputs> {
    let i = take_submitted()?;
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
    let i = take_submitted()?;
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

pub(crate) fn single(m: &M4) -> [[f32; 4]; 4] {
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

    pub(crate) fn validated(camera: &Camera, planes: [f32; 2], dispatch_fov: f32, depth_inverted: bool) -> Option<View> {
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

    // On a reset both transforms must use the current camera, even if a
    // previous present left a view behind (vaststudios #672, e52c97c1).
    fn set_history(&self, constants: &mut crate::streamline::Constants, earlier: Option<&View>, reset: bool) -> bool {
        let previous = earlier.filter(|_| !reset);
        let before = previous.unwrap_or(self);
        constants.clip_to_prev_clip = single(&self.clip_to_clip_of(before));
        constants.prev_clip_to_clip = single(&before.clip_to_clip_of(self));
        constants.reset = u8::from(previous.is_none());
        previous.is_none()
    }

    /// The camera in the world: its right, up and forward axes and its
    /// position.
    fn axes(&self) -> [[f32; 3]; 4] {
        let row = |i: usize, sign: f64| [0, 1, 2].map(|j| (self.to_world[i][j] * sign) as f32);
        [row(0, 1.0), row(1, 1.0), row(2, -1.0), row(3, 1.0)]
    }
}

/// A list of ours and its allocator, and our fence's value behind its
/// last run.
struct OwnList {
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    sent: u64,
    /// What the card's time report knows of it.
    time: crate::cardzones::Apart,
}

/// Most a frame may turn before a reset when the rate rule
/// (`LARP_FG_TURN_RESET_RATE`) is on: a cut in a cutscene still resets the
/// generation, a quick mouse turn at 14-20 fps does not. From deVIant-2.
const TURN_RESET_RATE_CAP_DEG: f32 = 45.0;

/// The turn, in degrees, past which a frame resets the generation: the
/// per-frame limit, or with a rate the rate times the frame's step, held
/// between the per-frame limit and [`TURN_RESET_RATE_CAP_DEG`].
fn turn_threshold_degrees(per_frame_deg: f32, deg_per_sec: f32, step: Duration) -> f32 {
    if deg_per_sec > 0.0 {
        let dt = step.as_secs_f32().clamp(0.004, 0.25);
        (deg_per_sec * dt).clamp(per_frame_deg.max(0.0), TURN_RESET_RATE_CAP_DEG)
    } else {
        per_frame_deg
    }
}

/// `LARP_FG_TURN_RESET` (degrees a frame, default off) or
/// `LARP_FG_TURN_RESET_RATE` (degrees a second, default off): when the
/// camera's forward axis turns more than the threshold between two of the
/// title's frames, the generation is reset, so the generated frames show the
/// title's picture instead of a warp whose motion is too large to fill
/// (smeared blocks on a fast mouse flick at a low base rate). A fixed limit a
/// frame resets far more often at a low rate than at a high one; the rate
/// rule scales it with the frame's step.
fn turned_too_far(earlier: &View, view: &View, step: Duration) -> bool {
    static LIMITS: OnceLock<(f32, f32)> = OnceLock::new();
    let (per_frame, per_sec) = *LIMITS.get_or_init(|| {
        let read = |name: &str| {
            std::env::var(name)
                .ok()
                .and_then(|v| v.trim().parse::<f32>().ok())
                .filter(|d| d.is_finite() && *d > 0.0)
                .unwrap_or(0.0)
        };
        let (degrees, rate) = (read("LARP_FG_TURN_RESET"), read("LARP_FG_TURN_RESET_RATE"));
        if rate > 0.0 {
            tracing::info!("frame generation: reset when the camera turns faster than {rate} deg/s (LARP_FG_TURN_RESET_RATE, floor {degrees} deg a frame, cap {TURN_RESET_RATE_CAP_DEG} deg a frame)");
        } else if degrees > 0.0 {
            tracing::info!("frame generation: reset when the camera turns more than {degrees} degrees a frame (LARP_FG_TURN_RESET)");
        }
        (degrees, rate)
    });
    let limit = turn_threshold_degrees(per_frame, per_sec, step);
    if limit <= 0.0 {
        return false;
    }
    let (a, b) = (earlier.axes()[2], view.axes()[2]);
    let dot = a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let len = (a[0] * a[0] + a[1] * a[1] + a[2] * a[2]).sqrt() * (b[0] * b[0] + b[1] * b[1] + b[2] * b[2]).sqrt();
    if !(len > 0.0) {
        return false;
    }
    let cos = (dot / len).clamp(-1.0, 1.0);
    cos.acos().to_degrees() > limit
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

/// A frame in the line: its pictures as the window shows them.
struct Coming {
    generated: Vec<Arc<Picture>>,
    own: Arc<Picture>,
    /// When its game tick began (for `crate::screen`).
    tick: Option<Instant>,
}

/// A picture for the window that is free, or a new one.
fn free_picture(window: Window) -> Option<Arc<Picture>> {
    crate::windowqueue::get()?.picture(window)
}

/// Puts `source`, of a size and format, into `target` as the window shows
/// it: copied where it has the window's size, else drawn scaled; then draws
/// the planes `over` it, and what `last` records with `target` a render
/// target, if anything. `target` is in the state a buffer of the swap chain
/// is in between lists, and left in it.
///
/// # Safety
/// `list` is open and a graphics list; `source` and the planes are in states
/// that hold a copy's and a pixel shader's read.
unsafe fn compose<'a>(
    host: &Host,
    list: &ID3D12GraphicsCommandList,
    target: &ID3D12Resource,
    (source, size, format): (&ID3D12Resource, [u32; 2], DXGI_FORMAT),
    window: Window,
    over: impl ExactSizeIterator<Item = (&'a ID3D12Resource, DXGI_FORMAT)>,
    last: Option<&mut dyn FnMut()>,
) {
    let mut state = D3D12_RESOURCE_STATE_PRESENT;
    let mut to = |next: D3D12_RESOURCE_STATES| {
        if state != next {
            // SAFETY: an open list, and the state it has left the target in.
            unsafe { list.ResourceBarrier(&[transition(target, state, next)]) };
            state = next;
        }
    };
    let whole = size == window.0;
    if whole {
        to(D3D12_RESOURCE_STATE_COPY_DEST);
        // SAFETY: as above, and the caller's word for `source`.
        unsafe { list.CopyResource(target, source) };
    }
    if !whole || over.len() != 0 || last.is_some() {
        to(D3D12_RESOURCE_STATE_RENDER_TARGET);
    }
    if !whole && !crate::planes::record(host, list, target, window.0, window.1, source, format, crate::planes::Layer::Scene) {
        crate::fit::failed();
    }
    for (plane, viewed) in over {
        crate::planes::record(host, list, target, window.0, window.1, plane, viewed, crate::planes::Layer::Overlay);
    }
    if let Some(last) = last {
        last();
    }
    to(D3D12_RESOURCE_STATE_PRESENT);
}

/// A new list of ours, closed.
fn new_list(host: &Host) -> windows::core::Result<OwnList> {
    // SAFETY: plain object creation.
    unsafe {
        let allocator: ID3D12CommandAllocator = host.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
        let list: ID3D12GraphicsCommandList =
            host.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
        list.Close()?;
        Ok(OwnList { allocator, list, sent: 0, time: Default::default() })
    }
}

/// What FSR's context is made for: one is made again when any of it
/// changes.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Made {
    /// The pictures' width, height and format.
    picture: (u32, u32, i32),
    render: [u32; 2],
    /// FSR's creation flags ([`crate::fsrfg::flags`]).
    flags: u32,
}

/// The generator's context (FSR's, AMD's runtime's; or MVFG's, the
/// layer's own), and what it was made for.
struct Feature {
    of: Of,
    made_for: Made,
    generator: Generator,
}

enum Of {
    Fsr(crate::fsrfg::Context),
    Mvfg(crate::mvfg::Context),
}

/// One of our pictures to show.
#[derive(Clone, Copy, PartialEq)]
enum Shown {
    Generated(usize),
    Kept,
}

// As in dlss/nr.rs, a removed device completes no work, even at sent zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Finished(u64);

fn completion(value: u64) -> Option<Finished> {
    (value != u64::MAX).then_some(Finished(value))
}

fn next_signal(sent: u64) -> Option<u64> {
    sent.checked_add(1).filter(|&n| n != u64::MAX)
}

fn retire_completed<T>(holds: &mut Vec<(u64, T)>, finished: Finished) {
    holds.retain(|(target, _)| *target > finished.0);
}

// An inactive presenter can still have tag lists in flight. Take the
// whole pool after the last submission so the caller can drop it unlocked.
fn take_stopped_lists<T>(finished: Finished, sent: u64, lists: &mut Vec<T>) -> Option<Vec<T>> {
    (finished.0 >= sent).then(|| std::mem::take(lists))
}

#[derive(Debug, PartialEq, Eq)]
enum ResizeError {
    Removed(usize),
    TimedOut([u64; 2]),
}

// Sample time before observing both owners so the boundary always gets a final poll.
fn preflight(
    sent: [u64; 2],
    deadline: Instant,
    mut now: impl FnMut() -> Instant,
    mut observe: impl FnMut() -> [u64; 2],
    mut sleep: impl FnMut(Duration),
) -> Result<[Finished; 2], ResizeError> {
    loop {
        let at = now();
        let values = observe();
        let done = [
            completion(values[0]).ok_or(ResizeError::Removed(0))?,
            completion(values[1]).ok_or(ResizeError::Removed(1))?,
        ];
        if done[0].0 >= sent[0] && done[1].0 >= sent[1] {
            return Ok(done);
        }
        if at >= deadline {
            return Err(ResizeError::TimedOut(values));
        }
        sleep((deadline - at).min(Duration::from_micros(200)));
    }
}

#[derive(Default)]
struct Cadence {
    arrival: Option<Instant>,
    interval: Option<Duration>,
    kept: Option<Instant>,
    // Keep the scheduled time separate from the actual entry (wake jitter).
    kept_due: Option<Instant>,
    paired: bool,
}

impl Cadence {
    fn arrive(&mut self, now: Instant, focused: bool) -> Option<Duration> {
        if !focused {
            *self = Self::default();
            return None;
        }
        let step = now.saturating_duration_since(self.arrival.replace(now)?);
        if step > Duration::from_millis(100) {
            *self = Self { arrival: Some(now), ..Self::default() };
            return None;
        }
        let sample = step.max(Duration::from_millis(4));
        self.interval = Some(self.interval.map_or(sample, |prev| (prev + sample) / 2));
        Some(step)
    }

    fn permit(&self, now: Instant, caught_up: bool) -> bool {
        let Some(interval) = self.interval else { return false };
        if caught_up { return false; }
        let Some(kept) = self.kept else { return true };
        let elapsed = now.saturating_duration_since(kept);
        let tolerance = interval / 4;
        // A real-only recovery breaks the pair. Its next arrival may be a
        // full interval later, so only enforce the lower bound in that case.
        elapsed >= tolerance && (!self.paired || elapsed <= interval - tolerance)
    }

    fn earliest_real(&self) -> Option<Instant> {
        self.kept?.checked_add(self.interval? / 4)
    }
}

#[derive(Clone, Copy, Debug)]
enum Show {
    NotSubmitted,
    Called { entered: Instant, returned: Instant, hr: i32 },
}

impl Show {
    fn due(self, interval: Duration, previous: Option<Instant>) -> Option<Instant> {
        match self {
            Self::Called { entered, hr: 0, .. } => Some(cadence_due(previous, entered, interval / 2)),
            _ => None,
        }
    }

    /// Tells a take under way when `picture` was presented.
    fn told(self, picture: &ID3D12Resource, due: Option<Instant>, ready: Option<Instant>) {
        if let Self::Called { entered, hr, .. } = self {
            crate::takes::shown(picture, entered, due, ready, hr);
        }
    }
}

// Adapted from larp-more-better v0.8.0 (b72e757d06, GPL-3.0-or-later).
// The generated picture goes straight to Present here, so advance the previous
// kept deadline by two steps. Recover lag gradually, with a 3/4-step floor
// after actual entry and a half-step limit on debt carried into the next pair.
fn cadence_due(previous: Option<Instant>, entered: Instant, step: Duration) -> Instant {
    let ideal = entered + step;
    let Some(previous) = previous else { return ideal };
    let next = previous + step;
    let lagging = next.saturating_duration_since(entered) > step / 2;
    let paced = next + if lagging { step * 7 / 8 } else { step };
    let floor = step * 3 / 4;
    paced.clamp(entered + floor, ideal + step / 2)
}

fn focused_window(swap_chain: &IDXGISwapChain3) -> bool {
    if cfg!(test) {
        // (A test's window takes no focus.)
        return true;
    }
    // SAFETY: query the live chain and compare window handles without taking focus.
    unsafe {
        swap_chain.GetHwnd().ok().is_none_or(|hwnd| {
            let fg = windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow();
            fg.0.is_null() || fg == hwnd
        })
    }
}

/// Whether the pictures go through the line now. On the graphics queue a
/// picture sent once the card has made it would stand behind all that the
/// title has sent since.
fn smooth() -> bool {
    crate::live::on(crate::live::Live::Presents) && crate::windowqueue::get().is_some_and(|queue| queue.own())
}

/// Everything the presenting side has, under one lock: the thread that
/// presents the title's frames and [`pacer`] take turns.
struct Presenting {
    owner: Generator,
    swap_chain: IDXGISwapChain3,
    window: Window,
    fence: ID3D12Fence,
    /// The value last signalled behind a list of ours.
    sent: u64,
    lists: Vec<OwnList>,
    pictures: Option<Arc<Pictures>>,
    feature: Option<Arc<Feature>>,
    /// What a feature that could not be made was asked for: not asked again.
    refused: Option<Made>,
    warp_field: Option<crate::framewarp::field::Field>,
    field_refused: bool,
    stretched: Option<(ID3D12Resource, [u32; 2], i32)>,
    /// Things lists of ours name, each until our fence passes its value.
    retiring: Vec<(u64, Box<dyn std::any::Any + Send>)>,
    /// The pictures go through the line: [`crate::live::Live::Presents`] as
    /// of the last present.
    smooth: bool,
    line: line::Line<Coming>,
    /// Frames passed on in a row ([`PASSED_ON`]).
    passed_on: u32,
    /// Without the line: queued pictures for the current frame (remaining
    /// generated pictures for 3x/4x followed by the real `Kept` picture).
    waiting: std::collections::VecDeque<(Shown, Instant)>,
    /// When the game tick of that picture began (for `crate::screen`).
    waiting_tick: Option<Instant>,
    cadence: Cadence,
    /// The last frame's camera, if the frame before this one was generated to.
    earlier: Option<View>,
    /// The next evaluation starts anew: the frame before it was not given
    /// to the feature.
    anew: bool,
    failures: u32,
    kept_failures: u32,
}

// SAFETY: host objects that are free-threaded (a swap chain, a fence, lists
// used by whoever holds the lock) and plain values.
unsafe impl Send for Presenting {}

static PRESENTING: Mutex<Option<Presenting>> = Mutex::new(None);

/// Told when [`Presenting::waiting`] gains a picture.
static WAITING: Condvar = Condvar::new();

impl Presenting {
    fn new(owner: Generator, host: &Host, swap_chain: &IDXGISwapChain3, window: Window) -> Option<Presenting> {
        // SAFETY: plain object creation.
        let fence = unsafe { host.device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) }.ok()?;
        Some(Presenting {
            owner,
            swap_chain: swap_chain.clone(),
            window,
            fence,
            sent: 0,
            lists: Vec::new(),
            pictures: None,
            feature: None,
            refused: None,
            warp_field: None,
            field_refused: false,
            stretched: None,
            retiring: Vec::new(),
            smooth: smooth(),
            line: line::Line::default(),
            passed_on: 0,
            waiting: std::collections::VecDeque::new(),
            waiting_tick: None,
            cadence: Cadence::default(),
            earlier: None,
            anew: true,
            failures: 0,
            kept_failures: 0,
        })
    }

    fn observe(&self) -> u64 {
        // SAFETY: a live fence belonging to this owner.
        unsafe { self.fence.GetCompletedValue() }
    }

    /// Waits until every list of ours has run (bounded: a removed device
    /// never signals; its fence reads past `sent`, and the next `reap`
    /// says so). PascalVODKA: before pictures or a generator context of
    /// other sizes or of another generator are made, so that both are never
    /// on the card at once.
    fn wait(&self) {
        let until = Instant::now() + Duration::from_secs(2);
        while self.observe() < self.sent && Instant::now() < until {
            std::thread::sleep(Duration::from_micros(200));
        }
    }

    fn reap(&mut self) -> Finished {
        let value = self.observe();
        let Some(done) = completion(value) else {
            crate::host::fail_hr(DXGI_ERROR_DEVICE_REMOVED, format_args!(
                "{:?} reap: device removed, sent {}, observed {value}", self.owner, self.sent
            ));
        };
        if self.owner == Generator::Dlss {
            crate::framewarp::finish_private(&self.fence, done.0);
        }
        retire_completed(&mut self.retiring, done);
        if self.owner == Generator::Dlss {
            crate::framewarp::trim_disabled();
            if !crate::framewarp::active() {
                self.warp_field = None;
            }
        }
        done
    }

    fn release_images(&mut self) {
        self.pictures = None;
        self.warp_field = None;
        self.stretched = None;
    }

    fn resize_ready(&mut self, done: Finished) {
        retire_completed(&mut self.retiring, done);
        if !self.waiting.is_empty() {
            let n = self.waiting.len() as u64;
            self.waiting.clear();
            wake_pacer();
            CANCELED.fetch_add(n, Relaxed);
        }
        self.let_go();
        self.reset_cadence();
        self.release_images();
        self.field_refused = false;
        self.feature = None;
        self.refused = None;
    }

    /// Records with `record` into a list of ours whose last run has
    /// finished (a new one if none has), runs it on the graphics queue and
    /// signals our fence behind it. False if there was no list or it did
    /// not run.
    fn run(&mut self, host: &Host, record: impl FnOnce(&ID3D12GraphicsCommandList)) -> bool {
        self.run_if(host, "layer: frame generation", record, |_| true)
    }

    fn run_if(
        &mut self,
        host: &Host,
        name: &'static str,
        record: impl FnOnce(&ID3D12GraphicsCommandList),
        submit: impl FnOnce(&Cadence) -> bool,
    ) -> bool {
        let finished = self.reap().0;
        let index = match self.lists.iter().position(|l| l.sent <= finished) {
            Some(i) => i,
            None => match new_list(host) {
                Ok(list) => {
                    self.lists.push(list);
                    self.lists.len() - 1
                }
                Err(e) => {
                    tracing::warn!(error = %e, "frame generation: no host list");
                    return false;
                }
            },
        };
        let own = &mut self.lists[index];
        crate::takes::opened();
        // SAFETY: the list's last run has finished and `record` records into an open list.
        let recorded = unsafe {
            (|| -> windows::core::Result<()> {
                own.allocator.Reset()?;
                own.list.Reset(&own.allocator, None)?;
                own.time.begin(&own.list, name);
                record(&own.list);
                own.time.end(&own.list);
                own.list.Close()
            })()
        };
        if let Err(error) = recorded {
            tracing::warn!(%error, "frame generation: a list of ours did not record");
            return false;
        }
        // Recording the back-buffer copy may itself have missed the spacing window.
        if !submit(&self.cadence) {
            return false;
        }
        // The queue may have accepted the list before signaling failed.
        // Its resources cannot be reclaimed without a completion fence.
        let Some(next) = next_signal(self.sent) else {
            crate::host::fail(format_args!("{:?} signal exhausted at {}", self.owner, self.sent));
        };
        own.time.sent(host);
        if let Err(error) = host.run_own(&own.list, &self.fence, next) {
            crate::host::fail_hr(error.code(), format_args!("frame generation: a submitted list could not be tracked ({error})"));
        }
        self.sent = next;
        own.sent = self.sent;
        crate::takes::sent(&self.fence, self.sent);
        true
    }

    /// Keeps `thing` until the list of ours run last has finished.
    fn retire(&mut self, thing: Box<dyn std::any::Any + Send>) {
        self.retiring.push((self.sent, thing));
    }

    /// Without the line: shows one of our pictures, with the planes over
    /// it: made for the window on a list for the graphics queue, behind all
    /// that queue was given, then presented.
    fn show(&mut self, host: &Host, shown: Shown, mark_reflex: bool) -> Show {
        let Some(pictures) = self.pictures.clone() else { return Show::NotSubmitted };
        let source = match shown {
            Shown::Kept => &pictures.kept,
            Shown::Generated(i) => &pictures.generated[i],
        };
        let (kind, tick) = match shown {
            Shown::Generated(_) => (crate::screen::Kind::Generated, None),
            Shown::Kept => (crate::screen::Kind::Own, self.waiting_tick),
        };
        let window @ (size, format) = self.window;
        let Some(target) = Target::of(&self.swap_chain, window) else { return Show::NotSubmitted };
        let made_for = pictures.made_for;
        // The layer's panel over the picture, if one shows: its buffer.
        let mut panel = None;
        let ran = self.run_if(host, "layer: frame generation's pictures to the window", |list| {
            let from = (source, [made_for.0, made_for.1], DXGI_FORMAT(made_for.2));
            let over = pictures.over.iter().map(|(plane, viewed)| (plane, *viewed));
            let mut last = || panel = crate::overlay::record(host, list, target.texture(), format, size[0], size[1]);
            let last: Option<&mut dyn FnMut()> = if target.takes_panel() && crate::overlay::shown() { Some(&mut last) } else { None };
            // SAFETY: an open list of ours, a target between lists, and
            // textures of ours in their states of rest.
            unsafe { compose(host, list, target.texture(), from, window, over, last) };
            crate::takes::window(list, target.texture(), D3D12_RESOURCE_STATE_PRESENT, kind, shown == Shown::Kept);
        }, |cadence| shown == Shown::Kept || cadence.permit(Instant::now(), false));
        if !ran {
            return Show::NotSubmitted;
        }
        if let Some(panel) = panel {
            self.retire(Box::new(panel.submitted()));
        }
        let taken = crate::takes::armed().then(|| target.texture().clone());
        if !target.put(host, &self.swap_chain) {
            return Show::NotSubmitted;
        }
        let reflex_frame = reflex_present_frame(mark_reflex, crate::reflex::presenting_frame());
        let called = self.call_present(host, reflex_frame, |entered| crate::screen::Picture { kind, entered, ready: None, due: None, tick });
        if let Some(picture) = &taken {
            called.told(picture, None, None);
        }
        called
    }

    /// Presents what the lists sent for it have put into the swap chain's
    /// buffer; `picture` is what the log of the screen says of it.
    fn call_present(
        &self,
        host: &Host,
        reflex_frame: u64,
        picture: impl FnOnce(Instant) -> crate::screen::Picture,
    ) -> Show {
        let _zone = larp_tracy::zone!("frame generation: swap chain Present");
        let (sync_interval, mut flags) = crate::host::present_params();
        if sync_interval == 0 && fg_no_tearing() {
            flags = windows::Win32::Graphics::Dxgi::DXGI_PRESENT(0);
        }
        crate::reflex::present_call_begin(reflex_frame);
        let entered = Instant::now();
        let hr = {
            let _guard = host.present_lock.lock().unwrap_or_else(|e| e.into_inner());
            // SAFETY: the submitted list fills the current buffer of this swap chain.
            unsafe { self.swap_chain.Present(sync_interval, flags) }
        };
        let returned = Instant::now();
        crate::reflex::present_call_end(reflex_frame);
        if reflex_frame != 0 {
            crate::tickhold::blocked(reflex_frame, returned.duration_since(entered).as_micros() as u64);
        }
        crate::host::presented(hr);
        ATTEMPTS.fetch_add(1, Relaxed);
        let picture = picture(entered);
        if hr.0 == 0 {
            if picture.kind == crate::screen::Kind::Generated {
                GENERATED_PRESENTED.fetch_add(1, Relaxed);
            }
            crate::screen::handed(&self.swap_chain, picture);
        }
        match hr.0 {
            0 => &PRESENTED,
            n if n > 0 => &STATUS,
            _ => &ERRORS,
        }.fetch_add(1, Relaxed);
        tracing::trace!(?entered, ?returned, kind = ?picture.kind, hr = hr.0, "FSR Present");
        Show::Called { entered, returned, hr: hr.0 }
    }

    /// The frame whose pictures the list sent last makes stands in the line
    /// from now on.
    fn join(&mut self, generated: Vec<Arc<Picture>>, own: Arc<Picture>) {
        let number = crate::reflex::presenting_frame();
        let generates = generated.len();
        let frame = Coming { generated, own, tick: crate::reflex::tick_time(number) };
        self.line.push(frame, self.sent, generates);
        // This is the title's present as the driver's latency mode takes it.
        // (Its frame number is not at hand when the pictures are shown.)
        crate::reflex::present_call_begin(number);
        crate::reflex::present_call_end(number);
        wake_pacer();
    }

    /// Nothing in the line is shown any more.
    fn let_go(&mut self) {
        CANCELED.fetch_add(self.line.clear().len() as u64, Relaxed);
    }

    /// The title's frame goes through the line with nothing generated to
    /// it, so that those before it are still shown, and at their times.
    /// False if the caller has to present it as it is: after a few of them
    /// (a menu, a load), or if there is nothing to put it into.
    fn pass_on(&mut self, host: &Host, shown: &crate::resource::HostTexture, over: &[Over], size: [u32; 2], format: DXGI_FORMAT) -> bool {
        self.passed_on = self.passed_on.saturating_add(1);
        let window = self.window;
        let own = if self.passed_on <= PASSED_ON { free_picture(window) } else { None };
        let Some(own) = own else {
            self.let_go();
            return false;
        };
        let ran = self.run(host, |list| {
            use crate::barriers::{ACCESS_COPY_SOURCE, ACCESS_SHADER_RESOURCE, bracket, record_textures};
            let (mut read, mut unread) = bracket(shown, if size == window.0 { ACCESS_COPY_SOURCE } else { ACCESS_SHADER_RESOURCE });
            for plane in over {
                let (there, from) = bracket(plane.0, ACCESS_SHADER_RESOURCE);
                read.extend(there);
                unread.extend(from);
            }
            record_textures(list, &read);
            let planes = over.iter().map(|plane| (&plane.0.texture, plane.1));
            // SAFETY: an open list of ours, a picture between lists, and the
            // title's textures bracketed to be read.
            unsafe { compose(host, list, own.texture(), (&shown.texture, size, format), window, planes, None) };
            crate::takes::window(list, own.texture(), D3D12_RESOURCE_STATE_PRESENT, crate::screen::Kind::Own, false);
            record_textures(list, &unread);
        });
        if !ran {
            self.let_go();
            return false;
        }
        if shown.rest().is_some() {
            self.retire(Box::new(shown.texture.clone()));
        }
        self.join(Vec::new(), own);
        true
    }

    /// What the thread that shows the pictures does next; the frames the
    /// card has made since the last look get their times first.
    fn next(&mut self) -> line::Next {
        if self.line.is_empty() {
            return line::Next::Nothing;
        }
        let done = self.reap().0;
        let now = Instant::now();
        DROPPED.fetch_add(self.line.look(now, done), Relaxed);
        self.line.next(now)
    }

    /// Shows the first frame's picture `which`, due at `due`.
    fn show_next(&mut self, host: &Host, which: line::Which, due: Instant) {
        let Some((frame, ready)) = self.line.first() else { return };
        let (kind, picture, tick) = match which {
            line::Which::Generated(idx) => (crate::screen::Kind::Generated, frame.generated.get(idx).cloned(), None),
            line::Which::Own => (crate::screen::Kind::Own, Some(frame.own.clone()), frame.tick),
        };
        let there = picture.as_ref().is_some_and(|picture| {
            crate::windowqueue::get().is_some_and(|queue| queue.show(host, &self.swap_chain, picture, false))
        });
        let called = if there {
            self.call_present(host, 0, |entered| crate::screen::Picture { kind, entered, ready, due: Some(due), tick })
        } else {
            Show::NotSubmitted
        };
        if let Some(picture) = &picture {
            called.told(picture.texture(), Some(due), ready);
        }
        let (at, hr) = match called {
            Show::Called { entered, hr, .. } => (entered, hr),
            Show::NotSubmitted => (Instant::now(), -1),
        };
        if hr != 0 {
            // (A status, as of a window that is covered, is no failure.)
            UNDELIVERED.fetch_add(1, Relaxed);
        }
        self.kept_failures = if hr < 0 { self.kept_failures.saturating_add(1) } else { 0 };
        if self.kept_failures >= FAILURES_TO_GIVE_UP {
            let generator = running().unwrap_or(Generator::Fsr);
            give_up(generator, format_args!("its pictures could not be shown {FAILURES_TO_GIVE_UP} times in a row ({called:?})"));
        }
        self.line.shown(which, at);
    }

    /// The next frame has none before it to generate from.
    fn cut(&mut self) {
        OBSERVED.clear();
        self.earlier = None;
        self.anew = true;
    }

    fn reset_cadence(&mut self) {
        self.cut();
        self.cadence = Cadence::default();
        self.kept_failures = 0;
    }

    fn real_only(&mut self, host: &Host, reason: &'static str) -> bool {
        tracing::trace!(reason, "FSR real frame only");
        self.cut();
        if let Some(at) = self.cadence.earliest_real() {
            wait_for_picture(at);
        }
        self.kept(host, false)
    }

    fn kept(&mut self, host: &Host, paired: bool) -> bool {
        // Paired pictures belong to an earlier frame, whether the pacer
        // delivers them or the title catches up during its next present.
        match deliver_kept(paired, || self.show(host, Shown::Kept, !paired)) {
            Show::Called { entered, hr, .. } => {
                self.cadence.kept = Some(entered);
                self.cadence.paired = paired && hr == 0;
                self.kept_failures = if hr < 0 { self.kept_failures.saturating_add(1) } else { 0 };
                if self.kept_failures >= FAILURES_TO_GIVE_UP {
                    give_up(Generator::Fsr, format_args!("repeated real Present failures ({hr})"));
                }
                if hr != 0 {
                    self.cut();
                    UNDELIVERED.fetch_add(1, Relaxed);
                    tracing::warn!(hr, "FSR real Present did not succeed, suppressing replay");
                }
                true
            }
            Show::NotSubmitted => {
                self.cut();
                if paired {
                    UNDELIVERED.fetch_add(1, Relaxed);
                    give_up(Generator::Fsr, format_args!("kept picture undelivered after retry"));
                }
                false
            }
        }
    }

    // Both claimants hold PRESENTING through the deadline and DXGI call.
    fn catch_up(&mut self, host: &Host) -> bool {
        let Some((_, due)) = self.waiting.pop_back() else { return false };
        let dropped = self.waiting.len() as u64;
        self.waiting.clear();
        if dropped > 0 {
            DROPPED.fetch_add(dropped, Relaxed);
        }
        self.reap();
        wake_pacer();
        wait_for_picture(due);
        LATE.fetch_add(1, Relaxed);
        tracing::trace!(?due, wake = ?Instant::now(), "FSR kept picture claimed by title");
        self.kept(host, true);
        true
    }

    /// Our pictures for a frame of this size and format, with `count`
    /// generated ones, and our copies for the planes `over` it.
    fn pictures_for(&mut self, size: [u32; 2], format: DXGI_FORMAT, count: usize, over: &[Over]) -> Option<Arc<Pictures>> {
        let key = (size[0], size[1], format.0);
        let (over_descs, over_for): (Vec<_>, Vec<_>) = over.iter().map(|plane| describe(&plane.0.texture)).unzip();
        if let Some(p) =
            self.pictures.as_ref().filter(|p| p.made_for == key && p.generated.len() == count && p.over_for == over_for)
        {
            return Some(p.clone());
        }
        // The pictures of other sizes go before these are made, once the
        // lists of ours that name them have run: else both are on the card
        // together (a change of resolution or of frame generation).
        // Bounded (`wait`); what has not run by then is kept still.
        if let Some(old) = self.pictures.take() {
            self.retire(Box::new(old));
            self.wait();
            self.reap();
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
        if let Some(old) = self.pictures.replace(made.clone()) {
            self.retire(Box::new(old));
        }
        Some(made)
    }
}

/// Makes `generator`'s context for `made`.
fn make_feature(made: Made, generator: Generator) -> Option<Feature> {
    let _zone = larp_tracy::zone!("frame generation: make the feature");
    let (picture, render) = (made.picture, made.render);
    if generator == Generator::Mvfg {
        return match crate::mvfg::Context::make([picture.0, picture.1], DXGI_FORMAT(picture.2), render) {
            Ok(context) => {
                FEATURES.fetch_add(1, Relaxed);
                tracing::info!(
                    picture = format_args!("{}x{} format {}", picture.0, picture.1, picture.2),
                    render = format_args!("{}x{}", render[0], render[1]),
                    "MVFG frame generation: context made"
                );
                Some(Feature { of: Of::Mvfg(context), made_for: made, generator })
            }
            Err(why) => {
                tracing::error!(
                    picture = format_args!("{}x{} format {}", picture.0, picture.1, picture.2),
                    render = format_args!("{}x{}", render[0], render[1]),
                    "MVFG frame generation: {why}; the title's frames are presented as they are"
                );
                None
            }
        };
    }
    // (What the context takes of the card is in no pool of the account:
    // the system's figures around its making say it.)
    let memory = |when| {
        if let Some(host) = crate::host::host() {
            host.log_video_memory(when);
        }
    };
    memory("right before the frame generation feature is made");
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
    Some(Feature { of: Of::Fsr(context), made_for: made, generator })
}

/// A plane the title lays over its picture (a title texture's host copy)
/// and the format it is read in.
pub(crate) type Over<'a> = (&'a crate::resource::HostTexture, DXGI_FORMAT);

/// `generator` goes off at the title's next present ([`switch`]) and stays
/// off: what failed would fail again.
fn give_up(generator: Generator, why: std::fmt::Arguments) {
    if GAVE_UP[generator.index()].set(why.to_string()).is_ok() {
        if running() == Some(generator) {
            RESERVED_EACH.store(0, Relaxed);
        }
        let after = if ASKED_GENERATOR.load(Relaxed) == 0 {
            "the other generator takes over where it can"
        } else {
            "the title's frames are presented as they are"
        };
        tracing::error!("{} frame generation is off for the rest of the run: {why}; {after}", generator.name());
    }
}

fn keep_inputs(boundary: bool, active: u32, shared: bool, requested: u32) -> bool {
    active != 0 || shared || (!boundary && requested != 0)
}

// A generator boundary invalidates unshared history even when another
// generator is requested. Idle cleanup must also respect a pending start.
fn invalidate_inputs(boundary: bool) {
    let mut pending = held(&PENDING);
    if keep_inputs(boundary, generated_each(), shared_inputs(), wanted().1) {
        return;
    }
    if !CAPTURE_DIRTY.swap(false, Acquire) && !boundary {
        return;
    }
    INPUT_EPOCH.fetch_add(1, Release);
    let old = std::mem::take(&mut *pending);
    PENDING_ANY.store(false, Relaxed);
    let submitted = held(&SUBMITTED).take();
    crate::framewarp::clear_view();
    TRIM.store(true, Release);
    drop(pending);
    drop((old, submitted));
}

fn trim_copies<T>(pool: &Mutex<Vec<Arc<T>>>, retry: &AtomicBool, idle: impl FnOnce() -> bool) {
    let mut pool = match pool.try_lock() {
        Ok(pool) => pool,
        Err(std::sync::TryLockError::WouldBlock) => return,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
    };
    if !idle() {
        return;
    }
    let detached: smallvec::SmallVec<[Arc<T>; COPY_SLOTS]> =
        pool.extract_if(.., |pair| Arc::strong_count(pair) == 1).collect();
    retry.store(!pool.is_empty(), Release);
    drop(pool);
    drop(detached);
}

fn clean_idle_inputs() {
    if generated_each() != 0 || shared_inputs() || wanted().1 != 0 {
        return;
    }
    if CAPTURE_DIRTY.load(Acquire) {
        invalidate_inputs(false);
    }
    if TRIM.load(Acquire) {
        let epoch = INPUT_EPOCH.load(Acquire);
        trim_copies(&COPIES, &TRIM, || {
            INPUT_EPOCH.load(Acquire) == epoch && !wants_inputs() && wanted().1 == 0
        });
    }
}

/// Releases stopped FSR state only after its last submitted list finishes.
fn drop_finished(presenting: &mut Option<Presenting>) {
    if presenting.as_mut().is_some_and(|p| p.reap().0 >= p.sent) {
        *presenting = None;
    }
}

fn wait_for_picture(at: Instant) {
    let remaining = at.saturating_duration_since(Instant::now());
    if !remaining.is_zero() {
        std::thread::sleep(remaining);
    }
}

fn deliver_kept(paired: bool, mut show: impl FnMut() -> Show) -> Show {
    let first = show();
    if paired && matches!(first, Show::NotSubmitted) { show() } else { first }
}

fn start_worker(
    slot: &OnceLock<Result<(), String>>,
    spawn: impl FnOnce() -> Result<(), String>,
) -> Result<(), &str> {
    slot.get_or_init(spawn).as_ref().map(|_| ()).map_err(String::as_str)
}

/// Takes up `wanted`, the generator and count asked for, at this present
/// of the title's where they are not the ones in use (the module's comment
/// says what each change does); the count in use after.
fn switch(
    presenting: &mut Option<Presenting>,
    host: &Host,
    swap_chain: &IDXGISwapChain3,
    window: Window,
    (generator, wanted): (Generator, u32),
) -> u32 {
    let current = generated_each();
    if wanted == current && (wanted == 0 || running() == Some(generator)) {
        return current;
    }
    if wanted == 0 {
        if let Some(p) = presenting.as_mut() {
            // Show the last frame's own picture before the caller presents this one.
            p.catch_up(host);
            p.let_go();
        }
        RESERVED_EACH.store(0, Relaxed);
        GENERATED_EACH.store(0, Relaxed);
        RUNNING.store(0, Relaxed);
        OBSERVED.clear();
        invalidate_inputs(true);
        tracing::info!("frame generation: off; the title's frames are presented as they are");
        return 0;
    }
    match presenting {
        Some(p) => {
            p.let_go();
            p.reset_cadence();
            p.failures = 0;
        }
        None => {
            let Some(made) = Presenting::new(Generator::Fsr, host, swap_chain, window) else {
                give_up(generator, format_args!("no fence"));
                return 0;
            };
            static PACER: OnceLock<Result<(), String>> = OnceLock::new();
            if let Err(reason) = start_worker(&PACER, || {
                let host = crate::host::host().ok_or("no gameplay host")?;
                std::thread::Builder::new().name("larp-frame-pacer".into())
                    .spawn(move || pacer(host)).map(|_| ()).map_err(|e| e.to_string())
            }) {
                give_up(generator, format_args!("pacer startup failed: {reason}"));
                return 0;
            }
            *presenting = Some(made);
        }
    }
    invalidate_inputs(true);
    GENERATED_EACH.store(wanted, Relaxed);
    RUNNING.store(generator.index() as u32 + 1, Relaxed);
    tracing::info!(
        generated_each = wanted,
        "{} frame generation: on, {wanted} generated to each frame of the title ({}x)",
        generator.name(),
        wanted + 1
    );
    wanted
}

fn selected((generator, count): (Generator, u32)) -> Option<Generator> {
    (count != 0).then_some(generator)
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
    hudless: Option<Arc<ID3D12Resource>>,
) -> bool {
    let arrival = Instant::now();
    crate::framewarp::finish_direct(host);
    *held(&SL_WARPED) = None;
    if crate::xefg::presents() {
        return false;
    }
    let target = wanted();
    let next = selected(target);
    // Resolve the old owner before starting another. Both inactive sides
    // keep draining even on the selected generator's zero-count route.
    if next != Some(Generator::Dlss) && running() == Some(Generator::Dlss) {
        streamline_off(next);
    }
    // The layer's own generators (FSR's and PascalVODKA's MVFG) share one
    // presenter: going from one to the other is `switch`'s, below; only
    // leaving both turns the running one off here.
    if !matches!(next, Some(Generator::Fsr | Generator::Mvfg)) {
        let mut fsr = held(&PRESENTING);
        if let Some(own @ (Generator::Fsr | Generator::Mvfg)) = running() {
            switch(&mut fsr, host, swap_chain, (window, format), (own, 0));
        }
        drop_finished(&mut fsr);
    }
    if next != Some(Generator::Dlss) {
        let mut dlss = held(&SL_SIDE);
        if let Some(side) = dlss.as_mut()
            && (!side.lists.is_empty() || !side.retiring.is_empty() || side.pictures.is_some()
                || side.stretched.is_some() || side.warp_field.is_some())
            && let Some(lists) = take_stopped_lists(side.reap(), side.sent, &mut side.lists)
        {
            side.release_images();
            drop(dlss);
            drop(lists);
        }
    }
    if next.is_none() {
        clean_idle_inputs();
        return false;
    }
    if target.0 == Generator::Dlss {
        return streamline_frame(host, swap_chain, shown, over, size, window, format, plain, target.1);
    }
    let mut presenting = held(&PRESENTING);
    tracing::trace!(?arrival, acquired = ?Instant::now(), "FSR title presenter lock");
    let _zone = larp_tracy::zone!("frame generation: present");
    let each = switch(&mut presenting, host, swap_chain, (window, format), target);
    if each == 0 {
        return false;
    }
    let generator = target.0;
    if crate::framewarp::active() {
        // FSR FG takes no distortion field, and this path records no warp.
        crate::framewarp::note(crate::framewarp::WarpState::BlockedByFg);
    }
    let Some(p) = presenting.as_mut() else { return false };
    let caught_up = p.catch_up(host);
    if !caught_up {
        p.reap();
    }
    let smooth = smooth();
    if p.smooth != smooth {
        p.let_go();
        p.reset_cadence();
        p.smooth = smooth;
    }
    if GAVE_UP[generator.index()].get().is_some() {
        p.let_go();
        return false;
    }
    if p.swap_chain != *swap_chain {
        p.swap_chain = swap_chain.clone();
        p.reset_cadence();
    }
    p.window = (window, format);
    TITLE_FRAMES.fetch_add(1, Relaxed);
    let focused = focused_window(swap_chain);
    let step = if smooth { p.line.arrived(arrival, focused) } else { p.cadence.arrive(arrival, focused) };
    let inputs = take_submitted();
    // Why this frame is presented as it is, if it is.
    let aside = |p: &mut Presenting, counter: &AtomicU64| {
        counter.fetch_add(1, Relaxed);
        p.cut();
        if smooth {
            return p.pass_on(host, shown, over, size, format);
        }
        if let Some(at) = p.cadence.earliest_real() {
            wait_for_picture(at);
        }
        p.cadence.paired = false;
        false
    };
    if plain && smooth {
        STEPPED_ASIDE.fetch_add(1, Relaxed);
        p.let_go();
        p.cut();
        return false;
    }
    if plain {
        return aside(p, &STEPPED_ASIDE);
    }
    let Some(step) = step else {
        tracing::trace!("FSR warm-up or discontinuity, presenting real frame");
        p.let_go();
        p.cut();
        return false;
    };
    let Some(inputs) = inputs else { return aside(p, &NO_INPUTS) };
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
        return aside(p, &NO_CAMERA);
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
        picture,
        render: inputs.render,
        flags: crate::fsrfg::flags(inputs.depth_inverted, inputs.vectors_jittered, inputs.vectors_at_output, format),
    };
    if p.refused == Some(wanted) {
        RESERVED_EACH.store(0, Relaxed);
        return aside(p, failed);
    }
    // A context of other sizes or of another generator goes before the next
    // is made, as the pictures do (`Presenting::pictures_for`).
    if p.feature.as_ref().is_some_and(|f| f.made_for != wanted || f.generator != generator) {
        if let Some(old) = p.feature.take() {
            p.retire(Box::new(old));
        }
        p.wait();
        p.reap();
    }
    // (Through the line the planes go over the pictures right away.)
    let Some(pictures) = p.pictures_for(size, format, each as usize, if smooth { &[] } else { over }) else {
        give_up(generator, format_args!("no textures for the generated frames"));
        return aside(p, failed);
    };
    let in_window = p.window;
    let into = if smooth {
        let gen_pics = (0..each as usize)
            .map(|_| free_picture(in_window))
            .collect::<Option<Vec<_>>>();
        gen_pics.zip(free_picture(in_window))
    } else {
        None
    };
    if smooth && into.is_none() {
        // The line is full, or the card's memory is full.
        return aside(p, &DROPPED);
    }
    let reset = p.anew
        || inputs.reset
        || p.earlier.is_none()
        || p.earlier.as_ref().is_some_and(|e| turned_too_far(e, &view, step));
    let mut feature = p.feature.clone().filter(|f| f.made_for == wanted && f.generator == generator);
    let mut made = None;
    // Why the generation failed, if it did.
    let mut failure: Option<String> = None;
    let swap_chain = p.swap_chain.as_raw();
    let frame_ms = step.as_secs_f32() * 1000.0;
    let ran = p.run(host, |list| {
        if feature.is_none() {
            made = Some(make_feature(wanted, generator).map(Arc::new));
            feature = made.clone().flatten();
        }
        // SAFETY: an open list of ours; the title's textures, read where
        // the layouts they have hold a copy's read or bracketed to where
        // one does (`crate::barriers::bracket`); our pictures and copies in
        // their states of rest, which they are left in.
        unsafe {
            let (mut read, mut unread) = crate::barriers::bracket(shown, crate::barriers::ACCESS_COPY_SOURCE);
            // Copied here, or drawn from at the end of the list.
            let mut drawn = Vec::new();
            for plane in over {
                let access = if into.is_some() { crate::barriers::ACCESS_SHADER_RESOURCE } else { crate::barriers::ACCESS_COPY_SOURCE };
                let (there, from) = crate::barriers::bracket(plane.0, access);
                read.extend(there);
                if into.is_some() { &mut drawn } else { &mut unread }.extend(from);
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
                match &feature.of {
                    Of::Fsr(context) => {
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
                        failure = context.generate(list, &frame).err();
                    }
                    Of::Mvfg(context) => {
                        // Separate interface planes already bypass interpolation. A
                        // single-plane composite instead needs the pre-HUD copy.
                        let bare = hudless.as_deref().filter(|_| over.is_empty());
                        if let Some(bare) = bare {
                            list.ResourceBarrier(&[transition(bare, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE)]);
                        }
                        let vectors_scale = mvfg_scale_override().unwrap_or(inputs.vectors_scale);
                        let frame = crate::mvfg::Frame {
                            depth: &inputs.copies.depth,
                            vectors: &inputs.copies.vectors,
                            picture: bare.unwrap_or(&pictures.kept),
                            outputs: &pictures.generated,
                            size,
                            format,
                            render: inputs.vectors_size,
                            vectors_scale,
                            planes: inputs.planes,
                            depth_inverted: inputs.depth_inverted,
                            reset,
                        };
                        failure = context.generate(list, &frame).err();
                        if let Some(bare) = bare {
                            if failure.is_none() {
                                failure = crate::mvfg::interface(list, &pictures.kept, bare, &pictures.generated, size, format).err();
                            }
                            list.ResourceBarrier(&[transition(bare, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COPY_DEST)]);
                        }
                    }
                }
                let to_show: Vec<_> = pictures
                    .generated
                    .iter()
                    .map(|g| transition(g, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, PICTURE_REST))
                    .collect();
                list.ResourceBarrier(&to_show);
            }
            list.ResourceBarrier(&[transition(&pictures.kept, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, PICTURE_REST)]);
            if let Some((gen_pics, own)) = &into {
                let put = |target: &Picture, source: &ID3D12Resource| {
                    let planes = over.iter().map(|plane| (&plane.0.texture, plane.1));
                    compose(host, list, target.texture(), (source, size, format), in_window, planes, None);
                };
                if feature.is_some() && failure.is_none() {
                    for (dst, src) in gen_pics.iter().zip(&pictures.generated) {
                        put(dst, src);
                    }
                }
                put(own, &pictures.kept);
                crate::barriers::record_textures(list, &drawn);
            }
            if crate::takes::armed() {
                let made = feature.is_some() && failure.is_none();
                crate::takes::generated(list, &crate::takes::Generation {
                    real: &pictures.kept,
                    bare: hudless.as_deref().filter(|_| generator == Generator::Mvfg && over.is_empty()),
                    made: pictures.generated.first().filter(|_| made),
                    windows: into.as_ref().and_then(|(gen_pics, own)| {
                        gen_pics.first().map(|g| [g.texture(), own.texture()])
                    }),
                    numbers: crate::takes::Making {
                        by: generator.name(),
                        reset,
                        render: if generator == Generator::Mvfg { inputs.vectors_size } else { inputs.render },
                        vectors_scale: inputs.vectors_scale,
                        planes: inputs.planes,
                        depth_inverted: inputs.depth_inverted,
                        format: format.0,
                        over: over.len(),
                    },
                });
            }
        }
    });
    // What the list names, until it has run.
    p.retire(Box::new((pictures.clone(), inputs.copies.clone(), feature.clone(), hudless)));
    // NR can release its output on the very next present. Its own fence
    // covers evaluation, while this list has a later, independent fence.
    if shown.rest().is_some() {
        p.retire(Box::new(shown.texture.clone()));
    }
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
        return aside(p, failed);
    }
    crate::tickhold::presented(crate::reflex::presenting_frame(), host.last_graphics_flight());
    if feature.is_none() || failure.is_some() {
        RESERVED_EACH.store(0, Relaxed);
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
        if let Some((_, own)) = into {
            p.cut();
            p.join(Vec::new(), own);
            return true;
        }
        return p.real_only(host, "generation failed");
    }
    RESERVED_EACH.store(each, Relaxed);
    p.failures = 0;
    p.anew = false;
    p.earlier = Some(view);
    RESETS.fetch_add(u64::from(reset), Relaxed);
    GENERATED[generator.index()].fetch_add(u64::from(each), Relaxed);
    let backend = if generator == Generator::Mvfg { Backend::Mvfg } else { Backend::Fsr };
    if let Some((gen_pics, own)) = into {
        p.passed_on = 0;
        OBSERVED.shown(backend, each + 1);
        p.join(gen_pics, own);
        return true;
    }
    p.waiting_tick = crate::reflex::tick_time(crate::reflex::presenting_frame());
    if !p.cadence.permit(Instant::now(), caught_up) {
        DROPPED.fetch_add(1, Relaxed);
        return p.real_only(host, if caught_up { "catch-up" } else { "spacing" });
    }
    let first = p.show(host, Shown::Generated(0), true);
    let previous = p.cadence.kept_due.filter(|_| p.cadence.paired);
    let Some(interval) = p.cadence.interval else {
        DROPPED.fetch_add(1, Relaxed);
        p.cut();
        return p.real_only(host, "no cadence interval");
    };
    let slice = interval / (each + 1);
    let Some(due_first) = first.due(slice * 2, previous) else {
        DROPPED.fetch_add(1, Relaxed);
        p.cut();
        return match first {
            Show::Called { hr, .. } if hr > 0 => {
                // Occlusion and other statuses are ambiguous. Do not replay.
                UNDELIVERED.fetch_add(1, Relaxed);
                true
            }
            _ => p.real_only(host, "generated picture rejected or unavailable"),
        };
    };
    if let Show::Called { returned, .. } = first {
        tracing::trace!(?due_first, ?returned, already_due = returned >= due_first, "FG kept deadline");
    }
    p.waiting.clear();
    for idx in 1..each as usize {
        p.waiting.push_back((Shown::Generated(idx), due_first + slice * (idx as u32 - 1)));
    }
    let kept_due = due_first + slice * (each.saturating_sub(1));
    p.waiting.push_back((Shown::Kept, kept_due));
    p.cadence.kept_due = Some(kept_due);
    // Before the pacer can take the kept picture and find its present failed.
    OBSERVED.shown(backend, each + 1);
    drop(presenting);
    WAITING.notify_one();
    true
}

/// DLSS, through Streamline: the frames generated to each of the title's
/// as last given to it (0: off); the camera of the last frame given to
/// DLSS-G; our lists (and the HUD-less picture) for the tags, which are not
/// shown by us and start no pacer.
static SL_EACH: AtomicU32 = AtomicU32::new(0);
static SL_EARLIER: Mutex<Option<SlHistory>> = Mutex::new(None);

struct SlHistory {
    view: View,
    formats: crate::streamline::DlssgFormats,
    at: Instant,
    usual: Option<Duration>,
}

// Adapted from larp-more-better v0.8.0 (b72e757d06, GPL-3.0-or-later).
// Either limit can break continuity. Reseed after a hitch so a sustained
// frame-rate change cannot keep tripping the old relative threshold.
fn history_gap(usual: &mut Option<Duration>, interval: Duration) -> bool {
    if interval > Duration::from_millis(100) || usual.is_some_and(|step| interval > step * 3) {
        *usual = None;
        return true;
    }
    if !interval.is_zero() {
        *usual = Some(usual.map_or(interval, |step| (step * 7 + interval) / 8));
    }
    false
}

static SL_SIDE: Mutex<Option<Presenting>> = Mutex::new(None);

// The presentation thread keeps the last eight valid Streamline counts, one
// per byte. F10 can read a single snapshot without another SDK call or lock.
static SL_PRESENTS: AtomicU64 = AtomicU64::new(0);

// Streamline reports the preceding present. Clear the old history on a
// reset and discard the reset present itself when its count arrives.
fn continuous_interval(skip_previous: &AtomicBool, reset: bool) -> bool {
    !skip_previous.swap(reset, Relaxed) && !reset
}

fn recent_presents(previous: u64, continuous: bool, state: Option<(u32, u32, u32)>) -> u64 {
    match state {
        Some((0, n @ 1..=255, _)) if continuous => (previous << 8) | u64::from(n),
        _ => 0,
    }
}

// A reset can discard the preceding present without invalidating the
// enabled feature. Only the SDK status determines its reserve.
fn streamline_reserve(active: u32, state: Option<(u32, u32, u32)>) -> u32 {
    if matches!(state, Some((0, _, _))) { active } else { 0 }
}

/// Takes in `state`, what Streamline says of the preceding present, with
/// `active` frames asked for to each of the title's. Only a `continuous`
/// reading that shows generated frames counts as generating.
fn note_streamline(active: u32, continuous: bool, state: Option<(u32, u32, u32)>) {
    RESERVED_EACH.store(streamline_reserve(active, state), Relaxed);
    let history = recent_presents(SL_PRESENTS.load(Relaxed), continuous, state);
    SL_PRESENTS.store(history, Relaxed);
    let presented = (history & 0xff) as u32;
    OBSERVED.shown(Backend::Dlss, presented.min(active + 1));
}

/// A pause invalidates the observed rate, but Streamline retains its resources.
/// Keep the last healthy reserve for the first frame back from a menu.
fn pause_streamline() {
    SL_PRESENTS.store(0, Relaxed);
    OBSERVED.clear();
}

fn forget_streamline() {
    RESERVED_EACH.store(0, Relaxed);
    pause_streamline();
}

/// Counts are generated frames. Streamline's observations include the real
/// frame too. None means the requested mode hasn't taken effect yet.
fn dlss_status(asked: u32, most: u32, recent: Option<u64>) -> String {
    let configured = asked.min(most) + 1;
    let mut said = match recent {
        None => "DLSS: taken at the title's next present.".to_owned(),
        Some(0) => format!("DLSS {configured}x configured, waiting for samples."),
        Some(history) => {
            let counts = history.to_ne_bytes();
            let samples = counts.iter().filter(|&&n| n != 0).count();
            let shown: u32 = counts.into_iter().map(u32::from).sum();
            let average = f64::from(shown) / samples as f64;
            format!("DLSS {configured}x configured, recent average {average:.1}x.")
        }
    };
    if asked > most {
        said.push_str(&format!(" {}x requested, cap {}x.", asked + 1, most + 1));
    }
    said
}

/// A paused frame keeps DLSS-G selected. Switching generators or disabling
/// generation ends its ownership, even if the last frame was paused.
fn retain_when_off(next: Option<Generator>) -> bool {
    next == Some(Generator::Dlss)
}

/// Leave DLSS-G and ask Streamline to release its resources.
fn streamline_off(next: Option<Generator>) {
    crate::streamline::dlssg(None, 1, retain_when_off(next));
    forget_streamline();
    SL_EACH.store(0, Relaxed);
    GENERATED_EACH.store(0, Relaxed);
    RUNNING.store(0, Relaxed);
    invalidate_inputs(true);
    *held(&SL_EARLIER) = None;
    tracing::info!("DLSS frame generation: off; the title's frames are presented as they are");
}

/// The HUD-less picture for Streamline where the title's picture is
/// stretched to the window: a render target of the window's size and
/// format, in [`PICTURE_REST`] between uses, made again when either changes.
fn sl_stretched(side: &mut Presenting, window: [u32; 2], format: DXGI_FORMAT) -> Option<ID3D12Resource> {
    let made = &mut side.stretched;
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

// A field describes this frame's warp only. An unsuccessful warp can still
// have recorded GPU work, but its output must never reach either picture.
fn use_warped_picture(path: Option<crate::framewarp::WarpPath>, warped: bool, recorded: bool) -> bool {
    use crate::framewarp::WarpPath;
    warped && match path {
        Some(WarpPath::FrameGeneration) => true,
        Some(WarpPath::RotationField) => recorded,
        _ => false,
    }
}

/// The title presents a frame with DLSS chosen, `count` frames to be
/// generated to each. Its camera and inputs are given to Streamline
/// for the present the caller then makes as it always does (false: the
/// caller presents), which Streamline turns into the generated frames and
/// this one, each shown at its time. A frame without inputs (a menu, the
/// loading screen, one read back at once) has DLSS-G off for its present.
#[allow(clippy::too_many_arguments)]
fn streamline_frame(
    host: &Host,
    swap_chain: &IDXGISwapChain3,
    shown: &crate::resource::HostTexture,
    over: &[Over],
    size: [u32; 2],
    window: [u32; 2],
    format: DXGI_FORMAT,
    plain: bool,
    count: u32,
) -> bool {
    let _zone = larp_tracy::zone!("frame generation: Streamline's inputs");
    if running() != Some(Generator::Dlss) {
        invalidate_inputs(true);
    }
    debug_assert_ne!(count, 0);
    let changed = count != SL_EACH.load(Relaxed);
    if changed {
        // A multiplier change can land while paused. Keep the last healthy
        // reserve until the SDK reports the new count or generation stops.
        pause_streamline();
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
    TITLE_FRAMES.fetch_add(1, Relaxed);
    let inputs = take_submitted();
    let frame = crate::reflex::presenting_frame();
    let mut earlier = held(&SL_EARLIER);
    let mut side = held(&SL_SIDE);
    if let Some(p) = side.as_mut() {
        p.reap();
    }
    static SL_WAS_ON: AtomicBool = AtomicBool::new(false);
    let off = |earlier: &mut Option<SlHistory>, counter: &AtomicU64, reason: &'static str| {
        counter.fetch_add(1, Relaxed);
        pause_streamline();
        *earlier = None;
        if SL_WAS_ON.swap(false, Relaxed) {
            tracing::info!(reason, "DLSS frame generation: paused for frame");
        }
        crate::streamline::dlssg(None, count, retain_when_off(Some(Generator::Dlss)));
        false
    };
    let failed = |earlier: &mut Option<SlHistory>, reason| {
        RESERVED_EACH.store(0, Relaxed);
        off(earlier, &FAILED[Generator::Dlss.index()], reason)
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
        return failed(&mut earlier, "no_reflex");
    }
    // Track window focus so Alt-Tabbing never permanently exhausts SL_STUCK_TRIES
    // and regaining focus immediately re-arms Streamline DLSS-G.
    let focused = focused_window(swap_chain);
    static WAS_FOCUSED: AtomicBool = AtomicBool::new(true);
    let focus_regained = focused && !WAS_FOCUSED.swap(true, Relaxed);
    if !focused {
        WAS_FOCUSED.store(false, Relaxed);
    }
    if focus_regained {
        *earlier = None;
    }
    let [right, up, forward, position] = view.axes();
    let scale = |v: f32| if v == 0.0 { 1.0 } else { v };
    let mut constants = crate::streamline::Constants::default();
    constants.view_to_clip = single(&view.to_clip);
    constants.clip_to_view = single(&view.from_clip);
    // Both the copied and stretched HUD-less pictures use the swap-chain
    // format. The copy descriptions are ordered depth, then motion vectors.
    let [depth, vectors] = &inputs.copies.made_for;
    let formats = crate::streamline::normalize_dlssg_formats(format, vectors.Format, depth.Format);
    let at = Instant::now();
    let mut usual = None;
    let previous = earlier.as_ref().filter(|old| {
        if old.formats != formats || inputs.reset {
            return false;
        }
        usual = old.usual;
        !history_gap(&mut usual, at.saturating_duration_since(old.at))
    });
    let reset = view.set_history(&mut constants, previous.map(|old| &old.view), inputs.reset);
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
    constants.motion_vectors_jittered = u8::from(inputs.vectors_jittered);
    if !crate::streamline::set_constants(frame, &constants) {
        return failed(&mut earlier, "set_constants");
    }
    if side.is_none() {
        *side = Presenting::new(Generator::Dlss, host, swap_chain, (window, format));
    }
    let Some(p) = side.as_mut() else { return failed(&mut earlier, "presenting_new") };
    // The HUD-less colour, at the back buffer's size: the title's picture
    // before its interface planes and our panel go over it (a copy where it
    // has the window's size, drawn stretched where not). With it DLSS-G
    // leaves the interface and the panel out of what it moves.
    let hudless: Option<ID3D12Resource> = if size == window {
        p.pictures_for(size, format, 0, &[]).map(|pictures| pictures.kept.clone())
    } else {
        sl_stretched(p, window, format)
    };
    let stretch = size != window;
    let has_ui_plane = !over.is_empty();
    let mut tagged = false;
    let mut warped_for_present: Option<ID3D12Resource> = None;
    let path = crate::framewarp::generation_path(has_ui_plane, p.field_refused);
    if crate::framewarp::active() {
        // Say why no warp is recorded under DLSS-G; a recorded one says its own.
        use crate::framewarp::{WarpState, note};
        if !has_ui_plane {
            note(WarpState::NoUiPlane);
        } else if hudless.is_some() && stretch {
            note(WarpState::Stretched);
        } else if path.is_none() {
            note(if p.field_refused { WarpState::FieldRefused } else { WarpState::BlockedByFg });
        }
    }
    let mut work = crate::framewarp::WarpWork::default();
    let mut field = p.warp_field.take();
    let mut field_recorded = false;
    let mut field_failed = false;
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
                    crate::planes::record(host, list, kept, window, format, &shown.texture, format, crate::planes::Layer::Scene);
                    list.ResourceBarrier(&[transition(kept, D3D12_RESOURCE_STATE_RENDER_TARGET, PICTURE_REST)]);
                    crate::barriers::record_textures(list, &unread);
                } else {
                    let target = path.and_then(|path| {
                        let fw_in = crate::framewarp::WarpFrameInputs {
                            depth: inputs.copies.depth.clone(),
                            depth_size: inputs.render,
                            depth_inverted: inputs.depth_inverted,
                            reset,
                            view,
                            consumed: inputs.consumed,
                        };
                        crate::framewarp::record_warp(
                            host,
                            list,
                            shown,
                            window,
                            format,
                            &fw_in,
                            path,
                            &mut work,
                        )
                    });
                    // After the first warp explicitly write a zero field on
                    // still frames. Never recycle the preceding rotation.
                    if path == Some(crate::framewarp::WarpPath::RotationField) && (target.is_some() || field.is_some()) {
                        match crate::framewarp::field::Field::ensure(&mut field, &host.device, window) {
                            Ok(()) => {
                                field_recorded = field.as_ref().is_some_and(|f| {
                                    f.record(list, &view, &target.unwrap_or(view), constants.mvec_scale)
                                });
                                field_failed = !field_recorded;
                            }
                            Err(error) => {
                                tracing::warn!(%error, "frame warp: could not create the DLSS-G distortion field");
                                field_failed = true;
                            }
                        }
                    }
                    let fw_src = work.output.as_ref().filter(|_| use_warped_picture(path, target.is_some(), field_recorded));
                    let (read, unread) = if fw_src.is_none() {
                        crate::barriers::bracket(shown, crate::barriers::ACCESS_COPY_SOURCE)
                    } else {
                        Default::default()
                    };
                    crate::barriers::record_textures(list, &read);
                    list.ResourceBarrier(&[transition(kept, PICTURE_REST, D3D12_RESOURCE_STATE_COPY_DEST)]);
                    list.CopyResource(kept, fw_src.unwrap_or(&shown.texture));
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
            field.as_ref().filter(|_| field_recorded).map(|f| crate::streamline::Tag {
                texture: &f.texture,
                state: crate::framewarp::field::REST.0 as u32,
                extent: extent(f.size[0], f.size[1]),
            }),
        );
    });
    work.bind_private(&p.fence, p.sent, ran);
    let has_hudless = hudless.is_some();
    p.retire(Box::new((hudless, inputs.copies.clone())));
    // NR can release its output on the very next present. Its own fence
    // covers evaluation, while this list has a later, independent fence.
    if shown.rest().is_some() {
        p.retire(Box::new(shown.texture.clone()));
    }
    if work.output.is_some() || field_recorded {
        p.retire(Box::new((work, field.as_ref().filter(|_| field_recorded).cloned())));
    }
    if field_failed || (field_recorded && !tagged) {
        p.field_refused = true;
        crate::framewarp::note(crate::framewarp::WarpState::FieldRefused);
        tracing::warn!("frame warp: distortion field unavailable, leaving DLSS-G unwarped until resize");
    } else if crate::framewarp::active() {
        p.warp_field = field;
    }
    if !ran || !tagged {
        *held(&SL_WARPED) = None;
        return failed(&mut earlier, "tag_failed");
    }
    *held(&SL_WARPED) = warped_for_present;
    static REARM_GRACE: AtomicU32 = AtomicU32::new(0);
    const POST_REARM_GRACE: u32 = 5;
    static SKIP_PREVIOUS: AtomicBool = AtomicBool::new(false);
    let continuous = continuous_interval(&SKIP_PREVIOUS, reset);
    let rearm = |requested, grace| {
        pause_streamline();
        SKIP_PREVIOUS.store(true, Relaxed);
        let result = crate::streamline::dlssg_rearm(requested);
        if let Some(actual) = result {
            SL_EACH.store(actual, Relaxed);
            GENERATED_EACH.store(actual, Relaxed);
        } else {
            RESERVED_EACH.store(0, Relaxed);
        }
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
        let Some(active) = crate::streamline::dlssg(Some(formats), count, true) else {
            return failed(&mut earlier, "dlssg_on_failed");
        };
        active
    };
    SL_WAS_ON.store(true, Relaxed);
    if active_count != count {
        SL_EACH.store(active_count, Relaxed);
        GENERATED_EACH.store(active_count, Relaxed);
    }
    let continuous = continuous && focused && !changed && active_count == count;
    *earlier = Some(SlHistory { view, formats, at, usual });
    RESETS.fetch_add(u64::from(reset), Relaxed);
    GENERATED[Generator::Dlss.index()].fetch_add(u64::from(active_count), Relaxed);
    // How DLSS-G stands (as of the last present), each frame: a change of
    // status is said at once, the rest every ten seconds or so. As Darner
    // does: on, asked for 2 or more, yet showing one frame a present for
    // SL_STUCK_AFTER presents in a row, it is switched off (on again at the
    // next frame), at most SL_STUCK_TRIES times until it shows more again.
    let state = crate::streamline::dlssg_state();
    // This reading covers the preceding interval. Exclude transitions and
    // record it before F9 applies its post-rearm grace estimate.
    note_streamline(active_count, continuous, state);
    let (status, presented) = if let Some((status, presented, most)) = state {
        // The panel's shown rate (F9) counts only the frames Streamline actually
        // generated. Allow a brief post-rearm grace window (5 presents) so
        // Alt-Tab recovery does not flicker to 1x, but never fabricate generated
        // frames when DLSS-G has genuinely stopped (#157) or when the preceding
        // swap-chain Present was not accepted (e.g. DXGI_STATUS_OCCLUDED).
        let grace = REARM_GRACE.fetch_update(Relaxed, Relaxed, |n| Some(n.saturating_sub(1))).unwrap_or(0);
        if presented >= 2 {
            REARM_GRACE.store(0, Relaxed);
        }
        let extra = shown_extra(
            crate::host::last_present_accepted(),
            status,
            presented,
            focused,
            grace,
            active_count,
        );
        crate::overlay::perf::presented_more(u64::from(extra));
        // What the menu offers and a count asked for is held to (monotonic: a
        // transient 1 on resume never downgrades an offered 4x).
        raise_most(&DLSS_MOST, most);
        if presented >= 2 {
            DLSS_MOST_SETTLED.store(true, Relaxed);
        }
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
                hudless = has_hudless,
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
    // Host presenter -> PRESENTING (exclude pacer) -> SL_SIDE. Neither
    // sent value may move until the two-owner transaction is committed.
    {
        let mut fsr = held(&PRESENTING);
        let mut dlss = held(&SL_SIDE);
        let owners = [fsr.as_ref(), dlss.as_ref()];
        let sent = owners.map(|p| p.map_or(0, |p| p.sent));
        let start = Instant::now();
        let deadline = start.checked_add(Duration::from_secs(2)).unwrap_or(start);
        let done = match preflight(sent, deadline, Instant::now,
            || owners.map(|p| p.map_or(0, Presenting::observe)), std::thread::sleep) {
            Ok(done) => done,
            Err(ResizeError::Removed(i)) => crate::host::fail_hr(DXGI_ERROR_DEVICE_REMOVED, format_args!(
                "{} resize: device removed, sent {}, observed {}", ["FSR", "DLSS"][i], sent[i], u64::MAX)),
            Err(ResizeError::TimedOut(values)) => crate::host::fail(format_args!(
                "frame generation resize timed out after 2 s: FSR/DLSS sent {sent:?}, observed {values:?}")),
        };
        // The host settled its own copy lists before entering this hook. The
        // window's queue may still show what they or ours made.
        if crate::windowqueue::get().is_some_and(|queue| !queue.settle()) {
            crate::host::fail(format_args!("frame generation resize: the window's queue did not finish in 2 s"));
        }
        // (The pacer may have drawn into a buffer since the caller did this.)
        crate::host::invalidate_target_views();
        crate::framewarp::discard_timing();
        if let Some(p) = fsr.as_mut() { p.resize_ready(done[0]); }
        if let Some(p) = dlss.as_mut() { p.resize_ready(done[1]); }
        if let Some(queue) = crate::windowqueue::get() {
            queue.forget();
        }
    }
    *held(&SL_WARPED) = None;
    *held(&SL_EARLIER) = None;
    // Clear observed rates for all generators, including XeSS, while keeping
    // the last healthy reserve across the resize.
    pause_streamline();
    crate::framewarp::clear_field_refused();
    if crate::streamline::active() && SL_EACH.load(Relaxed) != 0 {
        crate::streamline::resizing();
    }
}

const DEFAULT_FG_SPIN_US: u64 = 750;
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

// The single process-lifetime worker parks on WAITING while idle. A title
// catch-up or resize can also invalidate a timed wait while it is unlocked.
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
    /// Set by the card's fence ([`PacerTimer::wait_for`]).
    card: OwnedHandle,
}

impl PacerTimer {
    fn new() -> Option<Self> {
        use windows_sys::Win32::System::Threading::*;
        // SAFETY: unnamed auto-reset objects, each fresh handle owned once.
        unsafe {
            let raw = CreateWaitableTimerExW(
                std::ptr::null(), std::ptr::null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_MODIFY_STATE | SYNCHRONIZATION_SYNCHRONIZE,
            );
            if raw.is_null() { return None; }
            let timer = OwnedHandle::from_raw_handle(raw);
            let event = || {
                let raw = CreateEventW(std::ptr::null(), 0, 0, std::ptr::null());
                (!raw.is_null()).then(|| OwnedHandle::from_raw_handle(raw))
            };
            Some(Self { timer, wake: event()?, card: event()? })
        }
    }

    fn wake(&self) {
        // SAFETY: the owned event stays live for the call. Auto-reset also
        // covers a wake between dropping PRESENTING and entering the wait.
        unsafe { windows_sys::Win32::System::Threading::SetEvent(self.wake.as_raw_handle()) };
    }

    // Return to the locked predicate on either signal. On failure fall back
    // to the condition variable, including a guard against a stalled timer.
    fn wait_until(&self, at: Instant) -> bool {
        use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
        use windows_sys::Win32::System::Threading::{SetWaitableTimer, WaitForMultipleObjects};
        let handles = [self.timer.as_raw_handle(), self.wake.as_raw_handle()];
        let left = at.saturating_duration_since(Instant::now());
        if left.is_zero() { return true; }
        let ticks = -(left.as_nanos().div_ceil(100) as i64);
        let timeout = left.as_millis() as u32 + 50;
        // SAFETY: deadlines are bounded by the 100 ms cadence cutoff. Both
        // handles outlive the synchronous wait and only the pacer arms it.
        unsafe {
            if SetWaitableTimer(handles[0], &ticks, 0, None, std::ptr::null(), 0) == 0 {
                return false;
            }
            let result = WaitForMultipleObjects(2, handles.as_ptr(), 0, timeout);
            result == WAIT_OBJECT_0 || result == WAIT_OBJECT_0 + 1
        }
    }
}

impl PacerTimer {
    /// Until `until`, until the card has passed `card`'s value on its
    /// fence, or until woken: whichever is first, and a tenth of a second at
    /// most. `told` is the fence and value the event was last given to. False
    /// if it could not wait.
    fn wait_for(&self, card: Option<&(ID3D12Fence, u64)>, until: Option<Instant>, told: &mut (usize, u64)) -> bool {
        use windows_sys::Win32::Foundation::{WAIT_FAILED, WAIT_TIMEOUT};
        use windows_sys::Win32::System::Threading::{SetWaitableTimer, WaitForMultipleObjects};
        if let Some((fence, value)) = card {
            let this = (fence.as_raw() as usize, *value);
            if *told != this {
                // SAFETY: a live fence, and an event that lives as long as the process.
                if unsafe { fence.SetEventOnCompletion(*value, HANDLE(self.card.as_raw_handle())) }.is_err() {
                    return false;
                }
                *told = this;
            }
        }
        // (The timer last: only waited for when there is a time.)
        let handles = [self.wake.as_raw_handle(), self.card.as_raw_handle(), self.timer.as_raw_handle()];
        // SAFETY: handles of ours that outlive the wait; only the pacer
        // arms the timer.
        let result = unsafe {
            if let Some(until) = until {
                let left = until.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return true;
                }
                let ticks = -(left.as_nanos().div_ceil(100) as i64);
                if SetWaitableTimer(handles[2], &ticks, 0, None, std::ptr::null(), 0) == 0 {
                    return false;
                }
            }
            WaitForMultipleObjects(2 + u32::from(until.is_some()), handles.as_ptr(), 0, 100)
        };
        if result == WAIT_TIMEOUT {
            // The event may have been taken for an earlier value.
            *told = (0, 0);
        }
        result != WAIT_FAILED
    }
}

/// The thread that shows the pictures that wait, each at its time.
fn pacer(host: &'static Host) {
    crate::host::frame_thread();
    // SAFETY: only adjust this worker's priority.
    unsafe {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST};
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    }
    let mut timer = PACER_TIMER.get_or_init(PacerTimer::new).as_ref();
    let spin = fg_spin_margin();
    let mut told = (0, 0);
    let mut presenting = held(&PRESENTING);
    loop {
        if let Some(p) = presenting.as_mut().filter(|p| !p.line.is_empty()) {
            match p.next() {
                line::Next::Nothing => {}
                line::Next::Show(which, due) => {
                    let _zone = larp_tracy::zone!("frame generation: show a picture of the line");
                    p.show_next(host, which, due);
                }
                line::Next::Wait { card, until } => {
                    let card = card.map(|value| (p.fence.clone(), value));
                    if let Some(clock) = timer {
                        drop(presenting);
                        if !clock.wait_for(card.as_ref(), until, &mut told) {
                            timer = None;
                        }
                        presenting = held(&PRESENTING);
                    } else {
                        let step = Duration::from_millis(1);
                        presenting = WAITING.wait_timeout(presenting, step).unwrap_or_else(|e| e.into_inner()).0;
                    }
                }
            }
            continue;
        }
        let Some((shown_kind, at)) = presenting.as_ref().and_then(|p| p.waiting.front().copied()) else {
            presenting = WAITING.wait(presenting).unwrap_or_else(|e| e.into_inner());
            continue;
        };
        let now = Instant::now();
        if now < at {
            let sleep = (at - now).saturating_sub(spin);
            if sleep.is_zero() {
                // Instant uses QPC on Windows. Never spin with the owner lock.
                drop(presenting);
                while Instant::now() < at {
                    std::hint::spin_loop();
                }
            } else if let Some(clock) = timer {
                drop(presenting);
                if !clock.wait_until(now + sleep) {
                    timer = None;
                }
            } else {
                presenting = WAITING.wait_timeout(presenting, sleep).unwrap_or_else(|e| e.into_inner()).0;
                continue;
            }
            presenting = held(&PRESENTING);
            continue;
        }
        if let Some(p) = presenting.as_mut() {
            let _zone = larp_tracy::zone!("frame generation: show a waiting picture");
            p.reap();
            let _ = p.waiting.pop_front();
            match shown_kind {
                Shown::Kept => {
                    tracing::trace!(due = ?at, late_us = (now - at).as_micros() as u64, "FG worker kept picture");
                    p.kept(host, true);
                }
                Shown::Generated(idx) => {
                    tracing::trace!(idx, due = ?at, "FG worker extra generated picture");
                    let _ = p.show(host, Shown::Generated(idx), false);
                }
            }
        }
    }
}

/// The report's line (diagnostics builds): what was counted since the last;
/// inactive owners remain visible until their outstanding work drains.
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let seconds = held(&LAST).replace(Instant::now()).map_or(0.0, |last| last.elapsed().as_secs_f64());
    // Telemetry observes only. Never poll fences or wait behind a presenter.
    let outstanding = |side: &Mutex<Option<Presenting>>| {
        side.try_lock().ok().map(|p| p.as_ref().map_or(0, |p| p.retiring.len()))
    };
    let fsr_holds = outstanding(&PRESENTING);
    let dlss_holds = outstanding(&SL_SIDE);
    if generated_each() == 0 && TITLE_FRAMES.load(Relaxed) == 0
        && fsr_holds == Some(0) && dlss_holds == Some(0)
        && [&ATTEMPTS, &CANCELED, &UNDELIVERED].iter().all(|n| n.load(Relaxed) == 0)
    {
        return;
    }
    let take = |v: &AtomicU64| v.swap(0, Relaxed) as f64;
    let per_second = |v: f64| if seconds > 0.0 { v / seconds } else { 0.0 };
    let [dlss, fsr, mvfg] = Generator::BOTH.map(|g| g.index());
    let (presented, title) = (take(&PRESENTED), take(&TITLE_FRAMES));
    tracing::debug!(?fsr_holds, ?dlss_holds, attempts = take(&ATTEMPTS), successes = presented,
        generated_successes = take(&GENERATED_PRESENTED), statuses = take(&STATUS),
        errors = take(&ERRORS), resize_canceled = take(&CANCELED), undelivered = take(&UNDELIVERED),
        "FSR presentation outcomes");
    tracing::debug!(
        "  frame generation {}: per second {:.1} frames generated by DLSS, {:.1} by FSR and {:.1} by \
         MVFG, {:.1} presented by it, {:.1} of the title's frames; per frame of the title {:.2} input \
         copies, {:.2} presented as they are for no submitted dispatch, {:.2} for no camera, {:.2} read \
         back at once, {:.2} failed with DLSS, {:.2} with FSR and {:.2} with MVFG (generation, feature \
         or list), {:.2} resets, {:.2} of its own pictures shown late (the next frame was there), {:.2} \
         generated pictures let go; {} inputs of lists never submitted; since the start {} FSR contexts \
         made, {} input copy pairs",
        match (running(), generated_each()) {
            (Some(generator), n) if n != 0 => format!("{} {}x", generator.name(), n + 1),
            _ => "off".to_owned(),
        },
        per_second(take(&GENERATED[dlss])),
        per_second(take(&GENERATED[fsr])),
        per_second(take(&GENERATED[mvfg])),
        per_second(presented),
        per_second(title),
        take(&COPIED) / frames,
        take(&NO_INPUTS) / frames,
        take(&NO_CAMERA) / frames,
        take(&STEPPED_ASIDE) / frames,
        take(&FAILED[dlss]) / frames,
        take(&FAILED[fsr]) / frames,
        take(&FAILED[mvfg]) / frames,
        take(&RESETS) / frames,
        take(&LATE) / frames,
        take(&DROPPED) / frames,
        UNSUBMITTED.swap(0, Relaxed),
        FEATURES.load(Relaxed),
        COPIES_MADE.load(Relaxed),
    );
}

#[cfg(test)]
mod tests {
    #[test]
    fn turn_threshold_rate_scales_with_frame_time_and_caps_cuts() {
        use super::{Duration, TURN_RESET_RATE_CAP_DEG, turn_threshold_degrees};
        let ms = Duration::from_millis;
        // Without a rate the per-frame limit stands.
        assert_eq!(turn_threshold_degrees(8.0, 0.0, ms(56)), 8.0);
        // 400 deg/s: 13.2 degrees at 30 fps, 22.4 at 18 fps.
        assert!((turn_threshold_degrees(8.0, 400.0, ms(33)) - 13.2).abs() < 0.05);
        assert!((turn_threshold_degrees(8.0, 400.0, ms(56)) - 22.4).abs() < 0.05);
        // A hitch is capped, so a cut still resets.
        assert_eq!(turn_threshold_degrees(8.0, 400.0, ms(200)), TURN_RESET_RATE_CAP_DEG);
        // The per-frame limit is the floor at a high rate, and with no step.
        assert_eq!(turn_threshold_degrees(8.0, 400.0, ms(8)), 8.0);
        assert_eq!(turn_threshold_degrees(8.0, 400.0, Duration::ZERO), 8.0);
    }

    #[test]
    fn mvfg_needs_no_burst_room() {
        use super::{Generator, burst_of};
        assert_eq!(burst_of(Some(Generator::Mvfg), 1), 0);
        assert_eq!(burst_of(Some(Generator::Fsr), 1), 1);
        assert_eq!(burst_of(Some(Generator::Dlss), 3), 3);
        assert_eq!(burst_of(None, 2), 2, "asked for, not running yet");
    }

    #[test]
    fn only_pausing_dlss_keeps_streamline_resources() {
        use super::{Generator, retain_when_off};
        assert!(retain_when_off(Some(Generator::Dlss)));
        assert!(!retain_when_off(Some(Generator::Fsr)));
        assert!(!retain_when_off(None));
    }

    use super::{Arc, AtomicBool, COPY_SLOTS, CopySlot, continuous_interval, copy_slot, dlss_status, recent_presents};

    #[test]
    fn frame_generation_takes_only_finite_jitter_and_scale() {
        use super::{finite_jitter, finite_scale};
        assert_eq!(finite_jitter([0.25, -0.5]), [0.25, -0.5]);
        assert_eq!(finite_jitter([f32::NAN, f32::INFINITY]), [0.0, 0.0]);
        assert_eq!(finite_scale([-1280.0, 720.0]), [-1280.0, 720.0]);
        assert_eq!(finite_scale([0.0, f32::NAN]), [1.0, 1.0]);
    }

    #[test]
    fn stopped_dlss_lists_wait_for_the_last_signal() {
        use super::{completion, take_stopped_lists};
        let mut lists = vec![Arc::new(1), Arc::new(2)];
        let refs = [Arc::downgrade(&lists[0]), Arc::downgrade(&lists[1])];
        for value in [0, 1, u64::MAX] {
            assert!(completion(value).and_then(|done| take_stopped_lists(done, 2, &mut lists)).is_none());
            assert_eq!(lists.len(), 2);
        }
        let detached = take_stopped_lists(completion(2).unwrap(), 2, &mut lists).unwrap();
        assert!(lists.is_empty());
        assert!(refs.iter().all(|r| r.upgrade().is_some()));
        drop(detached);
        assert!(refs.iter().all(|r| r.upgrade().is_none()));
    }

    #[test]
    fn resize_requires_both_owners_before_any_commit() {
        use super::{Finished, ResizeError, preflight, retire_completed};
        use std::time::{Instant, Duration};
        let now = Instant::now();
        for (sent, seen, error) in [
            ([7, 7], [7, 6], ResizeError::TimedOut([7, 6])),
            ([7, 7], [6, 7], ResizeError::TimedOut([6, 7])),
            ([7, 7], [u64::MAX, 6], ResizeError::Removed(0)),
            ([7, 7], [7, u64::MAX], ResizeError::Removed(1)),
            ([0, 0], [u64::MAX, 0], ResizeError::Removed(0)),
            ([0, 7], [0, 6], ResizeError::TimedOut([0, 6])),
            ([7, 0], [6, 0], ResizeError::TimedOut([6, 0])),
        ] {
            let mut holds = vec![(7, Arc::new(7))];
            let weak = Arc::downgrade(&holds[0].1);
            let mut commit = |done: [Finished; 2]| retire_completed(&mut holds, done[0]);
            let first = preflight(sent, now, || now, || seen, |_| panic!()).map(&mut commit);
            assert_eq!(first, Err(error));
            assert!(weak.upgrade().is_some());
            preflight(sent, now, || now, || [7, 8], |_| panic!()).map(commit).unwrap();
            assert!(weak.upgrade().is_none());
        }
        for sent in [[0, 0], [0, 7], [7, 0], [7, 7]] {
            assert_eq!(preflight(sent, now, || now, || sent, |_| panic!()), Ok(sent.map(Finished)));
        }
        let t = std::cell::Cell::new(now);
        let deadline = now + Duration::from_micros(250);
        let mut sleeps = Vec::new();
        let done = preflight([7, 7], deadline, || t.get(),
            || [7, if t.get() == deadline { 7 } else { 6 }],
            |d| { sleeps.push(d.as_micros()); t.set(t.get() + d); });
        assert_eq!(sleeps, [200, 50]);
        assert_eq!(done, Ok([Finished(7); 2]));
    }

    #[test]
    fn stopped_lists_drain_once_before_nonblocking_pool_trim() {
        use super::{completion, next_signal, retire_completed, trim_copies, Relaxed};
        use std::sync::Mutex;
        let retry = AtomicBool::new(true);
        let pair = Arc::new(7);
        let pool = Mutex::new(vec![pair.clone()]);
        let mut retiring = vec![(7, pair.clone())];
        let weak = Arc::downgrade(&pair);
        for value in [6, 6, u64::MAX, 7, 7, 8] {
            if let Some(done) = completion(value) {
                retire_completed(&mut retiring, done);
                assert_eq!(done.0 >= 7, retiring.is_empty());
            } else {
                assert_eq!(retiring.len(), 1);
            }
            trim_copies(&pool, &retry, || true);
            assert!(retry.load(Relaxed));
        }
        drop(pair);
        let guard = pool.lock().unwrap();
        trim_copies(&pool, &retry, || panic!());
        assert!(retry.load(Relaxed));
        drop(guard);
        trim_copies(&pool, &retry, || false);
        assert!(weak.upgrade().is_some());
        trim_copies(&pool, &retry, || true);
        assert!(weak.upgrade().is_none());
        assert!(!retry.load(Relaxed));
        assert_eq!(next_signal(6), Some(7));
        assert_eq!(next_signal(u64::MAX - 1), None);
        assert_eq!(next_signal(u64::MAX), None);
    }

    #[test]
    fn transitions_and_shared_only_capture_preserve_live_readers() {
        use super::{Generator, keep_inputs, selected};
        for generator in Generator::BOTH {
            assert_eq!(selected((generator, 0)), None);
            assert_eq!(selected((generator, 1)), Some(generator));
            for requested in [0, 1] {
                assert!(keep_inputs(true, 0, true, requested));
                assert!(!keep_inputs(true, 0, false, requested));
                assert!(keep_inputs(false, 1, false, requested));
                assert_eq!(keep_inputs(false, 0, false, requested), requested > 0);
            }
        }
    }

    #[test]
    fn stale_success_or_miss_cannot_overwrite_a_new_pose() {
        use super::{AtomicU64, Publication, Release, current_inputs, publish_current};
        use std::sync::Mutex;
        let epoch = AtomicU64::new(7);
        let pending = Mutex::new((None, None));
        let pool = Mutex::new(Vec::<u8>::new());
        let publish = |captured, key, pose| publish_current(&pending, &epoch, captured, || true, |state| {
            if key != 0 { state.0 = pose; }
            state.1 = pose;
            pose.is_none()
        });
        assert_eq!(publish(7, 1, Some(1)), Publication::Accepted { cut: false });
        {
            let mut queue = pending.lock().unwrap();
            epoch.fetch_add(1, Release);
            *queue = (None, None);
        }
        assert_eq!(publish(8, 2, Some(2)), Publication::Accepted { cut: false });
        assert!(current_inputs(&pool, &epoch, 7).is_none());
        for (key, pose) in [(1, Some(1)), (1, None), (0, None)] {
            assert_eq!(publish(7, key, pose), Publication::Stale);
            assert_eq!(*pending.lock().unwrap(), (Some(2), Some(2)));
        }
        assert_eq!(publish(8, 0, None), Publication::Accepted { cut: true });
        assert_eq!(*pending.lock().unwrap(), (Some(2), None));
    }

    #[test]
    fn pacer_startup_is_cached_including_failure() {
        for result in [Ok(()), Err("no gameplay host"), Err("OS spawn error")] {
            let slot = std::sync::OnceLock::new();
            assert_eq!(super::start_worker(&slot, || result.map_err(str::to_owned)), result);
            assert_eq!(super::start_worker(&slot, || panic!()), result);
        }
    }

    #[test]
    fn cadence_due_tracks_phase_without_accumulating_wake_jitter() {
        use super::{Duration, Instant, cadence_due};
        let t = Instant::now();
        let ms = Duration::from_millis;
        let step = ms(8);
        assert_eq!(cadence_due(None, t, step), t + step);
        let previous = Some(t + step);
        // A millisecond of jitter in either direction leaves the deadline alone.
        for entry in [15, 16, 17] {
            assert_eq!(cadence_due(previous, t + ms(entry), step), t + ms(24));
        }
        // A late generated flip leaves at least 3/4 step for the kept one.
        assert_eq!(cadence_due(previous, t + ms(20), step), t + ms(26));
        // At half a step behind keep the full step, then catch up by 1/8.
        assert_eq!(cadence_due(previous, t + ms(12), step), t + ms(24));
        assert_eq!(cadence_due(previous, t + Duration::from_micros(11_500), step), t + ms(23));
        assert_eq!(cadence_due(previous, t + ms(8), step), t + ms(20));
    }

    #[test]
    fn pacer_timer_waits_and_consumes_one_wake_even_before_arming() {
        use super::{Duration, Instant, PacerTimer};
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
        use super::{Duration, Instant, PacerTimer};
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
        assert_eq!(parse_fg_spin_us(None), 750);
        assert_eq!(parse_fg_spin_us(Some("bad")), 750);
        assert_eq!(parse_fg_spin_us(Some("0")), 0);
        assert_eq!(parse_fg_spin_us(Some(" 1200 ")), 1200);
        assert_eq!(parse_fg_spin_us(Some("9999")), 3000);
    }

    #[test]
    fn pair_deadline_is_relative_to_actual_entry_even_when_present_blocks() {
        use super::{Cadence, Duration, Instant, Show};
        let us = Duration::from_micros;
        let t = Instant::now();
        for period in [33334, 25000, 16668] {
            for prep in [0, 6000, 9000] {
                let mut cadence = Cadence::default();
                assert_eq!(cadence.arrive(t, true), None);
                assert!(!cadence.permit(t, false));
                let entry = t + us(period + prep);
                assert_eq!(cadence.arrive(t + us(period), true), Some(us(period)));
                assert!(cadence.permit(entry, false));
                for block in [0, period / 2, period / 2 + 2000] {
                    let show = Show::Called { entered: entry, returned: entry + us(block), hr: 0 };
                    let due = show.due(us(period), None).unwrap();
                    assert_eq!(due - entry, us(period / 2));
                    if period == 16668 && prep == 9000 { assert_eq!(due - (t + us(period)), us(17334)); }
                    assert_eq!(due.saturating_duration_since(entry + us(block)), us((period / 2).saturating_sub(block)));
                    cadence.kept = Some(due);
                    cadence.paired = true;
                    assert!(!cadence.permit(due, false));
                    assert!(!cadence.permit(due + us(period / 2), true));
                    assert!(cadence.permit(entry + us(period), false));
                    assert!(!cadence.permit(due + us(period), false));
                }
            }
        }
    }

    #[test]
    fn pause_focus_and_recovery_reseed_the_estimate() {
        use super::{Cadence, Duration, Instant};
        let mut c = Cadence::default();
        let t = Instant::now();
        let ms = Duration::from_millis;
        assert_eq!(c.arrive(t, true), None);
        assert_eq!(c.arrive(t + ms(20), true), Some(ms(20)));
        assert_eq!(c.arrive(t + ms(50), true), Some(ms(30)));
        assert_eq!(c.interval, Some(ms(25)));
        assert_eq!(c.arrive(t + ms(151), true), None);
        assert_eq!(c.interval, None);
        assert_eq!(c.arrive(t + ms(152), true), Some(ms(1)));
        assert_eq!(c.interval, Some(ms(4)));
        assert_eq!(c.arrive(t + ms(153), false), None);
        assert_eq!(c.arrive(t + ms(200), true), None);
        assert_eq!(c.arrive(t + ms(216), true), Some(ms(16)));
        assert_eq!(c.interval, Some(ms(16)));
    }

    #[test]
    fn kept_retries_only_before_a_call_and_never_creates_a_failed_pair() {
        use super::{Duration, Instant, Show, deliver_kept};
        let t = Instant::now();
        for hr in [-1, 0, 1] {
            let mut calls = 0;
            let show = deliver_kept(true, || {
                calls += 1;
                Show::Called { entered: t, returned: t, hr }
            });
            assert_eq!(calls, 1);
            assert_eq!(show.due(Duration::from_millis(20), None).is_some(), hr == 0);
        }
        for paired in [true, false] {
            let mut calls = 0;
            let show = deliver_kept(paired, || { calls += 1; Show::NotSubmitted });
            assert_eq!(calls, if paired { 2 } else { 1 });
            assert!(show.due(Duration::from_millis(20), None).is_none());
        }
    }

    #[test]
    fn guide_copy_brackets_queue_specific_srvs_on_the_recording_list() {
        use crate::barriers::{ACCESS_SHADER_RESOURCE, holds, resolve_subresource_layout};
        let shape = [2, 2, 2];
        let entries = [([1, 0, 0, 0, 0, 0], 21), ([7, 0, 0, 0, 0, 0], 27)];
        let mut changes = Vec::new();
        super::guide_transitions(
            shape,
            |i| resolve_subresource_layout(shape, if i < 4 { 19 } else { 25 }, entries, i),
            |sub, layout| changes.push((sub[0], layout)),
        ).unwrap();
        assert_eq!(changes, [(1, 21), (7, 27)]);
        assert!(changes.iter().all(|&(_, layout)| holds(layout, ACCESS_SHADER_RESOURCE)));
    }

    #[test]
    fn history_gap_enforces_both_strict_limits_and_recovers() {
        use super::{Duration, history_gap};
        let ms = Duration::from_millis;
        let mut usual = None;
        assert!(!history_gap(&mut usual, ms(0)));
        assert_eq!(usual, None);
        assert!(!history_gap(&mut usual, ms(16)));
        assert!(!history_gap(&mut usual, ms(48)));
        assert_eq!(usual, Some(ms(20)));
        assert!(history_gap(&mut usual, ms(60) + Duration::from_micros(1)));
        assert_eq!(usual, None);
        assert!(!history_gap(&mut usual, ms(40)));
        assert!(!history_gap(&mut usual, ms(100)));
        assert!(history_gap(&mut usual, ms(100) + Duration::from_micros(1)));
        assert!(history_gap(&mut usual, ms(200)));
        assert!(!history_gap(&mut usual, ms(16)));
        assert_eq!(usual, Some(ms(16)));
    }

    #[test]
    fn frame_history_ignores_the_old_camera_on_reset_then_resumes_motion() {
        use super::View;
        let translation = |x| [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [x, 0.0, 0.0, 1.0]];
        let camera = |x: f64| View {
            to_world: translation(x),
            from_world: translation(-x),
            to_clip: translation(0.0),
            from_clip: translation(0.0),
            near: 0.1,
            far: 100.0,
            fov: 1.0,
            aspect: 1.0,
        };
        let mut constants = crate::streamline::Constants::default();
        let mut earlier = None;
        for (x, requested, expected_reset, motion) in [
            (2.0, false, true, 0.0),
            (5.0, false, false, 3.0),
            (90.0, true, true, 0.0),
            (91.0, false, false, 1.0),
        ] {
            let current = camera(x);
            assert_eq!(current.set_history(&mut constants, earlier.as_ref(), requested), expected_reset);
            assert_eq!(constants.reset, u8::from(expected_reset));
            assert_eq!(constants.clip_to_prev_clip, super::single(&translation(motion)));
            assert_eq!(constants.prev_clip_to_clip, super::single(&translation(-motion)));
            earlier = Some(current);
        }
    }

    #[test]
    fn nr_preserves_warp_only_inputs_and_explicit_misses() {
        for value in [Some(7), None] {
            let mut slot = Some(value);
            assert_eq!(super::read_nr(&mut slot, true, |i| Some(*i)), value);
            assert_eq!(slot, Some(value));
            assert_eq!(super::read_nr(&mut slot, false, |i| Some(*i)), value);
            assert_eq!(slot, None);
            assert_eq!(super::read_nr(&mut slot, false, |i| Some(*i)), None);
        }
    }

    #[test]
    fn distortion_field_and_warped_picture_are_paired() {
        use crate::framewarp::WarpPath::{FrameGeneration, RotationField};
        for recorded in [false, true] {
            assert!(!super::use_warped_picture(None, true, recorded));
            assert!(!super::use_warped_picture(Some(RotationField), false, recorded));
            assert!(!super::use_warped_picture(Some(FrameGeneration), false, recorded));
            assert!(super::use_warped_picture(Some(FrameGeneration), true, recorded));
            assert_eq!(super::use_warped_picture(Some(RotationField), true, recorded), recorded);
        }
    }

    #[test]
    fn dlss_support_status_fits_f10_and_preserves_other_failures() {
        // settings/menu.rs reserves one column at each edge of its 76-column panel.
        for code in [2, 3, 4, 6, 7, 42, i32::MIN, i32::MAX] {
            let why = format!("DLSS: {}", crate::streamline::support_error(code));
            let text = super::unavailable_status(&why);
            assert!(text.starts_with(&format!("DLSS error {code} - ")));
            assert!(text.chars().count() <= 74, "{text}");
            assert!(super::unavailable_status(&format!("{why}; FSR: missing")).ends_with("; FSR: missing."));
        }
        for why in ["FSR: missing", "DLSS: no camera", "DLSS: no camera; FSR: missing"] {
            assert_eq!(super::unavailable_status(why), format!("Not there: {why}."));
        }
    }

    #[test]
    fn abandoned_recording_cannot_clear_or_replay_inputs_after_pointer_reuse() {
        use super::{This, discard_pending, record_pending, submit_pending};
        let ids = [0u32; 2];
        let [a, b]: [This; 2] = ids.each_ref().map(|id| std::ptr::from_ref(id).cast());
        for stale in [None, Some("discarded")] {
            let mut pending = Vec::new();
            record_pending(&mut pending, a as usize, stale);
            record_pending(&mut pending, b as usize, Some("valid"));
            discard_pending(&mut pending, a as usize);
            let mut seen = Vec::new();
            submit_pending(&mut pending, &[b, a], |input| seen.push(input));
            assert_eq!(seen, [Some("valid")]);
        }
    }

    #[test]
    fn frame_history_recovers_after_a_missed_copy_with_one_reset() {
        use super::{This, carry_reset, discard_pending, record_pending, submit_pending};

        let ids = [0u32; 2];
        let [a, b]: [This; 2] = ids.each_ref().map(|id| std::ptr::from_ref(id).cast());
        // The bool represents the input's reset flag, without GPU resources.
        let mut pending = Vec::new();
        let record = |p: &mut Vec<(usize, Option<bool>)>, list: This, mut next: Option<bool>| {
            let key = list as usize;
            let prior = p.iter_mut().find(|(k, _)| *k == key).map(|(_, input)| input);
            carry_reset(prior, &mut next, |flag| flag);
            record_pending(p, key, next);
        };
        let present = |p: &mut Vec<(usize, Option<bool>)>, lists: &[This]| {
            let mut submitted: Option<Option<bool>> = None;
            for list in lists {
                submit_pending(p, std::slice::from_ref(list), |mut input| {
                    carry_reset(submitted.as_mut(), &mut input, |flag| flag);
                    submitted = Some(input);
                });
            }
            submitted.flatten()
        };
        for previous in [None, Some(true), Some(false)] {
            for same in [true, false] {
                record(&mut pending, a, previous);
                record(&mut pending, if same { a } else { b }, Some(false));
                assert_eq!(present(&mut pending, &[a, b]), Some(previous.unwrap_or(true)));
                record(&mut pending, b, Some(false));
                assert_eq!(present(&mut pending, &[b]), Some(false));
            }
        }
        record(&mut pending, a, None);
        discard_pending(&mut pending, a as usize);
        record(&mut pending, a, Some(false));
        assert_eq!(present(&mut pending, &[a]), Some(false));
        record(&mut pending, a, Some(true));
        record(&mut pending, b, None);
        assert_eq!(present(&mut pending, &[a, b]), None);
        let others = [0u32; COPY_SLOTS];
        record(&mut pending, a, None);
        for id in &others {
            record(&mut pending, std::ptr::from_ref(id).cast(), Some(false));
        }
        record(&mut pending, b, Some(false));
        assert_eq!(present(&mut pending, &[a, b]), Some(true));
        assert_eq!(pending.len(), COPY_SLOTS);
        record(&mut pending, a, None);
        record(&mut pending, b, Some(false));
        assert_eq!(present(&mut pending, &[b, a]), None);
    }

    #[test]
    fn missed_upscale_invalidates_only_the_matching_submission() {
        use super::{This, record_pending, submit_pending};

        // Only addresses are compared. No command list or GPU resources are needed.
        let ids = [0u32; 3];
        let [a, b, unrelated]: [This; 3] = ids.each_ref().map(|id| std::ptr::from_ref(id).cast());
        let mut pending = Vec::new();
        let mut submitted = Some("previous");
        record_pending(&mut pending, a as usize, Some("stale"));
        record_pending(&mut pending, b as usize, Some("other"));
        record_pending(&mut pending, a as usize, None);
        submit_pending(&mut pending, &[unrelated], |input| submitted = input);
        assert_eq!(submitted, Some("previous"));
        submit_pending(&mut pending, &[b], |input| submitted = input);
        assert_eq!(submitted, Some("other"));
        submit_pending(&mut pending, &[a], |input| submitted = input);
        assert_eq!(submitted, None);
        assert!(pending.is_empty());

        // A later success on the same list supersedes a miss. Submission order wins.
        record_pending(&mut pending, a as usize, None);
        record_pending(&mut pending, a as usize, Some("recovered"));
        record_pending(&mut pending, b as usize, None);
        let mut events = Vec::new();
        submit_pending(&mut pending, &[b, a, b], |input| events.push(input));
        assert_eq!(events, [None, Some("recovered")]);
        assert!(pending.is_empty());
    }

    #[test]
    fn dlss_status_separates_configured_and_reported_frames() {
        assert_eq!(dlss_status(3, 1, None), "DLSS: taken at the title's next present. 4x requested, cap 2x.");
        let mut seen = 0;
        assert!(dlss_status(1, 3, Some(seen)).contains("waiting for samples"));
        // A reported 1 stays 1 even during F9's five-present grace period.
        for _ in 0..5 {
            seen = recent_presents(seen, true, Some((0, 1, 1)));
        }
        assert_eq!(dlss_status(1, 3, Some(seen)), "DLSS 2x configured, recent average 1.0x.");
        assert_eq!(
            dlss_status(3, 1, Some(seen)),
            "DLSS 2x configured, recent average 1.0x. 4x requested, cap 2x."
        );
        for _ in 0..4 {
            seen = recent_presents(seen, true, Some((0, 2, 1)));
        }
        assert!(dlss_status(1, 3, Some(seen)).ends_with("1.5x."));
        for _ in 0..4 {
            seen = recent_presents(seen, true, Some((0, 2, 1)));
        }
        assert!(dlss_status(1, 3, Some(seen)).ends_with("2.0x."));
    }

    #[test]
    fn reset_present_is_discarded_when_its_count_arrives() {
        let skip = AtomicBool::new(false);
        let mut history = 0;
        for (reset, count, expected) in [(false, 3, 3), (true, 3, 0), (false, 1, 0), (false, 3, 3)] {
            history = recent_presents(history, continuous_interval(&skip, reset), Some((0, count, 3)));
            assert_eq!(history, expected);
        }
    }

    #[test]
    fn dlss_status_discards_stale_and_unavailable_counts() {
        let prior = recent_presents(0, true, Some((0, 4, 3)));
        assert!(dlss_status(3, 3, Some(prior)).ends_with("4.0x."));
        assert_eq!(recent_presents(prior, false, Some((0, 4, 3))), 0);
        for invalid in [None, Some((1, 2, 1)), Some((0, 0, 1)), Some((0, u32::MAX, 1))] {
            assert_eq!(recent_presents(prior, true, invalid), 0);
        }
    }

    #[test]
    fn dlssg_failed_query_or_bad_status_releases_reserve() {
        for active in 1..=3 {
            assert_eq!(super::streamline_reserve(active, Some((0, 1, 3))), active);
            assert_eq!(super::streamline_reserve(active, None), 0);
            assert_eq!(super::streamline_reserve(active, Some((2, 4, 3))), 0);
        }
    }

    // Serialize the two tests that write the shared observation and reserve.
    static STREAMLINE_TEST: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn streamline_reserve_survives_a_pause() {
        let _guard = STREAMLINE_TEST.lock().unwrap();
        super::note_streamline(1, true, Some((0, 2, 1)));
        for _ in 0..2 {
            super::pause_streamline();
            assert_eq!(super::reserved_generated_each(), 1);
            assert_eq!(super::live().running, None);
        }
        super::forget_streamline();
        assert_eq!(super::reserved_generated_each(), 0);
    }

    #[test]
    fn f10_sees_generation_only_while_streamline_shows_generated_frames() {
        use super::{Backend, OBSERVED, before_resize, forget_streamline, note_streamline, pause_streamline};
        let _guard = STREAMLINE_TEST.lock().unwrap();
        let running = || super::live().running;
        let generate = || note_streamline(3, true, Some((0, 4, 3)));
        assert_eq!(running(), None, "no present observed yet");
        generate();
        assert_eq!(super::reserved_generated_each(), 3);
        assert_eq!(running(), Some((Backend::Dlss, 4)));
        // A late count never passes the rate asked for.
        note_streamline(1, true, Some((0, 4, 3)));
        assert_eq!(running(), Some((Backend::Dlss, 2)));

        // A failed or single present, an error, no reading, and a reading
        // across a pause or a camera cut.
        for (continuous, state, reserved) in [
            (true, Some((0, 1, 3)), 3),
            (true, Some((0, 0, 3)), 3),
            (true, Some((2, 4, 3)), 0),
            (true, None, 0),
            (false, Some((0, 4, 3)), 3),
        ] {
            generate();
            note_streamline(3, continuous, state);
            assert_eq!(running(), None, "{continuous} {state:?}");
            assert_eq!(super::reserved_generated_each(), reserved, "{continuous} {state:?}");
        }
        generate();
        pause_streamline();
        assert_eq!(super::reserved_generated_each(), 3);
        assert_eq!(running(), None, "paused for a frame without inputs");
        for backend in Backend::ALL {
            OBSERVED.shown(backend, 2);
            before_resize();
            assert_eq!(running(), None, "{backend:?} across a resize");
        }
        forget_streamline();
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
    fn reflex_present_frame_marks_title_presents_and_skips_pacer() {
        // Title-thread Generated(0) and real_only Kept both pass mark_reflex=true;
        // background pacer and catch-up pass mark_reflex=false.
        assert_eq!(super::reflex_present_frame(true, 42), 42);
        assert_eq!(super::reflex_present_frame(false, 42), 0);
        assert_eq!(super::reflex_present_frame(true, 0), 0);
    }

    #[test]
    fn shown_extra_requires_an_accepted_base_present() {
        assert_eq!(super::shown_extra(true, 0, 2, true, 0, 1), 1);
        assert_eq!(super::shown_extra(true, 0, 1, true, 3, 2), 2);
        assert_eq!(super::shown_extra(true, 0, 1, false, 3, 2), 0);
        // Occluded or failed base Present must never fabricate generated frames on F9.
        assert_eq!(super::shown_extra(false, 0, 2, true, 0, 1), 0);
        assert_eq!(super::shown_extra(false, 0, 1, true, 3, 2), 0);
    }
}

fn shown_extra(accepted: bool, status: u32, presented: u32, focused: bool, grace: u32, active_count: u32) -> u32 {
    if !accepted {
        0
    } else if presented >= 2 {
        presented - 1
    } else if status == 0 && focused && grace > 0 {
        active_count
    } else {
        0
    }
}

fn reflex_present_frame(mark_reflex: bool, presenting: u64) -> u64 {
    if mark_reflex { presenting } else { 0 }
}

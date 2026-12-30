// Ported from larp-more-better v0.8.1 (GPL-3.0-or-later); the raw reflections are Beer by Foxhound's.
#![allow(dead_code)] // Beer RR's hooked title route is not carried over; its state machine is shared.
pub(crate) mod distance;
pub(crate) mod energy;
pub(crate) mod guides;
pub(crate) mod hit;
pub(crate) mod indirect;
pub(crate) mod layers;
pub mod state;

pub use state::{
    ArmReport, TitleMode, TitleSwitch, arm, armed, ask, configured, decline, frame_token, issue_token, on_stand_down, overdue, overdue_from_now,
    requested, running, status, stood_down, wanted,
};
pub(crate) use state::ever_armed;

use crate::descriptor::View;
use crate::host::HostList;
use crate::object::This;
use crate::resource::HostTexture;
use guides::surfaces;
use state::{BootFrame, Fault, HostPass, PerToken, Producer, Role, Sight, Taint, Token};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

pub(crate) type Lookup<'a> = &'a dyn Fn(usize, u64) -> Option<View>;

type Slot = (usize, u64);

const FRAME: Slot = (0, 1032);
const FRAME_BYTES: usize = 0x194;
const FRAME_VALUE: usize = 0x180;
const SCALES: Slot = (0, 176);
const EXPOSURE: Slot = (0, 688);
const DEPTH: Slot = (0, 752);
const RAYS: Slot = (1, 136);
/// The ray words where the cull program reads them and writes them back.
const CULL_RAYS: Slot = (1, 72);
const SAMPLES: Slot = (1, 48);
const MATERIAL: Slot = (1, 96);
const OUTPUTS: [Slot; 2] = [(1, 120), (1, 136)];
const LAYER_SAMPLES: Slot = (1, 72);
const LAYER_OWNERS: Slot = (1, 40);
// The layer shaders select separate linear and packed store paths (320 and
// 352 bits into table 1). A route may leave its unused UAV unset.
const LAYER_OUTPUTS: [Slot; 2] = [(1, 80), (1, 88)];
const OUTPUT_REFUSALS: [&str; 4] = [
    "the first opaque output is not bound", "the second opaque output is not bound",
    "the first layer output is not bound", "the second layer output is not bound",
];
const COMPUTE_TRACE: [Slot; 3] = [(1, 16), (1, 32), (1, 88)];
const DRAWN_TRACE: [Slot; 3] = [(1, 8), (1, 32), (1, 96)];
const TRACE_VERTEX: u64 = 0x66d4_8483_2187_660b;
const TRACE_PIXEL: [u64; 2] = [0xb0b1_3939_3368_8a5a, 0x791a_92af_b55b_daf6];
const TRACES_KEPT: usize = 8;
const READBACKS_KEPT: usize = 8;

pub(crate) const SIBLING_ABSENT: &str = "sibling_absent";
const FRAME_UNREADABLE: &str = "the frame constants are unreadable";

struct Traced {
    frame: u64,
    distance: Arc<HostTexture>,
    owners: Arc<HostTexture>,
}

struct BootView {
    /// The frame that last used it.
    used: u64,
    generation: u64,
    depth: ID3D12Resource,
    render: [u32; 2],
    grid: [u32; 2],
    distance: ID3D12Resource,
    owners: ID3D12Resource,
    stamp: ID3D12Resource,
    clock: ID3D12Resource,
    captures: Vec<BootCapture>,
}

struct BootCapture {
    frame: BootFrame,
    pair: [Arc<HostTexture>; 2],
    camera: Option<hit::Camera>,
}

impl BootView {
    fn reserve(&mut self, frame: BootFrame, pair: [Arc<HostTexture>; 2]) -> bool {
        if let Some(capture) = self.captures.iter().find(|capture| capture.frame == frame) {
            return Arc::ptr_eq(&capture.pair[0], &pair[0]) && Arc::ptr_eq(&capture.pair[1], &pair[1]);
        }
        self.captures.retain(|capture| capture.frame.sequence.saturating_add(8) >= frame.sequence);
        self.captures.push(BootCapture { frame, pair, camera: None });
        true
    }
}

struct Seen {
    rays: PerToken<Result<Arc<HostTexture>, &'static str>>,
    boot_prepass_rays: Option<(BootFrame, Arc<HostTexture>, [u32; 2])>,
    boot_rays: Option<(u64, [u32; 2], ID3D12Resource)>,
    boot_views: Vec<BootView>,
    traces: Vec<Traced>,
    readbacks: Vec<energy::WordReadback>,
}

impl Seen {
    fn take_boot_prepass_rays(&mut self, frame: BootFrame) -> Option<(BootFrame, Arc<HostTexture>, [u32; 2])> {
        if self.boot_prepass_rays.as_ref().is_some_and(|(pending, _, _)| *pending == frame) {
            self.boot_prepass_rays.take()
        } else {
            None
        }
    }
}

static SEEN: Mutex<Seen> = Mutex::new(Seen {
    rays: PerToken::new(),
    boot_prepass_rays: None,
    boot_rays: None,
    boot_views: Vec::new(),
    traces: Vec::new(),
    readbacks: Vec::new(),
});
static PREPARED: AtomicBool = AtomicBool::new(false);
static EVAL_RAW: AtomicBool = AtomicBool::new(false);
/// What could not be made at this render size ([`made_once`]).
static UNMADE: Mutex<Vec<(&'static str, [u32; 2], i32)>> = Mutex::new(Vec::new());
static OTHER_VIEWS: AtomicU64 = AtomicU64::new(0);
static BLOCKS: AtomicU64 = AtomicU64::new(0);

fn seen() -> MutexGuard<'static, Seen> {
    SEEN.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn said(n: u64) -> bool {
    n <= 8 || n.is_power_of_two()
}

fn blocked(why: &'static str) {
    let n = BLOCKS.fetch_add(1, Relaxed) + 1;
    if said(n) {
        tracing::warn!("LARP_RR_RAW_BLOCKED n={n} why=\"{why}\"");
    }
}

fn blocked_output(why: &'static str, (table, dword): Slot, detail: &'static str) {
    // Throttle the same reason independently from failures at other stages.
    static OUTPUT_BLOCKS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
    let index = [OUTPUTS, LAYER_OUTPUTS].into_iter().flatten()
        .position(|slot| slot == (table, dword)).unwrap();
    let count = OUTPUT_BLOCKS[index].fetch_add(1, Relaxed) + 1;
    let n = BLOCKS.fetch_add(1, Relaxed) + 1;
    if said(count) {
        tracing::warn!("LARP_RR_RAW_BLOCKED n={n} why=\"{why}\" table={table} dword={dword} detail=\"{detail}\"");
    }
}

/// How the title's program a pass of ours runs behind has the first subresource of a texture bound.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Binding {
    /// It reads it.
    Read,
    /// It writes it.
    Write,
    /// Its bindings do not tell ([`binding_of`]): it was seen in an earlier program, the program does
    /// not use the view, the view is of another part of the texture, or another view of the
    /// program's uses it the other way.
    None,
}

/// What a view says of the first subresource of its texture. `words`: the title's description,
/// none for the view a null description makes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    /// It is the one a shader sees at mip 0, slice 0 and plane 0.
    First,
    /// It is not in the view.
    Other,
    /// It may be.
    Unknown,
}

fn part(unordered: bool, words: Option<&[u32; 10]>) -> Part {
    let Some(words) = words else { return Part::First };
    let of = |[mip, slice, plane]: [u32; 3], empty: bool| match (mip, slice, plane) {
        _ if empty => Part::Unknown,
        (0, 0, 0) => Part::First,
        _ => Part::Other,
    };
    if unordered {
        // SAFETY: the words are the title's description of such a view, which is no longer than they are.
        let desc = unsafe { std::ptr::from_ref(words).cast::<D3D12_UNORDERED_ACCESS_VIEW_DESC>().read_unaligned() };
        // SAFETY: the dimension tells which it is.
        return match desc.ViewDimension {
            D3D12_UAV_DIMENSION_TEXTURE2D => {
                let t = unsafe { desc.Anonymous.Texture2D };
                of([t.MipSlice, 0, t.PlaneSlice], false)
            }
            D3D12_UAV_DIMENSION_TEXTURE2DARRAY => {
                let t = unsafe { desc.Anonymous.Texture2DArray };
                of([t.MipSlice, t.FirstArraySlice, t.PlaneSlice], t.ArraySize == 0)
            }
            _ => Part::Unknown,
        };
    }
    // SAFETY: as above.
    let desc = unsafe { std::ptr::from_ref(words).cast::<D3D12_SHADER_RESOURCE_VIEW_DESC>().read_unaligned() };
    // SAFETY: as above.
    match desc.ViewDimension {
        D3D12_SRV_DIMENSION_TEXTURE2D => {
            let t = unsafe { desc.Anonymous.Texture2D };
            of([t.MostDetailedMip, 0, t.PlaneSlice], t.MipLevels == 0)
        }
        D3D12_SRV_DIMENSION_TEXTURE2DARRAY => {
            let t = unsafe { desc.Anonymous.Texture2DArray };
            of([t.MostDetailedMip, t.FirstArraySlice, t.PlaneSlice], t.MipLevels == 0 || t.ArraySize == 0)
        }
        _ => Part::Unknown,
    }
}

thread_local! {
    /// The views of the program at hand that are not of another part of their texture: the texture,
    /// whether to write it, and what they are of. Empty outside [`behind_program`].
    static USED: std::cell::RefCell<Vec<(usize, bool, Part)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Runs `run`, what a pass of ours does behind a title program that uses the views `views` and no
/// other. What it had them for tells the layouts it left ([`binding_of`]).
pub(crate) fn behind_program<T>(views: impl Iterator<Item = View>, run: impl FnOnce() -> T) -> T {
    let used = views.filter_map(|view| {
        let (resource, unordered, words) = match view {
            View::Shader(resource, words) => (resource, false, words),
            View::Unordered(resource, _, words) => (resource, true, words),
            _ => return None,
        };
        let part = part(unordered, words.as_ref());
        (resource != 0 && part != Part::Other).then_some((resource, unordered, part))
    });
    let mut before = USED.replace(used.collect());
    let result = run();
    USED.with_borrow_mut(|now| std::mem::swap(now, &mut before));
    result
}

/// What the binding of a view of title texture `title` tells of its first subresource: only that
/// the program at hand used it so, by a view of its own of that very part, and no view of its that
/// may be of it the other way. A descriptor that merely lies in its tables tells nothing, and of
/// two views that disagree it is not known which one it used.
fn binding_of(title: This, unordered: bool, words: Option<&[u32; 10]>) -> Binding {
    let title = title as usize;
    let told = part(unordered, words) == Part::First && USED.with_borrow(|used| {
        used.contains(&(title, unordered, Part::First))
            && !used.iter().any(|&(resource, other, _)| resource == title && other != unordered)
    });
    match (told, unordered) {
        (false, _) => Binding::None,
        (true, true) => Binding::Write,
        (true, false) => Binding::Read,
    }
}

/// The texture `take` gives, if it is one no other texture shares memory with ([`state::reads`]).
fn own_memory<T>(take: impl FnOnce() -> Option<T>) -> Option<T> {
    let taken = take()?;
    state::reads().then_some(taken)
}

#[derive(Clone)]
struct Bound {
    copy: Arc<HostTexture>,
    words: Option<[u32; 10]>,
    title: This,
    /// Through a view to write it, not one to read it.
    unordered: bool,
    binding: Binding,
}

impl Bound {
    fn resource(&self) -> &ID3D12Resource {
        &self.copy.texture
    }

    fn format(&self) -> DXGI_FORMAT {
        self.words.as_ref()
            .map(|words| DXGI_FORMAT(crate::resource::pc_format(words[0]) as i32))
            .filter(|&format| format != DXGI_FORMAT_UNKNOWN)
            .unwrap_or_else(|| unsafe { self.copy.texture.GetDesc() }.Format)
    }

    fn srv(&self) -> Option<D3D12_SHADER_RESOURCE_VIEW_DESC> {
        self.words.as_ref().map(|words| {
            let mut words = *words;
            words[0] = crate::resource::pc_format(words[0]);
            unsafe { std::ptr::from_ref(&words).cast::<D3D12_SHADER_RESOURCE_VIEW_DESC>().read_unaligned() }
        })
    }

    fn target(&self) -> energy::PackedTarget<'_> {
        energy::PackedTarget { resource: self.resource(), format: self.format() }
    }

    /// As what a pass of ours reads: mip 0, slice 0 and plane 0 of what the title's program had.
    ///
    /// `alias`: another texture has the memory in the title ([`crate::resource::alias_of`]). A
    /// program that read this one then read the copy the layer made of that other one ahead of it,
    /// and so does the pass: its own binding tells the copy's layout, and nothing tells the other's.
    /// What a program wrote through such a view is not where the title looks for it.
    fn into_input(self, alias: bool) -> Result<Self, &'static str> {
        if part(self.unordered, self.words.as_ref()) != Part::First {
            return Err("a raw reflection input is not mip zero, slice zero and plane zero of its texture");
        }
        if alias && self.unordered {
            return Err("a raw reflection input was written through an alias");
        }
        Ok(self)
    }
}

fn bound(lookup: Lookup<'_>, slot: Slot) -> Option<Bound> {
    texture(lookup(slot.0, slot.1)?)
}

fn texture(view: View) -> Option<Bound> {
    let (resource, words, unordered) = match view {
        View::Shader(resource, words) => (resource, words, false),
        View::Unordered(resource, _, words) => (resource, words, true),
        _ => return None,
    };
    let title = resource as This;
    let copy = own_memory(|| crate::resource::host_copy(title))?;
    note_shared(&copy);
    let binding = binding_of(title, unordered, words.as_ref());
    Some(Bound { copy, words, title, unordered, binding })
}

/// Says once per format and size that a texture the raw chain uses is one of the alias pool's
/// tiled members: unless `LARP_ALIAS_OWN` has its format, others may write over its memory.
fn note_shared(copy: &HostTexture) {
    use windows::Win32::Graphics::Direct3D12::D3D12_TEXTURE_LAYOUT_64KB_UNDEFINED_SWIZZLE;
    static SAID: std::sync::Mutex<Vec<(i32, u64, u32)>> = std::sync::Mutex::new(Vec::new());
    // SAFETY: a live texture; its description never changes.
    let desc = unsafe { copy.texture.GetDesc() };
    if desc.Layout != D3D12_TEXTURE_LAYOUT_64KB_UNDEFINED_SWIZZLE {
        return;
    }
    let key = (desc.Format.0, desc.Width, desc.Height);
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if !said.contains(&key) {
        said.push(key);
        tracing::info!(format = key.0, width = key.1, height = key.2, "LARP_RR_RAW_POOLED");
    }
}

fn input(lookup: Lookup<'_>, slot: Slot, missing: &'static str) -> Result<Bound, &'static str> {
    let bound = bound(lookup, slot).ok_or(missing)?;
    let alias = crate::resource::alias_of(bound.title).is_some();
    bound.into_input(alias)
}

fn output(list: &HostList, lookup: Lookup<'_>, slot: Slot, transition: bool) -> Result<(Bound, u32), &'static str> {
    lookup(slot.0, slot.1)
        .ok_or("descriptor missing")
        .and_then(|view| output_view(list, view, texture, transition))
}

fn opaque_output(list: &HostList, lookup: Lookup<'_>, index: usize) -> Result<Bound, &'static str> {
    let slot = OUTPUTS[index];
    let why = OUTPUT_REFUSALS[index];
    output(list, lookup, slot, false).map(|(target, _)| target).map_err(|detail| {
        blocked_output(why, slot, detail);
        why
    })
}

fn output_view(
    list: &HostList,
    view: View,
    resolve: impl FnOnce(View) -> Option<Bound>,
    transition: bool,
) -> Result<(Bound, u32), &'static str> {
    match &view {
        View::Unordered(0, _, _) => return Err("null UAV"),
        View::Unordered(_, counter, _) if *counter != 0 => return Err("UAV has a counter"),
        View::Unordered(_, _, _) => {}
        View::Placed(true, _, _) => return Err("placed UAV has no native texture binding"),
        View::Shader(..) | View::Placed(false, ..) => return Err("descriptor is an SRV"),
        _ => return Err("descriptor is not a texture UAV"),
    }
    let target = resolve(view).ok_or("UAV has no host texture")?;
    if crate::resource::alias_of(target.title).is_some() {
        return Err("UAV resolves to a separate alias copy");
    }
    let desc = unsafe { target.resource().GetDesc() };
    if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || desc.DepthOrArraySize != 1
        || desc.SampleDesc.Count != 1
    {
        return Err("UAV is not a single-sampled non-array 2D texture");
    }
    if !desc.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS) {
        return Err("host texture lacks ALLOW_UNORDERED_ACCESS");
    }
    if let Some(words) = target.words.as_ref() {
        // The dimension is the second word of the description.
        if words[1] != D3D12_UAV_DIMENSION_TEXTURE2D.0 as u32 {
            return Err("UAV dimension is not Texture2D");
        }
        if part(true, Some(words)) != Part::First {
            return Err("UAV does not select mip and plane zero");
        }
    }
    let layout = list.layout_behind(&target.copy, target.binding).ok_or("UAV layout is untracked")?;
    if layout == crate::barriers::LAYOUT_UNDEFINED {
        return Err("UAV layout is UNDEFINED");
    }
    if !transition && !crate::barriers::holds(layout, crate::barriers::ACCESS_UNORDERED_ACCESS) {
        return Err("UAV layout does not allow unordered access");
    }
    Ok((target, layout))
}

fn constant_range(view: &View) -> Option<(u64, u64)> {
    match view {
        View::Constant(address, size) => Some((*address, u64::from(*size))),
        view => crate::descriptor::host::buffer_range(view),
    }
}

fn read_constants<const N: usize>(address: u64, size: u64) -> Option<[u8; N]> {
    let address = usize::try_from(address).ok()?;
    address.checked_add(N)?;
    if address == 0 || size < N as u64 || crate::regions::touches_taken(address, N) {
        return None;
    }
    let mut bytes = [0; N];
    crate::host::read_into(address as *const u8, &mut bytes).then_some(bytes)
}

fn constants<const N: usize>(view: Option<View>) -> Option<[u8; N]> {
    let (address, size) = constant_range(&view?)?;
    read_constants(address, size)
}

pub(crate) enum ConstantSlice<const N: usize> {
    Cpu([u8; N]),
    Gpu { buffer: ID3D12Resource, offset: u64 },
}

impl<const N: usize> ConstantSlice<N> {
    pub(crate) fn gpu(&self) -> Option<energy::BufferSlice<'_>> {
        match self {
            Self::Gpu { buffer, offset } => Some(energy::BufferSlice { resource: buffer, offset: *offset, size: N as u32 }),
            Self::Cpu(_) => None,
        }
    }

    fn energy<const M: usize>(&self, offsets: [usize; M]) -> energy::Constants<'_, [f32; M]> {
        match self {
            Self::Cpu(bytes) => energy::Constants::Cpu(offsets.map(|at| float(bytes, at))),
            Self::Gpu { buffer, offset } => energy::Constants::Gpu(energy::BufferSlice {
                resource: buffer, offset: *offset, size: N as u32,
            }),
        }
    }
}

/// Reads a bound constant range where the title's shader reads it. The GPU resource
/// and refresh belong to the consuming list, including on deferred-list boots.
pub(crate) fn resolve_gpu_constant_slice<const N: usize>(
    list: &HostList,
    view: Option<View>,
) -> Option<ConstantSlice<N>> {
    let view = view?;
    let (address, size) = constant_range(&view)?;
    let len = u64::from(u32::try_from(N).ok()?);
    if address == 0 || len == 0 || size < len || !len.is_multiple_of(4) {
        return None;
    }
    let end = address.checked_add(len)?;
    let taken = crate::regions::touches_taken(usize::try_from(address).ok()?, N);
    let shadow = match view {
        View::Constant(..) => crate::shadow::find(address, len),
        _ => crate::descriptor::host::try_buffer_copy(&view).ok().flatten()
            .filter(|(_, base, bytes)| *base == address && *bytes >= len)
            .map(|(copy, _, _)| copy.shared()),
    };
    let card_written = crate::host::late() && crate::host::flights_write(address as usize, end as usize);
    if let Some(shadow) = shadow
        && (!taken || shadow.only_held())
        && (taken || shadow.only_held() || card_written || !matches!(view, View::Constant(..)))
    {
        use crate::askwhy::{Ask, Who};
        let offset = shadow.offset_in(address)?;
        if !offset.is_multiple_of(4) || shadow.left(address) < len {
            return None;
        }
        shadow.refresh(list, address, len, Ask::sized(Who::TableCbv, len));
        // The host constants scratch path orders preceding in-flight GPU writes.
        let desc = unsafe { shadow.buffer.GetDesc() };
        let (buffer, offset) = if (card_written && !shadow.writes_stay())
            || desc.Flags.contains(D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE)
        {
            list.card_constants_at(&shadow, address, len)?
        } else {
            (shadow.buffer.clone(), offset)
        };
        list.keep(&buffer);
        return Some(ConstantSlice::Gpu { buffer, offset });
    }
    if taken || card_written {
        return None;
    }
    read_constants(address, size).map(ConstantSlice::Cpu)
}

fn snapshot_water_bias(list: &HostList, source: energy::BufferSlice<'_>) -> Option<ID3D12Resource> {
    let size = surfaces::BIAS_BYTES as u64;
    energy::validate_slice(&source, size as u32).ok()?;
    let host = crate::host::host()?;
    let buffer = hit::make_buffer(
        &host.device, size, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_COMMON,
    ).ok()?;
    crate::barriers::flush(list);
    // The title's buffer may be one no shader writes: only COMMON access is legal for every kind.
    use crate::barriers::{ACCESS_COMMON, ACCESS_COPY_DEST, ACCESS_COPY_SOURCE, Buffer, SYNC_ALL, SYNC_COPY};
    let read = Buffer::whole([SYNC_ALL, SYNC_COPY], [ACCESS_COMMON, ACCESS_COPY_SOURCE], source.resource);
    crate::barriers::record_buffers(list, &[read]);
    // SAFETY: the validated source range and the dedicated destination are kept by the list.
    unsafe { list.list.CopyBufferRegion(&buffer, 0, source.resource, source.offset, size) };
    let back = Buffer::whole([SYNC_COPY, SYNC_ALL], [ACCESS_COPY_SOURCE, ACCESS_COMMON], source.resource);
    let made = Buffer::whole([SYNC_COPY, SYNC_ALL], [ACCESS_COPY_DEST, ACCESS_COMMON], &buffer);
    crate::barriers::record_buffers(list, &[back, made]);
    list.mark_work();
    list.keep(source.resource);
    list.keep(&buffer);
    Some(buffer)
}

/// Makes a texture of the raw reflections' own. One that could not be made is not tried again
/// before they start over ([`clear`]): a card short of memory is not asked at every frame.
pub(crate) fn made_once<T>(
    what: &'static str,
    size: [u32; 2],
    format: DXGI_FORMAT,
    make: impl FnOnce() -> Result<T, &'static str>,
) -> Result<T, &'static str> {
    let unmade = || UNMADE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let key = (what, size, format.0);
    if unmade().contains(&key) {
        return Err("a raw reflection texture could not be made at this render size");
    }
    make().inspect_err(|_| unmade().push(key))
}

fn stable_texture(extent: [u32; 2], format: DXGI_FORMAT) -> Result<ID3D12Resource, &'static str> {
    energy::check_extent(extent)?;
    let host = crate::host::host().ok_or("no host device for raw reflections")?;
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(extent[0]),
        Height: extent[1],
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        ..Default::default()
    };
    let mut resource: Option<ID3D12Resource> = None;
    // SAFETY: the descriptor describes a single-sampled texture with a typed format.
    unsafe {
        host.device.CreateCommittedResource(
            &heap, D3D12_HEAP_FLAG_NONE, &desc, energy::GUIDES_READ, None, &mut resource,
        )
    }
    .map_err(|_| "creating a raw reflection texture failed")?;
    let resource = resource.ok_or("creating a raw reflection texture returned no resource")?;
    crate::hostmem::committed(crate::hostmem::Pool::RayReconstruction, &heap, &resource);
    Ok(resource)
}

/// Leaves the reserved texture in its read state between submitted lists.
fn copy_to_stable(
    list: &HostList,
    (copy, binding): (&Arc<HostTexture>, Binding),
    target: &ID3D12Resource,
    extent: [u32; 2],
    format: DXGI_FORMAT,
) -> Result<(), &'static str> {
    hit::list2(&list.list)?;
    // SAFETY: an open list.
    if unsafe { list.list.GetType() } != D3D12_COMMAND_LIST_TYPE_DIRECT {
        return Err("raw reflection rays were made on a compute list");
    }
    let resource = &copy.texture;
    energy::check_texture(resource, extent, format)?;
    crate::barriers::flush(list);
    let layout = list.layout_behind(copy, binding)
        .filter(|layout| *layout != crate::barriers::LAYOUT_UNDEFINED)
        .ok_or("raw reflection copy source layout is unknown")?;
    let bracket = (!crate::barriers::holds(layout, crate::barriers::ACCESS_COPY_SOURCE))
        .then(|| crate::barriers::around(resource, [0; 6], layout, crate::barriers::ACCESS_COPY_SOURCE));
    if let Some([enter, _]) = bracket.as_ref() {
        crate::barriers::record_textures7(&list.list7, std::slice::from_ref(enter));
    }
    let location = |resource: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: borrowed interface is retained by the list before returning.
        pResource: std::mem::ManuallyDrop::new(Some(unsafe { std::mem::transmute_copy(resource) })),
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
    };
    let region = D3D12_BOX { left: 0, top: 0, front: 0, right: extent[0], bottom: extent[1], back: 1 };
    let read = energy::GUIDES_READ;
    let copy_dest = D3D12_RESOURCE_STATE_COPY_DEST;
    // SAFETY: both textures cover the same region, with copy-compatible formats.
    unsafe {
        list.list.ResourceBarrier(&[crate::host::transition(target, read, copy_dest)]);
        list.list.CopyTextureRegion(&location(target), 0, 0, 0, &location(resource), Some(&region));
        list.list.ResourceBarrier(&[crate::host::transition(target, copy_dest, read)]);
    }
    if let Some([_, back]) = bracket.as_ref() {
        crate::barriers::record_textures7(&list.list7, std::slice::from_ref(back));
    }
    list.mark_work();
    list.hold(Box::new(copy.clone()));
    list.keep(target);
    Ok(())
}

fn boot_rays(frame: BootFrame, extent: [u32; 2]) -> Result<ID3D12Resource, &'static str> {
    let mut seen = seen();
    if frame.generation != state::boot_generation() {
        return Err("the ray words belong to a retired render generation");
    }
    if let Some((generation, size, rays)) = &seen.boot_rays
        && *generation == frame.generation && *size == extent
    {
        return Ok(rays.clone());
    }
    let rays = made_once("rays", extent, DXGI_FORMAT_R32_UINT, || stable_texture(extent, DXGI_FORMAT_R32_UINT))?;
    seen.boot_rays = Some((frame.generation, extent, rays.clone()));
    Ok(rays)
}

fn word(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn float(bytes: &[u8], at: usize) -> f32 {
    f32::from_bits(word(bytes, at))
}

fn frame_constants(lookup: Lookup<'_>) -> Option<[u8; FRAME_BYTES]> {
    constants(lookup(FRAME.0, FRAME.1))
}

fn frame_value(lookup: Lookup<'_>) -> Option<u32> {
    frame_constants(lookup).map(|bytes| word(&bytes, FRAME_VALUE))
}

fn live_render() -> Result<[u32; 2], &'static str> {
    crate::dlss::raw_render().ok_or("no live render size")
}

fn trace_grid(render: [u32; 2]) -> [u32; 2] {
    if armed() { render } else { render.map(|n| n.div_ceil(2)) }
}

fn asked() -> bool {
    state::decision().0
}

fn sighted(observed: Option<u32>, sight: Sight) -> Token {
    if observed.is_some() {
        return state::note_sight(observed, sight);
    }
    blocked(FRAME_UNREADABLE);
    state::note_sight(None, Sight::Blocked);
    Token::STOCK
}

fn token_at(observed: Option<u32>) -> Token {
    let token = state::token_of(observed);
    if token.issued && observed == Some(token.title_frame) { token } else { Token::STOCK }
}

fn refuse(token: Token, why: &'static str) {
    if token.raw {
        state::taint(Taint::Refused(why));
    } else {
        if !OUTPUT_REFUSALS.contains(&why) {
            blocked(why);
        }
        state::note_sight(Some(token.title_frame), Sight::Blocked);
    }
}

/// The token one of the five programs binds under: found by the frame value in its own scene constants, stock, counted and tainting a raw frame when that value is missing or unexplained. The dither declares no frame constants: it is bound by the value its table holds when a token explains it, else by the newest two tokens.
pub(crate) fn bind_token(program: u64, lookup: Lookup<'_>) -> Token {
    if let Some(frame) = state::boot_frame() {
        return frame.token;
    }
    if program == state::MATERIAL {
        return state::bind_dither(frame_value(lookup));
    }
    let value = frame_value(lookup);
    if value.is_none() {
        blocked(FRAME_UNREADABLE);
    }
    state::bind(program, value)
}

fn surface_capture_frame(boot: Option<BootFrame>, lookup: Lookup<'_>) -> Option<surfaces::FrameKey> {
    let token = boot.map_or_else(|| token_at(frame_value(lookup)), |frame| frame.token);
    if !token.raw || !token.knobs.guides {
        return None;
    }
    match boot {
        Some(_) => surfaces::capture_key(),
        None => Some(surfaces::FrameKey::Legacy(state::frame_of(token))),
    }
}

/// Runs what the raw chain owes after a title compute dispatch of `program`; true when a host pass was recorded and the title's state must be set again.
pub(crate) fn dispatched(list: &HostList, program: u64, lookup: Lookup<'_>, boot: Option<BootFrame>) -> bool {
    let Some(role) = state::role_of(program) else {
        return false;
    };
    if boot.is_some() && !state::reads() {
        return false;
    }
    if surfaces::captures(program)
        && let Some(key) = surface_capture_frame(boot, lookup)
    {
        if indirect::condition().is_some() {
            surfaces::note_predicated_capture();
        }
        // Behind a count of zero the snapshots are left empty; the hooked route has none.
        if indirect::condition().is_none() || boot.is_some() {
            surfaces::note(list, key, program, lookup, || {
                let (slot, dwords) = surfaces::FRAME;
                match resolve_gpu_constant_slice::<{ surfaces::BIAS_BYTES }>(list, lookup(slot, dwords))? {
                    ConstantSlice::Cpu(bytes) => surfaces::Bias::of_bytes(&bytes),
                    gpu => {
                        let backing = gpu.gpu()?;
                        let buffer = snapshot_water_bias(list, backing)?;
                        surfaces::Bias::of_slice(energy::BufferSlice {
                            resource: &buffer, offset: 0, size: surfaces::BIAS_BYTES as u32,
                        })
                    }
                }
            });
        }
    }
    if let Some(frame) = boot {
        return boot_dispatched(list, frame, role, lookup);
    }
    match role {
        Role::Sibling | Role::Cull => false,
        Role::Prepass => {
            rays_seen(lookup);
            false
        }
        Role::Resolve => resolved(list, lookup),
        Role::Water => layered(list, layers::Layer::Water, lookup),
        Role::Alpha => layered(list, layers::Layer::Alpha, lookup),
        Role::StockOnly => {
            sighted(frame_value(lookup), Sight::StockOnly);
            false
        }
        Role::SsrVariant => {
            sighted(frame_value(lookup), Sight::SsrVariant);
            false
        }
        Role::ComputeForm => {
            sighted(frame_value(lookup), Sight::ComputeForm);
            false
        }
        Role::ComputeTrace => {
            let token = sighted(frame_value(lookup), Sight::ComputeForm);
            if token.raw || (token.issued && asked()) {
                capture(list, lookup, COMPUTE_TRACE, None, token);
            }
            false
        }
    }
}

fn boot_dispatched(list: &HostList, frame: BootFrame, role: Role, lookup: Lookup<'_>) -> bool {
    let token = frame.token;
    let recorded = match role {
        Role::Prepass => {
            if let Err(why) = live_render().and_then(|render| remember_boot_prepass(frame, render, lookup)) {
                blocked(why);
                state::boot_refused(list, frame, why);
            }
            return false;
        }
        Role::Cull => {
            let pending = seen().take_boot_prepass_rays(frame);
            if let Some((_, rays, grid)) = pending {
                let save = || {
                    let bound = input(lookup, CULL_RAYS, "the culled ray words are not bound")?;
                    if !Arc::ptr_eq(&bound.copy, &rays) {
                        return Err("the culled ray words are not the ones of the prepass");
                    }
                    let target = boot_rays(frame, grid)?;
                    copy_to_stable(list, (&rays, bound.binding), &target, grid, DXGI_FORMAT_R32_UINT)
                };
                match save() {
                    Ok(()) => state::boot_producer(list, frame, Producer::Rays),
                    Err(why) => {
                        blocked(why);
                        state::boot_refused(list, frame, why);
                    }
                }
            }
            return false;
        }
        Role::Resolve => boot_opaque(list, frame, || opaque(list, lookup, token, Some(frame))),
        Role::Water | Role::Alpha => {
            let layer = if role == Role::Water { layers::Layer::Water } else { layers::Layer::Alpha };
            boot_layer(list, frame, layer, layer_bindings(list, lookup))
        }
        Role::ComputeTrace => {
            // Behind a dispatch the card may have found empty, its targets may still hold an older
            // frame's. The stamp is written immediately, which no predicate holds back.
            if indirect::condition().is_none() {
                boot_trace(list, frame, lookup, COMPUTE_TRACE, None);
            }
            return false;
        }
        Role::Sibling | Role::ComputeForm => return false,
        Role::StockOnly | Role::SsrVariant => {
            // Some stock programs run for secondary views. The primary energy/hit stamps
            // determine whether this evaluate consumed a complete raw view.
            return false;
        }
    };
    if let Err(why) = recorded {
        if !OUTPUT_REFUSALS.contains(&why) {
            blocked(why);
        }
        return false;
    }
    true
}

fn remember_boot_prepass(frame: BootFrame, render: [u32; 2], lookup: Lookup<'_>) -> Result<(), &'static str> {
    let grid = trace_grid(render);
    let rays = input(lookup, RAYS, "the opaque ray words are unavailable")?;
    // Cull rewrites the ray words in place. Keep the source until that dispatch.
    seen().boot_prepass_rays = Some((frame, rays.copy, grid));
    Ok(())
}

fn rays_seen(lookup: Lookup<'_>) {
    let token = token_at(frame_value(lookup));
    if !token.issued || !(token.raw || asked()) {
        return;
    }
    if let Some(rays) = bound(lookup, RAYS) {
        let alias = crate::resource::alias_of(rays.title).is_some();
        let rays = rays.into_input(alias).map(|binding| binding.copy);
        seen().rays.put(token, rays);
    }
}

struct Opaque {
    samples: Bound,
    rays: ID3D12Resource,
    title_rays: Option<Arc<HostTexture>>,
    material: Bound,
    exposure: Bound,
    outputs: [Bound; 2],
    scales: ConstantSlice<8>,
    frame: ConstantSlice<FRAME_BYTES>,
    extent: [u32; 2],
}

fn opaque(list: &HostList, lookup: Lookup<'_>, token: Token, boot: Option<BootFrame>) -> Result<Opaque, &'static str> {
    let samples = input(lookup, SAMPLES, "the opaque samples are not bound")?;
    let material = input(lookup, MATERIAL, "the material guide is not bound")?;
    let exposure = input(lookup, EXPOSURE, "the exposure is not bound")?;
    let outputs = [opaque_output(list, lookup, 0)?, opaque_output(list, lookup, 1)?];
    let extent = live_render()?;
    let (rays, title_rays) = if let Some(boot) = boot {
        boot_opaque_rays(list, boot, extent)?
    } else {
        let rays = seen().rays.get(token).cloned().ok_or("the ray words of this frame were not seen")??;
        (rays.texture.clone(), Some(rays))
    };
    let scales = resolve_gpu_constant_slice(list, lookup(SCALES.0, SCALES.1))
        .ok_or("the energy scale constants have no usable backing")?;
    let frame = resolve_gpu_constant_slice(list, lookup(FRAME.0, FRAME.1))
        .ok_or("the frame constants have no usable backing")?;
    Ok(Opaque { samples, rays, title_rays, material, exposure, outputs, scales, frame, extent })
}

fn boot_opaque_rays(
    list: &HostList,
    frame: BootFrame,
    extent: [u32; 2],
) -> Result<(ID3D12Resource, Option<Arc<HostTexture>>), &'static str> {
    hit::list2(&list.list)?;
    let pending = seen().take_boot_prepass_rays(frame);
    if let Some((_, rays, _)) = pending {
        state::boot_producer(list, frame, Producer::Rays);
        Ok((rays.texture.clone(), Some(rays)))
    } else {
        Ok((boot_rays(frame, trace_grid(extent))?, None))
    }
}

struct Readable<'a> {
    list: &'a HostList,
    back: Vec<crate::barriers::Texture>,
}

impl Drop for Readable<'_> {
    fn drop(&mut self) {
        crate::barriers::record_textures7(&self.list.list7, &self.back);
    }
}

/// Brackets reads of already validated own-memory inputs.
fn readable<'a, 'tex>(
    list: &'a HostList,
    reads: impl IntoIterator<Item = (&'tex Arc<HostTexture>, Binding)>,
) -> Result<Readable<'a>, &'static str> {
    crate::barriers::flush(list);
    // One texture may be read through several bindings. Each that tells a layout has to tell the same.
    let mut all: Vec<(&Arc<HostTexture>, Option<Binding>)> = Vec::new();
    for (copy, binding) in reads {
        let told = Some(binding).filter(|&binding| binding != Binding::None);
        match all.iter_mut().find(|(other, _)| Arc::ptr_eq(other, copy)) {
            None => all.push((copy, Some(binding))),
            Some((_, first)) if told.is_none() || *first == told => {}
            Some((_, first)) if *first == Some(Binding::None) => *first = told,
            // Neither is believed.
            Some((_, first)) => *first = None,
        }
    }
    let (mut to, mut back) = (Vec::new(), Vec::new());
    for (copy, binding) in all {
        match list.layout_behind(copy, binding.unwrap_or(Binding::None)) {
            None | Some(crate::barriers::LAYOUT_UNDEFINED) => return Err("a raw reflection input has no defined layout"),
            Some(layout) if crate::barriers::holds(layout, crate::barriers::ACCESS_SHADER_RESOURCE) => {}
            Some(layout) => {
                let [enter, leave] =
                    crate::barriers::around(&copy.texture, [0; 6], layout, crate::barriers::ACCESS_SHADER_RESOURCE);
                to.push(enter);
                back.push(leave);
            }
        }
    }
    if !to.is_empty() {
        list.mark_work();
        crate::barriers::record_textures7(&list.list7, &to);
    }
    Ok(Readable { list, back })
}

fn record_energy(list: &HostList, token: Token, opaque: &Opaque, boot: Option<BootFrame>) -> Result<(), &'static str> {
    let reads = [&opaque.samples, &opaque.material, &opaque.exposure].map(|read| (&read.copy, read.binding));
    // The rays were bound to an earlier program: only this list's own barrier tells their layout.
    let rays = opaque.title_rays.iter().map(|rays| (rays, Binding::None));
    let _readable = readable(list, reads.into_iter().chain(rays))?;
    let fault = state::fault();
    let ray_grid = trace_grid(opaque.extent);
    let readback = energy::record(
        list,
        energy::Inputs {
            samples: opaque.samples.resource(),
            rays: &opaque.rays,
            ray_grid,
            material: opaque.material.resource(),
            material_srv: opaque.material.srv(),
            exposure: opaque.exposure.resource(),
            exposure_srv: opaque.exposure.srv(),
        },
        [opaque.outputs[0].target(), opaque.outputs[1].target()],
        opaque.extent,
        energy::Params {
            scales: opaque.scales.energy([0, 4]),
            frame: opaque.frame.energy([0x190, 0x90, 0x74]),
            keep_mask: token.knobs.keep,
            force_unit_factor: unit_factor(fault),
            tint: tint(fault),
        },
        state::words_asked().then(|| u64::from(token.serial)),
    )?;
    if let Some(frame) = boot {
        state::boot_producer(list, frame, Producer::Energy);
    } else {
        state::note_energy();
    }
    if let Some(readback) = readback {
        let mut seen = seen();
        if seen.readbacks.len() >= READBACKS_KEPT {
            seen.readbacks.remove(0);
        }
        seen.readbacks.push(readback);
    }
    Ok(())
}

fn boot_opaque(
    list: &HostList,
    frame: BootFrame,
    bindings: impl FnOnce() -> Result<Opaque, &'static str>,
) -> Result<(), &'static str> {
    let result = bindings().and_then(|opaque| record_energy(list, frame.token, &opaque, Some(frame)));
    if let Err(why) = result {
        state::boot_refused(list, frame, why);
    }
    result
}

fn resolved(list: &HostList, lookup: Lookup<'_>) -> bool {
    let Some(value) = frame_value(lookup) else {
        state::forget_resolve();
        sighted(None, Sight::Resolve);
        return false;
    };
    let token = token_at(Some(value));
    if !token.issued || !(token.raw || asked()) {
        state::resolved(value, true);
        return false;
    }
    let result = opaque(list, lookup, token, None).and_then(|bindings| {
        if token.raw {
            record_energy(list, token, &bindings, None)?;
        }
        Ok(())
    });
    match result {
        Ok(()) => {
            state::resolved(value, true);
            token.raw
        }
        Err(why) => {
            if !OUTPUT_REFUSALS.contains(&why) {
                blocked(why);
            }
            state::resolved(value, false);
            false
        }
    }
}

struct Layered {
    samples: Bound,
    owners: Bound,
    outputs: [(Bound, u32); 2],
    extent: [u32; 2],
}

fn layer_outputs(
    results: [Result<(Bound, u32), &'static str>; 2],
) -> Result<[(Bound, u32); 2], &'static str> {
    match results {
        [Ok(first), Ok(second)] => Ok([first, second]),
        [Ok(only), Err(_)] | [Err(_), Ok(only)] => Ok([only.clone(), only]),
        [Err(first), Err(second)] => {
            blocked_output(OUTPUT_REFUSALS[2], LAYER_OUTPUTS[0], first);
            blocked_output(OUTPUT_REFUSALS[3], LAYER_OUTPUTS[1], second);
            Err(OUTPUT_REFUSALS[2])
        }
    }
}

fn layer_bindings(list: &HostList, lookup: Lookup<'_>) -> Result<Layered, &'static str> {
    let outputs = LAYER_OUTPUTS.map(|slot| {
        let (target, layout) = output(list, lookup, slot, true)?;
        if target.format() != DXGI_FORMAT_R32_UINT {
            return Err("UAV does not hold packed R32_UINT reflection color");
        }
        Ok((target, layout))
    });
    let outputs = layer_outputs(outputs)?;
    let samples = input(lookup, LAYER_SAMPLES, "the layer samples are not bound")?;
    let owners = input(lookup, LAYER_OWNERS, "the layer owners are not bound")?;
    Ok(Layered {
        samples,
        owners,
        outputs,
        extent: live_render()?,
    })
}

fn record_layer(list: &HostList, layer: layers::Layer, token: Token, layered: &Layered) -> Result<(), &'static str> {
    let [(first, _), (second, _)] = &layered.outputs;
    if [first, second].iter().any(|output| {
        output.resource() == layered.samples.resource() || output.resource() == layered.owners.resource()
    }) {
        return Err("a layer output aliases a layer input");
    }
    let pass = layers::plan(
        layer,
        layers::Inputs {
            samples: layered.samples.resource(),
            sample_format: layered.samples.format(),
            sample_srv: layered.samples.srv(),
            owners: layered.owners.resource(),
            owner_srv: layered.owners.srv(),
        },
        [first.target(), second.target()],
        layered.extent,
        token.knobs.keep,
        tint(state::fault()),
    )?;
    let _readable = readable(list, [&layered.samples, &layered.owners].map(|read| (&read.copy, read.binding)))?;
    let (to, back): (Vec<_>, Vec<_>) = layered.outputs.iter().enumerate().filter_map(|(i, (target, layout))| {
        let same = i == 1 && first.resource() == second.resource();
        (!same && !crate::barriers::holds(*layout, crate::barriers::ACCESS_UNORDERED_ACCESS))
            .then(|| surfaces::bracket(target.resource(), surfaces::Use::Write, *layout))
    }).map(|[enter, leave]| (enter, leave)).unzip();
    crate::barriers::record_textures7(&list.list7, &to);
    pass.record(list);
    crate::barriers::record_textures7(&list.list7, &back);
    Ok(())
}

fn boot_layer(
    list: &HostList,
    frame: BootFrame,
    layer: layers::Layer,
    bindings: Result<Layered, &'static str>,
) -> Result<(), &'static str> {
    let result = bindings.and_then(|bindings| record_layer(list, layer, frame.token, &bindings));
    state::boot_producer(list, frame, Producer::Layer { recorded: result.is_ok() });
    result
}

fn layered(list: &HostList, layer: layers::Layer, lookup: Lookup<'_>) -> bool {
    let token = sighted(frame_value(lookup), Sight::Sibling);
    if !token.issued || !(token.raw || asked()) {
        return false;
    }
    let bindings = match layer_bindings(list, lookup) {
        Ok(bindings) => bindings,
        Err(why) => {
            refuse(token, why);
            return false;
        }
    };
    if !token.raw {
        return false;
    }
    match record_layer(list, layer, token, &bindings) {
        Ok(()) => state::note_layer(),
        Err(why) => state::taint(Taint::Refused(why)),
    }
    true
}

fn with_boot_view<T>(
    frame: BootFrame,
    depth: &ID3D12Resource,
    render: [u32; 2],
    f: impl FnOnce(&mut BootView) -> T,
) -> Result<T, &'static str> {
    let mut seen = seen();
    let grid = trace_grid(render);
    if frame.generation != state::boot_generation() {
        return Err("the trace belongs to a retired render generation");
    }
    seen.boot_views.retain(|view| view.generation == frame.generation);
    let index = match seen.boot_views.iter().position(|view| {
        view.depth == *depth && view.render == render && view.grid == grid
    }) {
        Some(index) => index,
        None => {
            // The title moves its depth to another texture now and then: the views of those it
            // left go. Lists under way keep what they use.
            seen.boot_views.retain(|view| in_use(view.used, frame.sequence));
            if seen.boot_views.len() >= 4 {
                return Err("too many raw reflection depth routes");
            }
            let host = crate::host::host().ok_or("no host device for raw reflection trace")?;
            let view = made_once("trace", grid, DXGI_FORMAT_R16G16_FLOAT, || Ok(BootView {
                used: frame.sequence,
                generation: frame.generation, depth: depth.clone(), render, grid,
                distance: stable_texture(grid, DXGI_FORMAT_R16G16_FLOAT)?,
                owners: stable_texture(grid, DXGI_FORMAT_R32_UINT)?,
                stamp: hit::boot_stamp(&host.device)?,
                clock: hit::clock()?,
                captures: Vec::new(),
            }))?;
            seen.boot_views.push(view);
            seen.boot_views.len() - 1
        }
    };
    let view = &mut seen.boot_views[index];
    view.used = view.used.max(frame.sequence);
    Ok(f(view))
}

/// Whether what frame `used` used last may still be read for frame `now`.
fn in_use(used: u64, now: u64) -> bool {
    used.saturating_add(8) >= now
}

/// Lets the textures of depths the title left go: all but those a frame under way may still read,
/// and one, the last used, for when the title comes back from a menu.
fn retire_views(seen: &mut Seen, now: u64) {
    retire(&mut seen.boot_views, |view| view.used, now);
}

fn retire<T>(views: &mut Vec<T>, used: impl Fn(&T) -> u64, now: u64) {
    let last = views.iter().enumerate().max_by_key(|(at, view)| (used(view), *at)).map(|(at, _)| at);
    let mut at = 0;
    views.retain(|view| {
        at += 1;
        Some(at - 1) == last || in_use(used(view), now)
    });
}

fn matches_viewport(render: [u32; 2], viewport: [f32; 4]) -> bool {
    let [x, y, w, h] = viewport;
    x == 0.0 && y == 0.0 && w.is_finite() && h.is_finite()
        && [w, h].map(|v| v.round() as u32) == render
}

fn boot_trace(
    list: &HostList,
    frame: BootFrame,
    lookup: Lookup<'_>,
    slots: [Slot; 3],
    viewport: Option<[f32; 4]>,
) {
    if !state::reads() {
        return;
    }
    let capture = || {
        let render = live_render()?;
        if viewport.is_some_and(|viewport| !matches_viewport(render, viewport)) {
            return Ok(());
        }
        let grid = trace_grid(render);
        let depth = bound(lookup, DEPTH).ok_or("the trace depth is not bound")?;
        distance::depth_view(depth.resource(), render)?;
        let distance = input(lookup, slots[0], "the trace distance is not bound")?;
        let owners = input(lookup, slots[1], "the trace owners are not bound")?;
        energy::check_texture(distance.resource(), grid, DXGI_FORMAT_R16G16_FLOAT)?;
        energy::check_texture(owners.resource(), grid, DXGI_FORMAT_R32_UINT)?;
        let camera = constants::<480>(lookup(slots[2].0, slots[2].1))
            .and_then(|bytes| hit::Camera::of_bytes(&bytes))
            .ok_or("the raw trace camera is unavailable")?;
        let pair = [distance.copy.clone(), owners.copy.clone()];
        let reserved = with_boot_view(frame, depth.resource(), render, |view| {
            view.reserve(frame, pair).then(|| {
                (view.distance.clone(), view.owners.clone(), view.stamp.clone(), view.clock.clone())
            })
        })?;
        let Some((hit, words, stamp, clock)) = reserved else {
            return Ok(());
        };
        // The GPU may execute this producer before an evaluate that recorded first.
        let view = hit::View { frame: frame.sequence, depth_serial: depth.resource().as_raw() as u64, render };
        let written = (|| {
            copy_to_stable(list, (&distance.copy, distance.binding), &hit, grid, DXGI_FORMAT_R16G16_FLOAT)?;
            copy_to_stable(list, (&owners.copy, owners.binding), &words, grid, DXGI_FORMAT_R32_UINT)?;
            hit::mark_boot(list, &stamp, &clock, camera, view, state::fault() == Some(Fault::Stamp))?;
            list.hold(Box::new(depth.copy.clone()));
            Ok::<(), &'static str>(())
        })();
        with_boot_view(frame, depth.resource(), render, |view| {
            if written.is_ok() {
                if let Some(capture) = view.captures.iter_mut().find(|capture| capture.frame == frame) {
                    capture.camera = Some(camera);
                }
            } else {
                view.captures.retain(|capture| capture.frame != frame || capture.camera.is_some());
            }
        })?;
        written?;
        Ok::<(), &'static str>(())
    };
    if let Err(why) = capture() {
        // A secondary draw with a missing descriptor cannot revoke a valid primary capture.
        blocked(why);
    }
}

pub(crate) fn boot_trace_camera(
    frame: BootFrame,
    depth: &ID3D12Resource,
    render: [u32; 2],
    jitter: [f32; 2],
) -> Option<hit::Camera> {
    let seen = seen();
    let view = seen.boot_views.iter()
        .find(|view| view.generation == frame.generation && view.depth == *depth && view.render == render)?;
    // A trace translated before the present of the frame ahead of it goes by that one's number; the
    // jitter tells whose it is.
    [frame.sequence, frame.sequence.saturating_sub(1)].into_iter().find_map(|sequence| {
        let camera = view.captures.iter().find(|capture| capture.frame.sequence == sequence)?.camera?;
        hit::jitter_matches(camera.jitter_pixels(render), jitter).then_some(camera)
    })
}

pub(crate) fn boot_hit_trace(
    frame: BootFrame,
    depth: &ID3D12Resource,
    render: [u32; 2],
    camera: hit::Camera,
) -> Result<hit::Matched, &'static str> {
    distance::depth_view(depth, render)?;
    with_boot_view(frame, depth, render, |view| hit::Matched {
        distance: view.distance.clone(), owners: view.owners.clone(),
        grid: view.grid, camera,
        view: hit::View { frame: frame.sequence, depth_serial: depth.as_raw() as u64, render },
        stamp: view.stamp.clone(), clock: view.clock.clone(),
    })
}

fn traced(
    list: &HostList,
    lookup: Lookup<'_>,
    slots: [Slot; 3],
    viewport: Option<[f32; 2]>,
    token: Token,
) -> Result<(), &'static str> {
    let render = live_render()?;
    if let Some(drawn) = viewport.map(|size| size.map(|n| n.round() as u32))
        && drawn != render
    {
        let n = OTHER_VIEWS.fetch_add(1, Relaxed) + 1;
        if said(n) {
            tracing::info!(
                "LARP_RR_RAW_TRACE_OTHER_VIEW n={n} viewport={}x{} render={}x{}",
                drawn[0],
                drawn[1],
                render[0],
                render[1]
            );
        }
        return Ok(());
    }
    let distance = bound(lookup, slots[0]).ok_or("the trace distance is not bound")?;
    let owners = bound(lookup, slots[1]).ok_or("the trace owners are not bound")?;
    let camera = constants::<480>(lookup(slots[2].0, slots[2].1)).ok_or("the trace view constants are unreadable")?;
    let depth = bound(lookup, DEPTH).ok_or("the trace depth is not bound")?;
    let frame = state::frame_of(token);
    let depth_serial = depth.resource().as_raw() as u64;
    let view = match viewport {
        Some(viewport) => hit::View::from_drawn_viewport(frame, depth_serial, viewport)?,
        None => hit::View { frame, depth_serial, render },
    };
    if !token.raw {
        return Ok(());
    }
    hit::note(
        list,
        view,
        trace_grid(render),
        distance.resource(),
        owners.resource(),
        &camera,
        state::fault() == Some(Fault::Stamp),
    )?;
    let mut seen = seen();
    if seen.traces.len() >= TRACES_KEPT {
        seen.traces.remove(0);
    }
    seen.traces.push(Traced { frame, distance: distance.copy, owners: owners.copy });
    Ok(())
}

fn capture(list: &HostList, lookup: Lookup<'_>, slots: [Slot; 3], viewport: Option<[f32; 2]>, token: Token) {
    if let Err(why) = traced(list, lookup, slots, viewport, token) {
        blocked(why);
    }
}

/// Whether a pipeline with these stage programs is the drawn form of the reflection trace.
pub(crate) fn trace_stages(mut programs: impl Iterator<Item = u64> + Clone) -> bool {
    programs.clone().any(|program| program == TRACE_VERTEX) && programs.any(|program| TRACE_PIXEL.contains(&program))
}

/// Notes the drawn form of the trace for the frame whose constants it carries; a draw at another extent than the render size is another view and is left alone.
pub(crate) fn trace_drawn(list: &HostList, viewport: Option<[f32; 4]>, lookup: Lookup<'_>) {
    let Some(viewport) = viewport else { return };
    if let Some(frame) = state::boot_frame() {
        boot_trace(list, frame, lookup, DRAWN_TRACE, Some(viewport));
        return;
    }
    let [x, y, w, h] = viewport;
    if x != 0.0 || y != 0.0 {
        return;
    }
    let viewport = Some([w, h]);
    let token = match frame_value(lookup) {
        Some(value) => token_at(Some(value)),
        None => sighted(None, Sight::Sibling),
    };
    if viewport.is_none() || !token.issued || !(token.raw || asked()) {
        return;
    }
    capture(list, lookup, DRAWN_TRACE, viewport, token);
}

fn prepare() {
    if PREPARED.load(Relaxed) || !state::preparing() {
        return;
    }
    PREPARED.store(true, Relaxed);
    let made = |pass: HostPass, result: Result<(), &'static str>| {
        if let Err(why) = result {
            tracing::warn!("LARP_RR_RAW_HOST_PASS pass={} refused=\"{why}\"", pass.name());
        }
        state::note_host_pso(pass, result.is_ok());
    };
    made(HostPass::Energy, energy::prepare());
    made(HostPass::Water, layers::prepare());
    made(HostPass::Alpha, layers::prepare());
    made(HostPass::Distance, distance::prepare().and_then(|()| hit::prepare()));
    if let Err(why) = indirect::warm() {
        tracing::warn!("LARP_RR_RAW_INDIRECT refused=\"{why}\"");
    }
    if state::words_asked()
        && let Err(why) = energy::prepare_counts()
    {
        tracing::warn!("LARP_RR_RAW_WORDS refused=\"{why}\"");
    }
}

fn poll_words() {
    seen().readbacks.retain(|readback| match readback.poll() {
        Ok(Some(counts)) => {
            state::note_words(state::Words {
                serial: counts.serial as u16,
                sentinel: counts.sentinel,
                canon_nan: counts.canon_nan,
            });
            false
        }
        Ok(None) => true,
        Err(_) => false,
    });
}

fn unit_factor(fault: Option<Fault>) -> f32 {
    if fault == Some(Fault::Energy) { 1.0 } else { 0.0 }
}

fn tint(fault: Option<Fault>) -> f32 {
    if fault == Some(Fault::Tint) { 1.3 } else { 1.0 }
}

const STAMP_POLLS: usize = 16;

fn drain_stamps(
    mut poll: impl FnMut() -> Result<Option<(u64, hit::Stamp)>, (u64, &'static str)>,
    mut report: impl FnMut(u64, bool, Option<&'static str>),
) {
    for _ in 0..STAMP_POLLS {
        match poll() {
            Ok(None) => return,
            Ok(Some((serial, stamp))) => report(serial, stamp == hit::Stamp::Matched, None),
            Err((serial, why)) => report(serial, false, Some(why)),
        }
    }
}

pub(crate) fn poll_stamps() {
    state::poll_boot_reports();
    drain_stamps(hit::poll_stamp, |serial, matched, lost| {
        if let Some(why) = lost {
            blocked(why);
        }
        state::stamped(serial, matched);
    });
}

fn present_armed(list: &HostList) {
    prepare();
    poll_stamps();
    poll_words();
    state::judge();
    let present = crate::queue::presented();
    retire_views(&mut seen(), present);
    if present.is_multiple_of(120) {
        let counts = surfaces::counts();
        tracing::info!(
            present, water_captured = counts.water_captured, glass_captured = counts.glass_captured,
            water_recorded = counts.water_recorded, glass_recorded = counts.glass_recorded, water_dropped = counts.water_dropped,
            glass_dropped = counts.glass_dropped, owners_dropped = counts.owners_dropped,
            water_no_owners = counts.water_no_owners, glass_no_owners = counts.glass_no_owners,
            water_unused = counts.water_unused, glass_unused = counts.glass_unused,
            water_superseded = counts.water_superseded, glass_superseded = counts.glass_superseded,
            ring_miss = counts.ring_miss, predicated_captures = counts.predicated_captures,
            "LARP_RR_RAW_SURFACES"
        );
    }
    let clock = if state::boot_mode() {
        Some(present + 1)
    } else {
        state::clock()
    };
    if let Some(clock) = clock
        && let Err(why) = hit::present(list, clock)
    {
        blocked(why);
    }
}

fn present_with(armed: bool, run: impl FnOnce()) {
    if armed {
        run();
    }
}

/// The present-time work of an armed boot: host passes are prepared once, late reports are read and the clock of the next frame is written.
pub(crate) fn present(list: &HostList) {
    present_with(armed(), || present_armed(list));
    if state::finish() && !crate::rr::asked() {
        // Kept on for the raw reflections alone.
        crate::rr::release_guides();
    }
}

/// The title begins its frame reset: where raw reflections are to end, they end here, ahead of
/// all it makes again. True if they did.
pub(crate) fn frame_reset() -> bool {
    let ended = state::frame_reset();
    if ended {
        drop_held();
        crate::rr::release_guides();
    }
    ended
}

/// The token an upscaler evaluate runs under: the one the opaque resolve of this frame ran under.
pub(crate) fn begin_eval(reconstruction_capable: bool) -> state::Eval {
    if !armed() || state::boot_mode() {
        return state::Eval::STOCK;
    }
    let eval = state::begin_eval(reconstruction_capable);
    EVAL_RAW.store(eval.raw, Relaxed);
    eval
}

/// Reports how the evaluate begun last ended; false means the result must not count as an RR fallback.
pub(crate) fn evaluated(reconstructed: Option<bool>) -> bool {
    state::boot_mode() || state::evaluated(reconstructed)
}

/// Whether the resolve snapshot of the stock hit distance has no reader this frame: the frame being recorded and the last evaluate are both raw.
pub(crate) fn replaces_snapshot() -> bool {
    replaces_hit() && frame_token().raw
}

/// Whether the evaluate being recorded takes its hit distance from the raw chain instead of the resolve snapshot.
pub(crate) fn replaces_hit() -> bool {
    armed() && (state::boot_mode() || EVAL_RAW.load(Relaxed))
}

fn hit_chain(
    list: &HostList,
    token: Token,
    depth: &ID3D12Resource,
    diffuse_albedo: &ID3D12Resource,
    targets: guides::Targets<'_>,
    render: [u32; 2],
    jitter: [f32; 2],
) -> Result<(), &'static str> {
    let frame = state::frame_of(token);
    let trace = hit::take(hit::View { frame, depth_serial: depth.as_raw() as u64, render }, jitter)?;
    let copies = seen()
        .traces
        .iter()
        .rev()
        .find(|traced| {
            traced.frame == frame && traced.distance.texture == trace.distance && traced.owners.texture == trace.owners
        })
        .map(|traced| (traced.distance.clone(), traced.owners.clone()))
        .ok_or("the trace of this frame is no longer held")?;
    let _readable = readable(list, [&copies.0, &copies.1].map(|copy| (copy, Binding::None)))?;
    let key = Some(surfaces::FrameKey::Legacy(frame));
    record_surface_chain(list, &trace, depth, diffuse_albedo, targets, jitter, token, u64::from(token.serial), key)
}

/// Records the optional layers with the matched trace's frame key and keeps their
/// title-resource transitions active until all guide passes have been recorded. `serial`: what the
/// card reports on these distances by ([`state::stamped`]).
#[allow(clippy::too_many_arguments)]
pub(crate) fn record_surface_chain(
    list: &HostList,
    trace: &hit::Matched,
    depth: &ID3D12Resource,
    diffuse_albedo: &ID3D12Resource,
    targets: guides::Targets<'_>,
    jitter: [f32; 2],
    token: Token,
    serial: u64,
    key: Option<surfaces::FrameKey>,
) -> Result<(), &'static str> {
    let render = trace.view.render;
    let surface_guides = token.raw && token.knobs.guides;
    let held = key.filter(|_| surface_guides)
        .map(|key| surfaces::take_for_eval(key, &surfaces::Place::of(list))).unwrap_or_default();
    let policy = if surface_guides { surfaces::GuidePolicy::Surfaces } else { surfaces::GuidePolicy::Off };
    let mut layers = held.layers(list, surfaces::Scene { depth, render, grid: trace.grid, diffuse_albedo, policy });
    let inputs = ChainInputs { water: layers.water.take(), glass: layers.glass.take(), motion: None };
    let (water, glass) = (inputs.water.is_some(), inputs.glass.is_some());
    let result = record_chain(list, trace, depth, targets, render, jitter, serial, inputs);
    drop(layers);
    result.map(|_| surfaces::note_recorded(water, glass))
}

/// Optional surface plans share the same trace, scene depth and output textures.
struct ChainInputs<'a> {
    pub water: Option<guides::water::Inputs<'a>>,
    pub glass: Option<guides::glass::Inputs<'a>>,
    pub motion: Option<guides::ChainMotion<'a>>,
}

fn record_chain<'a>(
    list: &HostList,
    trace: &'a hit::Matched,
    depth: &'a ID3D12Resource,
    targets: guides::Targets<'a>,
    render: [u32; 2],
    jitter: [f32; 2],
    serial: u64,
    inputs: ChainInputs<'a>,
) -> Result<guides::ChainOutput<'a>, &'static str> {
    guides::record_chain(list, guides::Chain {
        trace, depth, targets, render, jitter, serial,
        water: inputs.water, glass: inputs.glass, motion: inputs.motion,
    })
}

/// Writes the raw hit distance of the evaluated frame into the decode targets; false binds no hit distance and taints the frame.
pub(crate) fn guide_hit(
    list: &HostList,
    depth: Option<&ID3D12Resource>,
    diffuse_albedo: &ID3D12Resource,
    targets: guides::Targets<'_>,
    render: [u32; 2],
    jitter: [f32; 2],
) -> bool {
    let token = state::evaluating();
    let written = match depth {
        Some(depth) if token.raw => hit_chain(list, token, depth, diffuse_albedo, targets, render, jitter),
        Some(_) => Err("the evaluated frame is not raw"),
        None => Err("the evaluate has no depth"),
    };
    if let Err(why) = written {
        state::taint(Taint::Refused(why));
    }
    state::note_hit_bound(written.is_ok());
    written.is_ok()
}

/// Drops what the chain holds of the title's resources, on the teardown of ray reconstruction and
/// before the title's targets are made again at another size.
pub(crate) fn clear() {
    if !armed() {
        return;
    }
    poll_stamps();
    state::reset_boot_generation();
    drop_held();
}

fn drop_held() {
    surfaces::clear();
    hit::clear();
    guides::clear();
    let mut seen = seen();
    seen.rays.clear();
    seen.boot_prepass_rays = None;
    seen.boot_rays = None;
    seen.boot_views.clear();
    seen.traces.clear();
    seen.readbacks.clear();
    drop(seen);
    crate::rr::release_raw_picture();
    UNMADE.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clear();
    EVAL_RAW.store(false, Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rrraw_resolve_output_takes_what_the_program_writes_and_refuses_views_and_counters() {
        let host = crate::host::host().unwrap();
        let list = host.new_list().unwrap();
        let mut fixture = energy::tests::Fixture::on_device(host.device.clone());
        let texture = fixture.texture([4, 4], DXGI_FORMAT_R32_UINT, 4, &[0; 64], energy::GUIDES_READ, true);
        let read_only = stable_texture([4, 4], DXGI_FORMAT_R32_UINT).unwrap();
        let bind = |texture: &ID3D12Resource, binding| Bound {
            // What the texture was left in last, by whichever list, is no answer.
            copy: Arc::new(HostTexture::new_for_test(texture.clone(), crate::barriers::LAYOUT_COMMON)),
            words: None, title: std::ptr::null(), unordered: binding == Binding::Write, binding,
        };
        let written = |_| Some(bind(&texture, Binding::Write));
        for transition in [false, true] {
            assert_eq!(output_view(&list, View::Unordered(1, 0, None), written, transition).map(|(_, layout)| layout),
                Ok(crate::barriers::LAYOUT_UNORDERED_ACCESS));
        }
        assert_eq!(output_view(&list, View::Unordered(1, 0, None), |_| Some(bind(&texture, Binding::None)), true).err(),
            Some("UAV layout is untracked"));
        assert_eq!(output_view(&list, View::Shader(1, None), written, true).err(), Some("descriptor is an SRV"));
        assert_eq!(output_view(&list, View::Unordered(1, 2, None), written, true).err(), Some("UAV has a counter"));
        assert_eq!(
            output_view(&list, View::Unordered(1, 0, None), |_| Some(bind(&read_only, Binding::Write)), true).err(),
            Some("host texture lacks ALLOW_UNORDERED_ACCESS")
        );
        list.close();
    }

    #[test]
    fn a_layout_comes_from_the_list_and_its_program_never_from_another_list() {
        use crate::barriers::{ACCESS_COPY_SOURCE, ACCESS_SHADER_RESOURCE, ACCESS_UNORDERED_ACCESS, LAYOUT_COMMON,
            LAYOUT_COPY_DEST, LAYOUT_COPY_SOURCE, LAYOUT_SHADER_RESOURCE, LAYOUT_UNORDERED_ACCESS, holds};
        const ALL: [u32; 6] = [u32::MAX, 0, 0, 0, 0, 0];
        let host = crate::host::host().unwrap();
        let mut fixture = energy::tests::Fixture::on_device(host.device.clone());
        let texture = fixture.texture([4, 4], DXGI_FORMAT_R32_UINT, 4, &[0; 64], energy::GUIDES_READ, true);
        let copy = Arc::new(HostTexture::new_for_test(texture, LAYOUT_COMMON));
        // Three lists of a frame: `earlier` runs first and `later` last. They are translated the
        // other way round, and `later` is even submitted before `now` asks.
        let [earlier, now, later, canceled] = std::array::from_fn(|_| host.new_list().unwrap());
        later.stated(&copy, ALL, LAYOUT_COPY_DEST, false);
        canceled.stated(&copy, ALL, LAYOUT_COPY_SOURCE, false);
        later.close();
        host.wait_for_test(&[&later]);
        let ask = |list: &HostList| [Binding::Read, Binding::Write, Binding::None].map(|how| list.layout_behind(&copy, how));
        let [read, write, unbound] = ask(&now);
        assert!([ACCESS_SHADER_RESOURCE, ACCESS_COPY_SOURCE].iter().all(|&access| holds(read.unwrap(), access)));
        assert!(holds(write.unwrap(), ACCESS_UNORDERED_ACCESS));
        assert_eq!(unbound, None, "nothing on this list tells, so the pass declines");
        earlier.stated(&copy, ALL, LAYOUT_SHADER_RESOURCE, false);
        assert_eq!(ask(&now), [read, write, unbound], "an earlier list translated late changes nothing");
        assert_eq!(ask(&earlier), [Some(LAYOUT_SHADER_RESOURCE); 3]);
        // The list's own last barrier wins over what the binding says.
        now.stated(&copy, ALL, LAYOUT_SHADER_RESOURCE, false);
        now.stated(&copy, ALL, LAYOUT_UNORDERED_ACCESS, true);
        assert_eq!(ask(&now), [Some(LAYOUT_UNORDERED_ACCESS); 3]);
        [earlier, now, canceled].iter().for_each(|list| list.close());
    }

    #[test]
    fn rrraw_gpu_water_bias_uses_a_dedicated_snapshot() {
        let host = crate::host::host().unwrap();
        let list = host.new_list().unwrap();
        let size = surfaces::BIAS_BYTES as u64;
        let source = hit::make_buffer(
            &host.device, size, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_COMMON,
        ).unwrap();
        let (upload, mapped) = host.upload_buffer(crate::hostmem::Pool::Bind, size).unwrap();
        let bias_at = size - 4;
        unsafe {
            mapped.add(bias_at as usize).cast::<u32>().write_unaligned(0.375f32.to_bits());
            list.list.CopyBufferRegion(&source, 0, &upload, 0, size);
        }
        let snapshot = snapshot_water_bias(&list, energy::BufferSlice {
            resource: &source, offset: 0, size: size as u32,
        }).unwrap();
        assert_ne!(snapshot, source);
        let readback = hit::make_buffer(
            &host.device, 4, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_COPY_DEST,
        ).unwrap();
        let barrier = crate::barriers::Buffer::whole(
            [crate::barriers::SYNC_ALL, crate::barriers::SYNC_COPY],
            [crate::barriers::ACCESS_SHADER_RESOURCE, crate::barriers::ACCESS_COPY_SOURCE],
            &snapshot,
        );
        crate::barriers::record_buffers(&list, &[barrier]);
        unsafe { list.list.CopyBufferRegion(&readback, 0, &snapshot, bias_at, 4) };
        list.close();
        host.wait_for_test(&[&list]);
        let mut mapped = std::ptr::null_mut();
        unsafe {
            readback.Map(0, Some(&D3D12_RANGE { Begin: 0, End: 4 }), Some(&mut mapped)).unwrap();
            assert_eq!(mapped.cast::<u32>().read_unaligned(), 0.375f32.to_bits());
            readback.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
        }
    }

    #[test]
    fn rr_raw_views_of_a_depth_the_title_left_make_room() {
        assert!(in_use(100, 100) && in_use(100, 108));
        assert!(!in_use(100, 109));
        assert!(in_use(101, 100), "one used by a later frame already");
        // At a present: four that the same frame used last, and an older one.
        let mut views = vec![("old", 99), ("a", 100), ("b", 100), ("c", 100), ("d", 100)];
        let mut left = |now| {
            retire(&mut views, |view| view.1, now);
            views.iter().map(|view| view.0).collect::<Vec<_>>()
        };
        assert_eq!(left(107), ["old", "a", "b", "c", "d"]);
        assert_eq!(left(108), ["a", "b", "c", "d"], "the card may still read them");
        for now in 109..5000 {
            assert_eq!(left(now), ["d"], "one for when the title comes back, however long a menu is shown");
        }
        retire(&mut Vec::<u64>::new(), |&used| used, 5000);
    }

    /// The title's description of a view of one mip, slice and plane, as its words.
    fn words(unordered: bool, array: bool, [mip, slice, plane]: [u32; 3]) -> Option<[u32; 10]> {
        let mut words = [0u32; 10];
        // SAFETY: neither description is longer than the words, and all of both is plain numbers.
        unsafe {
            if unordered {
                words.as_mut_ptr().cast::<D3D12_UNORDERED_ACCESS_VIEW_DESC>().write_unaligned(D3D12_UNORDERED_ACCESS_VIEW_DESC {
                    Format: DXGI_FORMAT_R32_UINT,
                    ViewDimension: if array { D3D12_UAV_DIMENSION_TEXTURE2DARRAY } else { D3D12_UAV_DIMENSION_TEXTURE2D },
                    Anonymous: if array {
                        D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                            Texture2DArray: D3D12_TEX2D_ARRAY_UAV { MipSlice: mip, FirstArraySlice: slice, ArraySize: 1, PlaneSlice: plane },
                        }
                    } else {
                        D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV { MipSlice: mip, PlaneSlice: plane } }
                    },
                });
            } else {
                words.as_mut_ptr().cast::<D3D12_SHADER_RESOURCE_VIEW_DESC>().write_unaligned(D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: DXGI_FORMAT_R32_UINT,
                    ViewDimension: if array { D3D12_SRV_DIMENSION_TEXTURE2DARRAY } else { D3D12_SRV_DIMENSION_TEXTURE2D },
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: if array {
                        D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                            Texture2DArray: D3D12_TEX2D_ARRAY_SRV {
                                MostDetailedMip: mip, MipLevels: 1, FirstArraySlice: slice, ArraySize: 1, PlaneSlice: plane,
                                ResourceMinLODClamp: 0.0,
                            },
                        }
                    } else {
                        D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                            Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: mip, MipLevels: 1, PlaneSlice: plane, ResourceMinLODClamp: 0.0 },
                        }
                    },
                });
            }
        }
        Some(words)
    }

    #[test]
    fn a_binding_tells_only_of_the_first_subresource_and_only_if_no_other_disagrees() {
        const TITLE: usize = 0x1000;
        let title = TITLE as This;
        let told = |unordered: bool| if unordered { Binding::Write } else { Binding::Read };
        let read = |words| View::Shader(TITLE, words);
        let write = |words| View::Unordered(TITLE, 0, words);
        for unordered in [false, true] {
            // Behind a program that uses the very view asked for.
            let of = |words: Option<[u32; 10]>| {
                let view = if unordered { write(words) } else { read(words) };
                behind_program([view].into_iter(), || binding_of(title, unordered, words.as_ref()))
            };
            assert_eq!(of(None), told(unordered), "the view a null description makes");
            for array in [false, true] {
                assert_eq!(of(words(unordered, array, [0; 3])), told(unordered));
                for other in [[1, 0, 0], [0, 0, 1]].into_iter().chain(array.then_some([0, 1, 0])) {
                    assert_eq!(part(unordered, words(unordered, array, other).as_ref()), Part::Other, "{other:?}");
                    assert_eq!(of(words(unordered, array, other)), Binding::None);
                }
            }
            let mut unknown = words(unordered, false, [0; 3]).unwrap();
            unknown[1] = 0;
            assert_eq!(of(Some(unknown)), Binding::None);
            let sure_beside_it = behind_program(
                [if unordered { read(Some(unknown)) } else { write(Some(unknown)) }, if unordered { write(None) } else { read(None) }]
                    .into_iter(),
                || binding_of(title, unordered, None),
            );
            assert_eq!(sure_beside_it, if part(!unordered, Some(&unknown)) == Part::Unknown { Binding::None } else { told(unordered) });
        }

        let both = || [binding_of(title, false, None), binding_of(title, true, None)];
        let (reads, writes, unsure) =
            ([Binding::Read, Binding::None], [Binding::None, Binding::Write], [Binding::None; 2]);
        for (views, expected) in [
            (vec![read(None), write(None)], unsure),
            (vec![write(None), read(None)], unsure),
            (vec![read(None), read(None), View::Shader(TITLE + 1, None), write(words(true, false, [0; 3]))], unsure),
            // Of the view it does not use nothing is known, whatever its tables hold.
            (vec![read(None), read(None), View::Unordered(TITLE + 1, 0, None)], reads),
            (vec![write(None), View::Shader(TITLE + 1, None)], writes),
            (vec![View::Shader(TITLE + 1, None), View::Unordered(TITLE + 2, 0, None)], unsure),
            (vec![], unsure),
            // A mip chain the program writes one level of and reads another.
            (vec![read(words(false, false, [1, 0, 0])), write(None)], writes),
            (vec![read(None), write(words(true, false, [1, 0, 0]))], reads),
            (vec![read(words(false, false, [1, 0, 0])), write(words(true, false, [1, 0, 0]))], unsure),
        ] {
            assert_eq!(behind_program(views.into_iter(), both), expected);
            assert_eq!(both(), unsure, "and nothing of it is left for the next program");
        }
    }

    #[test]
    fn an_input_is_the_first_subresource_and_nothing_that_was_written_through_an_alias() {
        let texture = stable_texture([4, 4], DXGI_FORMAT_R32_UINT).unwrap();
        let copy = Arc::new(HostTexture::new_for_test(texture, crate::barriers::LAYOUT_COMMON));
        const TITLE: usize = 0x1000;
        let bound = |unordered, words: Option<[u32; 10]>| {
            let view = if unordered { View::Unordered(TITLE, 0, words) } else { View::Shader(TITLE, words) };
            let binding = behind_program([view].into_iter(), || binding_of(TITLE as This, unordered, words.as_ref()));
            Bound { copy: copy.clone(), title: std::ptr::null(), unordered, binding, words }
        };
        for unordered in [false, true] {
            assert!(bound(unordered, None).into_input(false).is_ok());
            assert!(bound(unordered, words(unordered, false, [0; 3])).into_input(false).is_ok());
            for other in [[1, 0, 0], [0, 0, 1]] {
                assert!(bound(unordered, words(unordered, false, other)).into_input(false).is_err(), "{other:?}");
            }
        }
        let read = bound(false, None).into_input(true).unwrap_or_else(|why| panic!("{why}"));
        assert!(Arc::ptr_eq(&read.copy, &copy) && read.binding == Binding::Read);
        assert_eq!(bound(true, None).into_input(true).err(), Some("a raw reflection input was written through an alias"));
    }

    #[test]
    fn a_texture_read_through_bindings_that_disagree_needs_a_barrier_of_the_list() {
        use crate::barriers::{LAYOUT_COMMON, LAYOUT_SHADER_RESOURCE, LAYOUT_UNORDERED_ACCESS};
        const ALL: [u32; 6] = [u32::MAX, 0, 0, 0, 0, 0];
        let host = crate::host::host().unwrap();
        let mut fixture = energy::tests::Fixture::on_device(host.device.clone());
        let texture = fixture.texture([4, 4], DXGI_FORMAT_R32_UINT, 4, &[0; 64], energy::GUIDES_READ, true);
        let copy = Arc::new(HostTexture::new_for_test(texture, LAYOUT_COMMON));
        let list = host.new_list().unwrap();
        let moved = |list: &HostList, bindings: &[Binding]| {
            readable(list, bindings.iter().map(|&binding| (&copy, binding))).map(|held| held.back.len())
        };
        use Binding::{None as Nothing, Read, Write};
        for (bindings, expected) in [
            (&[Read][..], Some(0)), (&[Write], Some(1)), (&[Nothing], None),
            (&[Read, Read], Some(0)), (&[Read, Nothing], Some(0)), (&[Nothing, Read], Some(0)), (&[Nothing, Write, Write], Some(1)),
            (&[Read, Write], None), (&[Write, Read], None), (&[Read, Write, Read], None), (&[Nothing, Write, Read, Nothing], None),
        ] {
            assert_eq!(moved(&list, bindings).ok(), expected, "{bindings:?}");
        }
        // Written, read and written again on one list: its last barrier tells, whatever is bound.
        for (layout, expected) in [(LAYOUT_UNORDERED_ACCESS, 1), (LAYOUT_SHADER_RESOURCE, 0), (LAYOUT_UNORDERED_ACCESS, 1)] {
            list.stated(&copy, ALL, layout, false);
            for bindings in [&[Read, Write][..], &[Write, Read], &[Nothing]] {
                assert_eq!(moved(&list, bindings), Ok(expected), "{bindings:?} in {layout}");
            }
        }
        list.close();
    }

    /// The rays of a trace the card had nothing to do for: the copy is skipped with it, the words
    /// of before stay, and the count says so, which leaves the frame without rays of its own.
    #[test]
    fn a_copy_behind_a_count_of_zero_leaves_its_target_and_is_not_counted() {
        use energy::tests::{Fixture, bytes_u32};
        let host = crate::host::host().unwrap();
        let list = host.new_list().unwrap();
        let mut f = Fixture::on_device(host.device.clone());
        let format = DXGI_FORMAT_R32_UINT;
        let source = f.texture([2, 1], format, 4, &bytes_u32([33, 44]), energy::GUIDES_READ, false);
        let target = f.texture([2, 1], format, 4, &bytes_u32([11, 22]), energy::GUIDES_READ, false);
        let uploads = std::mem::replace(&mut f.list, list.list.clone());
        let counts = indirect::tests::words(&list, &[0, 1, 1, 1, 1]);
        let copy = Arc::new(HostTexture::new_for_test(source, crate::barriers::LAYOUT_SHADER_RESOURCE));
        let mut seen = Vec::new();
        let mut reads = Vec::new();
        for offset in [0, 4] {
            let asked = indirect::Asked { args: (&counts, 8), stride: 12, records: 1, count: Some((&counts, offset)) };
            indirect::prepare(&list, &asked, true).unwrap().run(&list, || {
                seen.push(indirect::condition().unwrap());
                copy_to_stable(&list, (&copy, Binding::Read), &target, [2, 1], format).unwrap();
            });
            reads.push(f.read(&target, 4, energy::GUIDES_READ));
        }
        assert!(copy_to_stable(&list, (&copy, Binding::None), &target, [2, 1], format).is_err());
        f.run_lists(&[&uploads, &f.list]);
        assert_eq!(seen.iter().map(indirect::Count::nonempty).collect::<Vec<_>>(), [Some(false), Some(true)]);
        let words: Vec<Vec<u32>> = reads.iter().map(|read| read.u32_words().to_vec()).collect();
        assert_eq!(words, [[11, 22], [33, 44]]);
    }

    /// The streaming runs out of memory while a pass has looked at whether it may read, but has not
    /// taken its texture yet.
    #[test]
    fn a_pass_that_was_let_in_takes_no_texture_that_may_share_memory() {
        if !state::tests::alone("LARP_TEST_RR_RAW_PAUSED_READER", &[]) {
            return;
        }
        state::tests::arm_beer();
        let own = Arc::new(());
        let held = own_memory(|| Some(own.clone())).expect("nothing shares memory yet");
        let (at_the_door, waiting) = std::sync::mpsc::channel();
        let (go_on, paused) = std::sync::mpsc::channel::<Arc<()>>();
        let reader = std::thread::spawn(move || {
            assert!(state::reads());
            own_memory(|| {
                at_the_door.send(()).unwrap();
                // What it finds is what the pool published meanwhile.
                paused.recv().ok()
            }).is_none()
        });
        waiting.recv().unwrap();
        state::refuse_reads("too little video memory for their textures");
        go_on.send(Arc::new(())).unwrap();
        assert!(reader.join().unwrap(), "it is not read");
        assert!(own_memory(|| Some(())).is_none());
        // One of before is its reader's until the card is done with it.
        assert_eq!(Arc::strong_count(&held), 2);
    }

    #[test]
    fn rr_raw_a_texture_that_could_not_be_made_is_not_asked_for_at_every_frame() {
        let tries = std::cell::Cell::new(0);
        let make = |size, works: bool| made_once("a test", size, DXGI_FORMAT_R32_UINT, || {
            tries.set(tries.get() + 1);
            if works { Ok(()) } else { Err("no memory") }
        });
        assert_eq!(make([4, 4], false), Err("no memory"));
        for _ in 0..3 {
            assert!(make([4, 4], true).is_err());
        }
        assert_eq!(tries.get(), 1);
        assert_eq!((make([8, 8], true), make([8, 8], true)), (Ok(()), Ok(())), "what was made may be made again");
        assert_eq!(tries.get(), 3);
    }

    fn forbidden(_: usize, _: u64) -> Option<View> {
        panic!("an unarmed boot looked a binding up");
    }

    #[test]
    fn rr_raw_unset_flag_makes_every_wired_entry_a_false_branch() {
        assert!(!armed());
        assert_eq!(state::role_of(state::RESOLVE), None);
        present_with(armed(), || panic!("an unarmed boot ran the present work"));
        assert_eq!(begin_eval(true), state::Eval::STOCK);
        assert!(evaluated(Some(false)));
        assert!(!replaces_hit());
        assert!(!replaces_snapshot());
        clear();
        assert_eq!(PREPARED.load(Relaxed), false);
        assert_eq!(BLOCKS.load(Relaxed), 0);
        assert_eq!(state::evaluating(), Token::STOCK);
        let looked = std::panic::catch_unwind(|| frame_value(&forbidden));
        assert!(looked.is_err(), "the control: the lookup an armed entry makes does panic here");

        let mut ran = false;
        present_with(true, || ran = true);
        assert!(ran, "the control: the same call runs the present work when armed");
    }

    #[test]
    fn rr_raw_drawn_trace_is_recognized_by_its_vertex_and_either_pixel_program() {
        for pixel in TRACE_PIXEL {
            assert!(trace_stages([TRACE_VERTEX, pixel].into_iter()));
            assert!(trace_stages([pixel, TRACE_VERTEX].into_iter()));
            assert!(!trace_stages([pixel].into_iter()), "the control: the pixel program alone is another draw");
        }
        assert!(!trace_stages([TRACE_VERTEX, state::RESOLVE].into_iter()));
        assert!(!trace_stages([TRACE_VERTEX].into_iter()));
    }

    #[test]
    fn rr_raw_fence_delayed_stamp_reports_the_original_serial() {
        use hit::Stamp::{Matched, Mismatched};
        let mut reports = [
            Ok(Some((65_539, Mismatched))), Ok(Some((65_540, Matched))),
            Err((65_541, "lost")), Ok(None), Ok(Some((65_542, Mismatched))),
        ].into_iter();
        let mut verdicts = Vec::new();
        drain_stamps(|| reports.next().unwrap(), |serial, matched, lost| verdicts.push((serial, matched, lost)));
        assert_eq!(verdicts, [(65_539, false, None), (65_540, true, None), (65_541, false, Some("lost"))]);
        let mut count = 0;
        drain_stamps(|| Err((1, "lost")), |_, _, _| count += 1);
        assert_eq!(count, STAMP_POLLS);
    }

    #[test]
    fn rr_raw_secondary_no_record_does_not_read_descriptors_or_revoke_primary() {
        let render = [2560, 1440];
        let primary = [0.0, 0.0, 2560.0, 1440.0];
        assert!(matches_viewport(render, primary));
        let mut active = Some("primary");
        for viewport in [[0.0, 0.0, 1280.0, 720.0], [0.0, 4.0, 2560.0, 1440.0], [0.0, 0.0, f32::NAN, 1440.0]] {
            if matches_viewport(render, viewport) {
                active = None;
            }
        }
        assert_eq!(active, Some("primary"));
    }

    #[test]
    fn rr_raw_fault_magnitudes_are_the_exact_off_values_without_a_fault() {
        assert_eq!((unit_factor(None).to_bits(), tint(None).to_bits()), (0.0f32.to_bits(), 1.0f32.to_bits()));
        assert_eq!((unit_factor(Some(Fault::Tint)), tint(Some(Fault::Energy))), (0.0, 1.0));
        assert_eq!((unit_factor(Some(Fault::Energy)), tint(Some(Fault::Tint))), (1.0, 1.3), "the control: each fault moves its own value");
    }

    #[test]
    fn rr_raw_constants_are_read_as_words_and_floats_at_their_offsets() {
        let mut bytes = [0u8; FRAME_BYTES];
        bytes[FRAME_VALUE..FRAME_VALUE + 4].copy_from_slice(&0xdead_beefu32.to_le_bytes());
        bytes[0x190..0x194].copy_from_slice(&1.5f32.to_le_bytes());
        bytes[0x90..0x94].copy_from_slice(&0.25f32.to_le_bytes());
        bytes[0x74..0x78].copy_from_slice(&9u32.to_le_bytes());
        assert_eq!(word(&bytes, FRAME_VALUE), 0xdead_beef);
        assert_eq!([float(&bytes, 0x190), float(&bytes, 0x90)], [1.5, 0.25]);
        assert_eq!(float(&bytes, 0x74).to_bits(), 9, "an integer word survives the float carrier bit for bit");
        assert_ne!(word(&bytes, FRAME_VALUE - 4), 0xdead_beef, "the control: the neighbouring word is not the frame value");
    }
}

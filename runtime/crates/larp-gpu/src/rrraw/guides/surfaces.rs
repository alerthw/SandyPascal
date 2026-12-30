// Ported from larp-more-better v0.8.1 (GPL-3.0-or-later); the raw reflections are Beer by Foxhound's.
use std::sync::atomic::{AtomicU64, Ordering::{Acquire, Relaxed}};
use std::sync::{Arc, Mutex, MutexGuard};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use crate::barriers;
use crate::descriptor::View;
use crate::host::HostList;
use crate::object::This;
use crate::resource::HostTexture;

use super::super::distance::depth_view;
use super::super::energy::{
    BufferSlice, Constants, WriteView, check_texture, texture_desc, validate_slice,
};
use super::super::{Binding, binding_of, own_memory, state};
use super::{glass, ray_views, water};

pub(crate) type Slot = (usize, u64);
pub(crate) type Lookup<'a> = &'a dyn Fn(usize, u64) -> Option<View>;

pub(crate) const FRAME: Slot = (0, 1032);
pub(crate) const WATER_SURFACE: Slot = (1, 72);
pub(crate) const WATER_DEPTH: Slot = (1, 24);
pub(crate) const WATER_HIT: Slot = (1, 120);
pub(crate) const WATER_OWNERS: Slot = (1, 40);
pub(crate) const GLASS_LAYER: Slot = (0, 936);
pub(crate) const GLASS_DISTANCE: Slot = (1, 16);
pub(crate) const GLASS_OWNERS: Slot = (1, 40);
pub(crate) const BIAS_BYTES: usize = water::BIAS_AT as usize + 4;

const FRAMES_KEPT: usize = 8;
const SURFACE_FORMATS: &[DXGI_FORMAT] =
    &[DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R8G8B8A8_TYPELESS];
const DEPTH_FORMATS: &[DXGI_FORMAT] = &[
    DXGI_FORMAT_R32_FLOAT,
    DXGI_FORMAT_R32_TYPELESS,
    DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS,
    DXGI_FORMAT_R32G8X24_TYPELESS,
];
const RAY_FORMATS: &[DXGI_FORMAT] = &[DXGI_FORMAT_R16G16_FLOAT];
const OWNER_FORMATS: &[DXGI_FORMAT] = &[DXGI_FORMAT_R32_UINT, DXGI_FORMAT_R32_TYPELESS];
const LAYER_FORMATS: &[DXGI_FORMAT] = &[DXGI_FORMAT_R32G32_UINT, DXGI_FORMAT_R32G32_TYPELESS];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GuidePolicy {
    Off,
    Surfaces,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Shader,
    Unordered,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Alias {
    None,
    Live,
    Stale,
}

/// Of a view of a texture whose memory `source` has in the title. What the title read through it is
/// in the copy the layer made of that one, or in the one `resolve` makes now. What it wrote through
/// it is not where the title looks for it (as `Bound::into_input` has it).
fn alias_state<T: Copy>(source: Option<T>, kind: Kind, used_by_title: bool, resolve: impl FnOnce(T) -> bool) -> Alias {
    match source {
        None => Alias::None,
        Some(source) if kind == Kind::Shader && (used_by_title || resolve(source)) => Alias::Live,
        Some(_) => Alias::Stale,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Use {
    Read,
    Write,
}

#[derive(Clone)]
pub(crate) struct TitleView {
    copy: Arc<HostTexture>,
    kind: Kind,
    /// What the program that has it bound tells of its layout.
    binding: Binding,
    counter: bool,
    words: Option<[u32; 10]>,
    alias: Alias,
    /// A snapshot of the layer's own ([`snapshot`]): the format the title read or wrote it as.
    shown: Option<DXGI_FORMAT>,
}

impl TitleView {
    pub(crate) fn bound(list: &HostList, view: Option<View>, used_by_title: bool) -> Option<Self> {
        let (resource, kind, counter, words) = match view? {
            View::Shader(resource, words) => (resource, Kind::Shader, false, words),
            View::Unordered(resource, counter, words) => {
                (resource, Kind::Unordered, counter != 0, words)
            }
            _ => return None,
        };
        let this = resource as This;
        let copy = own_memory(|| crate::resource::host_copy(this))?;
        let binding = binding_of(this, kind == Kind::Unordered, words.as_ref());
        let alias = alias_state(crate::resource::alias_of(this), kind, used_by_title, |source| {
            crate::texture::alias(list, this, source)
        });
        Some(Self {
            copy,
            kind,
            binding,
            counter,
            words,
            alias,
            shown: None,
        })
    }

    pub(crate) fn of_copy(copy: Arc<HostTexture>, kind: Kind) -> Self {
        Self {
            copy,
            kind,
            binding: match kind {
                Kind::Shader => Binding::Read,
                Kind::Unordered => Binding::Write,
            },
            counter: false,
            words: None,
            alias: Alias::None,
            shown: None,
        }
    }

    pub(crate) fn resource(&self) -> &ID3D12Resource {
        &self.copy.texture
    }

    pub(crate) fn kind(&self) -> Kind {
        self.kind
    }

    /// Its layout right behind the program that has it bound.
    fn layout_behind(&self, list: &HostList) -> Option<u32> {
        if self.copy.rest().is_some() {
            return list.layout_of_now(&self.copy, 0);
        }
        list.layout_behind(&self.copy, self.binding).filter(|&layout| layout != barriers::LAYOUT_UNDEFINED)
    }

    fn shape(&self, own: DXGI_FORMAT) -> (DXGI_FORMAT, bool, u32, u32) {
        let Some(words) = self.words.as_ref() else {
            return (self.shown.unwrap_or(own), true, 0, 0);
        };
        let mut words = *words;
        words[0] = crate::resource::pc_format(words[0]);
        let typed = |format: DXGI_FORMAT| {
            if format == DXGI_FORMAT_UNKNOWN {
                own
            } else {
                format
            }
        };
        match self.kind {
            Kind::Shader => {
                let desc = unsafe {
                    std::ptr::from_ref(&words)
                        .cast::<D3D12_SHADER_RESOURCE_VIEW_DESC>()
                        .read_unaligned()
                };
                if desc.ViewDimension != D3D12_SRV_DIMENSION_TEXTURE2D {
                    return (typed(desc.Format), false, 0, 0);
                }
                let texture = unsafe { desc.Anonymous.Texture2D };
                (
                    typed(desc.Format),
                    texture.MipLevels != 0,
                    texture.MostDetailedMip,
                    texture.PlaneSlice,
                )
            }
            Kind::Unordered => {
                let desc = unsafe {
                    std::ptr::from_ref(&words)
                        .cast::<D3D12_UNORDERED_ACCESS_VIEW_DESC>()
                        .read_unaligned()
                };
                if desc.ViewDimension != D3D12_UAV_DIMENSION_TEXTURE2D {
                    return (typed(desc.Format), false, 0, 0);
                }
                let texture = unsafe { desc.Anonymous.Texture2D };
                (
                    typed(desc.Format),
                    true,
                    texture.MipSlice,
                    texture.PlaneSlice,
                )
            }
        }
    }

    fn facts<'a>(
        &self,
        list: &HostList,
        usage: Use,
        formats: &'a [DXGI_FORMAT],
        extent: [u32; 2],
    ) -> Facts<'a> {
        let desc = unsafe { self.copy.texture.GetDesc() };
        let (format, view_plain, mip, plane) = self.shape(desc.Format);
        Facts {
            id: self.copy.texture.as_raw() as usize,
            usage,
            kind: self.kind,
            counter: self.counter,
            alias: self.alias,
            plain: view_plain
                && desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
                && desc.DepthOrArraySize == 1
                && desc.SampleDesc.Count == 1,
            mip,
            plane,
            format,
            formats,
            size: [u32::try_from(desc.Width).unwrap_or(u32::MAX), desc.Height],
            extent,
            writable: desc
                .Flags
                .contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS),
            // A snapshot, which rests in one layout. (The hooked title's own route, not in use,
            // would read the title's textures behind the lists submitted so far.)
            layout: list.layout_of_now(&self.copy, 0),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Facts<'a> {
    pub id: usize,
    pub usage: Use,
    pub kind: Kind,
    pub counter: bool,
    pub alias: Alias,
    pub plain: bool,
    pub mip: u32,
    pub plane: u32,
    pub format: DXGI_FORMAT,
    pub formats: &'a [DXGI_FORMAT],
    pub size: [u32; 2],
    pub extent: [u32; 2],
    pub writable: bool,
    pub layout: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Step {
    pub subject: usize,
    pub usage: Use,
    pub before: u32,
}

fn check_view(facts: &Facts<'_>) -> Result<(), &'static str> {
    if facts.alias == Alias::Stale {
        return Err("a raw reflection surface is a placed view whose alias is not resolved");
    }
    if facts.counter {
        return Err("a raw reflection surface view carries a counter");
    }
    if facts.usage == Use::Write && facts.kind != Kind::Unordered {
        return Err("a raw reflection surface is written through a shader-resource view");
    }
    if facts.usage == Use::Write && !facts.writable {
        return Err("a raw reflection surface does not allow unordered access");
    }
    if !facts.plain || facts.mip != 0 || facts.plane != 0 {
        return Err("a raw reflection surface view is not mip zero and plane zero of a 2D texture");
    }
    if !facts.formats.contains(&facts.format) {
        return Err("a raw reflection surface view has an unexpected format");
    }
    if facts.extent.contains(&0)
        || facts.size[0] < facts.extent[0]
        || facts.size[1] < facts.extent[1]
    {
        return Err("a raw reflection surface is smaller than the active extent");
    }
    Ok(())
}

fn held(layout: u32, usage: Use) -> bool {
    match usage {
        Use::Read => barriers::holds(layout, barriers::ACCESS_SHADER_RESOURCE),
        Use::Write => barriers::holds(layout, barriers::ACCESS_UNORDERED_ACCESS),
    }
}

pub(crate) fn plan_access(subjects: &[Facts<'_>]) -> Result<Vec<Step>, &'static str> {
    let mut steps = Vec::new();
    for (subject, facts) in subjects.iter().enumerate() {
        check_view(facts)?;
        let mut earlier = subjects[..subject]
            .iter()
            .filter(|other| other.id == facts.id);
        if let Some(other) = earlier.next() {
            if other.usage != facts.usage {
                return Err("a raw reflection surface is both read and written by one pass");
            }
            if facts.usage == Use::Write {
                return Err("a raw reflection surface is written twice by one pass");
            }
            continue;
        }
        let before = match facts.layout {
            None | Some(barriers::LAYOUT_UNDEFINED) => {
                return Err("a raw reflection surface has no defined layout");
            }
            Some(layout) => layout,
        };
        if !held(before, facts.usage) {
            steps.push(Step {
                subject,
                usage: facts.usage,
                before,
            });
        }
    }
    Ok(steps)
}

pub(crate) fn bracket(texture: &ID3D12Resource, usage: Use, before: u32) -> [barriers::Texture; 2] {
    let [mut enter, mut leave] =
        barriers::around(texture, [0; 6], before, barriers::ACCESS_SHADER_RESOURCE);
    if usage == Use::Write {
        enter.layout[1] = barriers::LAYOUT_UNORDERED_ACCESS;
        enter.access[1] = barriers::ACCESS_UNORDERED_ACCESS;
        leave.layout[0] = barriers::LAYOUT_UNORDERED_ACCESS;
        leave.access[0] = barriers::ACCESS_UNORDERED_ACCESS;
    }
    [enter, leave]
}

#[derive(Clone, Copy)]
pub(crate) struct Request<'a> {
    pub view: &'a TitleView,
    pub usage: Use,
    pub formats: &'a [DXGI_FORMAT],
    pub extent: [u32; 2],
}

impl<'a> Request<'a> {
    fn read(view: &'a TitleView, formats: &'a [DXGI_FORMAT], extent: [u32; 2]) -> Self {
        Self {
            view,
            usage: Use::Read,
            formats,
            extent,
        }
    }

    fn facts(&self, list: &HostList) -> Facts<'a> {
        self.view.facts(list, self.usage, self.formats, self.extent)
    }
}

pub(crate) struct Access<'a> {
    list: &'a HostList,
    back: Vec<barriers::Texture>,
}

impl Access<'_> {
    pub(crate) fn transitions(&self) -> usize {
        self.back.len()
    }
}

impl Drop for Access<'_> {
    fn drop(&mut self) {
        barriers::record_textures7(&self.list.list7, &self.back);
    }
}

fn planned(
    list: &HostList,
    requests: &[Request<'_>],
) -> Result<Vec<[barriers::Texture; 2]>, &'static str> {
    let facts: Vec<Facts<'_>> = requests.iter().map(|request| request.facts(list)).collect();
    let steps = plan_access(&facts)?;
    Ok(steps.into_iter()
        .map(|step| {
            bracket(
                requests[step.subject].view.resource(),
                step.usage,
                step.before,
            )
        })
        .collect())
}

fn entered(list: &HostList, pairs: Vec<[barriers::Texture; 2]>) -> Access<'_> {
    let (to, back): (Vec<_>, Vec<_>) = pairs
        .into_iter()
        .map(|[enter, leave]| (enter, leave))
        .unzip();
    if !to.is_empty() {
        list.mark_work();
        barriers::record_textures7(&list.list7, &to);
    }
    Access { list, back }
}

pub(crate) fn access<'a>(
    list: &'a HostList,
    requests: &[Request<'_>],
) -> Result<Access<'a>, &'static str> {
    barriers::flush(list);
    let pairs = planned(list, requests)?;
    Ok(entered(list, pairs))
}

#[derive(Clone)]
pub(crate) enum Bias {
    Cpu(f32),
    Gpu { buffer: ID3D12Resource, offset: u64 },
}

impl Bias {
    pub(crate) fn of_bytes(bytes: &[u8]) -> Option<Self> {
        let at = water::BIAS_AT as usize;
        let word = bytes.get(at..at + 4)?;
        Some(Self::Cpu(f32::from_le_bytes([
            word[0], word[1], word[2], word[3],
        ])))
    }

    pub(crate) fn of_slice(slice: BufferSlice<'_>) -> Option<Self> {
        validate_slice(&slice, BIAS_BYTES as u32).ok()?;
        Some(Self::Gpu {
            buffer: slice.resource.clone(),
            offset: slice.offset,
        })
    }

    fn constants(&self) -> Constants<'_, f32> {
        match self {
            Self::Cpu(value) => Constants::Cpu(*value),
            Self::Gpu { buffer, offset } => Constants::Gpu(BufferSlice {
                resource: buffer,
                offset: *offset,
                size: BIAS_BYTES as u32,
            }),
        }
    }
}

#[derive(Clone)]
struct WaterPrepass {
    surface: TitleView,
    depth: TitleView,
    hit: TitleView,
    bias: Bias,
}

#[derive(Clone)]
struct GlassResolve {
    layer: TitleView,
    distance: TitleView,
    owners: Option<TitleView>,
}

/// What the copies hold for a frame.
#[derive(Clone, Default)]
pub(crate) struct Held {
    water: Option<WaterPrepass>,
    water_owners: Option<TitleView>,
    glass: Option<GlassResolve>,
    /// The program that makes each ran in this frame, whether or not it could be captured.
    water_seen: bool,
    water_owners_seen: bool,
    glass_seen: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum FrameKey {
    Boot { generation: u64, sequence: u64 },
    Legacy(u64),
}

pub(crate) fn capture_key() -> Option<FrameKey> {
    state::boot_surfaces().then(|| FrameKey::Boot {
        generation: state::boot_generation(),
        sequence: crate::queue::presented() + 1,
    })
}

impl FrameKey {
    fn current(self) -> bool {
        match self {
            Self::Boot { generation, .. } => generation == state::boot_generation(),
            Self::Legacy(_) => true,
        }
    }

    fn before(self) -> Option<Self> {
        match self {
            Self::Boot { generation, sequence } => Some(Self::Boot { generation, sequence: sequence.checked_sub(1)? }),
            Self::Legacy(_) => None,
        }
    }
}

/// The layer's own copies of what the water and glass programs of a frame left. The title's render
/// targets share memory, so what these programs wrote is gone by the time DLSS runs: each is copied
/// right behind the program that made it, on the same list. The copies stay, so an evaluate recorded
/// ahead of that list still reads what the card wrote before it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Role {
    WaterSurface,
    WaterDepth,
    WaterHit,
    WaterOwners,
    GlassLayer,
    GlassDistance,
    GlassOwners,
}

impl Role {
    fn name(self) -> &'static str {
        match self {
            Self::WaterSurface => "water surface",
            Self::WaterDepth => "water depth",
            Self::WaterHit => "water distance",
            Self::WaterOwners => "water owners",
            Self::GlassLayer => "glass layer",
            Self::GlassDistance => "glass distance",
            Self::GlassOwners => "glass owners",
        }
    }
}

struct Snapshot {
    role: Role,
    size: [u32; 2],
    format: DXGI_FORMAT,
    copy: Arc<HostTexture>,
    /// Its render target view, where nothing drawn reads as zero.
    clear: Option<ID3D12DescriptorHeap>,
    cleared: Cleared,
}

/// Where a snapshot was emptied for a frame. A copy into it may be one the card skips, and then
/// the clear ahead of it is all there is of that frame: so it has to be on the same list, or on
/// one that was sent before.
#[derive(Default)]
struct Cleared {
    sent: Option<FrameKey>,
    recorded: std::collections::VecDeque<(FrameKey, u64)>,
}

impl Cleared {
    /// Whether list `list` has to do it, ahead of the first copy for `frame` on it.
    fn needed(&mut self, frame: FrameKey, list: u64) -> bool {
        if self.sent == Some(frame) || self.recorded.contains(&(frame, list)) {
            return false;
        }
        if self.recorded.len() >= 16 {
            self.recorded.pop_front();
        }
        self.recorded.push_back((frame, list));
        true
    }
}

static SNAPSHOTS: Mutex<Vec<Snapshot>> = Mutex::new(Vec::new());

fn copied_format(format: DXGI_FORMAT) -> DXGI_FORMAT {
    match format {
        DXGI_FORMAT_D32_FLOAT => DXGI_FORMAT_R32_TYPELESS,
        DXGI_FORMAT_D32_FLOAT_S8X24_UINT => DXGI_FORMAT_R32G8X24_TYPELESS,
        format => format,
    }
}

fn make_snapshot(role: Role, size: [u32; 2], format: DXGI_FORMAT) -> Result<Snapshot, &'static str> {
    let host = crate::host::host().ok_or("no host device for a raw reflection snapshot")?;
    let clears = match role {
        Role::WaterSurface => Some(DXGI_FORMAT_R8G8B8A8_UNORM),
        Role::GlassLayer => Some(DXGI_FORMAT_R32G32_UINT),
        _ => None,
    };
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(size[0]),
        Height: size[1],
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Flags: if clears.is_some() { D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET } else { D3D12_RESOURCE_FLAG_NONE },
        ..Default::default()
    };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: a plain single-sampled texture of a format the title made one of.
    unsafe {
        host.device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, super::GUIDES_READ, None, &mut made)
    }
    .map_err(|_| "creating a raw reflection snapshot failed")?;
    let texture = made.ok_or("creating a raw reflection snapshot returned no resource")?;
    crate::hostmem::committed(crate::hostmem::Pool::RayReconstruction, &heap, &texture);
    let clear = clears
        .map(|view_format| {
            let desc = D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                NumDescriptors: 1,
                ..Default::default()
            };
            // SAFETY: one view of the texture made above, which allows render targets.
            unsafe {
                let heap: ID3D12DescriptorHeap = host.device.CreateDescriptorHeap(&desc)
                    .map_err(|_| "no descriptor heap for a raw reflection snapshot")?;
                let view = D3D12_RENDER_TARGET_VIEW_DESC {
                    Format: view_format,
                    ViewDimension: D3D12_RTV_DIMENSION_TEXTURE2D,
                    ..Default::default()
                };
                host.device.CreateRenderTargetView(&texture, Some(&view), heap.GetCPUDescriptorHandleForHeapStart());
                Ok::<_, &'static str>(heap)
            }
        })
        .transpose()?;
    tracing::info!(?role, ?size, format = format.0, "Beer RR: snapshot texture made");
    Ok(Snapshot {
        role,
        size,
        format,
        copy: Arc::new(HostTexture::resting(texture, super::GUIDES_READ_LAYOUT)),
        clear,
        cleared: Cleared::default(),
    })
}

/// Copies the title's surface behind the program that made it, and gives the copy as the view to read later.
fn snapshot(list: &HostList, key: FrameKey, role: Role, view: &TitleView) -> Result<TitleView, &'static str> {
    // SAFETY: an open list.
    if unsafe { list.list.GetType() } != D3D12_COMMAND_LIST_TYPE_DIRECT {
        return Err("a raw reflection surface was made on a compute list");
    }
    if view.alias == Alias::Stale {
        return Err("a raw reflection surface was written through an alias");
    }
    let source = view.resource();
    // SAFETY: a live resource.
    let desc = unsafe { source.GetDesc() };
    let (shown, plain, mip, plane) = view.shape(desc.Format);
    if !plain || mip != 0 || plane != 0 || desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || desc.DepthOrArraySize != 1 || desc.SampleDesc.Count != 1
    {
        return Err("a raw reflection surface view is not mip zero and plane zero of a 2D texture");
    }
    let size = [u32::try_from(desc.Width).map_err(|_| "a raw reflection surface is too wide")?, desc.Height];
    let format = copied_format(desc.Format);
    barriers::flush(list);
    // Refused ahead of all that is noted or recorded below.
    let layout = view.layout_behind(list).ok_or("a raw reflection surface has no defined layout")?;
    let (copy, clear) = {
        let mut all = SNAPSHOTS.lock().unwrap_or_else(|e| e.into_inner());
        let at = match all.iter().position(|s| s.role == role && s.size == size && s.format == format) {
            Some(at) => at,
            None => {
                let made = super::super::made_once(role.name(), size, format, || make_snapshot(role, size, format))?;
                all.retain(|s| s.role != role);
                all.push(made);
                all.len() - 1
            }
        };
        let held = &mut all[at];
        // Once a frame, ahead of the first program: one the card then skips leaves an empty surface.
        let clear = held.clear.clone().filter(|_| held.cleared.needed(key, list.id()));
        (held.copy.clone(), clear)
    };
    let around = (!barriers::holds(layout, barriers::ACCESS_COPY_SOURCE))
        .then(|| barriers::around(source, [0; 6], layout, barriers::ACCESS_COPY_SOURCE));
    let target = &copy.texture;
    let read = super::GUIDES_READ;
    let step = |from, to| crate::host::transition(target, from, to);
    if let Some(heap) = &clear {
        // The clear runs also where the card skips the program and the copy behind it.
        super::super::indirect::unpredicated(list, || {
            let target_state = D3D12_RESOURCE_STATE_RENDER_TARGET;
            // SAFETY: an open list; the view is of `target`, kept by the list.
            unsafe {
                list.list.ResourceBarrier(&[step(read, target_state)]);
                list.list.ClearRenderTargetView(heap.GetCPUDescriptorHandleForHeapStart(), &[0.0; 4], None);
                list.list.ResourceBarrier(&[step(target_state, read)]);
            }
        });
        let made = Arc::downgrade(&copy);
        list.after_signal(move |fence| {
            if fence.value != u64::MAX
                && let Some(made) = made.upgrade()
                && let Some(held) = SNAPSHOTS.lock().unwrap_or_else(|e| e.into_inner()).iter_mut()
                    .find(|held| Arc::ptr_eq(&held.copy, &made))
            {
                held.cleared.sent = Some(key);
            }
        });
    }
    if let Some([enter, _]) = &around {
        barriers::record_textures7(&list.list7, std::slice::from_ref(enter));
    }
    let whole = |resource: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: a borrowed interface, kept by the list below.
        pResource: std::mem::ManuallyDrop::new(Some(unsafe { std::mem::transmute_copy(resource) })),
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
    };
    // SAFETY: both have the same size and format family; a whole subresource, as depth needs.
    unsafe {
        list.list.ResourceBarrier(&[step(read, D3D12_RESOURCE_STATE_COPY_DEST)]);
        list.list.CopyTextureRegion(&whole(target), 0, 0, 0, &whole(source), None);
        list.list.ResourceBarrier(&[step(D3D12_RESOURCE_STATE_COPY_DEST, read)]);
    }
    if let Some([_, leave]) = &around {
        barriers::record_textures7(&list.list7, std::slice::from_ref(leave));
    }
    list.mark_work();
    list.hold(Box::new(view.copy.clone()));
    list.hold(Box::new(copy.clone()));
    Ok(TitleView {
        copy,
        kind: Kind::Shader,
        binding: Binding::Read,
        counter: false,
        words: None,
        alias: Alias::None,
        shown: Some(shown),
    })
}

/// What a program of the title's did to the copies of its surfaces.
#[derive(Clone)]
enum Change {
    /// All of a surface was copied, or none of what is there now is of one picture.
    Water(Option<WaterPrepass>),
    Owners(Option<TitleView>),
    Glass(Option<GlassResolve>),
    /// It ran, and nothing was copied: what an earlier program of the frame left is still there.
    WaterKept,
    GlassKept,
}

/// Where something is recorded: the list, and when the title called for the recording it is of.
#[derive(Clone, Default)]
pub(crate) struct Place {
    list: u64,
    called: Option<crate::list::Called>,
}

impl Place {
    pub(crate) fn of(list: &HostList) -> Self {
        Self { list: list.id(), called: crate::list::translating() }
    }

    fn called(&self) -> u64 {
        self.called.as_ref().map_or(0, |called| called.load(Acquire))
    }

    /// Where it stands among what the card comes to before `reader`, which is being recorded now;
    /// none if nothing says that it does.
    fn ahead_of(&self, reader: &Self) -> Option<u64> {
        let same = self.list == reader.list
            || self.called.as_ref().zip(reader.called.as_ref()).is_some_and(|(own, other)| Arc::ptr_eq(own, other));
        if same {
            return Some(u64::MAX);
        }
        let (own, reader) = (self.called(), reader.called());
        // (One the title has not called for yet comes behind all it has.)
        (own != 0 && (reader == 0 || own < reader)).then_some(own)
    }
}

/// What the lists of the frames did to the copies. A list may be thrown away, and then the card
/// never does it: so it counts for an evaluate only from a list that was sent, or that is sure to
/// come ahead of the evaluate's own ([`Place::ahead_of`]).
struct Frames {
    sent: Vec<(FrameKey, Held)>,
    /// Of lists that were neither sent nor thrown away yet.
    unsent: Vec<Unsent>,
}

struct Unsent {
    frame: FrameKey,
    place: Place,
    changes: Vec<Change>,
    /// Its list tells what becomes of it ([`Fate`]).
    told: bool,
}

static FRAMES: Mutex<Frames> = Mutex::new(Frames { sent: Vec::new(), unsent: Vec::new() });

fn frames() -> MutexGuard<'static, Frames> {
    FRAMES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Frames {
    fn held_of(&mut self, frame: FrameKey) -> &mut Held {
        let at = match self.sent.iter().position(|(key, _)| *key == frame) {
            Some(at) => at,
            None => {
                if self.sent.len() == FRAMES_KEPT {
                    // (The last to come may be an old frame's, whose list was thrown away late.)
                    let oldest = (0..FRAMES_KEPT).min_by_key(|&at| self.sent[at].0).unwrap_or(0);
                    self.sent.remove(oldest).1.note_unused();
                }
                self.sent.push((frame, Held::default()));
                self.sent.len() - 1
            }
        };
        &mut self.sent[at].1
    }

    fn record(&mut self, frame: FrameKey, place: &Place, change: Change) {
        match self.unsent.iter_mut().find(|unsent| unsent.frame == frame && unsent.place.list == place.list) {
            Some(unsent) => unsent.changes.push(change),
            None => self.unsent.push(Unsent { frame, place: place.clone(), changes: vec![change], told: false }),
        }
    }

    /// The list `list` was sent, or thrown away. Lists are sent in the card's order.
    fn settle(&mut self, frame: FrameKey, list: u64, sent: bool) {
        let Some(at) = self.unsent.iter().position(|unsent| unsent.frame == frame && unsent.place.list == list) else {
            return;
        };
        let unsent = self.unsent.remove(at);
        let held = self.held_of(frame);
        for change in unsent.changes {
            if sent {
                held.note_superseded(&change);
                held.apply(change);
            } else {
                held.miss(&change);
            }
        }
    }

    /// What the copies hold for `frame` when the card comes to `reader`.
    fn seen(&self, frame: FrameKey, reader: &Place) -> Held {
        let mut held = self.sent.iter().find(|(key, _)| *key == frame).map(|(_, held)| held.clone()).unwrap_or_default();
        let mut ahead = Vec::new();
        for unsent in self.unsent.iter().filter(|unsent| unsent.frame == frame) {
            match unsent.place.ahead_of(reader) {
                Some(order) => ahead.push((order, unsent)),
                None => unsent.changes.iter().for_each(|change| held.miss(change)),
            }
        }
        ahead.sort_by_key(|&(order, _)| order);
        for change in ahead.into_iter().flat_map(|(_, unsent)| &unsent.changes) {
            held.apply(change.clone());
        }
        held
    }
}

/// Of one list's changes for one frame, on that list: dropped with it, they never happened.
struct Fate {
    frame: FrameKey,
    list: u64,
    sent: bool,
}

impl Fate {
    fn told(mut self, sent: bool) {
        self.sent = sent;
    }
}

impl Drop for Fate {
    fn drop(&mut self) {
        frames().settle(self.frame, self.list, self.sent);
    }
}

fn tell_fate(list: &HostList, frame: FrameKey) {
    let id = list.id();
    let new = frames().unsent.iter_mut()
        .find(|unsent| unsent.frame == frame && unsent.place.list == id)
        .is_some_and(|unsent| !std::mem::replace(&mut unsent.told, true));
    if new {
        let fate = Fate { frame, list: id, sent: false };
        list.after_signal(move |fence| fate.told(fence.value != u64::MAX));
    }
}

impl Held {
    fn apply(&mut self, change: Change) {
        self.miss(&change);
        match change {
            Change::Water(water) => self.water = water,
            Change::Owners(owners) => self.water_owners = owners,
            Change::Glass(glass) => self.glass = glass,
            Change::WaterKept | Change::GlassKept => {}
        }
    }

    /// The program ran in this frame, or was to. Where nothing else of the frame made it, the
    /// copies are an older one's.
    fn miss(&mut self, change: &Change) {
        match change {
            Change::Water(_) | Change::WaterKept => self.water_seen = true,
            Change::Owners(_) => self.water_owners_seen = true,
            Change::Glass(_) | Change::GlassKept => self.glass_seen = true,
        }
    }

    fn note_superseded(&self, change: &Change) {
        match change {
            Change::Water(_) => WATER_SUPERSEDED.fetch_add(u64::from(self.water.is_some()), Relaxed),
            Change::Glass(_) => GLASS_SUPERSEDED.fetch_add(u64::from(self.glass.is_some()), Relaxed),
            _ => 0,
        };
    }

    fn is_empty(&self) -> bool {
        !self.water_seen && !self.water_owners_seen && !self.glass_seen
    }

    fn note_unused(&self) {
        WATER_UNUSED.fetch_add(u64::from(self.water.is_some()), Relaxed);
        GLASS_UNUSED.fetch_add(u64::from(self.glass.is_some()), Relaxed);
    }
}

fn view_of(list: &HostList, lookup: Lookup<'_>, slot: Slot, kind: Kind) -> Option<TitleView> {
    TitleView::bound(list, lookup(slot.0, slot.1), true).filter(|view| view.kind == kind)
}

pub(crate) fn captures(program: u64) -> bool {
    matches!(
        program,
        state::WATER | state::WATER_SSR | state::WATER_RESOLVE | state::ALPHA_RESOLVE
    )
}

pub(crate) fn note(
    list: &HostList,
    frame: FrameKey,
    program: u64,
    lookup: Lookup<'_>,
    bias: impl FnOnce() -> Option<Bias>,
) -> bool {
    let noted = note_views(
        frame,
        &Place::of(list),
        program,
        |slot, kind| {
            let view = view_of(list, lookup, slot, kind)?;
            // The boot's frames read the copies; the hooked title's own route keeps the title's surfaces.
            if matches!(frame, FrameKey::Legacy(_)) {
                return Some(view);
            }
            let role = role_of(program, slot)?;
            snapshot(list, frame, role, &view)
                .inspect_err(|why| {
                    let water = program != state::ALPHA_RESOLVE;
                    let (counter, layer) = if water { (&WATER_DROPPED, "water") } else { (&GLASS_DROPPED, "glass") };
                    dropped(counter, layer, why);
                })
                .ok()
        },
        bias,
    );
    tell_fate(list, frame);
    noted
}

fn role_of(program: u64, slot: Slot) -> Option<Role> {
    Some(match (program, slot) {
        (state::WATER | state::WATER_SSR, WATER_SURFACE) => Role::WaterSurface,
        (state::WATER | state::WATER_SSR, WATER_DEPTH) => Role::WaterDepth,
        (state::WATER | state::WATER_SSR, WATER_HIT) => Role::WaterHit,
        (state::WATER_RESOLVE, WATER_OWNERS) => Role::WaterOwners,
        (state::ALPHA_RESOLVE, GLASS_LAYER) => Role::GlassLayer,
        (state::ALPHA_RESOLVE, GLASS_DISTANCE) => Role::GlassDistance,
        (state::ALPHA_RESOLVE, GLASS_OWNERS) => Role::GlassOwners,
        _ => return None,
    })
}

fn note_views(
    frame: FrameKey,
    place: &Place,
    program: u64,
    view: impl Fn(Slot, Kind) -> Option<TitleView>,
    bias: impl FnOnce() -> Option<Bias>,
) -> bool {
    if !frame.current() {
        return false;
    }
    let captured = |change| frames().record(frame, place, change);
    match program {
        state::WATER | state::WATER_SSR => {
            let parts = [
                view(WATER_SURFACE, Kind::Shader), view(WATER_DEPTH, Kind::Shader), view(WATER_HIT, Kind::Unordered),
            ];
            let copied = parts.iter().any(Option::is_some);
            let [Some(surface), Some(depth), Some(hit)] = parts else {
                // A part of it lies over what an earlier program of the frame left.
                captured(if copied { Change::Water(None) } else { Change::WaterKept });
                return false;
            };
            let Some(bias) = bias() else {
                captured(Change::Water(None));
                dropped(&WATER_DROPPED, "water", "the roughness bias has no retained backing");
                return false;
            };
            captured(Change::Water(Some(WaterPrepass { surface, depth, hit, bias })));
            WATER_CAPTURED.fetch_add(1, Relaxed);
            true
        }
        state::WATER_RESOLVE => {
            let owners = view(WATER_OWNERS, Kind::Shader);
            let noted = owners.is_some();
            captured(Change::Owners(owners));
            noted
        }
        state::ALPHA_RESOLVE => {
            let parts = [view(GLASS_LAYER, Kind::Shader), view(GLASS_DISTANCE, Kind::Shader)];
            let copied = parts.iter().any(Option::is_some);
            let [Some(layer), Some(distance)] = parts else {
                captured(if copied { Change::Glass(None) } else { Change::GlassKept });
                return false;
            };
            let owners = view(GLASS_OWNERS, Kind::Shader);
            captured(Change::Glass(Some(GlassResolve { layer, distance, owners })));
            GLASS_CAPTURED.fetch_add(1, Relaxed);
            true
        }
        _ => false,
    }
}

/// What an evaluate recorded at `reader` reads: this frame's surfaces, and those of the frame
/// before for what no list of this frame was to make so far. Both name the same copies, which the
/// card has written by the time the evaluate runs. What this frame had and could not be captured,
/// or is on a list that was thrown away or may yet be, is left out: the copies hold an older one's.
pub(crate) fn take_for_eval(frame: FrameKey, reader: &Place) -> Held {
    let frames = frames();
    let take = |frame: FrameKey| if frame.current() { frames.seen(frame, reader) } else { Held::default() };
    let mut held = take(frame);
    if let Some(before) = frame.before() {
        let before = take(before);
        if !held.water_seen {
            held.water = before.water;
        }
        if !held.water_owners_seen {
            held.water_owners = before.water_owners;
        }
        if !held.glass_seen {
            held.glass = before.glass;
        }
    }
    if held.water.is_none() && held.glass.is_none() {
        RING_MISS.fetch_add(1, Relaxed);
    }
    held
}

pub(crate) fn clear() {
    SNAPSHOTS.lock().unwrap_or_else(|e| e.into_inner()).clear();
    let mut frames = frames();
    for (_, held) in frames.sent.drain(..) {
        held.note_unused();
    }
    frames.unsent.clear();
}

pub(crate) fn note_predicated_capture() {
    PREDICATED_CAPTURES.fetch_add(1, Relaxed);
}

#[cfg(test)]
pub(crate) fn test_owners_copy() -> Arc<HostTexture> {
    let texture = super::super::stable_texture([2, 2], DXGI_FORMAT_R32_UINT).unwrap();
    Arc::new(HostTexture::new_for_test(texture, barriers::LAYOUT_COMMON))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    pub water_captured: u64,
    pub glass_captured: u64,
    pub water_recorded: u64,
    pub glass_recorded: u64,
    pub water_dropped: u64,
    pub glass_dropped: u64,
    pub owners_dropped: u64,
    pub water_no_owners: u64,
    pub glass_no_owners: u64,
    pub water_unused: u64,
    pub glass_unused: u64,
    pub water_superseded: u64,
    pub glass_superseded: u64,
    pub ring_miss: u64,
    pub predicated_captures: u64,
}

static WATER_CAPTURED: AtomicU64 = AtomicU64::new(0);
static GLASS_CAPTURED: AtomicU64 = AtomicU64::new(0);
static WATER: AtomicU64 = AtomicU64::new(0);
static GLASS: AtomicU64 = AtomicU64::new(0);
static WATER_DROPPED: AtomicU64 = AtomicU64::new(0);
static GLASS_DROPPED: AtomicU64 = AtomicU64::new(0);
static OWNERS_DROPPED: AtomicU64 = AtomicU64::new(0);

static WATER_NO_OWNERS: AtomicU64 = AtomicU64::new(0);
static GLASS_NO_OWNERS: AtomicU64 = AtomicU64::new(0);
static WATER_UNUSED: AtomicU64 = AtomicU64::new(0);
static GLASS_UNUSED: AtomicU64 = AtomicU64::new(0);
static WATER_SUPERSEDED: AtomicU64 = AtomicU64::new(0);
static GLASS_SUPERSEDED: AtomicU64 = AtomicU64::new(0);
static RING_MISS: AtomicU64 = AtomicU64::new(0);
static PREDICATED_CAPTURES: AtomicU64 = AtomicU64::new(0);

pub(crate) fn counts() -> Counts {
    Counts {
        water_captured: WATER_CAPTURED.load(Relaxed),
        glass_captured: GLASS_CAPTURED.load(Relaxed),
        water_recorded: WATER.load(Relaxed),
        glass_recorded: GLASS.load(Relaxed),
        water_dropped: WATER_DROPPED.load(Relaxed),
        glass_dropped: GLASS_DROPPED.load(Relaxed),
        owners_dropped: OWNERS_DROPPED.load(Relaxed),
        water_no_owners: WATER_NO_OWNERS.load(Relaxed),
        glass_no_owners: GLASS_NO_OWNERS.load(Relaxed),
        water_unused: WATER_UNUSED.load(Relaxed),
        glass_unused: GLASS_UNUSED.load(Relaxed),
        water_superseded: WATER_SUPERSEDED.load(Relaxed),
        glass_superseded: GLASS_SUPERSEDED.load(Relaxed),
        ring_miss: RING_MISS.load(Relaxed),
        predicated_captures: PREDICATED_CAPTURES.load(Relaxed),
    }
}

fn said(n: u64) -> bool {
    n <= 8 || n.is_power_of_two()
}

fn dropped(counter: &AtomicU64, layer: &str, why: &'static str) {
    let n = counter.fetch_add(1, Relaxed) + 1;
    if said(n) {
        tracing::warn!("LARP_RR_RAW_SURFACE_DROPPED layer={layer} n={n} why=\"{why}\"");
    }
}

pub(crate) fn note_recorded(water: bool, glass: bool) {
    if water {
        recorded(&WATER, "water");
    }
    if glass {
        recorded(&GLASS, "glass");
    }
}

fn recorded(counter: &AtomicU64, layer: &str) {
    if counter.fetch_add(1, Relaxed) == 0 {
        tracing::info!("LARP_RR_RAW_SURFACE layer={layer} first=1");
    }
}

pub(crate) struct Scene<'a> {
    pub depth: &'a ID3D12Resource,
    pub render: [u32; 2],
    pub grid: [u32; 2],
    pub diffuse_albedo: &'a ID3D12Resource,
    pub policy: GuidePolicy,
}

pub(crate) struct Layers<'a> {
    pub water: Option<water::Inputs<'a>>,
    pub glass: Option<glass::Inputs<'a>>,
    access: Access<'a>,
}

impl<'a> Layers<'a> {
    fn none(list: &'a HostList) -> Self {
        Self {
            water: None,
            glass: None,
            access: entered(list, Vec::new()),
        }
    }

    pub(crate) fn transitions(&self) -> usize {
        self.access.transitions()
    }
}

fn ray_grid(rays: &ID3D12Resource, render: [u32; 2], hint: [u32; 2]) -> [u32; 2] {
    let desc = unsafe { rays.GetDesc() };
    let size = [u32::try_from(desc.Width).unwrap_or(u32::MAX), desc.Height];
    [render, render.map(|n| n.div_ceil(2))]
        .into_iter()
        .find(|grid| *grid == size)
        .unwrap_or(hint)
}

fn owners_of<'a>(
    list: &HostList,
    owners: Option<&'a TitleView>,
    grid: [u32; 2],
    no_owners: &AtomicU64,
) -> Option<Request<'a>> {
    let Some(owners) = owners else {
        no_owners.fetch_add(1, Relaxed);
        return None;
    };
    let request = Request::read(owners, OWNER_FORMATS, grid);
    let facts = request.facts(list);
    let validation = (facts.size[0] >= grid[0] && facts.size[1] >= grid[1])
        .then_some(())
        .ok_or("the ray owners do not match the ray grid")
        .and_then(|_| check_texture(owners.resource(), grid, DXGI_FORMAT_R32_UINT))
        .and_then(|_| plan_access(&[facts]).map(|_| ()));
    if let Err(why) = validation {
        dropped(&OWNERS_DROPPED, "owners", why);
        return None;
    }
    Some(request)
}

fn check_read(list: &HostList, request: Request<'_>, no_layout: &'static str) -> Result<(), &'static str> {
    plan_access(&[request.facts(list)]).map(|_| ()).map_err(|why| {
        if why == "a raw reflection surface has no defined layout" { no_layout } else { why }
    })
}

fn water_layer<'a>(
    list: &HostList,
    noted: &'a WaterPrepass,
    owners: Option<&'a TitleView>,
    scene: &Scene<'a>,
) -> Result<(water::Inputs<'a>, Vec<Request<'a>>), &'static str> {
    water::prepare()?;
    let render = scene.render;
    let grid = ray_grid(noted.hit.resource(), render, scene.grid);
    texture_desc(noted.surface.resource(), render)?;
    depth_view(noted.depth.resource(), render)?;
    depth_view(scene.depth, render)?;
    ray_views(noted.hit.resource(), None, render, grid)?;
    let roughness_bias = noted.bias.constants();
    if let Constants::Gpu(slice) = &roughness_bias {
        validate_slice(slice, BIAS_BYTES as u32)?;
    }
    let mut requests = vec![
        Request::read(&noted.surface, SURFACE_FORMATS, render),
        Request::read(&noted.depth, DEPTH_FORMATS, render),
        Request::read(&noted.hit, RAY_FORMATS, grid),
    ];
    for (request, site) in requests.iter().copied().zip([
        "water surface has no defined layout", "water depth has no defined layout", "water distance has no defined layout",
    ]) {
        check_read(list, request, site)?;
    }
    let owners = owners_of(list, owners, grid, &WATER_NO_OWNERS);
    requests.extend(owners);
    let inputs = water::Inputs {
        surface: noted.surface.resource(),
        surface_depth: noted.depth.resource(),
        scene_depth: scene.depth,
        distance: noted.hit.resource(),
        owners: owners.map(|request| request.view.resource()),
        grid,
        roughness_bias,
    };
    Ok((inputs, requests))
}

fn glass_layer<'a>(
    list: &HostList,
    noted: &'a GlassResolve,
    scene: &Scene<'a>,
) -> Result<(glass::Inputs<'a>, Vec<Request<'a>>), &'static str> {
    glass::prepare()?;
    let render = scene.render;
    let grid = ray_grid(noted.distance.resource(), render, scene.grid);
    texture_desc(noted.layer.resource(), render)?;
    depth_view(scene.depth, render)?;
    ray_views(noted.distance.resource(), None, render, grid)?;
    WriteView::texture(scene.diffuse_albedo, render, DXGI_FORMAT_R16G16B16A16_FLOAT)?;
    let mut requests = vec![
        Request::read(&noted.layer, LAYER_FORMATS, render),
        Request::read(&noted.distance, RAY_FORMATS, grid),
    ];
    for (request, site) in requests.iter().copied().zip([
        "glass layer has no defined layout", "glass distance has no defined layout",
    ]) {
        check_read(list, request, site)?;
    }
    let owners = owners_of(list, noted.owners.as_ref(), grid, &GLASS_NO_OWNERS);
    requests.extend(owners);
    let inputs = glass::Inputs {
        layer: noted.layer.resource(),
        scene_depth: scene.depth,
        distance: noted.distance.resource(),
        owners: owners.map(|request| request.view.resource()),
        grid,
        diffuse_albedo: scene.diffuse_albedo,
    };
    Ok((inputs, requests))
}

fn kept<'a, T>(
    planned: Result<(T, Vec<Request<'a>>), &'static str>,
    requests: &mut Vec<Request<'a>>,
    counter: &AtomicU64,
    layer: &str,
) -> Option<T> {
    match planned {
        Ok((inputs, reads)) => {
            requests.extend(reads);
            Some(inputs)
        }
        Err(why) => {
            dropped(counter, layer, why);
            None
        }
    }
}

impl Held {
    pub(crate) fn layers<'a>(&'a self, list: &'a HostList, scene: Scene<'a>) -> Layers<'a> {
        if scene.policy == GuidePolicy::Off || (self.water.is_none() && self.glass.is_none()) {
            return Layers::none(list);
        }
        barriers::flush(list);
        let mut requests = Vec::new();
        let water = self.water.as_ref().and_then(|noted| {
            let layer = water_layer(list, noted, self.water_owners.as_ref(), &scene);
            kept(layer, &mut requests, &WATER_DROPPED, "water")
        });
        let glass = self.glass.as_ref().and_then(|noted| {
            let layer = glass_layer(list, noted, &scene);
            kept(layer, &mut requests, &GLASS_DROPPED, "glass")
        });
        let pairs = match planned(list, &requests) {
            Ok(pairs) => pairs,
            Err(why) => {
                if water.is_some() {
                    dropped(&WATER_DROPPED, "water", why);
                }
                if glass.is_some() {
                    dropped(&GLASS_DROPPED, "glass", why);
                }
                return Layers::none(list);
            }
        };
        Layers {
            water,
            glass,
            access: entered(list, pairs),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::super::hit::Camera;
    use crate::rrraw::energy::{
        GUIDES_READ,
        tests::{Fixture, READ},
    };

    const SHADER_RESOURCE: u32 = D3D12_BARRIER_LAYOUT_SHADER_RESOURCE.0 as u32;
    const COMMON: u32 = barriers::LAYOUT_COMMON;
    const UNORDERED: u32 = barriers::LAYOUT_UNORDERED_ACCESS;

    fn facts(id: usize, usage: Use, layout: u32) -> Facts<'static> {
        Facts {
            id,
            usage,
            kind: match usage {
                Use::Read => Kind::Shader,
                Use::Write => Kind::Unordered,
            },
            counter: false,
            alias: Alias::None,
            plain: true,
            mip: 0,
            plane: 0,
            format: DXGI_FORMAT_R16G16_FLOAT,
            formats: RAY_FORMATS,
            size: [8, 4],
            extent: [8, 4],
            writable: true,
            layout: Some(layout),
        }
    }

    /// Beer RR's own copies: what the title's program wrote is still there after its memory was given to
    /// another texture, and a program the card skipped leaves an empty surface, not the frame before's.
    #[test]
    fn rrraw_snapshots_outlive_the_title_surface_and_are_empty_behind_a_skipped_program() {
        use super::super::super::energy::{GUIDES_READ, tests::{Fixture, bytes_u32}};
        use super::super::super::indirect;
        let host = crate::host::host().unwrap();
        let list = host.new_list().unwrap();
        let mut f = Fixture::on_device(host.device.clone());
        let format = DXGI_FORMAT_R8G8B8A8_UNORM;
        let first = f.texture([2, 1], format, 4, &bytes_u32([0x11223344, 0x55667788]), GUIDES_READ, false);
        let second = f.texture([2, 1], format, 4, &bytes_u32([0xdeadbeef, 0x0badf00d]), GUIDES_READ, false);
        let uploads = std::mem::replace(&mut f.list, list.list.clone());
        let counts = indirect::tests::words(&list, &[0, 1, 1, 1, 1]);
        let gate = |offset| {
            let asked = indirect::Asked { args: (&counts, 8), stride: 12, records: 1, count: Some((&counts, offset)) };
            indirect::prepare(&list, &asked, true).unwrap()
        };
        let view = |texture: &ID3D12Resource| {
            TitleView::of_copy(Arc::new(HostTexture::new_for_test(texture.clone(), SHADER_RESOURCE)), Kind::Shader)
        };
        let key = |sequence| FrameKey::Boot { generation: 0, sequence };
        let mut reads = Vec::new();
        // Frame 1: made; the title's texture then holds something else.
        let held = snapshot(&list, key(1), Role::WaterSurface, &view(&first)).unwrap();
        assert_ne!(held.resource().as_raw(), first.as_raw());
        reads.push(f.read(held.resource(), 4, GUIDES_READ));
        // Frame 2: the program runs behind a count of zero.
        gate(0).run(&list, || {
            snapshot(&list, key(2), Role::WaterSurface, &view(&second)).unwrap();
        });
        reads.push(f.read(held.resource(), 4, GUIDES_READ));
        // Frame 3: behind a count of one; a second, skipped program of that frame leaves it alone.
        gate(4).run(&list, || {
            snapshot(&list, key(3), Role::WaterSurface, &view(&second)).unwrap();
        });
        gate(0).run(&list, || {
            snapshot(&list, key(3), Role::WaterSurface, &view(&first)).unwrap();
        });
        reads.push(f.read(held.resource(), 4, GUIDES_READ));
        f.run_lists(&[&uploads, &f.list]);
        let words: Vec<Vec<u32>> = reads.iter().map(|read| read.u32_words().to_vec()).collect();
        assert_eq!(words, [vec![0x11223344, 0x55667788], vec![0, 0], vec![0xdeadbeef, 0x0badf00d]]);
    }

    #[test]
    fn a_clear_counts_on_its_own_list_and_elsewhere_once_it_was_sent() {
        let key = |sequence| FrameKey::Boot { generation: 0, sequence };
        let mut cleared = Cleared::default();
        assert!(cleared.needed(key(1), 10) && !cleared.needed(key(1), 10));
        assert!(cleared.needed(key(1), 11), "the first list may never be sent");
        cleared.sent = Some(key(1));
        assert!(!cleared.needed(key(1), 12));
        assert!(cleared.needed(key(2), 12) && !cleared.needed(key(2), 12), "another frame on the same list");
        for list in 100..200 {
            assert!(cleared.needed(key(3), list));
        }
        assert!(cleared.recorded.len() <= 16);
    }

    /// The first list of a frame clears a surface and is thrown away, and one that could not be
    /// captured comes in between. Then a program the card skips must still leave an empty surface.
    #[test]
    fn a_clear_that_was_never_sent_leaves_no_older_frame_behind_a_skipped_copy() {
        use super::super::super::energy::{GUIDES_READ, tests::{Fixture, bytes_u32}};
        use super::super::super::indirect;
        let host = crate::host::host().unwrap();
        let [older, discarded, list] = std::array::from_fn(|_| host.new_list().unwrap());
        let mut f = Fixture::on_device(host.device.clone());
        let format = DXGI_FORMAT_R32G32_UINT;
        let layer = f.texture([1, 1], format, 8, &bytes_u32([5, 6]), GUIDES_READ, false);
        let uploads = std::mem::replace(&mut f.list, list.list.clone());
        // No groups in y: the card has nothing to run.
        let args = indirect::tests::words(&list, &[1, 0, 1]);
        let view = || TitleView::of_copy(Arc::new(HostTexture::new_for_test(layer.clone(), SHADER_RESOURCE)), Kind::Shader);
        let key = |sequence| FrameKey::Boot { generation: 0, sequence };
        let role = Role::GlassLayer;
        let held = snapshot(&older, key(10), role, &view()).unwrap();
        let before = f.read(held.resource(), 8, GUIDES_READ);
        snapshot(&discarded, key(11), role, &view()).unwrap();
        discarded.close();
        drop(discarded);
        let untold = TitleView { binding: Binding::None, ..view() };
        assert!(snapshot(&list, key(11), role, &untold).is_err());
        let asked = indirect::Asked { args: (&args, 0), stride: 12, records: 1, count: None };
        indirect::prepare(&list, &asked, true).unwrap().run(&list, || {
            snapshot(&list, key(11), role, &view()).unwrap();
        });
        let after = f.read(held.resource(), 8, GUIDES_READ);
        f.run_lists(&[&uploads, &older.list, &f.list]);
        assert_eq!((before.u32_words(), after.u32_words()), ([5, 6].into(), [0, 0].into()));
    }

    /// What Ray Reconstruction is told to take from this frame alone: a lone spark, not a wall in the
    /// sun; and the picture it reads has no value a light cannot have.
    #[test]
    fn rrraw_only_a_lone_spark_forgets_the_frames_before_and_the_picture_is_clean() {
        use super::super::super::energy::tests::{Fixture, bytes_u16};
        const REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_ALL_SHADER_RESOURCE;
        let host = crate::host::host().unwrap();
        let list = host.new_list().unwrap();
        let mut f = Fixture::on_device(host.device.clone());
        let size = [9, 3];
        // Half floats: a patch at 12, a patch at 1 with 16 in its middle, and an empty one.
        let (one, twelve, sixteen, two) = (0x3C00u16, 0x4A00, 0x4C00, 0x4000);
        let mut picture = Vec::new();
        for y in 0..3 {
            for x in 0..9 {
                let texel = match (x, y) {
                    (0..3, _) => [twelve; 3],
                    (4, 1) => [sixteen; 3],
                    (3..=5, _) => [one; 3],
                    (7, 1) => [0x7E00, 0xBC00, two], // not a number, -1, 2
                    (8, 1) => [0x7C00, one, 0x7BFF], // infinite, 1, 65504
                    _ => [0; 3],
                };
                picture.extend([texel[0], texel[1], texel[2], one]);
            }
        }
        let color = f.texture(size, DXGI_FORMAT_R16G16B16A16_FLOAT, 8, &bytes_u16(picture), REST, false);
        let surface = f.texture(size, DXGI_FORMAT_R8G8B8A8_UNORM, 4, &[0; 108], REST, false);
        let uploads = std::mem::replace(&mut f.list, list.list.clone());
        // The pass is made on a thread of its own.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        let (mask, cleaned) = loop {
            match crate::rr::test_convert(&list, size, &surface, &color, true) {
                Ok(made) => break made,
                Err(why) => assert!(std::time::Instant::now() < deadline, "{why}"),
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        let reads = [f.read(&mask, 1, REST), f.read(&cleaned.expect("a cleaned picture"), 8, REST)];
        assert!(crate::rr::test_convert(&list, size, &surface, &color, false).unwrap().1.is_none());
        f.run_lists(&[&uploads, &f.list]);
        let mask = reads[0].bytes();
        for (at, &value) in mask.iter().enumerate() {
            // 0.85 for the 16 among ones, and for the 65504 beside black.
            let asked = if at == 9 + 4 || at == 9 + 8 { 217 } else { 0 };
            assert!(value.abs_diff(asked) <= 1, "{at}: {value}, not {asked}; {mask:?}");
        }
        let clean = reads[1].bytes();
        let texel = |at: usize| -> [u16; 4] {
            std::array::from_fn(|i| u16::from_le_bytes([clean[at * 8 + i * 2], clean[at * 8 + i * 2 + 1]]))
        };
        assert_eq!(texel(9 + 1), [twelve, twelve, twelve, one]);
        assert_eq!(texel(9 + 7), [0, 0, two, one]);
        assert_eq!(texel(9 + 8), [0, one, 0x7BEF, one]); // 65000 as a half float
    }

    #[test]
    fn rrraw_an_evaluate_recorded_early_reads_the_frame_before_and_no_older() {
        // Other tests push frames of their own out of the ring.
        if !state::tests::alone("LARP_TEST_RR_RAW_RING", &[]) {
            return;
        }
        let key = |sequence| FrameKey::Boot { generation: state::boot_generation(), sequence };
        let view = || TitleView::of_copy(test_owners_copy(), Kind::Shader);
        let glass = || Change::Glass(Some(GlassResolve { layer: view(), distance: view(), owners: None }));
        let [made, reader] = [1, 2].map(|list| Place { list, called: None });
        let send = |frame, place: &Place, changes: Vec<Change>| {
            let mut frames = frames();
            changes.into_iter().for_each(|change| frames.record(frame, place, change));
            frames.settle(frame, place.list, true);
        };
        let take = |frame| take_for_eval(frame, &reader);
        send(key(70), &made, vec![Change::Owners(Some(view()))]);
        assert!(take(key(70)).water_owners.is_some());
        assert!(take(key(71)).water_owners.is_some());
        assert!(take(key(72)).water_owners.is_none());

        // The program of this frame ran and could not be captured: the copies are an older frame's.
        send(key(80), &made, vec![Change::Owners(Some(view())), glass()]);
        let waits = take(key(81));
        assert!(waits.glass.is_some() && waits.water_owners.is_some(), "not recorded yet: as the frame before left them");
        let none = |_, _| None;
        let note = |frame, program, view: &dyn Fn(Slot, Kind) -> Option<TitleView>| {
            note_views(frame, &reader, program, view, || None)
        };
        assert!(!note(key(81), state::ALPHA_RESOLVE, &none));
        let refused = take(key(81));
        assert!(refused.glass.is_none() && refused.water_owners.is_some(), "each for itself");
        assert!(!note(key(81), state::WATER_RESOLVE, &none));
        assert!(take(key(81)).water_owners.is_none());
        assert!(take(key(82)).glass.is_none(), "nor is it the next frame's");
        // One part of it was copied over what an earlier program of the frame left: that is gone.
        let part = |slot, _| (slot == GLASS_LAYER).then(view);
        let whole = |slot, _| (slot != GLASS_OWNERS).then(view);
        assert!(note(key(83), state::ALPHA_RESOLVE, &whole) && take(key(83)).glass.is_some());
        assert!(!note(key(83), state::ALPHA_RESOLVE, &none) && take(key(83)).glass.is_some());
        assert!(!note(key(83), state::ALPHA_RESOLVE, &part) && take(key(83)).glass.is_none());
        clear();
    }

    /// Frame N left its glass in the copies, and it was sent. In N + 1 all of the glass is captured
    /// again, on a list of its own: what an evaluate on another list finds goes by that list.
    #[test]
    fn a_surface_counts_only_from_a_list_that_is_sent_ahead_of_the_evaluate() {
        if !state::tests::alone("LARP_TEST_RR_RAW_DISCARDED", &[]) {
            return;
        }
        let host = crate::host::host().unwrap();
        let mut f = Fixture::on_device(host.device.clone());
        let made = |f: &mut Fixture, texel: u8| {
            let mut texture = |format, bytes: usize| {
                let texture = f.texture([1, 1], format, bytes, &vec![texel; bytes], GUIDES_READ, false);
                TitleView::of_copy(Arc::new(HostTexture::new_for_test(texture, SHADER_RESOURCE)), Kind::Shader)
            };
            GlassResolve { layer: texture(DXGI_FORMAT_R32G32_UINT, 8), distance: texture(DXGI_FORMAT_R16G16_FLOAT, 4), owners: None }
        };
        let key = |sequence| FrameKey::Boot { generation: state::boot_generation(), sequence };
        // As the program's own binding would: the copy on `list`, then what `note` makes of it.
        let capture = |list: &HostList, sequence, glass: &GlassResolve| {
            let copied = |slot, _| {
                let (role, view) = match slot {
                    GLASS_LAYER => (Role::GlassLayer, &glass.layer),
                    GLASS_DISTANCE => (Role::GlassDistance, &glass.distance),
                    _ => return None,
                };
                Some(snapshot(list, key(sequence), role, view).unwrap())
            };
            assert!(note_views(key(sequence), &Place::of(list), state::ALPHA_RESOLVE, copied, || None));
            tell_fate(list, key(sequence));
        };
        let glass_for = |list: &HostList, sequence| take_for_eval(key(sequence), &Place::of(list)).glass.is_some();
        let (old, new) = (made(&mut f, 1), made(&mut f, 2));
        f.run();

        let [first, discarded, evaluate] = std::array::from_fn(|_| host.new_list().unwrap());
        capture(&first, 90, &old);
        assert!(glass_for(&first, 90) && !glass_for(&evaluate, 90), "it may never be sent");
        first.close();
        host.wait_for_test(&[&first]);
        assert!(glass_for(&evaluate, 90) && glass_for(&evaluate, 91), "nothing of 91 is known yet");
        capture(&discarded, 91, &new);
        assert!(glass_for(&discarded, 91), "behind it on its own list it is there");
        assert!(!glass_for(&evaluate, 91), "elsewhere nothing says so");
        discarded.close();
        drop(discarded);
        assert!(!glass_for(&evaluate, 91), "the copies are still those of 90");
        assert!(!glass_for(&evaluate, 92), "and no later frame takes them for 91's");
        assert!(frames().unsent.is_empty());
        // Made again on a list that is sent, it is there.
        let again = host.new_list().unwrap();
        capture(&again, 91, &new);
        again.close();
        host.wait_for_test(&[&again]);
        assert!(glass_for(&evaluate, 91) && glass_for(&evaluate, 92));
        // What a list still says after the copies were forgotten changes nothing.
        let late = host.new_list().unwrap();
        capture(&late, 93, &new);
        clear();
        late.close();
        drop(late);
        assert!(frames().sent.is_empty() && frames().unsent.is_empty());
        evaluate.close();
    }

    #[test]
    fn a_list_the_title_called_for_first_is_ahead_whichever_is_translated_first() {
        let place = |list, called| Place { list, called: Some(Arc::new(AtomicU64::new(called))) };
        let evaluate = place(1, 5);
        assert_eq!(place(2, 4).ahead_of(&evaluate), Some(4));
        assert_eq!(place(3, 6).ahead_of(&evaluate), None, "called for behind it");
        assert_eq!(place(4, 0).ahead_of(&evaluate), None, "not called for: it may never be");
        assert_eq!(evaluate.ahead_of(&evaluate), Some(u64::MAX));
        let part = Place { list: 9, ..evaluate.clone() };
        assert_eq!(part.ahead_of(&evaluate), Some(u64::MAX), "another list of the same recording");
        // One recorded ahead of its submission comes behind all that was called for.
        let early = place(5, 0);
        assert_eq!((place(6, 7).ahead_of(&early), place(7, 0).ahead_of(&early)), (Some(7), None));
        // Nothing is known of a list the title records itself.
        let direct = |list| Place { list, called: None };
        assert_eq!((direct(8).ahead_of(&evaluate), direct(8).ahead_of(&direct(9))), (None, None));
        assert_eq!(direct(8).ahead_of(&direct(8)), Some(u64::MAX));

        // Two of a frame ahead of it, translated in the other order: the later one's stays.
        let key = FrameKey::Legacy(0x1eaf);
        let view = || TitleView::of_copy(test_owners_copy(), Kind::Shader);
        let (whole, mut frames) = (view(), Frames { sent: Vec::new(), unsent: Vec::new() });
        frames.record(key, &place(11, 3), Change::Owners(Some(whole.clone())));
        frames.record(key, &place(10, 2), Change::Owners(Some(view())));
        frames.record(key, &place(12, 6), Change::Owners(None));
        let owners = |frames: &Frames| frames.seen(key, &evaluate).water_owners.map(|view| view.copy);
        assert!(Arc::ptr_eq(&owners(&frames).unwrap(), &whole.copy));
        frames.settle(key, 10, true);
        frames.settle(key, 11, false);
        assert!(owners(&frames).is_some_and(|copy| !Arc::ptr_eq(&copy, &whole.copy)), "it was thrown away");
    }

    #[test]
    fn what_was_written_through_an_alias_is_no_surface() {
        let state = |source, kind, by_title, resolves| alias_state(source, kind, by_title, |()| resolves);
        for by_title in [false, true] {
            for resolves in [false, true] {
                assert_eq!(state(Some(()), Kind::Unordered, by_title, resolves), Alias::Stale);
                let read = if by_title || resolves { Alias::Live } else { Alias::Stale };
                assert_eq!(state(Some(()), Kind::Shader, by_title, resolves), read);
                assert_eq!(state(None, Kind::Unordered, by_title, resolves), Alias::None);
            }
        }
        // The water's distances, bound so: they are not copied, and no layout is asked for.
        let host = crate::host::host().unwrap();
        let list = host.new_list().unwrap();
        let mut f = Fixture::on_device(host.device.clone());
        let texture = f.texture([1, 1], DXGI_FORMAT_R16G16_FLOAT, 4, &[0; 4], READ, true);
        let view = |alias| TitleView {
            alias, ..TitleView::of_copy(Arc::new(HostTexture::new_for_test(texture.clone(), UNORDERED)), Kind::Unordered)
        };
        let key = FrameKey::Boot { generation: 0, sequence: 1 };
        assert_eq!(snapshot(&list, key, Role::WaterHit, &view(Alias::Stale)).err(),
            Some("a raw reflection surface was written through an alias"));
        assert!(snapshot(&list, key, Role::WaterHit, &view(Alias::None)).is_ok());
        list.close();
    }

    #[test]
    fn rrraw_surfaces_access_plan_moves_only_what_the_layout_does_not_hold() {
        let subjects = [
            facts(1, Use::Read, SHADER_RESOURCE),
            facts(2, Use::Read, UNORDERED),
            facts(3, Use::Write, SHADER_RESOURCE),
            facts(4, Use::Write, UNORDERED),
            facts(5, Use::Write, D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_UNORDERED_ACCESS.0 as u32),
            facts(6, Use::Read, COMMON),
            facts(2, Use::Read, UNORDERED),
        ];
        assert_eq!(
            plan_access(&subjects).unwrap(),
            [
                Step {
                    subject: 1,
                    usage: Use::Read,
                    before: UNORDERED
                },
                Step {
                    subject: 2,
                    usage: Use::Write,
                    before: SHADER_RESOURCE
                },
            ],
        );
    }

    #[test]
    fn rrraw_surfaces_access_plan_refuses_each_unsafe_view() {
        let fine = facts(1, Use::Write, SHADER_RESOURCE);
        assert!(plan_access(&[fine]).is_ok());
        let refused = |facts: Facts<'_>| plan_access(&[facts]).unwrap_err();
        assert_eq!(
            refused(Facts {
                alias: Alias::Stale,
                ..fine
            }),
            "a raw reflection surface is a placed view whose alias is not resolved",
        );
        assert!(
            plan_access(&[Facts {
                alias: Alias::Live,
                ..fine
            }])
            .is_ok()
        );
        assert_eq!(
            refused(Facts {
                counter: true,
                ..fine
            }),
            "a raw reflection surface view carries a counter",
        );
        assert_eq!(
            refused(Facts {
                kind: Kind::Shader,
                ..fine
            }),
            "a raw reflection surface is written through a shader-resource view",
        );
        assert_eq!(
            refused(Facts {
                writable: false,
                ..fine
            }),
            "a raw reflection surface does not allow unordered access",
        );
        for odd in [
            Facts { mip: 1, ..fine },
            Facts { plane: 1, ..fine },
            Facts {
                plain: false,
                ..fine
            },
        ] {
            assert_eq!(
                refused(odd),
                "a raw reflection surface view is not mip zero and plane zero of a 2D texture",
            );
        }
        assert_eq!(
            refused(Facts {
                format: DXGI_FORMAT_R16G16_UNORM,
                ..fine
            }),
            "a raw reflection surface view has an unexpected format",
        );
        assert_eq!(
            refused(Facts {
                size: [8, 3],
                ..fine
            }),
            "a raw reflection surface is smaller than the active extent",
        );
        assert!(
            plan_access(&[Facts {
                size: [16, 8],
                ..fine
            }])
            .is_ok()
        );
        for unknown in [None, Some(barriers::LAYOUT_UNDEFINED)] {
            assert_eq!(
                refused(Facts {
                    layout: unknown,
                    ..fine
                }),
                "a raw reflection surface has no defined layout",
            );
        }
        let read = facts(1, Use::Read, SHADER_RESOURCE);
        assert_eq!(
            plan_access(&[read, fine]).unwrap_err(),
            "a raw reflection surface is both read and written by one pass",
        );
        assert_eq!(
            plan_access(&[fine, read]).unwrap_err(),
            "a raw reflection surface is both read and written by one pass",
        );
        assert_eq!(
            plan_access(&[fine, fine]).unwrap_err(),
            "a raw reflection surface is written twice by one pass",
        );
        assert!(plan_access(&[read, Facts { id: 2, ..fine }]).is_ok());
    }

    #[test]
    fn rrraw_surfaces_bracket_enters_unordered_access_and_restores_the_exact_layout() {
        let mut f = Fixture::new();
        let texture = f.texture([1, 1], DXGI_FORMAT_R32_UINT, 4, &[0; 4], READ, true);
        let [enter, leave] = bracket(&texture, Use::Write, SHADER_RESOURCE);
        assert_eq!(enter.layout, [SHADER_RESOURCE, UNORDERED]);
        // (The resting side is as wide as `barriers::around` makes it.)
        assert_eq!(enter.access[1], barriers::ACCESS_UNORDERED_ACCESS);
        assert_eq!(leave.layout, [UNORDERED, SHADER_RESOURCE]);
        assert_eq!(leave.access, [barriers::ACCESS_UNORDERED_ACCESS, enter.access[0]]);
        assert_eq!(enter.sync[1], barriers::SYNC_ALL_SHADING);
        assert_eq!(leave.sync[0], barriers::SYNC_ALL_SHADING);
        assert_eq!(enter.sub, [0; 6]);
        assert_eq!(enter.resource(), texture.as_raw());
        assert_eq!(leave.resource(), texture.as_raw());
        let naive = barriers::around(
            &texture,
            [0; 6],
            SHADER_RESOURCE,
            barriers::ACCESS_UNORDERED_ACCESS,
        );
        assert_eq!(naive[0].layout[1], barriers::LAYOUT_COPY_SOURCE);
        let [enter, leave] = bracket(&texture, Use::Read, UNORDERED);
        assert_eq!(enter.layout, [UNORDERED, SHADER_RESOURCE]);
        assert_eq!(enter.access[1], barriers::ACCESS_SHADER_RESOURCE);
        assert_eq!(leave.layout, [SHADER_RESOURCE, UNORDERED]);
        assert_eq!(leave.access, [barriers::ACCESS_SHADER_RESOURCE, enter.access[0]]);
    }

    struct Title {
        texture: ID3D12Resource,
        view: TitleView,
    }

    fn title(
        f: &mut Fixture,
        size: [u32; 2],
        format: DXGI_FORMAT,
        bpp: usize,
        layout: u32,
        kind: Kind,
    ) -> Title {
        let bytes = vec![0; size[0] as usize * size[1] as usize * bpp];
        let texture = f.texture(size, format, bpp, &bytes, READ, kind == Kind::Unordered);
        let copy = Arc::new(HostTexture::new_for_test(texture.clone(), layout));
        Title {
            texture,
            view: TitleView::of_copy(copy, kind),
        }
    }

    struct Stage {
        held: Held,
        depth: ID3D12Resource,
        albedo: ID3D12Resource,
        hit: ID3D12Resource,
        glass_owners: ID3D12Resource,
    }

    fn stage(f: &mut Fixture, surface_format: DXGI_FORMAT, owners_size: [u32; 2]) -> Stage {
        let render = [4, 2];
        let surface_bpp = if surface_format == DXGI_FORMAT_R8G8B8A8_UNORM {
            4
        } else {
            8
        };
        let surface = title(
            f,
            render,
            surface_format,
            surface_bpp,
            SHADER_RESOURCE,
            Kind::Shader,
        );
        let water_depth = title(
            f,
            render,
            DXGI_FORMAT_R32_FLOAT,
            4,
            SHADER_RESOURCE,
            Kind::Shader,
        );
        let hit = title(
            f,
            [2, 1],
            DXGI_FORMAT_R16G16_FLOAT,
            4,
            UNORDERED,
            Kind::Unordered,
        );
        let layer = title(
            f,
            render,
            DXGI_FORMAT_R32G32_UINT,
            8,
            SHADER_RESOURCE,
            Kind::Shader,
        );
        let distance = title(f, render, DXGI_FORMAT_R16G16_FLOAT, 4, COMMON, Kind::Shader);
        let owners = title(
            f,
            owners_size,
            DXGI_FORMAT_R32_UINT,
            4,
            SHADER_RESOURCE,
            Kind::Shader,
        );
        let depth = f.texture(render, DXGI_FORMAT_R32_FLOAT, 4, &[0; 32], READ, false);
        let albedo = f.texture(
            render,
            DXGI_FORMAT_R16G16B16A16_FLOAT,
            8,
            &[0; 64],
            GUIDES_READ,
            true,
        );
        Stage {
            held: Held {
                water: Some(WaterPrepass {
                    surface: surface.view,
                    depth: water_depth.view,
                    hit: hit.view,
                    bias: Bias::Cpu(0.25),
                }),
                water_owners: None,
                glass: Some(GlassResolve {
                    layer: layer.view,
                    distance: distance.view,
                    owners: Some(owners.view),
                }),
                water_seen: true,
                water_owners_seen: true,
                glass_seen: true,
            },
            depth,
            albedo,
            hit: hit.texture,
            glass_owners: owners.texture,
        }
    }

    fn scene(stage: &Stage, policy: GuidePolicy) -> Scene<'_> {
        Scene {
            depth: &stage.depth,
            render: [4, 2],
            grid: [4, 2],
            diffuse_albedo: &stage.albedo,
            policy,
        }
    }

    #[test]
    fn rrraw_surfaces_layers_bracket_only_the_title_texture_left_in_unordered_access() {
        let host = crate::host::host().unwrap();
        let list = host.new_list().unwrap();
        let mut f = Fixture::on_device(host.device.clone());
        let stage = stage(&mut f, DXGI_FORMAT_R8G8B8A8_UNORM, [4, 2]);
        let off = stage.held.layers(&list, scene(&stage, GuidePolicy::Off));
        assert!(off.water.is_none() && off.glass.is_none());
        drop(off);
        assert!(list.untouched(), "a switched-off guide stack recorded work");
        let layers = stage
            .held
            .layers(&list, scene(&stage, GuidePolicy::Surfaces));
        let water = layers.water.as_ref().expect("the water layer was dropped");
        let glass = layers.glass.as_ref().expect("the glass layer was dropped");
        assert_eq!(water.grid, [2, 1]);
        assert!(water.distance == &stage.hit);
        assert!(water.scene_depth == &stage.depth && glass.scene_depth == &stage.depth);
        assert!(matches!(water.roughness_bias, Constants::Cpu(bias) if bias == 0.25));
        assert_eq!(glass.grid, [4, 2]);
        assert!(glass.owners == Some(&stage.glass_owners));
        assert_eq!(layers.transitions(), 1);
        assert!(!list.untouched());
        drop(layers);
        list.close();
    }

    #[test]
    fn rrraw_surfaces_layers_drop_a_bad_layer_and_mismatched_owners_without_failing() {
        let host = crate::host::host().unwrap();
        let list = host.new_list().unwrap();
        let mut f = Fixture::on_device(host.device.clone());
        let before = counts();
        let stage = stage(&mut f, DXGI_FORMAT_R32G32_UINT, [3, 2]);
        let layers = stage
            .held
            .layers(&list, scene(&stage, GuidePolicy::Surfaces));
        assert!(
            layers.water.is_none(),
            "a water surface of the wrong format was kept"
        );
        let glass = layers.glass.as_ref().expect("the glass layer was dropped");
        assert!(glass.owners.is_none(), "owners of another grid were kept");
        assert_eq!(layers.transitions(), 0);
        let after = counts();
        assert!(after.water_dropped > before.water_dropped);
        assert!(after.owners_dropped > before.owners_dropped);
        drop(layers);
        list.close();
    }

    #[test]
    fn rrraw_surfaces_hold_each_frame_apart_and_forget_the_oldest() {
        let base = 0x5afe_0000_0000u64;
        for frame in 0..=FRAMES_KEPT as u64 {
            frames().held_of(FrameKey::Legacy(base + frame)).water_owners = None;
        }
        let kept: Vec<u64> = frames()
            .sent
            .iter()
            .filter_map(|(key, _)| match key {
                FrameKey::Legacy(key) if (base..=base + FRAMES_KEPT as u64).contains(key) => Some(*key),
                _ => None,
            })
            .collect();
        assert!(!kept.contains(&base));
        assert!(kept.contains(&(base + FRAMES_KEPT as u64)));
        let absent = take_for_eval(FrameKey::Legacy(base), &Place::default());
        assert!(absent.water.is_none() && absent.glass.is_none());
    }

    #[test]
    fn rrraw_surfaces_bias_reads_the_frame_word_or_keeps_the_card_slice() {
        let mut bytes = [0u8; BIAS_BYTES];
        bytes[0x264..].copy_from_slice(&0.375f32.to_le_bytes());
        assert!(matches!(Bias::of_bytes(&bytes), Some(Bias::Cpu(bias)) if bias == 0.375));
        assert!(Bias::of_bytes(&bytes[..BIAS_BYTES - 1]).is_none());
        let f = Fixture::new();
        let buffer = buffer(&f.device, 0x400);
        let slice = |offset, size| BufferSlice {
            resource: &buffer,
            offset,
            size,
        };
        let kept = Bias::of_slice(slice(0x100, BIAS_BYTES as u32)).unwrap();
        assert!(matches!(
            kept.constants(),
            Constants::Gpu(BufferSlice {
                offset: 0x100,
                size: 0x268,
                ..
            })
        ));
        assert!(Bias::of_slice(slice(0x100, 0x264)).is_none());
        assert!(Bias::of_slice(slice(0x102, BIAS_BYTES as u32)).is_none());
        assert!(Bias::of_slice(slice(0x200, BIAS_BYTES as u32)).is_none());
    }

    fn buffer(device: &ID3D12Device, bytes: u64) -> ID3D12Resource {
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_UPLOAD,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: bytes,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            ..Default::default()
        };
        let mut resource = None;
        unsafe {
            device
                .CreateCommittedResource(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_GENERIC_READ,
                    None,
                    &mut resource,
                )
                .unwrap();
        }
        resource.unwrap()
    }

    const NEAR: f32 = 0.25;
    const FAR: f32 = 4000.0;
    const EYE: [f32; 3] = [123.5, -67.25, 9.0];

    fn trace_camera(position: [f32; 3], jitter: [f32; 2]) -> Camera {
        let (yaw, pitch) = (0.7f32, -0.3f32);
        let right = [yaw.cos(), yaw.sin(), 0.0];
        let back = [
            -yaw.sin() * pitch.cos(),
            yaw.cos() * pitch.cos(),
            pitch.sin(),
        ];
        let up = [
            back[1] * right[2] - back[2] * right[1],
            back[2] * right[0] - back[0] * right[2],
            back[0] * right[1] - back[1] * right[0],
        ];
        let view_to_world = [
            [right[0], right[1], right[2], 0.0],
            [up[0], up[1], up[2], 0.0],
            [back[0], back[1], back[2], 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ];
        let world_to_view: [[f32; 4]; 4] =
            std::array::from_fn(|r| std::array::from_fn(|c| view_to_world[c][r]));
        let (a, b) = (NEAR / (FAR - NEAR), NEAR * FAR / (FAR - NEAR));
        let projection = [
            [1.2, 0.0, 0.0, 0.0],
            [0.0, 2.1333334, 0.0, 0.0],
            [0.0, 0.0, a, -1.0],
            [0.0, 0.0, b, 0.0],
        ];
        let mut words = [0u32; 120];
        for (at, matrix) in [(0, world_to_view), (16, projection), (32, view_to_world)] {
            for (i, value) in matrix.into_iter().flatten().enumerate() {
                words[at + i] = value.to_bits();
            }
        }
        for (word, at) in words[48..51].iter_mut().zip(position) {
            *word = (-at).to_bits();
        }
        words[24] = jitter[0].to_bits();
        words[25] = jitter[1].to_bits();
        let bytes: [u8; 480] = std::array::from_fn(|i| words[i / 4].to_le_bytes()[i % 4]);
        Camera::of_bytes(&bytes).unwrap()
    }

    fn row_times(v: [f32; 4], m: &[[f32; 4]; 4]) -> [f32; 4] {
        std::array::from_fn(|c| (0..4).map(|r| v[r] * m[r][c]).sum())
    }

    fn fov() -> f32 {
        2.0 * (1.0f32 / 2.1333334).atan()
    }

}

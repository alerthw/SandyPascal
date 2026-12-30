// Ported from larp-more-better v0.8.1 (GPL-3.0-or-later); the raw reflections are Beer by Foxhound's.
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use crate::host::{HostList, QueueFence, transition};

use super::energy::{WriteView, check_extent, check_texture};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Camera {
    pub world_to_view: [[f32; 4]; 4],
    pub view_to_world: [[f32; 4]; 4],
    pub position: [f32; 3],
    pub projection: [[f32; 4]; 4],
    pub jitter: [f32; 2],
}

impl Camera {
    /// Used for the host guide interface when recording leads the trace. The GPU
    /// distance pass reads its actual rotation and projection from the stamped trace.
    pub(crate) fn from_lh([world_to_view, projection]: [[[f32; 4]; 4]; 2]) -> Self {
        let mut position = [0.0; 3];
        for (axis, at) in position.iter_mut().enumerate() {
            *at = -(0..3).map(|j| world_to_view[3][j] * world_to_view[axis][j]).sum::<f32>();
        }
        let mut world_to_view = world_to_view;
        world_to_view[3] = [0.0, 0.0, 0.0, 1.0];
        for row in &mut world_to_view[..3] {
            row[2] = -row[2];
        }
        let view_to_world = std::array::from_fn(|r| std::array::from_fn(|c| world_to_view[c][r]));
        let mut projection = projection;
        for element in &mut projection[2] {
            *element = -*element;
        }
        Self { world_to_view, view_to_world, position, projection, jitter: [0.0; 2] }
    }

    /// From the title's camera matrix (rows right, up, back and position in the world) and a
    /// projection without jitter that looks along -Z: for a frame whose evaluate is recorded
    /// before its trace.
    pub(crate) fn from_world(matrix: [[f32; 4]; 4], projection: [[f32; 4]; 4]) -> Option<Self> {
        let axes: [[f32; 3]; 3] = std::array::from_fn(|r| std::array::from_fn(|c| matrix[r][c]));
        let upright = (0..3).all(|r| (0..3).all(|s| {
            let dot = (0..3).map(|c| axes[r][c] * axes[s][c]).sum::<f32>();
            (dot - f32::from(u8::from(r == s))).abs() < 1e-3
        }));
        let position = [matrix[3][0], matrix[3][1], matrix[3][2]];
        if !upright || !position.iter().chain(projection.iter().flatten()).all(|x| x.is_finite()) {
            return None;
        }
        let whole = |at: &dyn Fn(usize, usize) -> f32| -> [[f32; 4]; 4] {
            std::array::from_fn(|r| std::array::from_fn(|c| {
                if r < 3 && c < 3 { at(r, c) } else { f32::from(u8::from(r == c)) }
            }))
        };
        Some(Self {
            world_to_view: whole(&|r, c| axes[c][r]), view_to_world: whole(&|r, c| axes[r][c]),
            position, projection, jitter: [0.0; 2],
        })
    }

    pub(in crate::rrraw) fn of_bytes(bytes: &[u8; 480]) -> Option<Self> {
        let word = |at: usize| {
            let i = at * 4;
            f32::from_bits(u32::from_le_bytes([
                bytes[i],
                bytes[i + 1],
                bytes[i + 2],
                bytes[i + 3],
            ]))
        };
        let matrix = |at| std::array::from_fn(|r| std::array::from_fn(|c| word(at + r * 4 + c)));
        let world_to_view: [[f32; 4]; 4] = matrix(0);
        let view_to_world: [[f32; 4]; 4] = matrix(32);
        let mut projection: [[f32; 4]; 4] = matrix(16);
        // The trace CBV holds the world-origin offset. Its negation is the eye
        // used by the viewport camera and by NGX.
        let position = [word(48), word(49), word(50)].map(|offset| -offset);
        let rotation = (0..3).all(|r| {
            world_to_view[r][3] == 0.0
                && view_to_world[r][3] == 0.0
                && (0..3).all(|s| {
                    let dot = (0..3)
                        .map(|c| world_to_view[r][c] * world_to_view[s][c])
                        .sum::<f32>();
                    (dot - f32::from(u8::from(r == s))).abs() < 1e-3
                        && (world_to_view[r][s] - view_to_world[s][r]).abs() < 1e-4
                })
        });
        if !rotation
            || world_to_view[3] != [0.0, 0.0, 0.0, 1.0]
            || view_to_world[3] != [0.0, 0.0, 0.0, 1.0]
            || !position
                .iter()
                .chain(projection.iter().flatten())
                .all(|x| x.is_finite())
            || projection[0][0] <= 0.0
            || projection[1][1] <= 0.0
            || projection[2][3] != -1.0
            || projection[3][3] != 0.0
            || projection[3][2] <= 0.0
        {
            return None;
        }
        let jitter = [projection[2][0], projection[2][1]];
        projection[2][0] = 0.0;
        projection[2][1] = 0.0;
        Some(Self {
            world_to_view,
            view_to_world,
            position,
            projection,
            jitter,
        })
    }

    pub(crate) fn jitter_pixels(self, render: [u32; 2]) -> [f32; 2] {
        [
            self.jitter[0] * render[0] as f32 * -0.5,
            self.jitter[1] * render[1] as f32 * 0.5,
        ]
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct View {
    pub frame: u64,
    pub depth_serial: u64,
    pub render: [u32; 2],
}

impl View {
    pub(crate) fn from_drawn_viewport(
        frame: u64,
        depth_serial: u64,
        viewport: [f32; 2],
    ) -> Result<Self, &'static str> {
        if !viewport.iter().all(|n| n.is_finite() && *n > 0.0) {
            return Err("raw reflection trace viewport is invalid");
        }
        let render = viewport.map(|n| n.round() as u32);
        check_extent(render)?;
        Ok(Self {
            frame,
            depth_serial,
            render,
        })
    }
}

#[derive(Clone)]
pub(crate) struct Matched {
    pub distance: ID3D12Resource,
    pub owners: ID3D12Resource,
    pub grid: [u32; 2],
    pub camera: Camera,
    pub(super) view: View,
    pub(super) stamp: ID3D12Resource,
    pub(super) clock: ID3D12Resource,
}

pub(super) const BOOT_STAMP_BYTES: u64 = 84;

pub(super) fn boot_stamp(device: &ID3D12Device) -> Result<ID3D12Resource, &'static str> {
    make_buffer(device, BOOT_STAMP_BYTES, D3D12_HEAP_TYPE_DEFAULT,
        D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON)
}

pub(super) fn clock() -> Result<ID3D12Resource, &'static str> {
    Ok(timeline()?.clock.clone())
}

pub(super) fn mark_boot(
    list: &HostList,
    stamp: &ID3D12Resource,
    clock: &ID3D12Resource,
    camera: Camera,
    view: View,
    fault: bool,
) -> Result<(), &'static str> {
    let native = list2(&list.list)?;
    mark_boot_on(&native, stamp, clock, camera, view, fault);
    list.keep(stamp);
    list.keep(clock);
    list.mark_work();
    Ok(())
}

pub(super) fn mark_boot_on(
    native: &ID3D12GraphicsCommandList2,
    stamp: &ID3D12Resource,
    clock: &ID3D12Resource,
    camera: Camera,
    view: View,
    fault: bool,
) {
    let common = D3D12_RESOURCE_STATE_COMMON;
    let dest = D3D12_RESOURCE_STATE_COPY_DEST;
    let source = D3D12_RESOURCE_STATE_COPY_SOURCE;
    let [x, y] = camera.jitter_pixels(view.render).map(f32::to_bits);
    let mut payload = [0; 16];
    for (row, axis) in camera.view_to_world[..3].iter().enumerate() {
        payload[row * 4..row * 4 + 3].copy_from_slice(&[axis[0], axis[1], axis[2]].map(f32::to_bits));
    }
    payload[3] = camera.projection[0][0].to_bits();
    payload[7] = camera.projection[1][1].to_bits();
    payload[11] = camera.projection[3][2].to_bits();
    payload[12] = camera.projection[2][2].to_bits();
    unsafe { native.ResourceBarrier(&[transition(stamp, common, dest)]) };
    unsafe {
        native.ResourceBarrier(&[transition(clock, common, source)]);
        native.CopyBufferRegion(stamp, 0, clock, 0, 4);
        native.CopyBufferRegion(stamp, 16, clock, 0, 4);
        native.ResourceBarrier(&[transition(clock, source, common)]);
    }
    write(native, stamp, 4, [u32::from(!fault), x, y]);
    write(native, stamp, 20, payload);
    unsafe { native.ResourceBarrier(&[transition(stamp, dest, common)]) };
}

struct Route {
    view: View,
    grid: [u32; 2],
    distance: ID3D12Resource,
    owners: ID3D12Resource,
    camera: Camera,
    stamp: ID3D12Resource,
    stale: bool,
}

pub(super) struct Timeline {
    pub(super) clock: ID3D12Resource,
    routes: Mutex<VecDeque<Route>>,
}

fn prune(routes: &mut VecDeque<Route>, frame: u64) {
    routes.retain(|r| frame.saturating_sub(r.view.frame) <= 8);
}

static TIMELINE: OnceLock<Result<Timeline, &'static str>> = OnceLock::new();
static STAMP_MISMATCHES: AtomicU64 = AtomicU64::new(0);

const MISMATCH_SLOTS: usize = 8;
static MISMATCH: OnceLock<Result<MismatchRing, &'static str>> = OnceLock::new();

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Stamp {
    Matched,
    Mismatched,
}

#[derive(Clone, Copy)]
enum Slot {
    Free,
    Recording(Option<u64>),
    Submitted { serial: u64, fence: QueueFence },
    Lost(u64),
}

pub(super) struct MismatchRing {
    output: ID3D12Resource,
    readback: ID3D12Resource,
    slots: Mutex<[Slot; MISMATCH_SLOTS]>,
    count: AtomicU64,
}

impl MismatchRing {
    pub(super) fn new(device: &ID3D12Device) -> Result<Self, &'static str> {
        let bytes = (MISMATCH_SLOTS as u64) * 4;
        let output = make_buffer(
            device,
            bytes,
            D3D12_HEAP_TYPE_DEFAULT,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        )?;
        let readback = make_buffer(
            device,
            bytes,
            D3D12_HEAP_TYPE_READBACK,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_COPY_DEST,
        )?;
        Ok(Self {
            output,
            readback,
            slots: Mutex::new([Slot::Free; MISMATCH_SLOTS]),
            count: AtomicU64::new(0),
        })
    }

    pub(super) fn acquire(&self) -> Result<MismatchSlot<'_>, &'static str> {
        let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        let (index, state) = slots
            .iter_mut()
            .enumerate()
            .find(|(_, s)| matches!(s, Slot::Free))
            .ok_or("raw reflection stamp readback ring is full")?;
        *state = Slot::Recording(None);
        Ok(MismatchSlot {
            ring: self,
            index,
            submitted: false,
        })
    }

    pub(super) fn poll(
        &self,
        completed: impl Fn(usize) -> u64,
    ) -> Result<Option<(u64, Stamp)>, (u64, &'static str)> {
        self.poll_with(completed, |index| self.mismatched(index))
    }

    fn poll_with(
        &self,
        completed: impl Fn(usize) -> u64,
        mismatched: impl Fn(usize) -> Result<bool, &'static str>,
    ) -> Result<Option<(u64, Stamp)>, (u64, &'static str)> {
        let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        for (index, slot) in slots.iter_mut().enumerate() {
            let (serial, stamp) = match *slot {
                Slot::Lost(serial) => (serial, Stamp::Mismatched),
                Slot::Submitted { serial, fence } => {
                    let done = completed(fence.queue);
                    if done == u64::MAX {
                        *slot = Slot::Free;
                        return Err((serial, "raw reflection stamp readback device was removed"));
                    }
                    if done < fence.value {
                        continue;
                    }
                    *slot = Slot::Free;
                    let mismatched = mismatched(index).map_err(|why| (serial, why))?;
                    (
                        serial,
                        if mismatched {
                            Stamp::Mismatched
                        } else {
                            Stamp::Matched
                        },
                    )
                }
                _ => continue,
            };
            *slot = Slot::Free;
            if stamp == Stamp::Mismatched {
                self.count.fetch_add(1, Ordering::Relaxed);
            }
            return Ok(Some((serial, stamp)));
        }
        Ok(None)
    }

    fn mismatched(&self, index: usize) -> Result<bool, &'static str> {
        let range = D3D12_RANGE {
            Begin: index * 4,
            End: (index + 1) * 4,
        };
        let mut mapped = std::ptr::null_mut();
        unsafe { self.readback.Map(0, Some(&range), Some(&mut mapped)) }
            .map_err(|_| "raw reflection stamp mismatch readback map failed")?;
        let result = if mapped.is_null() {
            Err("raw reflection stamp mismatch readback map returned no data")
        } else {
            Ok(unsafe { *mapped.cast::<u32>().add(index) } & 1 != 0)
        };
        unsafe { self.readback.Unmap(0, Some(&D3D12_RANGE::default())) };
        result
    }
}

pub(super) struct MismatchSlot<'a> {
    ring: &'a MismatchRing,
    index: usize,
    submitted: bool,
}

impl<'a> MismatchSlot<'a> {
    pub(super) fn view(&self) -> WriteView<'a> {
        WriteView::buffer(&self.ring.output, self.index as u64, 1)
    }

    fn copy(&self, list: &ID3D12GraphicsCommandList) {
        let uav = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        let source = D3D12_RESOURCE_STATE_COPY_SOURCE;
        let offset = self.index as u64 * 4;
        let output = &self.ring.output;
        unsafe {
            list.ResourceBarrier(&[transition(output, uav, source)]);
            list.CopyBufferRegion(&self.ring.readback, offset, output, offset, 4);
            list.ResourceBarrier(&[transition(output, source, uav)]);
        }
    }

    fn submitted(mut self, serial: u64, fence: QueueFence) {
        self.submitted = true;
        self.ring.slots.lock().unwrap_or_else(|e| e.into_inner())[self.index] =
            Slot::Submitted { serial, fence };
    }

    pub(super) fn finish(
        self,
        list: &ID3D12GraphicsCommandList,
        serial: u64,
    ) -> impl FnOnce(QueueFence) + Send + use<'a> {
        self.copy(list);
        self.ring.slots.lock().unwrap_or_else(|e| e.into_inner())[self.index] =
            Slot::Recording(Some(serial));
        move |fence| self.submitted(serial, fence)
    }
}

impl Drop for MismatchSlot<'_> {
    fn drop(&mut self) {
        if self.submitted {
            return;
        }
        let mut slots = self.ring.slots.lock().unwrap_or_else(|e| e.into_inner());
        if let Slot::Recording(serial) = slots[self.index] {
            slots[self.index] = serial.map_or(Slot::Free, Slot::Lost);
        }
    }
}

pub(super) fn mismatch_ring() -> Result<&'static MismatchRing, &'static str> {
    let host = crate::host::host().ok_or("no host device for raw reflection stamp feedback")?;
    MISMATCH
        .get_or_init(|| MismatchRing::new(&host.device))
        .as_ref()
        .map_err(|&why| why)
}

pub(crate) fn poll_stamp() -> Result<Option<(u64, Stamp)>, (u64, &'static str)> {
    match MISMATCH.get() {
        Some(Ok(ring)) => ring.poll(crate::host::capture_completed),
        _ => Ok(None),
    }
}

/// Counts mismatches and lost readbacks reported by polling.
pub(crate) fn gpu_stamp_mismatches() -> u64 {
    match MISMATCH.get() {
        Some(Ok(ring)) => ring.count.load(Ordering::Relaxed),
        _ => 0,
    }
}

fn timeline() -> Result<&'static Timeline, &'static str> {
    if let Some(timeline) = TIMELINE.get() {
        return timeline.as_ref().map_err(|&why| why);
    }
    let host = crate::host::host().ok_or("no host device for raw reflection clock")?;
    TIMELINE
        .get_or_init(|| {
            let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS3::default();
            let supported = unsafe {
                host.device.CheckFeatureSupport(
                    D3D12_FEATURE_D3D12_OPTIONS3,
                    std::ptr::from_mut(&mut options).cast(),
                    std::mem::size_of_val(&options) as u32,
                )
            }
            .is_ok()
                && options
                    .WriteBufferImmediateSupportFlags
                    .contains(D3D12_COMMAND_LIST_SUPPORT_FLAG_DIRECT);
            if !supported {
                return Err("raw reflection clock requires direct WriteBufferImmediate support");
            }
            let clock = buffer(&host.device)?;
            Ok(Timeline {
                clock,
                routes: Mutex::new(VecDeque::new()),
            })
        })
        .as_ref()
        .map_err(|&why| why)
}

pub(crate) fn prepare() -> Result<(), &'static str> {
    timeline().map(|_| ())
}

pub(super) fn buffer(device: &ID3D12Device) -> Result<ID3D12Resource, &'static str> {
    make_buffer(
        device,
        20,
        D3D12_HEAP_TYPE_DEFAULT,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_COMMON,
    )
}

pub(super) fn make_buffer(
    device: &ID3D12Device,
    bytes: u64,
    heap: D3D12_HEAP_TYPE,
    flags: D3D12_RESOURCE_FLAGS,
    state: D3D12_RESOURCE_STATES,
) -> Result<ID3D12Resource, &'static str> {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: flags,
        ..Default::default()
    };
    let heap = D3D12_HEAP_PROPERTIES {
        Type: heap,
        ..Default::default()
    };
    let mut resource = None;
    unsafe {
        device.CreateCommittedResource(
            &heap,
            D3D12_HEAP_FLAG_NONE,
            &desc,
            state,
            None,
            &mut resource,
        )
    }
    .map_err(|_| "raw reflection buffer creation failed")?;
    let resource: ID3D12Resource = resource.ok_or("raw reflection buffer creation returned no resource")?;
    crate::hostmem::committed(crate::hostmem::Pool::RayReconstruction, &heap, &resource);
    Ok(resource)
}

fn write<const N: usize>(
    list: &ID3D12GraphicsCommandList2,
    target: &ID3D12Resource,
    offset: u64,
    words: [u32; N],
) {
    let address = unsafe { target.GetGPUVirtualAddress() } + offset;
    let writes: [D3D12_WRITEBUFFERIMMEDIATE_PARAMETER; N] =
        std::array::from_fn(|i| D3D12_WRITEBUFFERIMMEDIATE_PARAMETER {
            Dest: address + (i as u64) * 4,
            Value: words[i],
        });
    unsafe { list.WriteBufferImmediate(N as u32, writes.as_ptr(), None) };
}

pub(super) fn list2(
    list: &ID3D12GraphicsCommandList,
) -> Result<ID3D12GraphicsCommandList2, &'static str> {
    if unsafe { list.GetType() } != D3D12_COMMAND_LIST_TYPE_DIRECT {
        return Err("raw reflection stamp requires direct-queue ordering");
    }
    list.cast()
        .map_err(|_| "raw reflection stamp requires WriteBufferImmediate")
}

pub(super) fn present_on(
    list: &ID3D12GraphicsCommandList2,
    clock: &ID3D12Resource,
    next_frame: u64,
) {
    let common = D3D12_RESOURCE_STATE_COMMON;
    let dest = D3D12_RESOURCE_STATE_COPY_DEST;
    unsafe { list.ResourceBarrier(&[transition(clock, common, dest)]) };
    write(list, clock, 0, [next_frame as u32]);
    unsafe { list.ResourceBarrier(&[transition(clock, dest, common)]) };
}

/// Publishes the frame that will consume the clock on the direct queue.
pub(crate) fn present(list: &HostList, next_frame: u64) -> Result<(), &'static str> {
    let timeline = timeline()?;
    present_on(&list2(&list.list)?, &timeline.clock, next_frame);
    prune(
        &mut timeline.routes.lock().unwrap_or_else(|e| e.into_inner()),
        next_frame,
    );
    list.mark_work();
    list.keep(&timeline.clock);
    Ok(())
}

pub(super) fn mark_on(
    list: &ID3D12GraphicsCommandList2,
    stamp: &ID3D12Resource,
    clock: &ID3D12Resource,
    jitter: [f32; 2],
    expected_frame: u64,
    stale_frame: Option<u32>,
) {
    let common = D3D12_RESOURCE_STATE_COMMON;
    let dest = D3D12_RESOURCE_STATE_COPY_DEST;
    let source = D3D12_RESOURCE_STATE_COPY_SOURCE;
    unsafe { list.ResourceBarrier(&[transition(stamp, common, dest)]) };
    let [x, y] = jitter.map(f32::to_bits);
    if let Some(frame) = stale_frame {
        write(list, stamp, 0, [frame, 1, x, y, expected_frame as u32]);
    } else {
        unsafe {
            list.ResourceBarrier(&[transition(clock, common, source)]);
            list.CopyBufferRegion(stamp, 0, clock, 0, 4);
            list.ResourceBarrier(&[transition(clock, source, common)]);
        }
        write(list, stamp, 4, [1, x, y, expected_frame as u32]);
    }
    unsafe { list.ResourceBarrier(&[transition(stamp, dest, common)]) };
}

/// Pass the consuming frame in `view.frame`. Its prepass can be recorded before the preceding present, when `presented() + 1` still names the preceding frame.
pub(crate) fn note(
    list: &HostList,
    view: View,
    grid: [u32; 2],
    distance: &ID3D12Resource,
    owners: &ID3D12Resource,
    constants: &[u8; 480],
    force_stale_stamp: bool,
) -> Result<(), &'static str> {
    let native = list2(&list.list)?;
    let timeline = timeline()?;
    let stamp = note_on(
        &native,
        timeline,
        view,
        grid,
        distance,
        owners,
        constants,
        force_stale_stamp,
    )?;
    list.mark_work();
    list.keep(&stamp);
    list.keep(&timeline.clock);
    Ok(())
}

pub(super) fn note_on(
    native: &ID3D12GraphicsCommandList2,
    timeline: &Timeline,
    view: View,
    grid: [u32; 2],
    distance: &ID3D12Resource,
    owners: &ID3D12Resource,
    constants: &[u8; 480],
    force_stale_stamp: bool,
) -> Result<ID3D12Resource, &'static str> {
    check_extent(view.render)?;
    if view.depth_serial == 0 || (grid != view.render && grid != view.render.map(|n| n.div_ceil(2)))
    {
        return Err("raw reflection trace has an invalid route or grid");
    }
    check_texture(distance, grid, DXGI_FORMAT_R16G16_FLOAT)?;
    check_texture(owners, grid, DXGI_FORMAT_R32_UINT)?;
    let camera = Camera::of_bytes(constants).ok_or("raw reflection trace camera is invalid")?;
    let mut routes = timeline.routes.lock().unwrap_or_else(|e| e.into_inner());
    prune(&mut routes, view.frame);
    let same_resources = |r: &Route| r.distance == *distance && r.owners == *owners;
    let stamp = if let Some(known) = routes.iter().rev().find(|r| same_resources(r)) {
        known.stamp.clone()
    } else {
        let mut device = None;
        unsafe { distance.GetDevice(&mut device) }
            .map_err(|_| "raw reflection trace has no device")?;
        make_buffer(
            &device.ok_or("raw reflection trace has no device")?,
            20,
            D3D12_HEAP_TYPE_DEFAULT,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_COMMON,
        )?
    };
    routes.retain(|r| !(r.view == view && r.camera == camera && same_resources(r)));
    if routes.len() >= 32 {
        return Err("raw reflection trace route ring is full");
    }
    let jitter = camera.jitter_pixels(view.render);
    let stale_frame = force_stale_stamp.then_some(view.frame.wrapping_sub(1) as u32);
    mark_on(
        native,
        &stamp,
        &timeline.clock,
        jitter,
        view.frame,
        stale_frame,
    );
    routes.push_back(Route {
        view,
        grid,
        distance: distance.clone(),
        owners: owners.clone(),
        camera,
        stamp: stamp.clone(),
        stale: force_stale_stamp,
    });
    Ok(stamp)
}

pub(crate) fn jitter_matches(a: [f32; 2], b: [f32; 2]) -> bool {
    (a[0] - b[0]).abs() < 0.015 && (a[1] - b[1]).abs() < 0.015
}

/// Jitter is the independent upscaling jitter in pixels before NGX sign inversion.
pub(crate) fn take(view: View, jitter: [f32; 2]) -> Result<Matched, &'static str> {
    take_from(timeline()?, view, jitter, &STAMP_MISMATCHES)
}

pub(super) fn take_from(
    timeline: &Timeline,
    view: View,
    jitter: [f32; 2],
    mismatches: &AtomicU64,
) -> Result<Matched, &'static str> {
    let mut routes = timeline.routes.lock().unwrap_or_else(|e| e.into_inner());
    prune(&mut routes, view.frame);
    let Some(route) = routes
        .iter()
        .rev()
        .find(|r| r.view == view && jitter_matches(r.camera.jitter_pixels(view.render), jitter))
    else {
        mismatches.fetch_add(1, Ordering::Relaxed);
        return Err("no raw reflection trace matches this frame, depth, extent and jitter");
    };
    if route.stale {
        mismatches.fetch_add(1, Ordering::Relaxed);
        return Err("raw reflection trace stamp is stale");
    }
    Ok(Matched {
        distance: route.distance.clone(),
        owners: route.owners.clone(),
        grid: route.grid,
        camera: route.camera,
        view,
        stamp: route.stamp.clone(),
        clock: timeline.clock.clone(),
    })
}

pub(crate) fn stamp_mismatches() -> u64 {
    STAMP_MISMATCHES.load(Ordering::Relaxed)
}

pub(crate) fn clear() {
    if let Some(Ok(timeline)) = TIMELINE.get() {
        timeline
            .routes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::rrraw::energy::tests::Fixture;

    #[test]
    fn the_title_camera_gives_the_camera_the_trace_does() {
        // A quarter turn, so a transposed matrix would show.
        let rows = [[0.0f32, 1.0, 0.0], [-1.0, 0.0, 0.0], [0.0, 0.0, 1.0]];
        let eye = [12.5f32, -34.25, 7.75];
        let mut words = [0u32; 120];
        for r in 0..3 {
            for c in 0..3 {
                words[r * 4 + c] = rows[c][r].to_bits();
                words[32 + r * 4 + c] = rows[r][c].to_bits();
            }
            words[48 + r] = (-eye[r]).to_bits();
        }
        let projection = [[1.5, 0.0, 0.0, 0.0], [0.0, 2.5, 0.0, 0.0], [0.0, 0.0, 0.01, -1.0], [0.0, 0.0, 0.15, 0.0]];
        for (at, value) in projection.iter().flatten().enumerate() {
            words[16 + at] = f32::to_bits(*value);
        }
        (words[15], words[47]) = (1.0f32.to_bits(), 1.0f32.to_bits());
        let mut bytes = [0u8; 480];
        for (to, word) in bytes.chunks_exact_mut(4).zip(words) {
            to.copy_from_slice(&word.to_le_bytes());
        }
        let row = |r: [f32; 3]| [r[0], r[1], r[2], 0.0];
        let title = Camera::from_world([row(rows[0]), row(rows[1]), row(rows[2]), row(eye)], projection);
        assert_eq!(title, Camera::of_bytes(&bytes));
        assert!(title.is_some());
        assert!(Camera::from_world([[0.0; 4]; 4], projection).is_none());
    }

    pub(in crate::rrraw) fn camera_fixture() -> [u8; 480] {
        let mut words = [0u32; 120];
        for offset in [0, 16, 32] {
            for i in 0..4 {
                words[offset + i * 5] = 1.0f32.to_bits();
            }
        }
        words[24] = (-0.25f32 / 640.0).to_bits();
        words[25] = (-0.125f32 / 360.0).to_bits();
        words[26] = 0;
        words[27] = (-1.0f32).to_bits();
        words[30] = 1.0f32.to_bits();
        words[31] = 0;
        words
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect::<Vec<_>>()
            .try_into()
            .unwrap()
    }

    pub(in crate::rrraw) fn timeline_fixture(device: &ID3D12Device) -> Timeline {
        Timeline {
            clock: buffer(device).unwrap(),
            routes: Mutex::default(),
        }
    }

    #[test]
    fn rrraw_finish_reports_serial_when_the_list_drops_after_signal_hooks() {
        let host = crate::host::host().unwrap();
        let ring = mismatch_ring().unwrap();
        let before = gpu_stamp_mismatches();
        let list = host.new_list().unwrap();
        list.after_signal(ring.acquire().unwrap().finish(&list.list, 167));
        assert_eq!(poll_stamp(), Ok(None));
        list.close();
        list.release();
        assert_eq!(poll_stamp(), Ok(Some((167, Stamp::Mismatched))));
        assert_eq!(gpu_stamp_mismatches(), before + 1);
        assert_eq!(poll_stamp(), Ok(None));
    }

    #[test]
    fn rrraw_every_completed_readback_is_reported_once_with_its_serial_and_verdict() {
        let f = Fixture::new();
        let ring = MismatchRing::new(&f.device).unwrap();
        for (serial, value) in [(71, 7), (72, 7), (73, 8)] {
            ring.acquire()
                .unwrap()
                .submitted(serial, QueueFence { queue: 0, value });
        }
        let second_differs = |index: usize| Ok(index == 1);
        assert_eq!(
            ring.poll_with(|_| 6, second_differs),
            Ok(None),
            "the control: nothing is reported before its fence"
        );
        assert_eq!(
            ring.poll_with(|_| 7, second_differs),
            Ok(Some((71, Stamp::Matched)))
        );
        assert_eq!(
            ring.count.load(Ordering::Relaxed),
            0,
            "a match is not counted as a mismatch"
        );
        assert_eq!(
            ring.poll_with(|_| 7, second_differs),
            Ok(Some((72, Stamp::Mismatched)))
        );
        assert_eq!(ring.count.load(Ordering::Relaxed), 1);
        assert_eq!(
            ring.poll_with(|_| 7, second_differs),
            Ok(None),
            "the third waits for its own fence"
        );
        assert_eq!(
            ring.poll_with(|_| 8, second_differs),
            Ok(Some((73, Stamp::Matched)))
        );
        assert_eq!(ring.poll_with(|_| 8, second_differs), Ok(None));
    }

    #[test]
    fn rrraw_readback_errors_keep_the_serial() {
        let f = Fixture::new();
        let ring = MismatchRing::new(&f.device).unwrap();
        for serial in [71, 72] {
            ring.acquire()
                .unwrap()
                .submitted(serial, QueueFence { queue: 0, value: 7 });
        }
        assert_eq!(
            ring.poll_with(|_| 7, |_| Err("fixture map failed")),
            Err((71, "fixture map failed"))
        );
        assert_eq!(
            ring.poll_with(|_| u64::MAX, |_| panic!("mapped a removed device")),
            Err((72, "raw reflection stamp readback device was removed"))
        );
        assert_eq!(ring.poll(|_| u64::MAX), Ok(None));
    }

    #[test]
    fn rrraw_present_prunes_routes_past_eight_frames() {
        use crate::rrraw::energy::tests::{READ, bytes_u32};
        let host = crate::host::host().unwrap();
        let mut f = Fixture::on_device(host.device.clone());
        let list = host.new_list().unwrap();
        let render = [1, 1];
        let distance = f.texture(
            render,
            DXGI_FORMAT_R16G16_FLOAT,
            4,
            &bytes_u32([0]),
            READ,
            false,
        );
        let owners = f.texture(
            render,
            DXGI_FORMAT_R32_UINT,
            4,
            &bytes_u32([0]),
            READ,
            false,
        );
        let view = View {
            frame: 51,
            depth_serial: 39,
            render,
        };
        note(
            &list,
            view,
            render,
            &distance,
            &owners,
            &camera_fixture(),
            false,
        )
        .unwrap();
        let count = || timeline().unwrap().routes.lock().unwrap().len();
        assert_eq!(count(), 1);
        present(&list, 59).unwrap();
        assert_eq!(count(), 1);
        present(&list, 60).unwrap();
        assert_eq!(count(), 0);
        list.close();
    }

    #[test]
    fn rrraw_drawn_routes_use_viewport_and_choose_the_latest_compatible_note() {
        use crate::rrraw::energy::tests::{READ, bytes_u32};
        let mut f = Fixture::new();
        let view = View::from_drawn_viewport(71, 3, [1279.6, 720.0]).unwrap();
        assert_eq!(view.render, [1280, 720]);
        assert!(View::from_drawn_viewport(71, 3, [f32::INFINITY, 720.0]).is_err());
        let small = View::from_drawn_viewport(71, 3, [5.0, 3.0]).unwrap();
        let grid = [3, 2];
        let alloc = [8, 4];
        let distance = f.texture(
            alloc,
            DXGI_FORMAT_R16G16_FLOAT,
            4,
            &bytes_u32([0; 32]),
            READ,
            false,
        );
        let other_distance = f.texture(
            alloc,
            DXGI_FORMAT_R16G16_FLOAT,
            4,
            &bytes_u32([0; 32]),
            READ,
            false,
        );
        let owners = f.texture(
            alloc,
            DXGI_FORMAT_R32_UINT,
            4,
            &bytes_u32([0; 32]),
            READ,
            false,
        );
        let other_owners = f.texture(
            alloc,
            DXGI_FORMAT_R32_UINT,
            4,
            &bytes_u32([0; 32]),
            READ,
            false,
        );
        let bytes = camera_fixture();
        let camera = Camera::of_bytes(&bytes).unwrap();
        assert_eq!(camera.view_to_world[0], [1.0, 0.0, 0.0, 0.0]);
        assert_eq!(camera.projection[3][2], 1.0);
        assert_eq!(camera.jitter_pixels(view.render), [0.25, -0.125]);
        let timeline = Timeline {
            clock: buffer(&f.device).unwrap(),
            routes: Mutex::new(VecDeque::new()),
        };
        let list = list2(&f.list).unwrap();
        let mismatches = AtomicU64::new(0);
        let jitter = camera.jitter_pixels(small.render);
        let a = note_on(
            &list, &timeline, small, grid, &distance, &owners, &bytes, false,
        )
        .unwrap();
        let b = note_on(
            &list, &timeline, small, grid, &distance, &owners, &bytes, false,
        )
        .unwrap();
        assert!(a == b);
        assert_eq!(timeline.routes.lock().unwrap().len(), 1);
        let first = take_from(&timeline, small, jitter, &mismatches).unwrap();
        assert!(first.distance == distance && first.owners == owners);
        assert_eq!(first.view.render, [5, 3]);
        assert_eq!(first.grid, grid);
        let c = note_on(
            &list,
            &timeline,
            small,
            grid,
            &other_distance,
            &other_owners,
            &bytes,
            false,
        )
        .unwrap();
        assert!(a != c);
        let second = take_from(&timeline, small, jitter, &mismatches).unwrap();
        assert!(second.distance == other_distance && second.owners == other_owners);
        let future = View { frame: 72, ..small };
        let future_stamp = note_on(
            &list,
            &timeline,
            future,
            grid,
            &other_distance,
            &other_owners,
            &bytes,
            false,
        )
        .unwrap();
        assert!(future_stamp == c);
        assert!(take_from(&timeline, small, jitter, &mismatches).is_ok());
        assert!(
            take_from(&timeline, small, jitter, &mismatches)
                .unwrap()
                .stamp
                == future_stamp
        );
        assert_eq!(mismatches.load(Ordering::Relaxed), 0);
        prune(&mut timeline.routes.lock().unwrap(), 80);
        assert_eq!(timeline.routes.lock().unwrap().len(), 1);
        prune(&mut timeline.routes.lock().unwrap(), 81);
        assert!(timeline.routes.lock().unwrap().is_empty());
    }

    #[test]
    fn rrraw_hit_route_matches_depth_size_frame_and_jitter_and_counts_stale_stamp() {
        let f = Fixture::new();
        let clock = buffer(&f.device).unwrap();
        let view = View {
            frame: u64::from(u32::MAX) + 2,
            depth_serial: 32,
            render: [1280, 720],
        };
        let jitter = [0.25, -0.125];
        let bytes = camera_fixture();
        let camera = Camera::of_bytes(&bytes).unwrap();
        assert_eq!(camera.jitter_pixels(view.render), jitter);
        let timeline = Timeline {
            clock,
            routes: Mutex::new(VecDeque::from([Route {
                view,
                grid: view.render,
                distance: buffer(&f.device).unwrap(),
                owners: buffer(&f.device).unwrap(),
                camera,
                stamp: buffer(&f.device).unwrap(),
                stale: false,
            }])),
        };
        let mismatches = AtomicU64::new(0);
        assert!(take_from(&timeline, view, jitter, &mismatches).is_ok());
        assert!(take_from(&timeline, view, [jitter[0] + 0.014, jitter[1]], &mismatches).is_ok());
        assert_eq!(mismatches.load(Ordering::Relaxed), 0);
        let old_epoch = View { frame: 1, ..view };
        let other_depth = View {
            depth_serial: 33,
            ..view
        };
        let other_size = View {
            render: [1281, 720],
            ..view
        };
        for wrong in [old_epoch, other_depth, other_size] {
            assert!(take_from(&timeline, wrong, jitter, &mismatches).is_err());
        }
        assert!(take_from(&timeline, view, [jitter[0] + 0.016, jitter[1]], &mismatches).is_err());
        timeline.routes.lock().unwrap()[0].stale = true;
        assert_eq!(
            take_from(&timeline, view, jitter, &mismatches).err(),
            Some("raw reflection trace stamp is stale")
        );
        assert_eq!(mismatches.load(Ordering::Relaxed), 5);
    }
}

//! Small sway left out of the motion vectors the upscaler is given, while the camera stands still.
//!
//! Leaves and blades sway, and the title's motion vectors say so, which is right. But the upscaler takes a pixel
//! whose vector is longer than about a tenth of a pixel for one in motion, and keeps much less there of what it has
//! gathered. At the 45 to 65 ms a frame takes on a small card that is many of the leaves in the middle distance:
//! they are drawn anew from a few samples each time and shimmer, before a camera that does not move and beside
//! walls that are quite still. Such a leaf sways about one place by less than a pixel, and gathered at that place it
//! is calm and no less sharp. So while the camera stands still the upscaler gets a copy of the vectors in which
//! those of what sways in place are left out up to the first of [`LIMITS`], and fade in up to the second. Longer
//! ones stay: a leaf that goes far would smear. Before a camera in motion every pixel is in motion and nothing would
//! be gained, so no copy is made then, nor with [`Live::Foliage`] off: the upscaler reads the title's own.
//!
//! What sways in place is told by the stencil plane of the title's depth texture, whose low three bits name what
//! owns a pixel. Type 3 is the plants' (what the title's programs do with it says so; the counts of the report are
//! there to show it), and of the types without an owner (0, 4 and 7) those pixels count that are not marked as
//! moving by themselves. People (1), vehicles (2), hair (5) and water (6) keep their vectors.
//!
//! Frame generation gets the same copy ([`share`]). The pictures it works from hold these leaves in their places, so
//! vectors that move them are wrong for it: it would read both pictures beside the texels, which makes the one between
//! softer than its neighbours, and the leaves would go on flickering on the screen from sharp to soft and back.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use crate::barriers::{
    ACCESS_SHADER_RESOURCE, LAYOUT_UNDEFINED, Texture, around, holds, record_textures,
};
use crate::dlssfg::Camera;
use crate::host::{HostList, transition};
use crate::live::Live;
use crate::resource::HostTexture;

const SOURCE: &str = include_str!("foliage.hlsl");

/// Pixels of the render size a frame: up to the first a vector is left out, from the second on it stays. Tried on
/// made-up leaves with the upscaler itself: 0.1 to 0.2 takes a third to a half of the shimmer of slow leaves. It takes
/// nothing of their detail where they swing by up to about a pixel, as most trees do that are not close by, and 1 to
/// 4 % of it where they swing slowly and by several. 0.25 to 0.5 takes more of both: up to 8 % of the detail.
const LIMITS: [f32; 2] = [0.1, 0.2];

/// One frame in so many is counted, for the report.
const COUNTED: u32 = 16;

/// The counters in the shader, 32 bits each: see `COUNT` there.
const COUNTS: usize = 22;
const PIXELS: usize = 1;
const MOVING: usize = 9;
const SPEEDS: usize = 17;

/// Descriptors of a dispatch (the vectors, the stencil, our copy), and how many dispatches our heap has room for:
/// used as a ring, each lasts until its list has run.
const TABLE: u32 = 3;
const TABLES: u32 = 64;

/// The state our copy rests in: that of an input of the upscaler.
const REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;

/// The frames since the last report whose generated picture gets our copy too.
static SHARED: AtomicU32 = AtomicU32::new(0);

/// `Given` in the shader.
#[repr(C)]
struct Constants {
    scale: [f32; 2],
    limits: [f32; 2],
    size: [u32; 2],
    spare: [u32; 2],
}
const CONSTANTS: u32 = (size_of::<Constants>() / 4) as u32;

/// What the title gave its upscaler: the vectors and the depth plane in a state shaders read them in. (The stencil
/// plane: [`opened`].)
pub(crate) struct Given<'a> {
    pub vectors: &'a ID3D12Resource,
    pub depth: &'a ID3D12Resource,
    /// The vectors' scale to pixels, and the part of the textures in use.
    pub scale: [f32; 2],
    pub render: [u32; 2],
    pub reset: bool,
}

/// Pixels a frame ([`moved`]): a camera that moves no more stands still. A slow one that went on for a second at this
/// would be a third of a pixel away.
const STILL: f32 = 0.02;

/// How far the camera's own motion between two frames moves something ten metres away on a picture `high` pixels
/// high, about; no number if the cameras have none.
fn moved(before: &Camera, now: &Camera, high: u32) -> f32 {
    let focal = |c: &Camera| high as f32 / 2.0 / (c.fov_degrees.to_radians() / 2.0).tan();
    let (was, is) = (focal(before), focal(now));
    let row = |r: usize| {
        (0..3)
            .map(|c| (now.matrix[r][c] - before.matrix[r][c]).powi(2))
            .sum::<f32>()
            .sqrt()
    };
    let zoomed = (is - was).abs() / was + (now.aspect - before.aspect).abs();
    (row(0) + row(1) + row(2) + row(3) / 10.0 + zoomed) * is
}

/// The formats the vectors and the stencil plane are read through, and the one of our copy; Err: what does not fit.
fn formats(
    vectors: &D3D12_RESOURCE_DESC,
    depth: &D3D12_RESOURCE_DESC,
    render: [u32; 2],
) -> Result<[DXGI_FORMAT; 3], String> {
    let (read, own) = match vectors.Format {
        DXGI_FORMAT_R16G16_FLOAT | DXGI_FORMAT_R16G16_TYPELESS => {
            (DXGI_FORMAT_R16G16_FLOAT, DXGI_FORMAT_R16G16_FLOAT)
        }
        DXGI_FORMAT_R16G16B16A16_FLOAT | DXGI_FORMAT_R16G16B16A16_TYPELESS => {
            (DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_R16G16_FLOAT)
        }
        DXGI_FORMAT_R32G32_FLOAT | DXGI_FORMAT_R32G32_TYPELESS => {
            (DXGI_FORMAT_R32G32_FLOAT, DXGI_FORMAT_R32G32_FLOAT)
        }
        other => return Err(format!("motion vectors of format {}", other.0)),
    };
    let stencil = match depth.Format {
        DXGI_FORMAT_R32G8X24_TYPELESS | DXGI_FORMAT_D32_FLOAT_S8X24_UINT => {
            DXGI_FORMAT_X32_TYPELESS_G8X24_UINT
        }
        DXGI_FORMAT_R24G8_TYPELESS | DXGI_FORMAT_D24_UNORM_S8_UINT => {
            DXGI_FORMAT_X24_TYPELESS_G8_UINT
        }
        other => {
            return Err(format!(
                "a depth texture of format {}, which has no stencil",
                other.0
            ));
        }
    };
    for (what, d) in [("motion vectors", vectors), ("depth", depth)] {
        if d.SampleDesc.Count != 1 || d.Width < u64::from(render[0]) || d.Height < render[1] {
            return Err(format!(
                "the {what}'s {}x{} with {} samples for a frame of {}x{}",
                d.Width, d.Height, d.SampleDesc.Count, render[0], render[1]
            ));
        }
    }
    Ok([read, stencil, own])
}

/// The number of the stencil plane among the parts of a texture of so many levels, slices and planes, and the layout
/// it is in if shaders cannot read it in that one. None: there is no such plane, or nothing in it that is known.
fn stencil(
    [levels, slices, planes]: [u32; 3],
    layout_now: impl FnOnce(u32) -> Option<u32>,
) -> Option<(u32, Option<u32>)> {
    let part = levels.checked_mul(slices).filter(|_| planes == 2)?;
    let layout = layout_now(part).filter(|&layout| layout != LAYOUT_UNDEFINED)?;
    Some((
        part,
        (!holds(layout, ACCESS_SHADER_RESOURCE)).then_some(layout),
    ))
}

/// The barriers that let our pass read the stencil plane of the title's `depth` on `list`, and those that take it back:
/// none where shaders can read it already, as behind the title's own mask pass. The state the title names to its
/// upscaler does not tell: that one reads the depth plane alone, and the title moves each plane by itself. None: it
/// is not known, and the plane must be left alone.
fn opened(list: &HostList, depth: &Arc<HostTexture>) -> Option<[Vec<Texture>; 2]> {
    // One of the layer's own is in one state as a whole, which `HostList::uses` has seen to.
    if depth.rest().is_some() {
        return Some([Vec::new(), Vec::new()]);
    }
    let (part, layout) = stencil(depth.shape(), |part| list.layout_of_now(depth, part))?;
    let Some(layout) = layout else {
        return Some([Vec::new(), Vec::new()]);
    };
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Relaxed) {
        tracing::info!(
            layout,
            "calm foliage: the stencil plane is not in a layout shaders read, it is taken to one and back (said once)"
        );
    }
    let part = [part, 0, 0, 0, 0, 0];
    Some(around(&depth.texture, part, layout, ACCESS_SHADER_RESOURCE).map(|b| vec![b]))
}

/// The root signature, the pipelines (without and with the counting), the heap and the counters: made once.
struct Pass {
    root: ID3D12RootSignature,
    pipelines: [ID3D12PipelineState; 2],
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    next: AtomicU32,
    /// The counters on the card, which only ever go up, and where a copy of them is left to be read.
    counts: ID3D12Resource,
    back: ID3D12Resource,
    read: *const [u32; COUNTS],
}

// SAFETY: D3D12 objects are free-threaded; the read-back buffer stays mapped as long as the pass lives, and what the
// card writes there is only ever read, for the log.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

static PASS: OnceLock<Option<Pass>> = OnceLock::new();

/// Makes the pass on a thread of its own, so that no frame waits for the compiler: called when the title makes its
/// upscaler. Until it is made the upscaler gets the title's vectors.
pub(crate) fn prepare() {
    static ASKED: AtomicBool = AtomicBool::new(false);
    if ASKED.swap(true, Relaxed) {
        return;
    }
    let made = std::thread::Builder::new()
        .name("larp-foliage".into())
        .spawn(|| {
            PASS.get_or_init(|| {
                let host = crate::host::host()?;
                Pass::new(&host.device)
                    .inspect_err(|e| tracing::warn!("calm foliage: not there, {e}"))
                    .ok()
            });
        });
    if let Err(e) = made {
        tracing::warn!(error = %e, "calm foliage: not there, no thread to make it");
    }
}

fn buffer(
    device: &ID3D12Device,
    place: D3D12_HEAP_TYPE,
    flags: D3D12_RESOURCE_FLAGS,
    state: D3D12_RESOURCE_STATES,
) -> windows::core::Result<ID3D12Resource> {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: (COUNTS * 4) as u64,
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
    create(
        device,
        place,
        &desc,
        state,
        crate::hostmem::Pool::Diagnostics,
    )
}

fn create(
    device: &ID3D12Device,
    place: D3D12_HEAP_TYPE,
    desc: &D3D12_RESOURCE_DESC,
    state: D3D12_RESOURCE_STATES,
    pool: crate::hostmem::Pool,
) -> windows::core::Result<ID3D12Resource> {
    let heap = D3D12_HEAP_PROPERTIES {
        Type: place,
        ..Default::default()
    };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creation of a resource; the out pointer is ours.
    unsafe {
        device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, desc, state, None, &mut made)?
    };
    let made = made.ok_or_else(windows::core::Error::empty)?;
    crate::hostmem::committed(pool, &heap, &made);
    Ok(made)
}

impl Pass {
    fn new(device: &ID3D12Device) -> Result<Pass, String> {
        let range = |kind, count, at| D3D12_DESCRIPTOR_RANGE {
            RangeType: kind,
            NumDescriptors: count,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: at,
        };
        let ranges = [
            range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 2, 0),
            range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, 1, 2),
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
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_UAV,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Descriptor: D3D12_ROOT_DESCRIPTOR {
                        ShaderRegister: 1,
                        RegisterSpace: 0,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
        ];
        let desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: params.len() as u32,
            pParameters: params.as_ptr(),
            ..Default::default()
        };
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        // SAFETY: the description points at the live parameters and ranges; the blob's bytes are used before it is
        // dropped; plain heap creation.
        let (root, views) = unsafe {
            let mut blob: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
            D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)
                .map_err(|e| format!("its root signature ({e})"))?;
            let blob = blob.ok_or("its root signature (no blob)")?;
            let bytes = std::slice::from_raw_parts(
                blob.GetBufferPointer().cast::<u8>(),
                blob.GetBufferSize(),
            );
            let root: ID3D12RootSignature = device
                .CreateRootSignature(0, bytes)
                .map_err(|e| format!("its root signature ({e})"))?;
            let heap = D3D12_DESCRIPTOR_HEAP_DESC {
                Type: kind,
                NumDescriptors: TABLE * TABLES,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            };
            let views: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&heap)
                .map_err(|e| format!("its heap ({e})"))?;
            (root, views)
        };
        let pipeline = |counting| {
            let code =
                compiled(counting).map_err(|e| format!("its shader did not compile ({e})"))?;
            // SAFETY: the description points at the live code and root signature through the call.
            unsafe {
                device.CreateComputePipelineState::<ID3D12PipelineState>(
                    &D3D12_COMPUTE_PIPELINE_STATE_DESC {
                        pRootSignature: std::mem::transmute_copy(&root),
                        CS: D3D12_SHADER_BYTECODE {
                            pShaderBytecode: code.as_ptr().cast(),
                            BytecodeLength: code.len(),
                        },
                        ..Default::default()
                    },
                )
            }
            .map_err(|e| format!("its pipeline ({e})"))
        };
        let pipelines = [pipeline(false)?, pipeline(true)?];
        let counters = |e| format!("its counters ({e})");
        let counts = buffer(
            device,
            D3D12_HEAP_TYPE_DEFAULT,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_COMMON,
        )
        .map_err(counters)?;
        let back = buffer(
            device,
            D3D12_HEAP_TYPE_READBACK,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_COPY_DEST,
        )
        .map_err(counters)?;
        let mut read = std::ptr::null_mut();
        // SAFETY: a read-back buffer, which may stay mapped; plain queries of a live heap and device.
        unsafe {
            back.Map(0, None, Some(&mut read)).map_err(counters)?;
            Ok(Pass {
                cpu: views.GetCPUDescriptorHandleForHeapStart().ptr,
                gpu: views.GetGPUDescriptorHandleForHeapStart().ptr,
                step: device.GetDescriptorHandleIncrementSize(kind),
                views,
                root,
                pipelines,
                next: AtomicU32::new(0),
                counts,
                back,
                read: read.cast_const().cast(),
            })
        }
    }

    /// The counters as of the last copy that has run.
    fn counted(&self) -> [u32; COUNTS] {
        // SAFETY: the mapped buffer, of this size; the card may be writing it, which costs a line of the log at most.
        unsafe { self.read.read_volatile() }
    }

    /// Records the copy of the vectors into `calm`, which rests in [`REST`] before and after.
    fn record(
        &self,
        device: &ID3D12Device,
        list: &ID3D12GraphicsCommandList,
        given: &Given,
        formats: [DXGI_FORMAT; 3],
        calm: &ID3D12Resource,
        counting: bool,
    ) {
        let slot = self.next.fetch_add(1, Relaxed) % TABLES * TABLE;
        let cpu = |at: u32| D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: self.cpu + ((slot + at) * self.step) as usize,
        };
        let srv = |format, plane| D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: format,
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV {
                    MostDetailedMip: 0,
                    MipLevels: 1,
                    PlaneSlice: plane,
                    ResourceMinLODClamp: 0.0,
                },
            },
        };
        let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: formats[2],
            ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_UAV {
                    MipSlice: 0,
                    PlaneSlice: 0,
                },
            },
        };
        let constants = Constants {
            scale: given.scale,
            limits: LIMITS,
            size: given.render,
            spare: [0; 2],
        };
        // SAFETY: live resources and slots of our heap; an open list; our heap, root signature, pipelines and
        // counters, which live for the run; the caller keeps the list's textures until it has run.
        unsafe {
            device.CreateShaderResourceView(given.vectors, Some(&srv(formats[0], 0)), cpu(0));
            device.CreateShaderResourceView(given.depth, Some(&srv(formats[1], 1)), cpu(1));
            device.CreateUnorderedAccessView(calm, None::<&ID3D12Resource>, Some(&uav), cpu(2));
            list.ResourceBarrier(&[transition(
                calm,
                REST,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            )]);
            list.SetDescriptorHeaps(&[Some(self.views.clone())]);
            list.SetComputeRootSignature(&self.root);
            list.SetPipelineState(&self.pipelines[usize::from(counting)]);
            list.SetComputeRoot32BitConstants(0, CONSTANTS, (&raw const constants).cast(), 0);
            list.SetComputeRootDescriptorTable(
                1,
                D3D12_GPU_DESCRIPTOR_HANDLE {
                    ptr: self.gpu + u64::from(slot * self.step),
                },
            );
            if counting {
                list.ResourceBarrier(&[transition(
                    &self.counts,
                    D3D12_RESOURCE_STATE_COMMON,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                )]);
                list.SetComputeRootUnorderedAccessView(2, self.counts.GetGPUVirtualAddress());
            }
            list.Dispatch(given.render[0].div_ceil(8), given.render[1].div_ceil(8), 1);
            list.ResourceBarrier(&[transition(
                calm,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                REST,
            )]);
            if counting {
                list.ResourceBarrier(&[transition(
                    &self.counts,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                )]);
                list.CopyBufferRegion(&self.back, 0, &self.counts, 0, (COUNTS * 4) as u64);
                list.ResourceBarrier(&[transition(
                    &self.counts,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                    D3D12_RESOURCE_STATE_COMMON,
                )]);
            }
        }
    }
}

fn compiled(counting: bool) -> windows::core::Result<Vec<u8>> {
    let source = format!("{}{SOURCE}", if counting { "#define COUNT\n" } else { "" });
    crate::host::compile(
        &source,
        windows::core::s!("main"),
        windows::core::s!("cs_5_1"),
    )
}

/// What is kept from one dispatch of the upscaler to the next.
struct Kept {
    camera: Option<Camera>,
    calm: Option<ID3D12Resource>,
    /// No texture could be made: not tried again.
    failed: bool,
    /// Since the last report: the upscaler's frames, those before a still camera, and those with calmed vectors; and
    /// the least a camera moved that did not stand still.
    frames: [u32; 3],
    least: f32,
    /// The counters at the last report.
    counts: [u32; COUNTS],
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Kept {}

static KEPT: Mutex<Kept> = Mutex::new(Kept {
    camera: None,
    calm: None,
    failed: false,
    frames: [0; 3],
    least: f32::INFINITY,
    counts: [0; COUNTS],
});

/// The vectors to give the upscaler in place of the title's, recorded into `list` right before it, if this is a frame
/// for them. The caller keeps them on the list, and gives the list's state back as after the upscaler itself. `depth`
/// is the title's texture that `given.depth` belongs to.
pub(crate) fn calmed(
    list: &HostList,
    given: &Given,
    depth: Option<&Arc<HostTexture>>,
) -> Option<ID3D12Resource> {
    let mut kept = KEPT.lock().unwrap_or_else(PoisonError::into_inner);
    let now = crate::dlssfg::title_camera();
    let before = std::mem::replace(&mut kept.camera, now);
    if !crate::live::on(Live::Foliage) {
        return None;
    }
    kept.frames[0] += 1;
    let moved = before.zip(now).map_or(f32::NAN, |(before, now)| {
        moved(&before, &now, given.render[1])
    });
    if given.reset || !(moved <= STILL) {
        kept.least = kept.least.min(moved);
        return None;
    }
    kept.frames[1] += 1;
    let (host, pass) = (crate::host::host()?, PASS.get()?.as_ref()?);
    if kept.failed {
        return None;
    }
    // SAFETY: live resources.
    let (vectors, of_depth) = unsafe { (given.vectors.GetDesc(), given.depth.GetDesc()) };
    list.flush_pending_barriers();
    let checked = formats(&vectors, &of_depth, given.render).and_then(|formats| {
        let stencil = depth.and_then(|depth| opened(list, depth));
        Ok((
            formats,
            stencil.ok_or("the layout of the stencil plane is not known")?,
        ))
    });
    let (formats, [open, close]) = match checked {
        Ok(checked) => checked,
        Err(why) => {
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                tracing::warn!(
                    "calm foliage: the title's vectors are used as they are: {why} (said once)"
                );
            }
            return None;
        }
    };
    let fits = |calm: &ID3D12Resource| {
        // SAFETY: a live resource.
        let d = unsafe { calm.GetDesc() };
        (d.Width, d.Height, d.Format) == (vectors.Width, vectors.Height, formats[2])
    };
    let calm = match kept.calm.take().filter(fits) {
        Some(calm) => calm,
        None => {
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: vectors.Width,
                Height: vectors.Height,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: formats[2],
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                ..Default::default()
            };
            match create(
                &host.device,
                D3D12_HEAP_TYPE_DEFAULT,
                &desc,
                REST,
                crate::hostmem::Pool::Sharpen,
            ) {
                Ok(calm) => {
                    tracing::info!(
                        size = format_args!("{}x{}", vectors.Width, vectors.Height),
                        format = vectors.Format.0,
                        "calm foliage: a copy of the motion vectors made"
                    );
                    calm
                }
                Err(e) => {
                    tracing::warn!(error = %e, "calm foliage: no texture for the motion vectors, the title's are used from here on");
                    kept.failed = true;
                    return None;
                }
            }
        }
    };
    crate::cardzones::own(list, "layer: small sway left out of the motion vectors");
    record_textures(&list.list, &open);
    pass.record(
        &host.device,
        &list.list,
        given,
        formats,
        &calm,
        kept.frames[2] % COUNTED == 0,
    );
    record_textures(&list.list, &close);
    kept.frames[2] += 1;
    kept.calm = Some(calm.clone());
    Some(calm)
}

/// Whether what is in `calm` can be copied as it is into `copy`, which is made like the title's own vectors: the same
/// size and the same family of formats, with one level and one slice.
fn stands_in(calm: &D3D12_RESOURCE_DESC, copy: &D3D12_RESOURCE_DESC) -> bool {
    let family = match calm.Format {
        DXGI_FORMAT_R16G16_FLOAT => [DXGI_FORMAT_R16G16_FLOAT, DXGI_FORMAT_R16G16_TYPELESS],
        _ => [DXGI_FORMAT_R32G32_FLOAT, DXGI_FORMAT_R32G32_TYPELESS],
    };
    family.contains(&copy.Format)
        && (
            copy.Width,
            copy.Height,
            copy.DepthOrArraySize,
            copy.MipLevels,
        ) == (calm.Width, calm.Height, 1, 1)
}

/// Frame generation's copy of this frame's vectors, taken from what [`calmed`] gave for it: `copy` is in the state of a
/// copy's target. False, with nothing recorded, where it does not fit: then the title's own are to be copied.
pub(crate) fn share(
    list: &ID3D12GraphicsCommandList,
    calm: &ID3D12Resource,
    copy: &ID3D12Resource,
) -> bool {
    // SAFETY: live resources.
    let (from, to) = unsafe { (calm.GetDesc(), copy.GetDesc()) };
    if !stands_in(&from, &to) {
        return false;
    }
    // SAFETY: an open list, which keeps both until it has run; ours rests in `REST` before and after.
    unsafe {
        list.ResourceBarrier(&[transition(calm, REST, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
        list.CopyResource(copy, calm);
        list.ResourceBarrier(&[transition(calm, D3D12_RESOURCE_STATE_COPY_SOURCE, REST)]);
    }
    SHARED.fetch_add(1, Relaxed);
    true
}

/// What the counters say of the frames counted since `before`, if any were: thousands of pixels a frame.
fn said(before: &[u32; COUNTS], now: &[u32; COUNTS]) -> Option<String> {
    let since: [u32; COUNTS] = std::array::from_fn(|i| now[i].wrapping_sub(before[i]));
    if since[0] == 0 {
        return None;
    }
    let thousands = |i: usize| f64::from(since[i]) / f64::from(since[0]) / 1e3;
    let types: Vec<String> = [
        "things", "people", "vehicles", "plants", "ground", "hair", "water", "type 7",
    ]
    .iter()
    .enumerate()
    .filter(|&(t, _)| since[PIXELS + t] != 0)
    .map(|(t, name)| {
        format!(
            "{name} {:.1} ({:.1} moving)",
            thousands(PIXELS + t),
            thousands(MOVING + t)
        )
    })
    .collect();
    let speeds: Vec<String> = (SPEEDS..COUNTS)
        .map(|i| format!("{:.1}", thousands(i)))
        .collect();
    Some(format!(
        "thousands of pixels a frame, in {} of them: {}; what sways in place, by pixels a frame up to 0.05, 0.1, 0.2, 0.4 and above: {}",
        since[0],
        types.join(", "),
        speeds.join(", ")
    ))
}

/// A line with every report, while the switch is on and the upscaler runs.
pub(crate) fn report() {
    let now = PASS
        .get()
        .and_then(|p| p.as_ref())
        .map_or([0; COUNTS], Pass::counted);
    // (The line is written after the lock is given back: a frame may be waiting for it.)
    let (frames, least, before) = {
        let mut kept = KEPT.lock().unwrap_or_else(PoisonError::into_inner);
        (
            std::mem::take(&mut kept.frames),
            std::mem::replace(&mut kept.least, f32::INFINITY),
            std::mem::replace(&mut kept.counts, now),
        )
    };
    let [frames, still, calmed] = frames;
    let shared = SHARED.swap(0, Relaxed);
    if frames == 0 {
        return;
    }
    let others = if least.is_finite() {
        format!(" (in the others it moved what is ten metres away by {least:.3} pixels or more)")
    } else {
        String::new()
    };
    let counted = said(&before, &now).unwrap_or_else(|| "none counted".to_owned());
    tracing::info!(
        "calm foliage: the camera stood still in {still} of {frames} frames{others}, small sway left out of the motion vectors in {calmed}, for the generated picture too in {shared}; {counted}"
    );
}

#[cfg(test)]
mod tests;

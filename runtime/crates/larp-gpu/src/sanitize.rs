//! Clean copies of HDR colour and motion vectors before upscaling (FSR 3.1 / DLSS).
//!
//! Ported/adapted from recompdev/tequila 2dc2158 (`crates/larp-gpu/src/dlss/sanitize.rs`,
//! GPL-3.0-or-later) and extended for FSR 3.1 on Pascal / non-DLSS GPUs.
//!
//! A NaN or infinity in HDR colour or motion vectors propagates across temporal
//! upscaler history as persistent black/bright speckles (around bright car
//! reflections, rims, glass, and sun highlights). The title's own textures are
//! never modified: a pooled float texture of the same format receives every
//! texel of the render area with non-finite components replaced — for colour,
//! by the spark-trimmed mean of finite surrounding texels (`larp_around`) and
//! negatives clamped to 0; for motion vectors, by 0 — and the upscaler reads
//! the clean copy instead.
//!
//! Switches (default on):
//! - `LARP_FSR_SANITIZE` (fallback `LARP_DLSS_SANITIZE`): `0|off|false|no` disables.
//! - `LARP_FSR_SANITIZE_FILL` (fallback `LARP_DLSS_SANITIZE_FILL`): `0|off|false|no`
//!   replaces non-finite colour with black instead of the surrounding mean.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::s;

const GROUP: u32 = 8;
/// Copies per kind when two queues may run lists of one type.
const RING: usize = 4;

fn copies(separate: bool) -> usize {
    if separate { 1 } else { RING }
}

const HEAPS: usize = 16;
/// Colour SRV + UAV, then motion vectors SRV + UAV.
const VIEWS: u32 = 4;
const PASS_VIEWS: usize = 2;
const REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
const NON_NEGATIVE: u32 = 1;
const FILL: u32 = 2;

const ROOT: &str = "RootConstants(num32BitConstants=3, b0), DescriptorTable(SRV(t0, numDescriptors=1), UAV(u0, numDescriptors=1))";

const SOURCE: &str = r#"
cbuffer Constants : register(b0)
{
    uint width;
    uint height;
    uint flags;
};
Texture2D<float4> source_in : register(t0);
RWTexture2D<float4> clean_out : register(u0);

[RootSignature(LARP_SANITIZE_ROOT)]
[numthreads(8, 8, 1)]
void larp_upscaler_sanitize(uint3 id : SV_DispatchThreadID)
{
    if (id.x >= width || id.y >= height)
        return;
    float4 v = larp_texel(source_in, int2(id.xy), int2(width, height), (flags & 2u) != 0u);
    clean_out[id.xy] = larp_clean(v, (flags & 1u) != 0u);
}
"#;

const CLEAN_HLSL: &str = r#"
float clean(float v, bool non_negative)
{
    if (!isfinite(v))
        return 0.0;
    return non_negative ? max(v, 0.0) : v;
}
float4 larp_clean(float4 v, bool non_negative)
{
    return float4(clean(v.x, non_negative), clean(v.y, non_negative),
                  clean(v.z, non_negative), clean(v.w, non_negative));
}

// Replace a broken colour texel with the mean of finite neighbours at reach
// 1, else 2, else 4; drops the brightest neighbour when 3+ finite exist so a
// lone specular spark never widens into adjacent pixels.
float3 larp_around(Texture2D<float4> from, int2 at, int2 size)
{
    float4 sum = 0.0;
    [loop] for (int reach = 1; reach <= 4 && sum.w == 0.0; reach *= 2)
    {
        float3 top = 0.0;
        [loop] for (uint i = 0; i < 9; i++)
        {
            int2 beside = at + reach * (int2(i % 3, i / 3) - 1);
            if (all(beside >= 0) && all(beside < size))
            {
                float3 v = from.Load(int3(beside, 0)).rgb;
                if (all(isfinite(v)))
                {
                    v = max(v, 0.0);
                    bool brighter = dot(v, 1.0) > dot(top, 1.0);
                    sum += float4(brighter ? top : v, 1.0);
                    top = brighter ? v : top;
                }
            }
        }
        sum += sum.w > 2.0 ? float4(0.0, 0.0, 0.0, -1.0) : float4(top, 0.0);
    }
    return sum.rgb / max(sum.w, 1.0);
}

float4 larp_texel(Texture2D<float4> from, int2 at, int2 size, bool fill)
{
    float4 v = from.Load(int3(at, 0));
    [branch] if (fill && !all(isfinite(v.rgb)))
        v.rgb = larp_around(from, at, size);
    return v;
}
"#;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Color,
    Vectors,
}

static CLEANED: AtomicU64 = AtomicU64::new(0);
static PASSED: AtomicU64 = AtomicU64::new(0);

fn parse_enabled(raw: Option<&str>) -> bool {
    !raw.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

fn env_default_on(primary: &str, alias: &str) -> bool {
    let val = std::env::var(primary).ok().or_else(|| std::env::var(alias).ok());
    parse_enabled(val.as_deref())
}

pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = env_default_on("LARP_FSR_SANITIZE", "LARP_DLSS_SANITIZE");
        tracing::info!(
            on,
            "upscaler: non-finite colour and motion vectors are cleaned before FSR (LARP_FSR_SANITIZE)"
        );
        on
    })
}

fn fill() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = env_default_on("LARP_FSR_SANITIZE_FILL", "LARP_DLSS_SANITIZE_FILL");
        tracing::info!(
            on,
            "upscaler: non-finite colour texels are filled from finite neighbours (LARP_FSR_SANITIZE_FILL)"
        );
        on
    })
}

#[allow(dead_code)]
pub(crate) fn counts() -> (u64, u64) {
    (CLEANED.load(Relaxed), PASSED.load(Relaxed))
}

fn flags(kind: Kind, fill: bool) -> u32 {
    match kind {
        Kind::Color => NON_NEGATIVE | if fill { FILL } else { 0 },
        Kind::Vectors => 0,
    }
}

fn source() -> String {
    format!("#define LARP_SANITIZE_ROOT \"{ROOT}\"\n{CLEAN_HLSL}{SOURCE}")
}

struct Pass {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

static MADE: OnceLock<Option<Pass>> = OnceLock::new();

fn make_for_device(device: &ID3D12Device) -> Option<Pass> {
    let code = match crate::host::compile(&source(), s!("larp_upscaler_sanitize"), s!("cs_5_1")) {
        Ok(code) => code,
        Err(e) => {
            tracing::warn!(error = %e, "upscaler: input cleaning shader did not compile; inputs are bound as-is");
            return None;
        }
    };
    // SAFETY: bytecode embeds its root signature.
    let made = unsafe {
        device.CreateRootSignature::<ID3D12RootSignature>(0, &code).and_then(|root| {
            let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE {
                    pShaderBytecode: code.as_ptr().cast(),
                    BytecodeLength: code.len(),
                },
                ..Default::default()
            };
            let pso = device.CreateComputePipelineState::<ID3D12PipelineState>(&desc)?;
            Ok(Pass { root, pso })
        })
    };
    match made {
        Ok(pass) => Some(pass),
        Err(e) => {
            tracing::warn!(error = %e, "upscaler: input cleaning PSO was not made");
            None
        }
    }
}

fn pass(device: &ID3D12Device) -> Option<&'static Pass> {
    MADE.get_or_init(|| make_for_device(device)).as_ref()
}

pub(crate) fn float_format(format: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    Some(match format {
        DXGI_FORMAT_R11G11B10_FLOAT => DXGI_FORMAT_R11G11B10_FLOAT,
        DXGI_FORMAT_R16G16B16A16_TYPELESS | DXGI_FORMAT_R16G16B16A16_FLOAT => DXGI_FORMAT_R16G16B16A16_FLOAT,
        DXGI_FORMAT_R32G32B32A32_TYPELESS | DXGI_FORMAT_R32G32B32A32_FLOAT => DXGI_FORMAT_R32G32B32A32_FLOAT,
        DXGI_FORMAT_R16G16_TYPELESS | DXGI_FORMAT_R16G16_FLOAT => DXGI_FORMAT_R16G16_FLOAT,
        DXGI_FORMAT_R32G32_TYPELESS | DXGI_FORMAT_R32G32_FLOAT => DXGI_FORMAT_R32G32_FLOAT,
        DXGI_FORMAT_R16_TYPELESS | DXGI_FORMAT_R16_FLOAT => DXGI_FORMAT_R16_FLOAT,
        DXGI_FORMAT_R32_TYPELESS | DXGI_FORMAT_R32_FLOAT => DXGI_FORMAT_R32_FLOAT,
        _ => return None,
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Key {
    kind: Kind,
    compute: bool,
    format: DXGI_FORMAT,
    size: [u32; 2],
}

impl Key {
    fn of(self, other: Key) -> bool {
        self.kind == other.kind && self.compute == other.compute
    }
}

struct Slot {
    key: Key,
    next: usize,
    textures: Vec<ID3D12Resource>,
}
// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for Slot {}

static POOL: Mutex<Vec<Slot>> = Mutex::new(Vec::new());
struct Heaps(Vec<ID3D12DescriptorHeap>);
// SAFETY: D3D12 descriptor heaps are free-threaded; slots are handed out round-robin.
unsafe impl Send for Heaps {}
static HEAP_LIST: Mutex<Heaps> = Mutex::new(Heaps(Vec::new()));
static NEXT_HEAP: AtomicUsize = AtomicUsize::new(0);

/// Retires pooled clean copies through the host fence when an upscaler context drops.
pub(crate) fn clear() {
    let old = std::mem::take(&mut *POOL.lock().unwrap_or_else(|e| e.into_inner()));
    if !old.is_empty() {
        crate::host::retire(old);
    }
}

fn make_texture(device: &ID3D12Device, size: [u32; 2], format: DXGI_FORMAT) -> Option<ID3D12Resource> {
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
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut made: Option<ID3D12Resource> = None;
    let _zone = larp_tracy::zone!("driver: sanitize texture made");
    // SAFETY: plain committed resource creation in REST (default Normal residency priority).
    unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, REST, None, &mut made) }.ok()?;
    let made = made?;
    crate::hostmem::committed(crate::hostmem::Pool::Sharpen, &heap, &made);
    Some(made)
}

fn pixels(size: [u32; 2]) -> u64 {
    u64::from(size[0]) * u64::from(size[1])
}

fn reusable(have: [u32; 2], source: [u32; 2]) -> bool {
    have[0] >= source[0] && have[1] >= source[1] && pixels(have) <= 2 * pixels(source)
}

fn acquire_output(device: &ID3D12Device, key: Key) -> Option<ID3D12Resource> {
    let mut pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(slot) = pool
        .iter_mut()
        .find(|s| s.key.of(key) && s.key.format == key.format && reusable(s.key.size, key.size))
    {
        let tex = slot.textures[slot.next % slot.textures.len()].clone();
        slot.next = slot.next.wrapping_add(1);
        return Some(tex);
    }
    let (old, kept): (Vec<Slot>, Vec<Slot>) = std::mem::take(&mut *pool).into_iter().partition(|s| s.key.of(key));
    *pool = kept;
    if !old.is_empty() {
        crate::host::retire(old);
    }
    let count = copies(crate::queues::async_compute());
    let textures = (0..count).map(|_| make_texture(device, key.size, key.format)).collect::<Option<Vec<_>>>()?;
    let first = textures[0].clone();
    pool.push(Slot { key, next: 1, textures });
    Some(first)
}

fn acquire_heap(device: &ID3D12Device) -> Option<ID3D12DescriptorHeap> {
    let mut heaps = HEAP_LIST.lock().unwrap_or_else(|e| e.into_inner());
    while heaps.0.len() < HEAPS {
        // SAFETY: plain shader-visible CBV/SRV/UAV descriptor heap creation.
        let made = unsafe {
            device.CreateDescriptorHeap::<ID3D12DescriptorHeap>(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: VIEWS,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })
        }
        .ok()?;
        heaps.0.push(made);
    }
    Some(heaps.0[NEXT_HEAP.fetch_add(1, Relaxed) % HEAPS].clone())
}

fn area(render: [u32; 2], source: [u32; 2]) -> [u32; 2] {
    [render[0].min(source[0]), render[1].min(source[1])]
}

struct Job {
    source: ID3D12Resource,
    out: ID3D12Resource,
    format: DXGI_FORMAT,
    words: [u32; 3],
}

fn plan(
    device: &ID3D12Device,
    source: &ID3D12Resource,
    kind: Kind,
    compute: bool,
    render: [u32; 2],
) -> Option<Job> {
    if render[0] == 0 || render[1] == 0 {
        return None;
    }
    // SAFETY: live D3D12 resource.
    let desc = unsafe { source.GetDesc() };
    if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || desc.SampleDesc.Count != 1
        || desc.Width == 0
        || desc.Width > u64::from(u32::MAX)
        || desc.Height == 0
        || (desc.Flags & D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE) != D3D12_RESOURCE_FLAG_NONE
    {
        PASSED.fetch_add(1, Relaxed);
        return None;
    }
    let Some(format) = float_format(desc.Format) else {
        PASSED.fetch_add(1, Relaxed);
        return None;
    };
    let size = [desc.Width as u32, desc.Height];
    let out = acquire_output(device, Key { kind, compute, format, size })?;
    let [width, height] = area(render, size);
    let words = [width, height, flags(kind, fill())];
    Some(Job { source: source.clone(), out, format, words })
}

/// Records NaN/Inf cleaning of colour and motion vectors (each already in
/// `NON_PIXEL_SHADER_RESOURCE`) into pooled copies left in
/// `NON_PIXEL_SHADER_RESOURCE` in a single combined pass.
pub(crate) fn record_pair(
    list: &crate::host::HostList,
    state: &mut crate::draw::State,
    color: Option<&ID3D12Resource>,
    color_render: [u32; 2],
    vectors: Option<&ID3D12Resource>,
    vector_render: [u32; 2],
) -> (Option<ID3D12Resource>, Option<ID3D12Resource>) {
    if !enabled() || (color.is_none() && vectors.is_none()) {
        return (None, None);
    }
    let Some(host) = crate::host::host() else { return (None, None) };
    let device = &host.device;
    let Some(pass) = pass(device) else { return (None, None) };
    let jobs = [
        color.and_then(|c| plan(device, c, Kind::Color, list.compute, color_render)),
        vectors.and_then(|v| plan(device, v, Kind::Vectors, list.compute, vector_render)),
    ];
    if !jobs.iter().any(Option::is_some) {
        return (None, None);
    }
    let Some(heap) = acquire_heap(device) else { return (None, None) };
    crate::cardzones::own(list, "layer: upscaler input cleaning");
    list.flush_pending_barriers();
    let barriers = |back: bool| -> Vec<D3D12_RESOURCE_BARRIER> {
        let ua = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        let (from, to) = if back { (ua, REST) } else { (REST, ua) };
        jobs.iter()
            .flatten()
            .map(|job| crate::host::transition(&job.out, from, to))
            .collect()
    };
    // SAFETY: open host list; sources are in NON_PIXEL_SHADER_RESOURCE and
    // barriers are flushed; each output rests in REST and writes a distinct copy.
    unsafe {
        let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
        let cpu = heap.GetCPUDescriptorHandleForHeapStart();
        let gpu = heap.GetGPUDescriptorHandleForHeapStart();
        let at = |i: usize| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + i * step };
        for (i, job) in jobs.iter().enumerate() {
            let Some(job) = job else { continue };
            let srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: job.format,
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() },
                },
            };
            device.CreateShaderResourceView(Some(&job.source), Some(&srv), at(i * PASS_VIEWS));
            let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: job.format,
                ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 },
                },
            };
            device.CreateUnorderedAccessView(
                Some(&job.out),
                None::<&ID3D12Resource>,
                Some(&uav),
                at(i * PASS_VIEWS + 1),
            );
        }

        let raw_list = &list.list;
        raw_list.ResourceBarrier(&barriers(false));
        raw_list.SetDescriptorHeaps(&[Some(heap.clone())]);
        raw_list.SetComputeRootSignature(&pass.root);
        raw_list.SetPipelineState(&pass.pso);
        for (i, job) in jobs.iter().enumerate() {
            let Some(job) = job else { continue };
            let words = job.words;
            raw_list.SetComputeRoot32BitConstants(0, words.len() as u32, words.as_ptr().cast(), 0);
            let table = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: gpu.ptr + (i * PASS_VIEWS * step) as u64 };
            raw_list.SetComputeRootDescriptorTable(1, table);
            raw_list.Dispatch(words[0].div_ceil(GROUP), words[1].div_ceil(GROUP), 1);
        }
        raw_list.ResourceBarrier(&barriers(true));
    }
    state.after_foreign(list);
    list.keep(&heap);
    for job in jobs.iter().flatten() {
        CLEANED.fetch_add(1, Relaxed);
        list.keep(&job.out);
    }
    let [color_job, vector_job] = jobs;
    (color_job.map(|j| j.out), vector_job.map(|j| j.out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::core::Interface;

    #[test]
    fn sanitize_shader_compiles() {
        if let Err(e) = crate::host::compile(&source(), s!("larp_upscaler_sanitize"), s!("cs_5_1")) {
            panic!("sanitize compile failed: {e}");
        }
    }

    #[test]
    fn switches_default_on_and_only_float_formats_are_copied() {
        assert!(parse_enabled(None));
        assert!(parse_enabled(Some("1")));
        assert!(!parse_enabled(Some("0")));
        assert!(!parse_enabled(Some(" off ")));
        assert_eq!(float_format(DXGI_FORMAT_R11G11B10_FLOAT), Some(DXGI_FORMAT_R11G11B10_FLOAT));
        assert_eq!(float_format(DXGI_FORMAT_R16G16B16A16_TYPELESS), Some(DXGI_FORMAT_R16G16B16A16_FLOAT));
        assert_eq!(float_format(DXGI_FORMAT_R16G16_FLOAT), Some(DXGI_FORMAT_R16G16_FLOAT));
        assert_eq!(float_format(DXGI_FORMAT_R8G8B8A8_UNORM), None);
        assert_eq!(float_format(DXGI_FORMAT_R10G10B10A2_UNORM), None);
        assert_eq!(copies(true), 1);
        assert!(copies(false) > 3);
        assert!(reusable([1920, 1080], [1440, 816]));
        assert!(!reusable([1920, 1080], [1344, 752]));
        assert!(!reusable([1344, 752], [1920, 1080]));
        assert!(!reusable([3840, 2160], [1920, 1080]));
        assert_eq!(area([1344, 752], [1920, 1080]), [1344, 752]);
        assert_eq!(flags(Kind::Color, true), NON_NEGATIVE | FILL);
        assert_eq!(flags(Kind::Color, false), NON_NEGATIVE);
        assert_eq!(flags(Kind::Vectors, true), 0);
    }

    fn warp_device() -> Option<ID3D12Device> {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
        use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter, IDXGIFactory4};
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: private software WARP adapter.
        unsafe {
            let adapter = CreateDXGIFactory1::<IDXGIFactory4>().ok()?.EnumWarpAdapter::<IDXGIAdapter>().ok()?;
            D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut device).ok()?;
        }
        device
    }

    const SIDE: usize = 8;
    type Picture = [[[f32; 4]; SIDE]; SIDE];

    fn cleaned(device: &ID3D12Device, picture: &Picture, pass_flags: u32) -> windows::core::Result<Picture> {
        use std::mem::ManuallyDrop;
        const ROW: usize = 256;
        let pass = make_for_device(device).expect("sanitize pass");
        // SAFETY: every object lives through the blocking fence wait.
        unsafe {
            let direct = D3D12_COMMAND_LIST_TYPE_DIRECT;
            let queue: ID3D12CommandQueue =
                device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: direct, ..Default::default() })?;
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(direct)?;
            let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, direct, &allocator, None)?;
            let make = |heap, desc: &D3D12_RESOURCE_DESC, state| {
                let heap = D3D12_HEAP_PROPERTIES { Type: heap, ..Default::default() };
                let mut made: Option<ID3D12Resource> = None;
                device
                    .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, desc, state, None, &mut made)
                    .map(|()| made.expect("a resource"))
            };
            let format = DXGI_FORMAT_R32G32B32A32_FLOAT;
            let texture = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: SIDE as u64,
                Height: SIDE as u32,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                ..Default::default()
            };
            let bytes = D3D12_RESOURCE_DESC {
                Flags: D3D12_RESOURCE_FLAG_NONE,
                ..crate::poolheap::buffer_desc((ROW * SIDE) as u64)
            };
            let (copied, ua) = (D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
            let source = make(D3D12_HEAP_TYPE_DEFAULT, &texture, copied)?;
            let out = make(D3D12_HEAP_TYPE_DEFAULT, &texture, ua)?;
            let upload = make(D3D12_HEAP_TYPE_UPLOAD, &bytes, D3D12_RESOURCE_STATE_GENERIC_READ)?;
            let back = make(D3D12_HEAP_TYPE_READBACK, &bytes, copied)?;

            let mut data = std::ptr::null_mut();
            upload.Map(0, None, Some(&mut data))?;
            for (y, row) in picture.iter().enumerate() {
                data.cast::<u8>().add(y * ROW).cast::<[[f32; 4]; SIDE]>().write_unaligned(*row);
            }
            upload.Unmap(0, None);

            let copy = |to: &ID3D12Resource, from: &ID3D12Resource, is_upload: bool| {
                let buffer = |of: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
                    pResource: ManuallyDrop::new(Some(of.clone())),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                            Offset: 0,
                            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                                Format: format,
                                Width: SIDE as u32,
                                Height: SIDE as u32,
                                Depth: 1,
                                RowPitch: ROW as u32,
                            },
                        },
                    },
                };
                let picture = |of: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
                    pResource: ManuallyDrop::new(Some(of.clone())),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                };
                let (dst, src) = if is_upload { (picture(to), buffer(from)) } else { (buffer(to), picture(from)) };
                list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
                drop(ManuallyDrop::into_inner(dst.pResource));
                drop(ManuallyDrop::into_inner(src.pResource));
            };
            copy(&source, &upload, true);
            list.ResourceBarrier(&[crate::host::transition(&source, copied, REST)]);
            let heap: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: PASS_VIEWS as u32,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })?;
            let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
            let at = heap.GetCPUDescriptorHandleForHeapStart();
            device.CreateShaderResourceView(&source, None, at);
            let next = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: at.ptr + step };
            device.CreateUnorderedAccessView(&out, None::<&ID3D12Resource>, None, next);
            list.SetDescriptorHeaps(&[Some(heap.clone())]);
            list.SetComputeRootSignature(&pass.root);
            list.SetPipelineState(&pass.pso);
            let words = [SIDE as u32, SIDE as u32, pass_flags];
            list.SetComputeRoot32BitConstants(0, words.len() as u32, words.as_ptr().cast(), 0);
            list.SetComputeRootDescriptorTable(1, heap.GetGPUDescriptorHandleForHeapStart());
            list.Dispatch(1, 1, 1);
            list.ResourceBarrier(&[crate::host::transition(&out, ua, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            copy(&back, &out, false);
            list.Close()?;
            queue.ExecuteCommandLists(&[Some(list.cast()?)]);
            queue.Signal(&fence, 1)?;
            fence.SetEventOnCompletion(1, Default::default())?;

            let mut data = std::ptr::null_mut();
            back.Map(0, None, Some(&mut data))?;
            let read = std::array::from_fn(|y| {
                data.cast::<u8>().add(y * ROW).cast::<[[f32; 4]; SIDE]>().read_unaligned()
            });
            back.Unmap(0, None);
            Ok(read)
        }
    }

    #[test]
    fn non_finite_colour_fills_from_neighbours_without_spark_bleed_and_vectors_zero() {
        let Some(device) = warp_device() else { return };
        let road = [40.0, 30.0, 20.0, 1.0];
        let mut picture: Picture = [[road; SIDE]; SIDE];
        picture[2][2] = [f32::INFINITY, 30.0, 20.0, 1.0];
        picture[2][3] = [65504.0, 65504.0, 65504.0, 1.0];
        picture[0][7] = [f32::NAN; 4];
        picture[5][5] = [-1.0, 30.0, 20.0, 1.0];
        let seen = cleaned(&device, &picture, NON_NEGATIVE | FILL).expect("sanitize runs");
        assert_eq!(seen[2][2], road);
        assert_eq!(seen[0][7], [40.0, 30.0, 20.0, 0.0]);
        assert_eq!(seen[5][5], [0.0, 30.0, 20.0, 1.0]);
        assert_eq!(seen[2][3], picture[2][3]);

        let mut vecs: Picture = [[[-3.0, 2.0, 0.0, 0.0]; SIDE]; SIDE];
        vecs[3][3] = [f32::NAN, 2.0, 0.0, 0.0];
        let seen_v = cleaned(&device, &vecs, flags(Kind::Vectors, true)).expect("sanitize runs");
        assert_eq!(seen_v[3][3], [0.0, 2.0, 0.0, 0.0]);
        assert_eq!(seen_v[3][4], [-3.0, 2.0, 0.0, 0.0]);
    }
}

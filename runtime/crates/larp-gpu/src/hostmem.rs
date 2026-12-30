//! The memory the layer takes on the host device, by pool: what each pool
//! holds now, in every build, for a log line ([`second`]) and the
//! performance panel (`crate::overlay::perf`).
//!
//! A pool is a purpose, as one tuning memory names it ([`Pool`]); the
//! maker of a resource names the pool, as a parameter of the function that
//! makes it (`Host::uav_buffer` and its kin, `crate::heaps::buffer`). Each
//! count says where the memory lies ([`Place`], from the heap's
//! properties): the card's own memory (heap types DEFAULT and GPU_UPLOAD,
//! a custom heap in pool L1) or the PC's (UPLOAD, READBACK, the custom
//! write-back heap of `Host::shared_buffer`).
//!
//! What is counted, and its bytes:
//! - A committed resource ([`committed`]): a buffer's width on 64 KiB (the
//!   step D3D12 places a buffer on), a texture's `GetResourceAllocationInfo`
//!   size.
//! - A heap used whole by one maker ([`heap`]): its size. A resource placed
//!   in it takes nothing more (`Host::uav_buffer_from`).
//! - A piece of a heap of `crate::heaps`' ([`piece`]): the piece's length,
//!   in the maker's pool; the heaps themselves ([`heap_of_pieces`]) are
//!   counted apart, and what pieces do not take of them is their free
//!   space.
//! - The textures the title places (`crate::texheap`): D3D12 Memory
//!   Allocator's own counts of its heaps and of the pieces taken, read when
//!   the account is read; the pieces are [`Pool::Streamed`], the rest of
//!   those heaps is free space.
//!
//! What is done with the account, the card's budget and what each pool
//! gives up for it, is `crate::cardmem`; its figures end the line.
//!
//! So the pools on the card and the free space of the layer's heaps there
//! are the card's memory the layer took. The system's count of the card's
//! memory in use (`Host::video_memory_groups`) less that is memory nothing
//! here names: the runtime's and the driver's own, DLSS's, the swap chain,
//! pipelines, descriptor and query heaps (not counted: small, and their
//! memory is the host's to lay out).
//!
//! A count ends when the host destroys the object: a private-data object of
//! the resource's or the heap's ([`Tag`]), which the host releases then, as
//! `crate::host`'s `Gone` and `crate::heaps`' pieces are; no release path
//! has to know of the account. A piece of `crate::heaps` is taken out by
//! that module's own private data, so a piece costs two atomic adds and
//! nothing else. The counts are atomics, read without a lock of the
//! layer's by the panel four times a second ([`now`]).

use std::ffi::c_void;
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::{GUID, HRESULT, IUnknown, Interface};

/// What memory is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Pool {
    /// The textures the title places in its memory and streams: pieces of
    /// D3D12 Memory Allocator's heaps (`crate::texheap`), the kept mip
    /// textures among them (`crate::mips`).
    Streamed = 0,
    /// The title's texture objects (its render targets and the other
    /// textures it makes as objects, `crate::resource` `host_texture`),
    /// their depth twins and the buffers copies between twins and aliased
    /// textures go through.
    Textures,
    /// Host copies of title memory (`crate::shadow`): buffers on the card,
    /// windows mapped on the card or in the PC's memory, buffer objects'
    /// copies, the hashes of copies' pieces on the card.
    Copies,
    /// The title's graphics heap fed on the card (`crate::heapfeed`,
    /// `Host::uav_buffer_in_heap`).
    FedHeap,
    /// The buffers streamed geometry is cut from (`crate::pieces`).
    Geometry,
    /// Ray tracing (`crate::rt`): structures, scratch, the positions' pool,
    /// decoded inputs, instance arrays, counts.
    RayTracing,
    /// What binding takes: the lists' scratch chunks and constants on the
    /// card, indirect work's budget and arguments, the shift table
    /// (`crate::descriptor::host`), the walks' directory and tables
    /// (`crate::memory`), buffers a list's copy goes through.
    Bind,
    /// Frame generation's own textures (`crate::dlssfg`).
    FrameGen,
    /// The sharpening pass's copy of the upscaled picture (`crate::sharpen`),
    /// and the upscaler's copy of the motion vectors (`crate::foliage`).
    Sharpen,
    /// Ray Reconstruction's guide textures (`crate::rr`).
    RayReconstruction,
    /// Upload and staging memory the CPU fills for the card to read.
    Upload,
    /// Memory the card writes for the CPU to read: read-back buffers,
    /// textures' read-back buffers (`crate::copyback`), what shaders wrote
    /// to copies fetched back, occlusion query results.
    ReadBack,
    /// Diagnostics and timing: time stamps, the pass recorder, captures.
    Diagnostics,
    /// The heaps the title's alias pool's host copies share
    /// (`crate::poolheap`); without sharing those copies are with the
    /// texture objects and the title memory copies.
    AliasPool,
}

/// Every pool, in [`Pool`]'s order.
pub(crate) const POOLS: [Pool; 14] = [
    Pool::Streamed,
    Pool::Textures,
    Pool::Copies,
    Pool::FedHeap,
    Pool::Geometry,
    Pool::RayTracing,
    Pool::Bind,
    Pool::FrameGen,
    Pool::Sharpen,
    Pool::RayReconstruction,
    Pool::Upload,
    Pool::ReadBack,
    Pool::Diagnostics,
    Pool::AliasPool,
];
const N: usize = POOLS.len();

impl Pool {
    /// Its name in the log line and on the panel (20 characters at most).
    pub(crate) fn name(self) -> &'static str {
        match self {
            Pool::Streamed => "streamed textures",
            Pool::Textures => "texture objects",
            Pool::Copies => "title memory copies",
            Pool::FedHeap => "fed graphics heap",
            Pool::Geometry => "geometry pieces",
            Pool::RayTracing => "ray tracing",
            Pool::Bind => "bind scratch, tables",
            Pool::FrameGen => "frame generation",
            Pool::Sharpen => "sharpening",
            Pool::RayReconstruction => "ray reconstruction",
            Pool::Upload => "upload, staging",
            Pool::ReadBack => "read-backs",
            Pool::Diagnostics => "diagnostics",
            Pool::AliasPool => "alias pool, shared",
        }
    }
}

/// Where memory lies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Place {
    /// The card's own memory.
    Card = 0,
    /// The PC's memory.
    Pc = 1,
}

/// Where a heap of `heap`'s properties lies.
pub(crate) fn place_of(heap: &D3D12_HEAP_PROPERTIES) -> Place {
    match heap.Type {
        D3D12_HEAP_TYPE_DEFAULT | D3D12_HEAP_TYPE_GPU_UPLOAD => Place::Card,
        D3D12_HEAP_TYPE_CUSTOM if heap.MemoryPoolPreference == D3D12_MEMORY_POOL_L1 => Place::Card,
        _ => Place::Pc,
    }
}

/// Bytes alive by pool and place: committed resources, heaps used whole,
/// pieces of `crate::heaps`' heaps (not `crate::texheap`'s, read at
/// [`now`]).
static BYTES: [[AtomicU64; 2]; N] = [const { [const { AtomicU64::new(0) }; 2] }; N];
/// `crate::heaps`' heaps by place, and the bytes of their pieces taken.
static HEAPS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static IN_HEAPS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// Objects that took no private data, so are not counted (said once).
static UNTAGGED: AtomicU64 = AtomicU64::new(0);

fn add(pool: Pool, place: Place, bytes: u64) {
    BYTES[pool as usize][place as usize].fetch_add(bytes, Ordering::Relaxed);
}

fn sub(pool: usize, place: usize, bytes: u64) {
    BYTES[pool][place].fetch_sub(bytes, Ordering::Relaxed);
}

/// `resource`, made committed in a heap of `heap`'s properties, is counted
/// into `pool` until the host destroys it.
pub(crate) fn committed(pool: Pool, heap: &D3D12_HEAP_PROPERTIES, resource: &ID3D12Resource) {
    // SAFETY: a plain query of a live resource.
    let desc = unsafe { resource.GetDesc() };
    let bytes = if desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
        desc.Width.next_multiple_of(64 << 10)
    } else {
        let Some(host) = crate::host::host() else { return };
        // SAFETY: a plain query on a live device.
        unsafe { host.device.GetResourceAllocationInfo(0, &[desc]).SizeInBytes }
    };
    tag(resource, pool, place_of(heap), bytes);
}

/// `heap`, made for `pool` and used whole by it, is counted into it until
/// the host destroys it.
pub(crate) fn heap(pool: Pool, heap: &ID3D12Heap) {
    // SAFETY: a plain query of a live heap.
    let desc = unsafe { heap.GetDesc() };
    tag(heap, pool, place_of(&desc.Properties), desc.SizeInBytes);
}

/// A heap of `crate::heaps`' of `bytes` was made at `place`;
/// [`heap_of_pieces_gone`] when it is released.
pub(crate) fn heap_of_pieces(place: Place, bytes: u64) {
    HEAPS[place as usize].fetch_add(bytes, Ordering::Relaxed);
}

/// A heap [`heap_of_pieces`] counted was released.
pub(crate) fn heap_of_pieces_gone(place: Place, bytes: u64) {
    HEAPS[place as usize].fetch_sub(bytes, Ordering::Relaxed);
}

/// A piece of `bytes` of a heap of `crate::heaps`' at `place` was taken for
/// `pool`; [`piece_back`] when it is given back.
pub(crate) fn piece(pool: Pool, place: Place, bytes: u64) {
    add(pool, place, bytes);
    IN_HEAPS[place as usize].fetch_add(bytes, Ordering::Relaxed);
}

/// A piece [`piece`] counted was given back.
pub(crate) fn piece_back(pool: Pool, place: Place, bytes: u64) {
    sub(pool as usize, place as usize, bytes);
    IN_HEAPS[place as usize].fetch_sub(bytes, Ordering::Relaxed);
}

/// Non-owning identities only. A retired layout can disappear minutes
/// before the final placed resource releases its heap. Never call into the
/// driver or acquire another lock while holding this table.
#[derive(Default)]
struct AliasHeap {
    heap: usize,
    tag: usize,
    bytes: u64,
    retired: Option<Instant>,
    layout: u64,
    candidates: std::collections::HashSet<usize>,
    inspected: bool,
}

static ALIASES: Mutex<Vec<AliasHeap>> = Mutex::new(Vec::new());

pub(crate) fn note_alias(resource: &ID3D12Resource, heap: &ID3D12Heap) {
    let mut aliases = ALIASES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(a) = aliases.iter_mut().find(|a| a.heap == heap.as_raw() as usize)
        && !a.inspected && a.candidates.len() < 4096
    {
        a.candidates.insert(resource.as_raw() as usize);
    }
}

pub(crate) fn alias_layout_gone(layout: u64, heaps: &[ID3D12Heap]) {
    if heaps.is_empty() {
        return;
    }
    let now = Instant::now();
    let mut aliases = ALIASES.lock().unwrap_or_else(|e| e.into_inner());
    for a in aliases.iter_mut() {
        if heaps.iter().any(|h| h.as_raw() as usize == a.heap) {
            a.layout = layout;
            a.retired = Some(now);
        }
    }
}

impl AliasHeap {
    fn inspect_once(&mut self, now: Instant) -> bool {
        let Some(at) = self.retired else { return false };
        if self.inspected || now.saturating_duration_since(at).as_secs() < 10 {
            return false;
        }
        self.inspected = true;
        true
    }
}

// Walk slots off the submission thread, once per heap that actually
// outlives its layout. Never hold the tag table during a slot or COM query.
fn inspect_retired() {
    let Ok(mut aliases) = ALIASES.try_lock() else { return };
    let now = Instant::now();
    let mut pending = Vec::new();
    for a in aliases.iter_mut() {
        if a.inspect_once(now) {
            pending.push((a.layout, a.heap, a.bytes, std::mem::take(&mut a.candidates)));
        }
    }
    drop(aliases);
    if pending.is_empty() {
        return;
    }
    let result = std::thread::Builder::new().name("alias-holders".into()).spawn(move || {
        for (layout, heap, bytes, candidates) in pending {
            let holders = crate::descriptor::alias_holders(heap, &candidates);
            let staged = crate::descriptor::stage::alias_waiters(heap, &candidates);
            // Reject results for an old pointer reused by another layout.
            let live = ALIASES.lock().unwrap_or_else(|e| e.into_inner()).iter()
                .any(|a| a.layout == layout && a.heap == heap);
            if live {
                tracing::info!(
                    layout, heap_mb = bytes >> 20, candidates = candidates.len(),
                    late_objects = ?crate::poolheap::late_objects(layout),
                    fallbacks = ?crate::poolheap::fallback_counts(),
                    slot_order = "expired,live,address,dynamic,unpublished",
                    slots = ?holders.counts, first_heap_slot = ?holders.examples, busy = holders.busy,
                    staged_waiting_oldest_age_lists_scanned_hits = ?staged,
                    "alias heap still held ten seconds after layout retirement"
                );
                crate::poolheap::revisit_expired(holders.expired);
            }
        }
    });
    if let Err(error) = result {
        tracing::warn!(%error, "alias heap holder inspection unavailable");
    }
}

/// MiB held for less than 10 s, 10 to 60 s, and at least one minute.
/// Round once per bucket so small objects contribute to the total.
pub(crate) fn held_mb(now: Instant, holds: impl Iterator<Item = (Instant, u64)>) -> [u64; 3] {
    let mut buckets = [0u64; 3];
    for (since, bytes) in holds {
        let index = match now.saturating_duration_since(since).as_secs() {
            0..10 => 0,
            10..60 => 1,
            _ => 2,
        };
        buckets[index] = buckets[index].saturating_add(bytes);
    }
    buckets.map(|b| b >> 20)
}

fn retired_alias_mb(now: Instant, aliases: &[AliasHeap]) -> [u64; 3] {
    held_mb(now, aliases.iter().filter_map(|a| Some((a.retired?, a.bytes))))
}

/// Counts `bytes` at `place` into `pool` until the host destroys `object`.
fn tag(object: &ID3D12Object, pool: Pool, place: Place, bytes: u64) {
    let tag = Box::into_raw(Box::new(Tag { methods: &METHODS, refs: AtomicU32::new(1), pool, place, bytes }));
    if pool == Pool::AliasPool {
        let entry = AliasHeap { heap: object.as_raw() as usize, tag: tag as usize, bytes, ..Default::default() };
        ALIASES.lock().unwrap_or_else(|e| e.into_inner()).push(entry);
    }
    // SAFETY: a COM object of ours, its first field its method table; the
    // `IUnknown` made here owns the reference it was made with.
    let unknown = unsafe { IUnknown::from_raw(tag.cast()) };
    // Counted first: the host may release the tag at once on a refusal.
    add(pool, place, bytes);
    // SAFETY: a plain call on a live object; the host takes a reference of
    // its own and releases it when it destroys the object.
    if let Err(e) = unsafe { object.SetPrivateDataInterface(&KEY, &unknown) } {
        // `unknown` goes here and takes the bytes out again.
        if UNTAGGED.fetch_add(1, Ordering::Relaxed) == 0 {
            tracing::warn!(error = %e, pool = pool.name(), bytes, "memory account: a host object takes no private data and is not counted (said once; counted)");
        }
    }
}

/// A counted object's pool, place and bytes: private data of the object, a
/// minimal COM object (its first field the table of `IUnknown`'s three
/// methods) whose last release takes the bytes out.
#[repr(C)]
struct Tag {
    methods: &'static Methods,
    refs: AtomicU32,
    pool: Pool,
    place: Place,
    bytes: u64,
}

#[repr(C)]
struct Methods {
    query: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
}

static METHODS: Methods = Methods { query: Tag::query, add_ref: Tag::add_ref, release: Tag::release };

/// The key of a [`Tag`] in an object's private data.
const KEY: GUID = GUID::from_u128(0x2b7e_41c9_d305_4a86_b1f2_6c0e_93a5_d71b);

impl Tag {
    unsafe extern "system" fn query(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
        if out.is_null() {
            return windows::Win32::Foundation::E_POINTER;
        }
        // SAFETY: the caller's pointers; `this` is a live `Tag`.
        unsafe {
            if !iid.is_null() && *iid == IUnknown::IID {
                Tag::add_ref(this);
                *out = this;
                return windows::Win32::Foundation::S_OK;
            }
            *out = std::ptr::null_mut();
        }
        windows::Win32::Foundation::E_NOINTERFACE
    }

    unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
        // SAFETY: a live `Tag`.
        unsafe { &*this.cast::<Tag>() }.refs.fetch_add(1, Ordering::Relaxed) + 1
    }

    unsafe extern "system" fn release(this: *mut c_void) -> u32 {
        // SAFETY: a live `Tag`.
        let left = unsafe { &*this.cast::<Tag>() }.refs.fetch_sub(1, Ordering::AcqRel) - 1;
        if left == 0 {
            // SAFETY: the last reference: made by `Box::into_raw` in `tag`.
            let tag = unsafe { Box::from_raw(this.cast::<Tag>()) };
            if tag.pool == Pool::AliasPool {
                ALIASES.lock().unwrap_or_else(|e| e.into_inner()).retain(|a| a.tag != this as usize);
            }
            sub(tag.pool as usize, tag.place as usize, tag.bytes);
        }
        left
    }
}

/// The account as it stands.
pub(crate) struct Account {
    /// Bytes by pool and place.
    pub(crate) pools: [[u64; 2]; N],
    /// The free space of the layer's heaps by place, and of it what is in
    /// the streamed textures' heaps (on the card).
    pub(crate) free: [u64; 2],
    pub(crate) streamed_free: u64,
}

impl Account {
    /// What the layer took at `place`: its pools and its heaps' free space.
    pub(crate) fn total(&self, place: Place) -> u64 {
        self.pools.iter().map(|p| p[place as usize]).sum::<u64>() + self.free[place as usize]
    }

    /// The pools at `place` with bytes, largest first.
    pub(crate) fn largest(&self, place: Place) -> Vec<(Pool, u64)> {
        let mut pools: Vec<(Pool, u64)> =
            POOLS.iter().map(|&p| (p, self.pools[p as usize][place as usize])).filter(|&(_, b)| b > 0).collect();
        pools.sort_by_key(|&(_, b)| std::cmp::Reverse(b));
        pools
    }
}

fn free_in_heaps(place: usize) -> u64 {
    HEAPS[place].load(Ordering::Relaxed).saturating_sub(IN_HEAPS[place].load(Ordering::Relaxed))
}

/// What the layer took of the PC's memory, and of it the free space of its
/// heaps: atomics only, where [`now`] can ask the driver for the budget.
pub(crate) fn pc() -> (u64, u64) {
    let place = Place::Pc as usize;
    let free = free_in_heaps(place);
    (BYTES.iter().map(|pool| pool[place].load(Ordering::Relaxed)).sum::<u64>() + free, free)
}

/// Reads the account: atomics, and D3D12 Memory Allocator's own counts
/// (`crate::texheap::bytes`, under the allocator's budget lock, which it
/// writes only when it asks the system for the budget; no lock of the
/// layer's).
pub(crate) fn now() -> Account {
    let mut pools = [[0u64; 2]; N];
    for (p, bytes) in pools.iter_mut().zip(&BYTES) {
        *p = [0, 1].map(|i| bytes[i].load(Ordering::Relaxed));
    }
    let mut free = [free_in_heaps(0), free_in_heaps(1)];
    let [heaps, taken] = crate::texheap::bytes().unwrap_or_default();
    let streamed_free = heaps.saturating_sub(taken);
    pools[Pool::Streamed as usize][Place::Card as usize] += taken;
    free[Place::Card as usize] += streamed_free;
    Account { pools, free, streamed_free }
}

/// The title's write-combined heap's allocator object, 0 until named
/// ([`title_wc_heap`]).
static TITLE_WC_HEAP: AtomicU64 = AtomicU64::new(0);

/// Names the title's write-combined heap's allocator (the object's address;
/// `larp_game::hooks::Capacities::wc_heap_allocator`), for the line's
/// reading of how full that heap is: the title stops at a break when an
/// allocation finds no room in it.
pub fn title_wc_heap(allocator: usize) {
    TITLE_WC_HEAP.store(allocator as u64, Ordering::Relaxed);
}

/// The title's write-combined heap as its allocator counts it: bytes
/// handed out, the heap's size, and the largest allocation made so far.
/// Zeros before the title made the heap.
fn title_wc_heap_use() -> Option<[u64; 3]> {
    let allocator = TITLE_WC_HEAP.load(Ordering::Relaxed) as usize;
    if allocator == 0 {
        return None;
    }
    // SAFETY: a static object of the title's image, named by the build's
    // table; three aligned u64 fields the title writes under its own lock,
    // read here as figures for a log line.
    Some([88, 48, 128].map(|at| unsafe { ((allocator + at) as *const u64).read_volatile() }))
}

/// How often the line is written.
const EVERY: Duration = Duration::from_secs(30);
/// How often the line is written when `LARP_MEM_LOG=1` is set in release builds.
const EVERY_MEM_LOG: Duration = Duration::from_secs(10);

fn mem_log_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_MEM_LOG").as_deref() == Ok("1"))
}

/// When the line was last written, in milliseconds from [`START`]; whether
/// the card's use was above its budget at the last look.
static START: OnceLock<Instant> = OnceLock::new();
static WRITTEN: AtomicU64 = AtomicU64::new(0);
static OVER: AtomicBool = AtomicBool::new(false);

const SNAPSHOT_MS: u64 = 120_000;
static LAST_SNAPSHOT: AtomicU64 = AtomicU64::new(0);

fn snapshot_due(last: &AtomicU64, now: u64) -> bool {
    let previous = last.load(Ordering::Relaxed);
    now.saturating_sub(previous) >= SNAPSHOT_MS
        && last.compare_exchange(previous, now, Ordering::Relaxed, Ordering::Relaxed).is_ok()
}

/// Only at a pressure transition or from the seconds timer. A busy table
/// reports None. These subsets overlap their pools and must not be added.
pub(crate) fn snapshot() -> String {
    LAST_SNAPSHOT.fetch_max(crate::host::now_ms(), Ordering::Relaxed);
    let instant = Instant::now();
    let groups = crate::host::host().and_then(|h| h.video_memory_groups());
    let card = groups.map(|[own, _]| crate::cardmem::Figures {
        system: own[0], budget: crate::cardmem::effective_budget(own[0]), used: own[1],
    });
    let account = now();
    let pools = POOLS.map(|pool| {
        let [local, pc] = account.pools[pool as usize];
        format!("{pool:?}={}/{}", local >> 20, pc >> 20)
    }).join(" ");
    let aliases = ALIASES.try_lock().ok().map(|a| retired_alias_mb(instant, &a));
    let evicted = crate::resource::evicted_mb(instant);
    let waiting = crate::poolheap::waiting_counts();
    let inputs = crate::dlssfg::input_counts();
    let fallbacks = crate::poolheap::fallback_counts();
    let copies = crate::cardmem::copy_admission_mb();
    let [_, paging_refused, _, _] = crate::residency::async_counts();
    let (started, finished) = crate::host::submissions();
    format!(
        "local_mb={:?} effective_budget_mb={:?} target_mb={:?} shared_mb={:?} shared_budget_mb={:?} \
         pools_mb(local/pc)=[{pools}] free_mb(local/pc)={:?} age_s=[0-10,10-60,60+] \
         retired_alias_mb={aliases:?} evicted_copy_mb={evicted:?} layouts/late_objects/reset_keys/loose_keys={waiting:?} \
         alias_busy/late/unlike/refused/no_heap/more_tiles={fallbacks:?} copies_used/cap/room_mb={copies:?} \
         fg_pairs(idle/in_use)={inputs:?} in_flight={} paging_refused_total={paging_refused}",
        card.map(|f| f.used >> 20), card.map(|f| f.budget >> 20), card.map(|f| f.target() >> 20),
        groups.map(|[_, shared]| shared[1] >> 20), groups.map(|[_, shared]| shared[0] >> 20),
        account.free.map(|b| b >> 20), started.saturating_sub(finished),
    )
}

/// Once a second (the frame line's): writes the account's line every
/// [`EVERY`], and at once when the card's use first passes its budget.
pub(crate) fn second() {
    inspect_retired();
    if snapshot_due(&LAST_SNAPSHOT, crate::host::now_ms())
        && let Some((budget_total, space_total, used, budget)) = crate::pager::pressure_sample()
    {
        tracing::info!(
            level = crate::cardmem::pressure_level(),
            pool_mb = used >> 20,
            pool_budget_mb = budget >> 20,
            budget_refused_total = budget_total,
            space_refused_total = space_total,
            memory = %snapshot(),
            "streaming memory"
        );
    }
    let force_info = mem_log_enabled();
    if !force_info && !tracing::enabled!(tracing::Level::DEBUG) {
        return;
    }
    let start = *START.get_or_init(Instant::now);
    let now = start.elapsed().as_millis() as u64;
    let groups = crate::host::host().and_then(|h| h.video_memory_groups());
    let over = groups.is_some_and(|[own, _]| own[1] > own[0]);
    let was_over = OVER.swap(over, Ordering::Relaxed);
    let passed = over && !was_over;
    let every = if force_info { EVERY_MEM_LOG } else { EVERY };
    if !passed && now < WRITTEN.load(Ordering::Relaxed) + every.as_millis() as u64 {
        return;
    }
    WRITTEN.store(now, Ordering::Relaxed);
    line(groups, passed, force_info);
}

/// The account's line. The kept mip textures' bytes in it are read under
/// the mip handles' lock (`crate::mips::kept_bytes`): once a line, not by
/// the panel.
fn line(groups: Option<[[u64; 4]; 2]>, passed: bool, as_info: bool) {
    let mb = |b: u64| b >> 20;
    let a = now();
    let kept = crate::mips::kept_bytes();
    let list = |place: Place| {
        a.largest(place)
            .iter()
            .map(|&(p, b)| {
                if p == Pool::Streamed {
                    format!("{} {} (kept mip textures {})", p.name(), mb(b), mb(kept))
                } else {
                    format!("{} {}", p.name(), mb(b))
                }
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    let card = a.total(Place::Card);
    let system = groups.map_or_else(
        || "the system reports no figures".to_owned(),
        |[own, shared]| {
            format!(
                "the system's count: the card's own memory in use {} of a budget of {}, the PC's shared with the card in \
                 use {} of {}; on the card and in no pool (the runtime's and the driver's, DLSS's, the swap chain, \
                 pipelines, descriptor heaps): {}",
                mb(own[1]),
                mb(own[0]),
                mb(shared[1]),
                mb(shared[0]),
                (own[1] as i64 - card as i64) / (1 << 20)
            )
        },
    );
    let msg = format!(
        "the layer's memory on the host device, MB{}: on the card {}: {}; free in the layer's heaps there {} (of it in the \
         streamed textures' heaps {}); in the PC's memory {}: {}; free in the layer's heaps there {}; {}{}{}{}",
        if passed { ", as the card's use passes its budget" } else { "" },
        mb(card),
        list(Place::Card),
        mb(a.free[0]),
        mb(a.streamed_free),
        mb(a.total(Place::Pc)),
        list(Place::Pc),
        mb(a.free[1]),
        system,
        match title_wc_heap_use() {
            Some([used, size, largest]) if size > 0 => format!(
                "; the title's write-combined heap: {} of {} handed out, its largest allocation {}{}",
                mb(used),
                mb(size),
                mb(largest),
                match crate::wcdemand::figures() {
                    Some(([now, most, outside, refused], [commits, commit_ms, decommits, decommit_ms])) => format!(
                        ", committed for it {} (at most {}), {outside} pages committed for an access outside an \
                         allocation, {refused} commits refused, {commits:.1} commits ({commit_ms:.3} ms) and \
                         {decommits:.1} decommits ({decommit_ms:.3} ms) a frame",
                        mb(now),
                        mb(most)
                    ),
                    None => ", committed whole".to_owned(),
                }
            ),
            _ => String::new(),
        },
        match UNTAGGED.load(Ordering::Relaxed) {
            0 => String::new(),
            n => format!("; {n} objects not counted (they took no private data)"),
        },
        crate::cardmem::line(&a, kept)
    );
    if as_info {
        tracing::info!("{msg}");
    } else {
        tracing::debug!("{msg}");
    }
}

#[cfg(test)]
mod snapshot_tests {
    use super::*;

    #[test]
    fn inspect_only_once_after_ten_seconds_of_retirement() {
        let mut a = AliasHeap::default();
        let now = Instant::now();
        assert!(!a.inspect_once(now));
        a.retired = Some(now);
        assert!(!a.inspect_once(now + Duration::from_millis(9999)));
        assert!(a.inspect_once(now + Duration::from_secs(10)));
        assert!(!a.inspect_once(now + Duration::from_secs(20)));
    }

    #[test]
    fn a_pressure_change_postpones_the_next_periodic_snapshot() {
        let last = AtomicU64::new(0);
        assert!(!snapshot_due(&last, SNAPSHOT_MS - 1));
        assert!(snapshot_due(&last, SNAPSHOT_MS));
        assert!(!snapshot_due(&last, SNAPSHOT_MS));
        last.fetch_max(SNAPSHOT_MS + 10, Ordering::Relaxed);
        assert!(!snapshot_due(&last, 2 * SNAPSHOT_MS));
        assert!(snapshot_due(&last, 2 * SNAPSHOT_MS + 10));
    }

    #[test]
    fn only_retired_live_heaps_count_and_small_holds_round_together() {
        let start = Instant::now();
        let now = start + Duration::from_secs(60);
        let mut heaps = vec![AliasHeap { heap: 1, tag: 1, bytes: 8 << 20, ..Default::default() }];
        for (tag, age) in [0, 9, 10, 59, 60].into_iter().enumerate() {
            heaps.push(AliasHeap {
                heap: tag + 2, tag: tag + 2, bytes: if age == 60 { 2 << 20 } else { 1 << 19 },
                retired: Some(now - Duration::from_secs(age)), ..Default::default()
            });
        }
        assert_eq!(retired_alias_mb(now, &heaps), [1, 1, 2]);
        heaps.pop();
        assert_eq!(retired_alias_mb(now, &heaps), [1, 1, 0]);
    }
}

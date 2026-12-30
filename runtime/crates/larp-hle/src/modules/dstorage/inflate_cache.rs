//! Short-lived working set for ordinary zlib requests. Changing the camera can
//! repeatedly request the same compressed blocks, even when the file data is
//! already in the OS cache. Probe this before the persistent store.
//!
//! While the world streams in, next to nothing is asked for twice: one block
//! of 21 in a run of drives, a flight and standing views. A block kept for
//! nothing costs memory of its own, long out of the caches or just faulted
//! in, and a copy out of it. So a block is kept from the second time it is
//! asked for ([`Shard::asked_before`]). The first time it is decoded in the
//! worker's own buffer, which its last decode left in the caches, and copied
//! from there past them ([`copy_past`]), or decoded right into a texture's
//! buffer ([`Miss::passes`]). `LARP_SMOOTH_READERS=0` keeps every block, as
//! before.
use super::{HRESULT, MEMORY_SOURCE, Request, Scratch, SourceBytes, ZLIB};
use std::cell::RefCell;
use std::collections::{HashMap, TryReserveError, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};

const SHARDS: usize = 16;
const MIB: usize = 1 << 20;
const MAX_ENTRIES: usize = 4096;
const MAX_RECORD_BYTES: usize = 4 * MIB;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Source {
    File {
        generation: u64,
        offset: u64,
        bytes: u32,
    },
    Memory([u8; 32]),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Key {
    source: Source,
    size: u32,
}

/// The marks a shard keeps of what was asked for ([`Shard::asked_before`]),
/// 4,096 in all. A drive asks for some fifty new blocks a frame, so a mark
/// stands for a few seconds: longer than a full set kept a block, and not so
/// long that the same road driven again is taken for a block asked for again.
const ASKED: usize = 256;

struct Shard {
    used: usize,
    order: VecDeque<Key>,
    data: HashMap<Key, (Arc<Vec<u8>>, bool)>,
    asked: [u64; ASKED],
}

impl Default for Shard {
    fn default() -> Self {
        Self { used: 0, order: VecDeque::new(), data: HashMap::new(), asked: [0; ASKED] }
    }
}

impl Shard {
    /// Whether `key` was asked for a short while ago, noting that it is now.
    /// A mark takes the place of another whose hash ends alike, so one can be
    /// forgotten early: that block is decoded once more before it is kept.
    fn asked_before(&mut self, key: &Key) -> bool {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::hash::DefaultHasher::new();
        key.hash(&mut hasher);
        // (Never 0, an empty place.)
        let mark = hasher.finish() | 1 << 63;
        let place = &mut self.asked[mark as usize % ASKED];
        std::mem::replace(place, mark) == mark
    }

    fn get(&mut self, key: &Key) -> Option<Arc<Vec<u8>>> {
        let (value, used) = self.data.get_mut(key)?;
        *used = true;
        Some(value.clone())
    }

    // Second chance for frequently zoomed assets. A scan of unrelated world
    // data should evict cold entries first. One order entry per live key.
    fn insert(&mut self, key: Key, value: Arc<Vec<u8>>, budget: usize, retired: &mut Vec<Arc<Vec<u8>>>) {
        let cost = value.capacity();
        if cost > budget || self.data.contains_key(&key) {
            return;
        }
        while self.used + cost > budget || self.order.len() >= MAX_ENTRIES {
            let Some(old) = self.order.pop_front() else {
                return;
            };
            if let Some((_, referenced)) = self.data.get_mut(&old)
                && std::mem::take(referenced)
            {
                self.order.push_back(old);
                continue;
            }
            if let Some((old, _)) = self.data.remove(&old) {
                self.used -= old.capacity();
                // If reserving the retirement list failed, fall back to the
                // original eviction without growing the list under the lock.
                if retired.len() < retired.capacity() {
                    retired.push(old);
                }
            }
        }
        self.order.push_back(key);
        self.used += cost;
        self.data.insert(key, (value, false));
    }
}

/// The most a worker keeps in evicted buffers for its next outputs, beside
/// the working set: 16 of the usual 64 KiB. Larger buffers are freed. With the
/// most workers the scheduler starts by itself (24), 24 MiB in all.
const SPARE_BYTES: usize = MIB;
const SPARE_COUNT: usize = 64;

/// Buffers the cache evicted, for this worker's next outputs. A full cache
/// evicts about what it takes in, so the outputs then come from memory that is
/// already resident instead of faulting in a fresh allocation page by page.
struct Spares {
    idle: Vec<Vec<u8>>,
    bytes: usize,
}

/// Times the decoded blocks were given back under pressure. Buffers that
/// were in use before the last one are freed, not kept.
static RELEASES: AtomicU64 = AtomicU64::new(0);

// Only the opt-in scheduler callback changes this flag. Shard and spare
// locks order any insertion racing the worker's sweep.
static UNDER_PRESSURE: AtomicBool = AtomicBool::new(false);

pub(super) fn under_pressure() -> bool {
    UNDER_PRESSURE.load(Relaxed)
}

pub(super) fn set_pressure(low: bool) {
    UNDER_PRESSURE.store(low, Relaxed);
}

/// Every worker's buffers, so that pressure also reaches those of a worker
/// that is parked. A worker that ended takes its own along.
static WORKER_SPARES: Mutex<Vec<Weak<Mutex<Spares>>>> = Mutex::new(Vec::new());

impl Spares {
    const fn new() -> Self {
        Self { idle: Vec::new(), bytes: 0 }
    }

    /// The smallest buffer that holds `size`, if it wastes no more than an
    /// eighth of it: the cache is charged for whole buffers. Empty, and its
    /// old bytes are never exposed.
    fn take(&mut self, size: usize) -> Option<Vec<u8>> {
        let (i, _) = self.idle.iter().enumerate()
            .filter(|(_, data)| (size..=size + size / 8).contains(&data.capacity()))
            .min_by_key(|(_, data)| data.capacity())?;
        let data = self.idle.remove(i);
        self.bytes -= data.capacity();
        Some(data)
    }

    /// Keeps `data`, unless it is too large, in place of the oldest ones:
    /// sizes no longer asked for must not hold the room.
    fn put(&mut self, mut data: Vec<u8>) {
        let capacity = data.capacity();
        if !(1..=SPARE_BYTES).contains(&capacity) {
            return;
        }
        while self.bytes + capacity > SPARE_BYTES || self.idle.len() == SPARE_COUNT {
            self.bytes -= self.idle.remove(0).capacity();
        }
        data.clear();
        self.bytes += capacity;
        self.idle.push(data);
    }
}

thread_local! {
    static RETIRED: RefCell<Vec<Arc<Vec<u8>>>> = const { RefCell::new(Vec::new()) };
    static SPARES: Arc<Mutex<Spares>> = {
        let spares = Arc::new(Mutex::new(Spares::new()));
        let mut workers = WORKER_SPARES.lock().unwrap_or_else(|e| e.into_inner());
        workers.retain(|worker| worker.strong_count() != 0);
        workers.push(Arc::downgrade(&spares));
        spares
    };
}

fn lock_spares(spares: &Mutex<Spares>) -> MutexGuard<'_, Spares> {
    spares.lock().unwrap_or_else(|e| e.into_inner())
}

fn take_spare(size: usize, limit: usize) -> Option<Vec<u8>> {
    let data = SPARES.with(|spares| lock_spares(spares).take(size))?;
    // Never spend an output the cache would refuse for its slack.
    (data.capacity() <= limit).then_some(data)
}

/// Keeps `buffers` for this worker, unless memory was given back since
/// `releases` was read. The count is raised before any worker's buffers are
/// cleared, so these are either seen here to be late or cleared after.
fn keep_spares(releases: u64, buffers: impl Iterator<Item = Vec<u8>>) {
    SPARES.with(|spares| {
        let mut spares = lock_spares(spares);
        if RELEASES.load(Relaxed) == releases && !under_pressure() {
            buffers.for_each(|data| spares.put(data));
        }
    });
}

// Reserve before locking. At most one full shard can be retired per insert.
// The caller retains the new value even if a concurrent miss won the race.
fn insert_and_collect(
    bucket: &Mutex<Shard>,
    key: Key,
    decoded: &Arc<Vec<u8>>,
    limit: usize,
    retired: &mut Vec<Arc<Vec<u8>>>,
) {
    debug_assert!(retired.is_empty());
    let _ = retired.try_reserve_exact(MAX_ENTRIES);
    let mut shard = bucket.lock().unwrap_or_else(|e| e.into_inner());
    // A miss may have begun before pressure and completed after the sweep.
    if !under_pressure() {
        shard.insert(key, decoded.clone(), limit, retired);
    }
}

fn allocate_output(
    request: &Request,
    mut reserve: impl FnMut(&mut Vec<u8>, usize) -> Result<(), TryReserveError>,
    release: impl FnOnce(),
) -> Result<Vec<u8>, HRESULT> {
    let size = request.destination_size as usize;
    allocate(request, release, || {
        let mut data = Vec::new();
        reserve(&mut data, size).map(|()| data)
    })
}

/// Memory for a block, to keep or the worker's own, from `get`: asked for
/// once more after `release` gave back what the set holds.
fn allocate<T>(
    request: &Request,
    release: impl FnOnce(),
    mut get: impl FnMut() -> Result<T, TryReserveError>,
) -> Result<T, HRESULT> {
    get()
        .or_else(|_| {
            release();
            get()
        })
        .map_err(|_| super::fail(request, super::E_OUTOFMEMORY, "allocating zlib output"))
}

fn inflate_uninit(source: &[u8], data: &mut Vec<u8>, size: usize) -> Result<(), HRESULT> {
    let _zone = larp_tracy::zone!("dstorage: inflate");
    super::stats::timed(super::Phase::Inflate, || {
        debug_assert!(data.is_empty());
        if super::use_libdeflate()
            && let Some(result) = super::DECOMP.with_borrow_mut(|slot| {
                let decoder = slot.as_mut()?;
                Some(decoder.zlib_uninit(source, &mut data.spare_capacity_mut()[..size]))
            })
        {
            let written = result.map_err(|_| super::INVALID_DATA)?;
            assert!(written <= size);
            // SAFETY: libdeflate verified the stream and initialized this
            // prefix of the reserved storage. Never expose the unused tail.
            unsafe { data.set_len(written) };
            return Ok(());
        }
        // zlib-rs requires initialized storage. Also use it if libdeflate
        // couldn't allocate a decompressor on this worker.
        data.resize(size, 0);
        let result = super::inflate_zlib(source, data);
        data.truncate(result.unwrap_or(0));
        result.map(|_| ()).map_err(|_| super::INVALID_DATA)
    })
}

fn budget_mb(ram: Option<u64>) -> usize {
    match ram {
        Some(48..) => 768,
        Some(24..) => 512,
        Some(15..) => 192,
        _ => 0,
    }
}

fn budget() -> usize {
    #[cfg(test)]
    if let Some(limit) = tests::LIMIT.get() {
        return limit;
    }
    static BYTES: OnceLock<usize> = OnceLock::new();
    *BYTES.get_or_init(|| {
        let mb = std::env::var("LARP_INFLATE_CACHE_MB")
            .ok()
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or_else(|| budget_mb(super::total_ram_gib()))
            .min(2048);
        tracing::info!(mb, "dstorage: decoded zlib working set");
        mb * MIB / SHARDS
    })
}

/// `LARP_SMOOTH_READERS`: whether a block asked for the first time passes the
/// set by. Not where the store keeps decoded blocks on the disk: its writer
/// shares the set's.
pub(super) fn smooth() -> bool {
    #[cfg(test)]
    if let Some(on) = tests::SMOOTH.get() {
        return on;
    }
    larp_gpu::live::on(larp_gpu::live::Live::Readers) && !super::store::keeps_zlib()
}

static CACHE: OnceLock<[Mutex<Shard>; SHARDS]> = OnceLock::new();

/// Give back disposable decoded blocks under resource pressure. In-flight
/// copies own their Arcs. Drop each shard outside its lock, before the next.
#[cold]
pub(super) fn release_decoded() {
    RELEASES.fetch_add(1, Relaxed);
    for worker in WORKER_SPARES.lock().unwrap_or_else(|e| e.into_inner()).iter() {
        if let Some(spares) = worker.upgrade() {
            let old = std::mem::replace(&mut *lock_spares(&spares), Spares::new());
            drop(old);
        }
    }
    if let Some(shards) = CACHE.get() {
        for shard in shards {
            let mut guard = shard.lock().unwrap_or_else(|e| e.into_inner());
            let old = std::mem::take(&mut *guard);
            drop(guard);
            drop(old);
        }
    }
}

fn shard(key: &Key) -> &'static Mutex<Shard> {
    let shards = CACHE.get_or_init(|| std::array::from_fn(|_| Mutex::default()));
    let seed = match key.source {
        Source::File {
            generation, offset, ..
        } => offset ^ generation.wrapping_mul(0x9e3779b97f4a7c15),
        Source::Memory(bytes) => u64::from_le_bytes(bytes[..8].try_into().unwrap()),
    };
    &shards[(seed.wrapping_mul(0x9e3779b97f4a7c15) >> 60) as usize]
}

fn count(hit: bool, size: usize, memory: bool) {
    static REPORT: OnceLock<bool> = OnceLock::new();
    if !*REPORT.get_or_init(|| std::env::var("LARP_INFLATE_STATS").as_deref() == Ok("1")) {
        return;
    }
    static REQUESTS: AtomicU64 = AtomicU64::new(0);
    static MEMORY: AtomicU64 = AtomicU64::new(0);
    static HITS: AtomicU64 = AtomicU64::new(0);
    static BYTES: AtomicU64 = AtomicU64::new(0);
    if hit {
        HITS.fetch_add(1, Relaxed);
        BYTES.fetch_add(size as u64, Relaxed);
    }
    if memory {
        MEMORY.fetch_add(1, Relaxed);
    }
    let requests = REQUESTS.fetch_add(1, Relaxed) + 1;
    if requests % 1024 == 0 {
        tracing::info!(
            requests,
            memory = MEMORY.load(Relaxed),
            hits = HITS.load(Relaxed),
            reused_mb = BYTES.load(Relaxed) >> 20,
            "dstorage: zlib reuse"
        );
    }
}

pub(super) enum Entry<'a> {
    Decoded(Arc<Vec<u8>>),
    Uncached(Scratch),
    Replay(SourceBytes<'a>),
}

impl Entry<'_> {
    /// Writes the block at the start of `out`, `title` memory or a texture's
    /// buffer, and gives its length.
    pub(super) fn fill(&self, request: &Request, out: &mut [u8], title: bool) -> Result<usize, HRESULT> {
        let bytes: &[u8] = match self {
            Self::Decoded(bytes) => bytes,
            Self::Uncached(bytes) => bytes,
            Self::Replay(source) => {
                // A changed reread can succeed with a shorter stream. Replay
                // only on final failure, or the bad stream can taint the tail
                // of a successful request. Recovery copies only verified bytes.
                return recover(request, source, out).or_else(|why| {
                    super::inflate(source, out).map_err(|hr| {
                        super::fail_with_read(request, hr, &format!("zlib ({why})"), Some(source.len()))
                    })
                });
            }
        };
        copy_out(bytes, out, title);
        Ok(bytes.len())
    }
}

/// Copies `from` to the start of a request's destination, `title` memory or a
/// texture's buffer.
pub(super) fn copy_out(from: &[u8], to: &mut [u8], title: bool) {
    let to = &mut to[..from.len()];
    if title && smooth() {
        copy_past(from, to);
    } else {
        to.copy_from_slice(from);
    }
}

/// Copies `from` over `to`, as long, in title memory. Other threads read it
/// there later, and its old bytes are in no cache as a rule: an ordinary copy
/// fetches every line of them only to write over it. This one writes whole
/// lines past the caches, in about half the time. Not for a texture's buffer,
/// which this thread reads again at once.
fn copy_past(from: &[u8], to: &mut [u8]) {
    assert_eq!(from.len(), to.len());
    #[cfg(target_arch = "x86_64")]
    {
        use std::arch::x86_64::{__m128i, _mm_loadu_si128, _mm_sfence, _mm_stream_si128};
        const LINE: usize = 64;
        // (A shorter copy gains nothing that is worth the fence.)
        const LEAST: usize = 8 << 10;
        if from.len() >= LEAST {
            let (from_head, from) = from.split_at(to.as_ptr().align_offset(LINE).min(from.len()));
            let (to_head, to) = to.split_at_mut(from_head.len());
            to_head.copy_from_slice(from_head);
            let mut to_lines = to.chunks_exact_mut(LINE);
            let from_lines = from.chunks_exact(LINE);
            let from_tail = from_lines.remainder();
            for (to, from) in to_lines.by_ref().zip(from_lines) {
                let (to, from) = (to.as_mut_ptr().cast::<__m128i>(), from.as_ptr().cast::<__m128i>());
                // SAFETY: both are lines of 64 bytes, `to` an aligned one of
                // ours to write, and every x86-64 processor has SSE2. A
                // guarded page of title memory faults into the guard here as
                // under any other store.
                unsafe {
                    let line = [0, 1, 2, 3].map(|i| _mm_loadu_si128(from.add(i)));
                    for (i, bytes) in line.into_iter().enumerate() {
                        _mm_stream_si128(to.add(i), bytes);
                    }
                }
            }
            // Before anyone is told of the bytes, or this thread touches them.
            // SAFETY: as above.
            unsafe { _mm_sfence() };
            to_lines.into_remainder().copy_from_slice(from_tail);
            return;
        }
    }
    to.copy_from_slice(from);
}

pub(super) enum Lookup {
    Hit(Arc<Vec<u8>>),
    Miss(Miss),
    Direct,
}

// None still needs private scratch for replay, but won't populate the cache.
pub(super) struct Miss(Option<(Key, usize)>);

/// File reads are stable for the life of the open, read-only, FILE_SHARE_READ
/// handle. A new open always receives a fresh generation, even at the same
/// path and object address. Memory sources can be overwritten between reads.
pub(super) fn lookup(request: &Request) -> Lookup {
    lookup_with_limit(request, if under_pressure() { 0 } else { budget() })
}

fn lookup_with_limit(request: &Request, limit: usize) -> Lookup {
    if request.options != ZLIB && request.options != (ZLIB | MEMORY_SOURCE) {
        return Lookup::Direct;
    }
    let size = request.destination_size;
    if size as usize > MAX_RECORD_BYTES || request.source_size == 0 || request.source.is_null() {
        return Lookup::Direct;
    }
    if size < 4096 || size as usize > limit {
        return Lookup::Miss(Miss(None));
    }
    let memory = request.options & MEMORY_SOURCE != 0;
    let source = if memory {
        // SAFETY: request validation and lifetime are the same as read_source.
        let bytes = unsafe {
            std::slice::from_raw_parts(request.source.cast::<u8>(), request.source_size as usize)
        };
        Source::Memory(*blake3::hash(bytes).as_bytes())
    } else {
        // SAFETY: file reference is held by this worker until completion.
        let file = unsafe { &*request.source.cast::<super::Instance<super::File>>() };
        Source::File {
            generation: file.state.generation,
            offset: request.offset,
            bytes: request.source_size,
        }
    };
    let key = Key { source, size };
    let every = !smooth();
    let (hit, keep) = {
        let mut shard = shard(&key).lock().unwrap_or_else(|e| e.into_inner());
        let hit = shard.get(&key);
        let keep = every || hit.is_some() || shard.asked_before(&key);
        (hit, keep)
    };
    count(hit.is_some(), size as usize, memory);
    match hit {
        Some(data) => Lookup::Hit(data),
        None => Lookup::Miss(Miss(keep.then_some((key, limit)))),
    }
}

impl Miss {
    /// Whether the set does not keep the block, so that it can be decoded
    /// right where it goes. That is for a texture's buffer only, which is the
    /// layer's own: nobody reads it before it has landed, what a stream
    /// leaves of it is zeroed, and after a failure it is thrown away. Title
    /// memory gets what a good stream gave and not a byte more: decoded there,
    /// a first read that was bad, or a stream that ends early, could leave
    /// others behind it.
    pub(super) fn passes(&self) -> bool {
        self.0.is_none() && smooth()
    }

    /// Promote a verified disk hit using the same key, admission limits and
    /// retirement path as a fresh inflate. A failed copy is just a cache miss.
    pub(super) fn remember_stored(self, bytes: &[u8]) {
        let Some((key, limit)) = self.0 else { return };
        let size = key.size as usize;
        if bytes.len() > size || under_pressure() {
            return;
        }
        let mut data = take_spare(size, limit).unwrap_or_default();
        if data.try_reserve_exact(size).is_err() {
            return;
        }
        data.extend_from_slice(bytes);
        Self::remember(key, limit, data);
    }

    // No lock held during I/O, decoding or copying to the title. Cache only
    // successful results, and never remember uninitialised destination tails.
    pub(super) fn serve<'a>(self, request: &Request, compressed: SourceBytes<'a>) -> Result<Entry<'a>, HRESULT> {
        let size = request.destination_size as usize;
        let Some((key, limit)) = self.0 else {
            // Keep retryable decodes private even with the cache disabled. A
            // decoder can write past its returned prefix on padded input.
            let mut data = allocate(request, release_decoded, || Scratch::intermediate(size))?;
            let Ok(n) = super::inflate(&compressed, &mut data) else {
                return Ok(Entry::Replay(compressed));
            };
            data.truncate(n);
            return Ok(Entry::Uncached(data));
        };
        let releases = RELEASES.load(Relaxed);
        let mut data = match take_spare(size, limit) {
            Some(data) => data,
            None => allocate_output(request, Vec::try_reserve_exact, release_decoded)?,
        };
        // #820/#827: a decoder may have written part of a block when it
        // fails, with no reliable byte count. Keep the same source alive
        // through recovery and any final replay inside into_destination.
        if inflate_uninit(&compressed, &mut data, size).is_err() {
            keep_spares(releases, std::iter::once(data));
            return Ok(Entry::Replay(compressed));
        }

        Ok(Entry::Decoded(Self::remember(key, limit, data)))
    }

    fn remember(key: Key, limit: usize, data: Vec<u8>) -> Arc<Vec<u8>> {
        let decoded = Arc::new(data);
        RETIRED.with_borrow_mut(|retired| {
            let releases = RELEASES.load(Relaxed);
            insert_and_collect(shard(&key), key, &decoded, limit, retired);
            // A buffer still being copied or written to disk is freed by its
            // last owner instead.
            keep_spares(releases, retired.drain(..).filter_map(Arc::into_inner));
            retired.clear();
        });
        decoded
    }
}

// A second buffered read can see the same bad file-cache page. Reopen the
// same file object for direct I/O only after a failed decode.
#[cold]
fn reopen_uncached(file: &std::fs::File) -> Option<std::fs::File> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use windows_sys::Win32::Foundation::{GENERIC_READ, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_NO_BUFFERING, FILE_SHARE_READ, ReOpenFile};

    // SAFETY: the request keeps the original handle live throughout the retry.
    let handle = unsafe {
        ReOpenFile(file.as_raw_handle(), GENERIC_READ, FILE_SHARE_READ, FILE_FLAG_NO_BUFFERING)
    };
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return None;
    }
    // SAFETY: ReOpenFile returned a new handle owned exclusively by this File.
    Some(unsafe { std::fs::File::from_raw_handle(handle) })
}

// Align the offset, transfer length and buffer for 512-byte and 4 KiB
// sectors. Volumes that reject this alignment take the buffered fallback.
#[cold]
fn read_aligned(reader: &std::fs::File, out: &mut [u8], offset: u64) -> Option<()> {
    use std::os::windows::fs::FileExt;

    const ALIGN: usize = 4096;
    if out.is_empty() || out.len() > MAX_RECORD_BYTES {
        return None;
    }
    let skip = (offset % ALIGN as u64) as usize;
    let start = offset - skip as u64;
    let end = skip.checked_add(out.len())?;
    let span = end.checked_next_multiple_of(ALIGN)?;
    if start.checked_add(span as u64)? > i64::MAX as u64 {
        return None;
    }

    let size = span.checked_add(ALIGN - 1)?;
    let mut bytes = Vec::<u8>::new();
    bytes.try_reserve_exact(size).ok()?;
    bytes.resize(size, 0);
    let pad = bytes.as_ptr().align_offset(ALIGN);
    let aligned = bytes.get_mut(pad..pad.checked_add(span)?)?;
    // EOF may cut off padding, but never publish a partial record.
    if super::shield::file_read(|| reader.seek_read(aligned, start)).ok()? < end {
        return None;
    }
    out.copy_from_slice(&aligned[skip..end]);
    Some(())
}

#[cold]
fn read_retry(file: &std::fs::File, out: &mut [u8], offset: u64) -> Result<(), (usize, HRESULT)> {
    if let Some(reader) = reopen_uncached(file)
        && read_aligned(&reader, out, offset).is_some()
    {
        return Ok(());
    }
    super::read_exact_at(file, out, offset)
}

/// Failed plain file reads only. Never extend a borrowed memory span.
#[cold]
pub(super) fn recover(request: &Request, source: &[u8], out: &mut [u8]) -> Result<usize, &'static str> {
    if request.options != ZLIB {
        return Err("no archive retry for a memory source");
    }
    let file = request.file_source().ok_or("no file for archive retry")?;
    // SAFETY: queued file requests keep the original file alive until completion.
    let entry = unsafe { &(*file).state };
    retry_archive(
        source,
        out,
        entry.id.as_ref().and_then(super::store::FileId::basename),
        request.offset,
        entry.length.or_else(|| entry.file.metadata().ok().map(|m| m.len())),
        |buf, at| read_retry(&entry.file, buf, at),
    )
}

// A trailer read or size check can fail after the first decode error.
// Only a terminal decoder error can diagnose the record's contents.
#[derive(Debug, PartialEq, Eq)]
enum RetryError {
    Decode(&'static str),
    Other(&'static str),
}

impl From<&'static str> for RetryError {
    fn from(why: &'static str) -> Self {
        Self::Other(why)
    }
}

impl RetryError {
    fn reason(&self) -> &'static str {
        match *self {
            Self::Decode(why) | Self::Other(why) => why,
        }
    }
}

fn finish_record(source: &mut Vec<u8>, out: &mut [u8], tail: &[u8]) -> Result<usize, RetryError> {
    let tail = &tail[..tail.len().min(4)];
    if source.len() > MAX_RECORD_BYTES - tail.len() {
        return Err(RetryError::Other("record size outside archive retry limits"));
    }
    // A normal Vec growth here can double the buffer for just four bytes.
    source.try_reserve_exact(tail.len()).map_err(|_| "no memory for retry")?;
    source.extend_from_slice(tail);
    let n = super::inflate_zlib(source, out).map_err(RetryError::Decode)?;
    if n != out.len() {
        return Err(RetryError::Other("completed record did not fill destination"));
    }
    Ok(n)
}

// #820: distinguish transient reads from a reproducibly invalid stream.
// Bypass the pool of reopened handles. Only a complete, checksum-verified
// zlib stream can turn a failed request into a successful one.
#[cold]
fn retry_archive(
    source: &[u8],
    output: &mut [u8],
    archive: Option<&str>,
    offset: u64,
    length: Option<u64>,
    mut read: impl FnMut(&mut [u8], u64) -> Result<(), (usize, HRESULT)>,
) -> Result<usize, &'static str> {
    // Uncached requests can have much larger destinations. Bound both
    // scratch buffers before rereading, even for a tiny compressed record.
    if source.is_empty() || source.len() > MAX_RECORD_BYTES || output.len() > MAX_RECORD_BYTES {
        return Err("record size outside archive retry limits");
    }
    let mut fresh = vec![0; source.len()];
    // An I/O error can itself be ERROR_INVALID_DATA. Never interpret it as
    // a decoder failure or try adding a trailer to a partially read buffer.
    let mut read_part = |buf: &mut [u8], at, part| {
        read(buf, at).map_err(|(done, hr)| {
            tracing::warn!(
                archive, offset, part, at, requested = buf.len(), read = done,
                retry_hr = format_args!("{:#010x}", hr as u32),
                "dstorage: archive retry read failed"
            );
            "archive retry read failed"
        })
    };
    read_part(&mut fresh, offset, "record")?;
    let read_len = fresh.len();
    let digest = blake3::hash(&fresh);
    let changed = source != fresh;
    // Leave the first decoder's partial writes intact if either retry fails.
    let mut decoded = Vec::new();
    decoded.try_reserve_exact(output.len()).map_err(|_| "no memory for retry")?;
    decoded.resize(output.len(), 0);
    let mut trailer_read = 0;
    let result = super::inflate_zlib(&fresh, &mut decoded).or_else(|why| {
        // #827: some 64 KiB RPF records omit the end of the four-byte
        // Adler-32 trailer from source_size. Never read beyond EOF.
        if output.len() != 65536 || !archive.is_some_and(|name| name.ends_with(".rpf")) {
            return Err(RetryError::Decode(why));
        }
        let at = offset.checked_add(source.len() as u64).ok_or("record offset overflow")?;
        let available = length.ok_or("archive length unknown")?.saturating_sub(at);
        let tail = available.min(4) as usize;
        if tail == 0 {
            return Err(RetryError::Decode(why));
        }
        let mut extra = [0; 4];
        read_part(&mut extra[..tail], at, "trailer")?;
        trailer_read = tail;
        finish_record(&mut fresh, &mut decoded, &extra[..tail])
    });
    tracing::warn!(
        archive, offset, requested = source.len(), read = read_len, trailer_read,
        digest = %digest, changed, written = result.as_ref().ok().copied(),
        recovered = result.is_ok(), reason = result.as_ref().err().map(RetryError::reason),
        "dstorage: retried archive read with zlib-rs"
    );
    let n = result.map_err(|error| match error {
        RetryError::Decode(_) if !changed && source.iter().all(|&byte| byte == 0) => {
            "archive record was all zeros on both reads"
        }
        _ => error.reason(),
    })?;
    output[..n].copy_from_slice(&decoded[..n]);
    Ok(n)
}

#[cfg(test)]
pub(super) mod tests {
    use super::super::{
        Destination, FILE_VTABLE, File, INVALID_DATA, Instance, Object, execute, store,
    };
    use super::*;
    use std::cell::Cell;

    thread_local! {
        pub(in super::super) static NOTIFIED: Cell<Option<(usize, usize)>> = const { Cell::new(None) };
        pub(in super::super) static LIMIT: Cell<Option<usize>> = const { Cell::new(None) };
        pub(in super::super) static SMOOTH: Cell<Option<bool>> = const { Cell::new(None) };
    }

    fn compressed(len: usize) -> Vec<u8> {
        let mut output = vec![0; zlib_rs::compress_bound(len)];
        let (stream, code) =
            zlib_rs::compress_slice(&mut output, &vec![0x33; len], Default::default());
        assert_eq!(code, zlib_rs::ReturnCode::Ok);
        stream.to_vec()
    }

    // Compare the actual request dispatcher with the cache disabled, on a
    // miss, and on a second request, where every block is kept and where only
    // those asked for again are, and with the way changed in between. Observe
    // the post-fill GPU notification on this worker, including when the
    // decoder reports an error.
    fn compare(
        request: Request,
        key: Key,
        expected: Result<(), HRESULT>,
        cacheable: bool,
    ) -> Vec<u8> {
        let mut baseline = None;
        let size = request.destination_size as usize;
        // Whether the block is kept after one more request for it.
        let mut ask = |smooth: bool, limit: usize| {
            let mut out = vec![0xa5; size];
            let request = Request {
                destination: out.as_mut_ptr().cast(),
                ..request
            };
            NOTIFIED.set(None);
            LIMIT.set(Some(limit));
            SMOOTH.set(Some(smooth));
            let result = execute(&request, Some(&Destination::Title)).map(drop);
            LIMIT.set(None);
            SMOOTH.set(None);
            assert_eq!(result, expected, "{key:?} smooth={smooth} limit={limit}");
            assert_eq!(NOTIFIED.take(), Some((request.destination as usize, size)));
            assert!(out == *baseline.get_or_insert_with(|| out.clone()), "cached output differed from direct output");
            shard(&key).lock().unwrap().data.contains_key(&key)
        };
        ask(false, 0);
        for smooth in [false, false, true] {
            assert_eq!(ask(smooth, MIB), cacheable);
        }

        {
            let mut shard = shard(&key).lock().unwrap();
            if let Some((data, _)) = shard.data.remove(&key) {
                shard.used -= data.capacity();
                shard.order.retain(|other| *other != key);
            }
        }
        ask(true, 0);
        assert!(!ask(true, MIB), "kept at the first request");
        // (Another test's block can take the place of the mark in between.)
        assert_eq!((0..3).any(|_| ask(true, MIB)), cacheable);
        for smooth in [true, false] {
            assert_eq!(ask(smooth, MIB), cacheable);
        }
        baseline.unwrap()
    }

    fn memory_request(source: &[u8], size: usize) -> (Request, Key) {
        let request = Request {
            options: ZLIB | MEMORY_SOURCE,
            source: source.as_ptr().cast(),
            offset: 0,
            source_size: source.len() as u32,
            destination_size: size as u32,
            intermediate_size: 0,
            destination: std::ptr::null_mut(),
            _page_offset: 0,
            tag: 0,
            name: std::ptr::null(),
        };
        let key = Key {
            source: Source::Memory(*blake3::hash(source).as_bytes()),
            size: size as u32,
        };
        (request, key)
    }

    fn archive(
        source: &[u8],
        missing: usize,
        size: usize,
        expected: Result<(), HRESULT>,
    ) -> Vec<u8> {
        archive_with_first_read(source, missing, size, expected, None)
    }

    fn archive_with_first_read(
        source: &[u8],
        missing: usize,
        size: usize,
        expected: Result<(), HRESULT>,
        first_read: Option<&[u8]>,
    ) -> Vec<u8> {
        let cacheable = expected.is_ok() && missing == 0 && first_read.is_none();
        with_archive(source, missing, size, first_read, |request, key| compare(request, key, expected, cacheable))
    }

    /// Runs `ask` with a request for the record `source` of a file of its own.
    fn with_archive<R>(
        source: &[u8],
        missing: usize,
        size: usize,
        first_read: Option<&[u8]>,
        ask: impl FnOnce(Request, Key) -> R,
    ) -> R {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Relaxed);
        let path = std::env::temp_dir().join(format!("larp-zlib-{}-{id}.rpf", std::process::id()));
        std::fs::write(&path, source).unwrap();
        let handle = std::fs::File::open(&path).unwrap();
        let id = store::FileId::of(path.to_str().unwrap(), &handle);
        let file = Instance {
            base: Object::new("dstorage file", &FILE_VTABLE),
            refs: std::sync::atomic::AtomicU32::new(1),
            state: File::new(handle, id),
        };
        // Feed the pooled reader a different record. Recovery reads the
        // original file, so no file needs to change while open.
        let alternate = path.with_extension("first");
        if let Some(bytes) = first_read {
            assert_eq!(bytes.len(), source.len());
            std::fs::write(&alternate, bytes).unwrap();
            let reader = std::fs::File::open(&alternate).unwrap();
            file.state.readers.lock().unwrap().push(reader);
        }
        let (mut request, mut key) = memory_request(source, size);
        request.source = std::ptr::from_ref(&file).cast();
        request.options = ZLIB;
        request.source_size -= missing as u32;
        key.source = Source::File {
            generation: file.state.generation,
            offset: 0,
            bytes: request.source_size,
        };
        let out = ask(request, key);
        drop(file);
        if first_read.is_some() {
            std::fs::remove_file(alternate).unwrap();
        }
        std::fs::remove_file(path).unwrap();
        out
    }

    #[test]
    fn aligned_retry_requires_the_record_but_not_sector_padding_at_eof() {
        let path = std::env::temp_dir().join(format!("larp-aligned-{}.rpf", std::process::id()));
        let bytes: Vec<u8> = (0..4133).map(|i| (i % 251) as u8).collect();
        std::fs::write(&path, &bytes).unwrap();
        // Exercise the same range calculations even without direct I/O support.
        let file = std::fs::File::open(&path).unwrap();
        for at in [0, 4093, 4096, 4097] {
            let mut buf = vec![0; bytes.len() - at];
            assert_eq!(read_aligned(&file, &mut buf, at as u64), Some(()));
            assert_eq!(buf, bytes[at..]);
        }
        let eof = bytes.len() as u64;
        for at in [eof - 1, eof, eof + 1, i64::MAX as u64 - 16, u64::MAX] {
            let mut buf = [0xa5; 16];
            assert_eq!(read_aligned(&file, &mut buf, at), None);
            assert_eq!(buf, [0xa5; 16]);
        }
        assert_eq!(read_aligned(&file, &mut [], 0), None);
        assert_eq!(read_aligned(&file, &mut vec![0; MAX_RECORD_BYTES + 1], 4095), None);
        // A short direct read falls back to the original reader's byte count.
        let mut buf = [0xa5; 2];
        assert_eq!(read_retry(&file, &mut buf, eof - 1), Err((1, super::super::END_OF_FILE)));
        assert_eq!(buf, [bytes[bytes.len() - 1], 0xa5]);
        drop(file);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn denied_direct_reopen_retries_on_the_original_handle() {
        use std::os::windows::fs::OpenOptionsExt;

        let path = std::env::temp_dir().join(format!("larp-buffered-{}.rpf", std::process::id()));
        std::fs::write(&path, b"prefix-record").unwrap();
        let file = std::fs::OpenOptions::new().read(true).share_mode(0).open(&path).unwrap();
        assert!(reopen_uncached(&file).is_none());
        let mut buf = [0; 6];
        assert_eq!(read_retry(&file, &mut buf, 7), Ok(()));
        assert_eq!(&buf, b"record");
        drop(file);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    #[ignore = "requires a Windows volume supporting unbuffered reads"]
    fn direct_retry_verifies_a_record_across_sectors_and_releases_handles() {
        let record = compressed(262144);
        let mut bad = record.clone();
        *bad.last_mut().unwrap() ^= 1;
        let mut out = vec![0; 262144];
        assert!(super::super::inflate_zlib(&bad, &mut out).is_err());
        out.fill(0xa5);

        let path = std::env::temp_dir().join(format!("larp-direct-{}.rpf", std::process::id()));
        let mut bytes = vec![0x42; 4093];
        bytes.extend_from_slice(&record);
        std::fs::write(&path, &bytes).unwrap();
        let file = std::fs::File::open(&path).unwrap();
        let eof = bytes.len() as u64;
        let n = retry_archive(&bad, &mut out, Some("test.rpf"), 4093, Some(eof), |buf, at| {
            let reader = reopen_uncached(&file).unwrap();
            read_aligned(&reader, buf, at).ok_or((0, INVALID_DATA))
        });
        assert_eq!(n, Ok(out.len()));
        assert!(out.iter().all(|&byte| byte == 0x33));

        // FILE_SHARE_READ excludes deletion while any reopened handle lives.
        let reader = reopen_uncached(&file).unwrap();
        assert_eq!(read_aligned(&reader, &mut [0; 2], eof - 1), None);
        assert!(std::panic::catch_unwind(move || {
            let _reader = reader;
            panic!("unwind during retry");
        }).is_err());
        drop(file);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn shorter_verified_reread_cannot_publish_the_failed_decoders_tail() {
        let mut bad = compressed(8192);
        *bad.last_mut().unwrap() ^= 1;
        let mut good = compressed(4096);
        assert!(good.len() <= bad.len());
        good.resize(bad.len(), 0);

        // Prove the original decoder writes past the end of the good stream.
        let mut partial = vec![0xa5; 8192];
        assert_eq!(super::super::inflate(&bad, &mut partial), Err(INVALID_DATA));
        assert_eq!(partial[4096], 0x33);
        Scratch::intermediate(8192).unwrap().fill(0xcc);
        let out = archive_with_first_read(&good, 0, 8192, Ok(()), Some(&bad));
        assert_eq!(&out[..4096], &[0x33; 4096]);
        assert_eq!(&out[4096..], &[0xa5; 4096]);
    }

    #[test]
    fn padded_short_stream_publishes_only_the_returned_prefix() {
        // A fixed-Huffman 'A' followed by enough input padding to exercise
        // libdeflate's fast loop, which stores two bytes for one literal.
        let mut stream = vec![0x78, 0x9c, 0x73, 0x04, 0, 0, 0x42, 0, 0x42];
        stream.extend_from_slice(&[0; 64]);
        let (request, key) = memory_request(&stream, 4096);
        let out = compare(request, key, Ok(()), true);
        assert_eq!(out[0], b'A');
        assert!(out[1..].iter().all(|&byte| byte == 0xa5));
    }

    #[test]
    fn a_texture_s_buffer_gets_the_same_bytes_decoded_in_place() {
        use larp_gpu::mips;

        let size = 65536;
        let full = compressed(size);
        let short = compressed(size - 4096);
        let mut bad = full.clone();
        *bad.last_mut().unwrap() ^= 1;
        // The bad stream writes all of the buffer before it fails its check,
        // the good one read then only the first bytes: the rest are zeros.
        let mut good = compressed(4096);
        good.resize(bad.len(), 0);
        for (source, first_read, bytes) in [
            (&full, None, Some(size)),
            (&short, None, Some(size - 4096)),
            (&good, Some(bad.as_slice()), Some(4096)),
            (&bad, None, None),
        ] {
            let [before, now] = [false, true].map(|smooth| {
                with_archive(source, 0, size, first_read, |request, key| {
                    let at = mips::read_into(mips::HANDLE, 0, size as u64);
                    let into = mips::destination(at as usize, size);
                    assert!(matches!(into, Destination::Buffer(_)));
                    // SAFETY: our hold covers all the bytes, with no other writer.
                    unsafe { at.write_bytes(0xa5, size) };
                    Scratch::intermediate(size).unwrap().fill(0xcc);
                    NOTIFIED.set(None);
                    LIMIT.set(Some(MIB));
                    SMOOTH.set(Some(smooth));
                    let result = execute(&Request { destination: at.cast(), ..request }, Some(&into)).map(drop);
                    LIMIT.set(None);
                    SMOOTH.set(None);
                    assert_eq!(result.err(), bytes.is_none().then_some(INVALID_DATA));
                    assert_eq!(NOTIFIED.take(), None);
                    let kept = shard(&key).lock().unwrap().data.contains_key(&key);
                    assert_eq!(kept, !smooth && bytes.is_some() && first_read.is_none());
                    // Decoded nowhere else, unless the first read was bad.
                    let beside = Scratch::intermediate(size).unwrap().iter().any(|&byte| byte != 0xcc);
                    assert!(!beside || !smooth || first_read.is_some());
                    // SAFETY: execution is complete and the hold remains live.
                    let out = unsafe { std::slice::from_raw_parts(at, size) }.to_vec();
                    mips::landed(into, result.is_ok());
                    out
                })
            });
            assert!(before == now);
            if let Some(bytes) = bytes {
                assert!(now[..bytes].iter().all(|&byte| byte == 0x33));
                assert!(now[bytes..].iter().all(|&byte| byte == 0));
            }
        }
    }

    #[test]
    fn a_copy_past_the_caches_writes_what_a_copy_writes() {
        let from: Vec<u8> = (0..20_000u32).map(|i| (i * 31 + i / 251) as u8).collect();
        let mut to = vec![0; from.len() + 128];
        for len in [0, 1, 63, 64, 8191, 8192, 8193, 8255, 8256, 12_345, 19_990] {
            for at in 0..=64 {
                let from = &from[at % 7..][..len];
                to.fill(0xa5);
                copy_past(from, &mut to[at..at + len]);
                assert!(to[at..at + len] == *from, "{len} bytes to {at}");
                let beside = to[..at].iter().chain(&to[at + len..]);
                assert!(beside.into_iter().all(|&byte| byte == 0xa5), "{len} bytes to {at}");
            }
        }
    }

    #[test]
    fn a_mark_tells_of_a_block_until_others_have_taken_its_place() {
        let mut shard = Shard::default();
        assert!(!shard.asked_before(&key(1)));
        assert!(shard.asked_before(&key(1)));
        assert!(shard.asked_before(&key(1)));
        // Another range, or another size of the same, is another block.
        assert!(!shard.asked_before(&Key { size: 7, ..key(1) }));
        // A few at a time are all but a few known again.
        let few = ASKED as u64 / 4;
        for i in 0..few {
            shard.asked_before(&key(1000 + i));
        }
        let known = (0..few).filter(|i| shard.asked_before(&key(1000 + i))).count();
        assert!(known as u64 > few / 2, "{known} of {few}");
        // And the first is not, after very many.
        for i in 0..64 * ASKED as u64 {
            shard.asked_before(&key(2000 + i));
        }
        assert!(!shard.asked_before(&key(1)));
    }

    #[test]
    fn zlib_before_bcpack_exposes_only_the_inflated_bytes_on_reuse() {
        let mut retained = super::super::Scratch::intermediate(16384).unwrap();
        retained.fill(0xa5);
        let at = retained.as_ptr();
        drop(retained);
        let compressed = compressed(4096);
        let (mut request, _) = memory_request(&compressed, 8192);
        request.options |= 1 << 1;
        request.intermediate_size = 8192;
        let packed = super::super::unpacked_source(&request, 1).unwrap();
        assert_eq!(packed.as_ptr(), at);
        assert_eq!(&*packed, &[0x33; 4096]);
    }

    #[test]
    fn damaged_streams_preserve_partial_writes_error_and_untouched_tail() {
        for (size, payload) in [(65536, 65536), (393216, 393216), (393216, 393216 - 4096)] {
            let mut source = compressed(payload);
            *source.last_mut().unwrap() ^= 1;
            let out = archive(&source, 0, size, Err(INVALID_DATA));
            assert!(out[..payload].iter().all(|&b| b == 0x33));
            assert!(out[payload..].iter().rev().take(64).all(|&b| b == 0xa5));
            let (request, key) = memory_request(&source, size);
            let out = compare(request, key, Err(INVALID_DATA), false);
            assert!(out[..payload].iter().all(|&b| b == 0x33));
        }
        let (request, key) = memory_request(b"not a zlib stream", 65536);
        assert!(
            compare(request, key, Err(INVALID_DATA), false)
                .iter()
                .all(|&b| b == 0xa5)
        );
    }

    #[test]
    fn complete_short_and_truncated_records_use_the_same_destination_contract() {
        let full = compressed(65536);
        for missing in 0..=4 {
            let out = archive(&full, missing, 65536, Ok(()));
            assert!(out.iter().all(|&b| b == 0x33));
        }
        archive(&full, 5, 65536, Err(INVALID_DATA));
        archive(&full, 1, 131072, Err(INVALID_DATA));
        let (request, key) = memory_request(&full[..full.len() - 1], 65536);
        compare(request, key, Err(INVALID_DATA), false);
        // Uncacheable output sizes must continue through the ordinary path.
        let (request, key) = memory_request(&full, 4 * MIB + 1);
        let out = compare(request, key, Ok(()), false);
        assert_eq!(out[65536], 0xa5);
        let short = compressed(61440);
        let out = archive(&short, 0, 65536, Ok(()));
        assert!(out[..61440].iter().all(|&b| b == 0x33));
        assert!(out[61440..].iter().all(|&b| b == 0xa5));
    }

    fn key(i: u64) -> Key {
        Key {
            source: Source::File {
                generation: i,
                offset: 0,
                bytes: 4,
            },
            size: 8,
        }
    }

    #[test]
    fn stored_result_respects_ram_admission_and_keeps_only_the_verified_prefix() {
        let key = Key { size: 16384, ..key(u64::MAX) };
        let cached = || shard(&key).lock().unwrap().get(&key);
        let payload = vec![0x31; key.size as usize - 7];
        Miss(None).remember_stored(&payload);
        assert!(cached().is_none());
        Miss(Some((key, MIB))).remember_stored(&vec![0; key.size as usize + 1]);
        assert!(cached().is_none());
        Miss(Some((key, MIB))).remember_stored(&payload);
        let hit = cached().expect("disk hit retained for the next read");
        assert_eq!(hit.as_slice(), payload);
        assert_eq!(hit.capacity(), key.size as usize);
    }

    fn spare_bytes() -> (usize, usize) {
        SPARES.with(|spares| {
            let spares = lock_spares(spares);
            assert_eq!(spares.bytes, spares.idle.iter().map(Vec::capacity).sum::<usize>());
            assert!(spares.bytes <= SPARE_BYTES && spares.idle.len() <= SPARE_COUNT);
            assert!(spares.idle.iter().all(Vec::is_empty));
            (spares.idle.len(), spares.bytes)
        })
    }

    #[test]
    fn spare_buffers_fit_closely_and_stay_within_one_workers_bound() {
        let mut spares = Spares::new();
        let buffer = |capacity| {
            let data = vec![0xa5; capacity];
            assert_eq!(data.capacity(), capacity);
            data
        };
        for capacity in [73728, 65536, 73729] {
            spares.put(buffer(capacity));
        }
        // The closest first, then up to an eighth more, never less or more.
        assert_eq!(spares.take(65536).map(|d| (d.len(), d.capacity())), Some((0, 65536)));
        assert_eq!(spares.take(65536).map(|d| d.capacity()), Some(73728));
        assert_eq!(spares.take(65536), None);
        assert_eq!(spares.take(73730), None);
        assert_eq!(spares.bytes, 73729);

        // Too large for the bound: dropped, and what is kept stays.
        spares.put(buffer(SPARE_BYTES + 1));
        spares.put(Vec::new());
        assert_eq!((spares.idle.len(), spares.bytes), (1, 73729));
        // The oldest make room, by bytes and by count.
        for capacity in [4096, SPARE_BYTES - 4096, 8192] {
            spares.put(buffer(capacity));
        }
        assert_eq!((spares.idle.len(), spares.bytes), (1, 8192));
        spares.put(buffer(SPARE_BYTES));
        assert_eq!((spares.idle.len(), spares.bytes), (1, SPARE_BYTES));
        spares.put(buffer(1));
        assert_eq!((spares.idle.len(), spares.bytes), (1, 1));
        for _ in 0..2 * SPARE_COUNT {
            spares.put(buffer(4096));
        }
        assert_eq!((spares.idle.len(), spares.bytes), (SPARE_COUNT, SPARE_COUNT * 4096));
    }

    /// Decodes `source` through the cache on this worker, at the shard's limit.
    fn decode(source: &[u8], size: usize, limit: usize) -> Arc<Vec<u8>> {
        let (request, key) = memory_request(source, size);
        match Miss(Some((key, limit))).serve(&request, SourceBytes::Memory(source)).unwrap() {
            Entry::Decoded(data) => data,
            _ => panic!("a valid stream is cached"),
        }
    }

    #[test]
    fn evicted_outputs_are_reused_without_changing_what_is_decoded() {
        const CHILD: &str = "LARP_TEST_INFLATE_SPARES";
        if !alone(CHILD) {
            return;
        }
        let size = 65536;
        // Distinct full streams, then a short one, which must not show the
        // longer output that was in its buffer.
        let payload = |i: usize| -> Vec<u8> {
            (0..if i % 3 == 2 { size / 2 } else { size }).map(|at| (at * 7 + at / 251 + i) as u8).collect()
        };
        let mut reused = 0;
        for i in 0..96 {
            let expected = payload(i);
            let mut packed = vec![0; zlib_rs::compress_bound(expected.len())];
            let (stream, code) = zlib_rs::compress_slice(&mut packed, &expected, Default::default());
            assert_eq!(code, zlib_rs::ReturnCode::Ok);
            // One entry a shard: each insert into a used shard evicts one.
            let spare = SPARES.with(|spares| lock_spares(spares).idle.first().map(|data| data.as_ptr()));
            let data = decode(stream, size, size);
            assert_eq!(*data, expected);
            assert_eq!(data.capacity(), size);
            if let Some(spare) = spare {
                assert_eq!(data.as_ptr(), spare);
                reused += 1;
            }
            drop(data);
            // What this worker holds besides the cache is at most one eviction.
            assert!(spare_bytes().0 <= 1);
        }
        // Only the output after a shard's first has nothing to reuse.
        assert!(reused >= 95 - SHARDS, "{reused}");

        // A failed decode returns its buffer, not its bytes.
        let before = spare_bytes();
        let mut bad = compressed(size);
        *bad.last_mut().unwrap() ^= 1;
        let (request, bad_key) = memory_request(&bad, size);
        let entry = Miss(Some((bad_key, size))).serve(&request, SourceBytes::Memory(&bad)).unwrap();
        assert!(matches!(entry, Entry::Replay(_)));
        assert_eq!(spare_bytes().0, before.0.max(1));

        // Stored results take the same buffers and keep only their own prefix.
        let key = Key { size: size as u32, ..key(u64::MAX - 1) };
        Miss(Some((key, size))).remember_stored(&[0x31; 100]);
        assert_eq!(shard(&key).lock().unwrap().get(&key).unwrap().as_slice(), [0x31; 100]);

        // Pressure leaves nothing behind on this worker.
        release_decoded();
        assert_eq!(spare_bytes(), (0, 0));
    }

    #[test]
    fn pressure_frees_the_buffers_of_parked_workers_at_once() {
        const CHILD: &str = "LARP_TEST_INFLATE_PARKED";
        if !alone(CHILD) {
            return;
        }
        let size = 65536;
        let held = || -> usize {
            WORKER_SPARES.lock().unwrap().iter().filter_map(Weak::upgrade).map(|s| lock_spares(&s).bytes).sum()
        };
        let (parked, resume) = (std::sync::Barrier::new(4), std::sync::Barrier::new(4));
        std::thread::scope(|scope| {
            let workers = [0, 1, 2u8].map(|i| {
                let (parked, resume) = (&parked, &resume);
                scope.spawn(move || {
                    let releases = RELEASES.load(Relaxed);
                    keep_spares(releases, (0..=i).map(|_| Vec::with_capacity(size)));
                    assert_eq!(spare_bytes().0, usize::from(i) + 1);
                    parked.wait();
                    resume.wait();
                    // Awake again: nothing old to reuse, and what was in use
                    // across the release is not kept either.
                    assert!(take_spare(size, size).is_none());
                    keep_spares(releases, std::iter::once(Vec::with_capacity(size)));
                    assert_eq!(spare_bytes(), (0, 0));
                    // New ones are.
                    keep_spares(RELEASES.load(Relaxed), std::iter::once(Vec::with_capacity(size)));
                    assert_eq!(spare_bytes(), (1, size));
                })
            });
            parked.wait();
            let before = held();
            release_decoded();
            let after = held();
            // Let the workers go before a failure here could leave them waiting.
            resume.wait();
            assert_eq!((before, after), (6 * size, 0), "freed while every worker was parked");
            // The scope alone does not wait for thread-local destructors.
            for worker in workers {
                worker.join().unwrap();
            }
        });
        // Workers that ended leave nothing.
        assert_eq!(held(), 0);
    }

    #[test]
    fn a_buffer_still_being_copied_is_never_reused() {
        const CHILD: &str = "LARP_TEST_INFLATE_SHARED";
        if !alone(CHILD) {
            return;
        }
        let size = 8192;
        let mut held = Vec::new();
        for i in 0..64u8 {
            let mut packed = vec![0; zlib_rs::compress_bound(size)];
            let (stream, _) = zlib_rs::compress_slice(&mut packed, &vec![i; size], Default::default());
            held.push(decode(stream, size, size));
            assert_eq!(spare_bytes(), (0, 0));
        }
        for (i, data) in held.iter().enumerate() {
            assert_eq!(data.as_slice(), vec![i as u8; size]);
        }
    }

    #[test]
    fn a_spare_the_cache_would_refuse_is_not_spent_on_an_output() {
        SPARES.with(|spares| lock_spares(spares).put(Vec::with_capacity(9000)));
        assert!(take_spare(8192, 8999).is_none());
    }

    #[test]
    fn only_verified_bytes_become_visible_in_reserved_output() {
        let mut input = compressed(4096);
        let mut data = Vec::with_capacity(8192);
        *input.last_mut().unwrap() ^= 1;
        assert_eq!(inflate_uninit(&input, &mut data, 8192), Err(INVALID_DATA));
        assert!(data.is_empty());
        *input.last_mut().unwrap() ^= 1;
        inflate_uninit(&input, &mut data, 8192).unwrap();
        assert_eq!(data, [0x33; 4096]);
    }

    #[test]
    fn allocation_releases_once_and_retries_once_or_returns_oom() {
        let (request, _) = memory_request(b"test", 4096);
        for fail_again in [false, true] {
            let mut attempts = 0;
            let releases = std::cell::Cell::new(0);
            let result = allocate_output(&request, |data, size| {
                assert_eq!(releases.get(), attempts);
                attempts += 1;
                let fail = attempts == 1 || fail_again;
                data.try_reserve_exact(if fail { usize::MAX } else { size })
            }, || releases.set(releases.get() + 1));
            assert_eq!((attempts, releases.get()), (2, 1));
            if fail_again {
                assert_eq!(result.unwrap_err(), super::super::E_OUTOFMEMORY);
            } else {
                let data = result.unwrap();
                assert!(data.is_empty() && data.capacity() >= 4096);
            }
        }
        let data = allocate_output(&request, Vec::try_reserve_exact, || panic!("unneeded release")).unwrap();
        assert!(data.is_empty() && data.capacity() >= 4096);
    }

    #[test]
    fn full_referenced_sweep_releases_last_arcs_after_unlock_and_charges_capacity() {
        let bucket = Mutex::new(Shard::default());
        let mut retired = Vec::new();
        let mut weak = Vec::new();
        let budget = MAX_ENTRIES * 8;
        for i in 0..MAX_ENTRIES as u64 {
            let value = Arc::new(vec![3; 8]);
            weak.push(Arc::downgrade(&value));
            insert_and_collect(&bucket, key(i), &value, budget, &mut retired);
            bucket.lock().unwrap().get(&key(i)).unwrap();
        }
        let active = weak[1].upgrade().unwrap();
        let mut bytes = Vec::with_capacity(budget);
        bytes.push(7);
        let decoded = Arc::new(bytes);
        insert_and_collect(&bucket, key(9000), &decoded, budget, &mut retired);
        assert_eq!(retired.len(), MAX_ENTRIES);
        assert_eq!(Arc::strong_count(&retired[0]), 1);
        assert!(weak.iter().all(|w| w.upgrade().is_some()));
        {
            let shard = bucket.try_lock().expect("shard unlocked before releasing evictions");
            assert_eq!((shard.used, shard.order.len(), shard.data.len()), (budget, 1, 1));
        }
        retired.clear();
        assert!(weak[0].upgrade().is_none());
        assert_eq!(Arc::strong_count(&active), 1);
        assert_eq!(active.as_slice(), &[3; 8]);
        drop(active);
        assert!(weak.iter().all(|w| w.upgrade().is_none()));
        // A duplicate cannot evict the winner, even with a full budget.
        insert_and_collect(&bucket, key(9000), &Arc::new(vec![9; 8]), budget, &mut retired);
        assert!(retired.is_empty());
        assert!(Arc::ptr_eq(&bucket.lock().unwrap().get(&key(9000)).unwrap(), &decoded));
    }

    #[test]
    fn racing_decodes_publish_only_one_value() {
        let bucket = Mutex::new(Shard::default());
        let start = std::sync::Barrier::new(4);
        std::thread::scope(|scope| {
            for i in 0..4 {
                let (bucket, start) = (&bucket, &start);
                scope.spawn(move || {
                    let value = Arc::new(vec![i; 8]);
                    start.wait();
                    insert_and_collect(bucket, key(0), &value, 8, &mut Vec::new());
                    assert_eq!(value.as_slice(), &[i; 8]);
                });
            }
        });
        let shard = bucket.lock().unwrap();
        assert_eq!((shard.used, shard.order.len(), shard.data.len()), (8, 1, 1));
    }

    /// Whether this is the test's own process, where the process-wide cache is
    /// its alone. Otherwise runs it there: clearing or filling the cache must
    /// not race the cache hit tests.
    fn alone(child: &str) -> bool {
        if std::env::var_os(child).is_some() {
            return true;
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", std::thread::current().name().unwrap(), "--nocapture"])
            .env(child, "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed;"),
            "{stdout}{}",
            String::from_utf8_lossy(&output.stderr)
        );
        false
    }

    #[test]
    fn reclaim_defaults_off_and_preserves_cache_hits_and_spares() {
        if !alone("LARP_TEST_ZLIB_RECLAIM_OFF") {
            return;
        }
        let src = compressed(4096);
        let (req, _) = memory_request(&src, 4096);
        LIMIT.set(Some(MIB));
        let active = decode(&src, 4096, MIB);
        keep_spares(RELEASES.load(Relaxed), std::iter::once(vec![0; 4096]));
        for value in [None, Some("0"), Some("off"), Some("invalid")] {
            let policy = super::super::Scheduling::from_env(|name| {
                value.filter(|_| name == "LARP_DSTORAGE_ZLIB_RECLAIM").map(str::to_owned)
            });
            assert!(policy.ram_pressure_handler().is_none());
            assert!(matches!(lookup(&req), Lookup::Hit(hit) if Arc::ptr_eq(&active, &hit)));
            assert_eq!(spare_bytes(), (1, 4096));
        }
    }

    #[test]
    fn pressure_wakes_a_worker_and_blocks_readmission_until_recovery() {
        if !alone("LARP_TEST_ZLIB_RECLAIM_ON") {
            return;
        }
        let policy = super::super::Scheduling::from_env(|name| {
            (name == "LARP_DSTORAGE_ZLIB_RECLAIM").then(|| "1".to_owned())
        });
        let report = policy.ram_pressure_handler().unwrap();
        let scheduler = super::super::scheduler().unwrap();
        let src = compressed(4096);
        let (req, key) = memory_request(&src, 4096);
        LIMIT.set(Some(MIB));
        // (Kept at the first request, so that one shows what is let in.)
        SMOOTH.set(Some(false));
        let active = decode(&src, 4096, MIB);
        let idle = Arc::downgrade(&Miss::remember(self::key(2), MIB, vec![1; 8]));
        keep_spares(RELEASES.load(Relaxed), std::iter::once(vec![0; 4096]));
        let before = RELEASES.load(Relaxed);

        // Contention must neither block the present thread nor lose the retry.
        let lanes = scheduler.lock();
        report(true);
        assert!(!under_pressure());
        drop(lanes);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while idle.upgrade().is_some() || Arc::strong_count(&active) != 1 {
            assert!(std::time::Instant::now() < deadline, "worker did not reclaim decoded blocks");
            report(true);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(RELEASES.load(Relaxed), before + 1);
        assert_eq!(spare_bytes(), (0, 0));
        assert_eq!(active.as_slice(), &[0x33; 4096]);
        assert!(matches!(lookup(&req), Lookup::Miss(Miss(None))));
        let mut out = vec![0; 4096];
        let req = Request { destination: out.as_mut_ptr().cast(), ..req };
        execute(&req, Some(&Destination::Title)).unwrap();
        assert_eq!(out, active.as_slice());

        // Both a disk promotion and a decode started before the sweep can
        // arrive late. Neither may refill a shard or the worker spare pool.
        Miss(Some((key, MIB))).remember_stored(&active);
        let _ = Miss::remember(key, MIB, vec![0; 4096]);
        keep_spares(RELEASES.load(Relaxed), std::iter::once(vec![0; 4096]));
        assert_eq!(spare_bytes(), (0, 0));
        assert!(shard(&key).lock().unwrap().data.is_empty());
        report(false);
        assert!(matches!(lookup(&req), Lookup::Miss(Miss(Some(_)))));
        execute(&req, Some(&Destination::Title)).unwrap();
        assert!(matches!(lookup(&req), Lookup::Hit(hit) if hit.as_slice() == active.as_slice()));

        // Under pressure nothing is noted either, and a sweep forgets what was
        // asked for with what was kept.
        SMOOTH.set(Some(true));
        release_decoded();
        for limit in [0, 0, MIB] {
            assert!(matches!(lookup_with_limit(&req, limit), Lookup::Miss(Miss(None))));
        }
        assert!(matches!(lookup(&req), Lookup::Miss(Miss(Some(_)))));
        release_decoded();
        assert!(matches!(lookup(&req), Lookup::Miss(Miss(None))));
    }

    #[test]
    fn pressure_releases_cache_ownership_but_keeps_active_copies() {
        if !alone("LARP_TEST_DSTORAGE_PRESSURE") {
            return;
        }

        let bucket = shard(&key(0));
        let mut cache = bucket.lock().unwrap();
        cache.insert(key(0), Arc::new(vec![7; 8]), 16, &mut Vec::new());
        cache.insert(key(1), Arc::new(vec![9; 8]), 16, &mut Vec::new());
        let active = cache.get(&key(0)).unwrap();
        let idle = Arc::downgrade(&cache.get(&key(1)).unwrap());
        drop(cache);

        release_decoded();
        assert!(idle.upgrade().is_none());
        assert_eq!(Arc::strong_count(&active), 1);
        assert_eq!(active.as_slice(), &[7; 8]);
        let mut cache = bucket.lock().unwrap();
        assert_eq!((cache.used, cache.order.len(), cache.data.len()), (0, 0, 0));
        cache.insert(key(0), Arc::new(vec![3; 8]), 8, &mut Vec::new());
        assert_eq!(cache.get(&key(0)).unwrap().as_slice(), &[3; 8]);
    }

    #[test]
    fn clock_keeps_hot_entries_and_active_copies_survive_eviction() {
        let mut cache = Shard::default();
        for i in 0..2 {
            cache.insert(key(i), Arc::new(vec![i as u8; 8]), 16, &mut Vec::new());
        }
        let hold = cache.get(&key(0)).unwrap();
        cache.insert(key(2), Arc::new(vec![2; 8]), 16, &mut Vec::new());
        assert!(cache.get(&key(1)).is_none());
        assert!(cache.get(&key(0)).is_some());
        for i in 3..9 {
            cache.insert(key(i), Arc::new(vec![i as u8; 8]), 16, &mut Vec::new());
        }
        assert_eq!(hold.as_slice(), &[0; 8]);
        assert_eq!(cache.used, 16);
    }
    #[test]
    fn concurrent_misses_cannot_double_charge_or_override_a_value() {
        let mut cache = Shard::default();
        for _ in 0..4 {
            cache.insert(key(1), Arc::new(vec![3; 8]), 8, &mut Vec::new());
        }
        assert_eq!((cache.used, cache.order.len()), (8, 1));
        assert!(cache.get(&key(2)).is_none());
        assert!(cache.get(&Key { size: 7, ..key(1) }).is_none());
        cache.insert(key(3), Arc::new(vec![0; 9]), 8, &mut Vec::new());
        assert!(cache.get(&key(1)).is_some());
        assert_eq!(budget_mb(Some(8)), 0);
    }

    #[test]
    fn short_archive_trailer_requires_checksum_and_exact_length() {
        // zlib-compressed 4096 x 'A'.
        let data = [
            120, 156, 237, 193, 1, 13, 0, 0, 0, 194, 160, 108, 239, 95, 202, 30, 14, 40, 0, 0, 0,
            160, 115, 3, 255, 173, 16, 61,
        ];
        for missing in 1..=5 {
            let (head, tail) = data.split_at(data.len() - missing);
            let mut out = vec![0; 4096];
            let result = finish_record(&mut head.to_vec(), &mut out, tail);
            if missing == 5 {
                assert!(result.is_err());
            } else {
                assert_eq!(result.unwrap(), 4096);
                assert!(out.iter().all(|&b| b == b'A'));
            }
            assert!(finish_record(&mut head.to_vec(), &mut out, &[0; 4]).is_err());
            assert!(finish_record(&mut head.to_vec(), &mut [0; 4097], tail).is_err());
        }
    }

    #[test]
    fn oversized_retry_is_skipped_before_rereading_or_writing() {
        let mut oversized = vec![0xa5; MAX_RECORD_BYTES + 1];
        let mut small = [0x33; 16];
        assert_eq!(
            retry_archive(&small, &mut oversized, None, 0, None, |_, _| panic!("unexpected reread")),
            Err("record size outside archive retry limits")
        );
        assert_eq!(
            retry_archive(&oversized, &mut small, None, 0, None, |_, _| panic!("unexpected reread")),
            Err("record size outside archive retry limits")
        );
        assert!(oversized.iter().all(|&b| b == 0xa5));
        assert_eq!(small, [0x33; 16]);

        oversized.truncate(MAX_RECORD_BYTES);
        assert_eq!(
            finish_record(&mut oversized, &mut small, &[0; 4]),
            Err(RetryError::Other("record size outside archive retry limits"))
        );
        assert_eq!(oversized.len(), MAX_RECORD_BYTES);
    }

    #[test]
    fn file_retry_requires_a_complete_valid_stream() {
        let good = [
            120, 156, 237, 193, 1, 13, 0, 0, 0, 194, 160, 108, 239, 95, 202, 30, 14, 40, 0, 0, 0,
            160, 115, 3, 255, 173, 16, 61,
        ];
        let mut bad = good;
        bad[27] ^= 1;
        let mut output = vec![0; 8192];
        assert!(super::super::inflate(&bad, &mut output).is_err());
        let retry = retry_archive(&bad, &mut output, None, 123, None, |buf, _| {
            buf.copy_from_slice(&bad);
            Ok(())
        });
        assert_eq!(retry, Err("incorrect data check"));
        output.fill(0xa5);
        let n = retry_archive(&bad, &mut output, Some("test.rpf"), 123, None, |buf, _| {
            buf.copy_from_slice(&good);
            Ok(())
        })
        .unwrap();
        assert_eq!(n, 4096);
        assert_eq!(&output[..n], &[0x41; 4096]);
        assert!(output[n..].iter().all(|&b| b == 0xa5));
    }

    #[test]
    fn zero_record_diagnosis_requires_two_complete_identical_reads() {
        let zeros = [0; 32];
        let mut damaged = zeros;
        damaged[31] = 1;
        let mut out = [0xa5; 4096];
        let raw = |bytes: &[u8]| super::super::inflate_zlib(bytes, &mut [0; 4096]).unwrap_err();
        for (first, second, expected) in [
            (zeros, zeros, "archive record was all zeros on both reads"),
            (damaged, zeros, raw(&zeros)),
            (zeros, damaged, raw(&damaged)),
            (damaged, damaged, raw(&damaged)),
        ] {
            let result = retry_archive(&first, &mut out, None, 0, None, |buf, _| {
                buf.copy_from_slice(&second);
                Ok(())
            });
            assert_eq!(result, Err(expected));
            assert_eq!(out, [0xa5; 4096]);
        }
        assert_eq!(
            retry_archive(&[], &mut out, None, 0, None, |_, _| panic!("unexpected reread")),
            Err("record size outside archive retry limits")
        );
        assert_eq!(
            retry_archive(&zeros, &mut out, None, 0, None, |_, _| Err((8, INVALID_DATA))),
            Err("archive retry read failed")
        );
        // Exercise the dispatcher with caching disabled and enabled.
        archive(&zeros, 0, 4096, Err(INVALID_DATA));
    }

    #[test]
    fn zero_record_diagnosis_excludes_trailer_bytes_and_preserves_io_errors() {
        let mut out = vec![0xa5; 65536];
        for fail_trailer in [false, true] {
            let read = |buf: &mut [u8], at| {
                if at == 0 {
                    buf.fill(0);
                } else {
                    assert_eq!(at, 32);
                    if fail_trailer {
                        return Err((0, INVALID_DATA));
                    }
                    buf.fill(1);
                }
                Ok(())
            };
            let result = retry_archive(&[0; 32], &mut out, Some("test.rpf"), 0, Some(36), read);
            let why = if fail_trailer {
                "archive retry read failed"
            } else {
                "archive record was all zeros on both reads"
            };
            assert_eq!(result, Err(why));
            assert!(out.iter().all(|&b| b == 0xa5));
        }
    }

    #[test]
    fn failed_reread_never_uses_a_partial_record_or_replaces_the_first_writes() {
        let mut record = compressed(65536);
        let mut out = vec![0xa5; 65536];
        let mut calls = 0;
        let result = retry_archive(&record, &mut out, Some("test.rpf"), 123, Some(4096), |buf, at| {
            calls += 1;
            assert_eq!(at, 123);
            buf[..8].copy_from_slice(&record[..8]);
            Err((8, INVALID_DATA))
        });
        assert_eq!(result, Err("archive retry read failed"));
        assert_eq!(calls, 1);
        assert!(out.iter().all(|&b| b == 0xa5));

        // A different, damaged reread can itself produce all 64 KiB before
        // failing its checksum. None of those writes should escape.
        *record.last_mut().unwrap() ^= 1;
        let result = retry_archive(
            &vec![0; record.len()],
            &mut out,
            Some("test.rpf"),
            123,
            Some(4096),
            |buf, at| {
                if at == 123 {
                    buf.copy_from_slice(&record);
                } else {
                    assert_eq!(at, 123 + record.len() as u64);
                    buf.fill(0);
                }
                Ok(())
            },
        );
        assert!(result.is_err());
        assert!(out.iter().all(|&b| b == 0xa5));
    }

    #[test]
    fn repeated_decode_matches_bytes_and_never_reuses_a_mutated_memory_source() {
        fn serve_with_limit(request: &Request, limit: usize) -> Option<Result<Entry<'_>, HRESULT>> {
            match lookup_with_limit(request, limit) {
                Lookup::Hit(bytes) => Some(Ok(Entry::Decoded(bytes))),
                Lookup::Miss(miss) => Some(super::super::unpacked_source(request, 0)
                    .and_then(|source| miss.serve(request, source))),
                Lookup::Direct => None,
            }
        }

        // Two equal-size compressed streams at the same address, shorter than
        // the destination. A cache hit must not change either written length.
        let mut src: [u8; 28] = [
            120, 156, 237, 193, 1, 13, 0, 0, 0, 194, 160, 108, 239, 95, 202, 30, 14, 40, 0, 0, 0,
            160, 115, 3, 255, 173, 16, 61,
        ];
        let mut req = Request {
            options: ZLIB | MEMORY_SOURCE,
            source: src.as_ptr().cast(),
            offset: 0,
            source_size: src.len() as u32,
            destination_size: 8192,
            intermediate_size: 0,
            destination: std::ptr::null_mut(),
            _page_offset: 0,
            tag: 0,
            name: std::ptr::null(),
        };
        assert!(matches!(serve_with_limit(&req, 0), Some(Ok(Entry::Uncached(_)))));
        SMOOTH.set(Some(false));
        let decoded = |r: &Request| match serve_with_limit(r, MIB).unwrap().unwrap() {
            Entry::Decoded(bytes) => bytes,
            Entry::Uncached(_) => panic!("cacheable stream unexpectedly bypassed the cache"),
            Entry::Replay(_) => panic!("valid stream unexpectedly failed"),
        };
        let first = decoded(&req);
        let again = decoded(&req);
        assert!(Arc::ptr_eq(&first, &again));
        assert_eq!(first.as_slice(), &[0x41; 4096]);
        src.copy_from_slice(&[
            120, 156, 237, 193, 1, 13, 0, 0, 0, 194, 160, 110, 239, 31, 202, 30, 14, 40, 0, 0, 0,
            160, 115, 3, 15, 60, 32, 61,
        ]);
        req.source = src.as_ptr().cast();
        let changed = decoded(&req);
        assert_eq!(changed.as_slice(), &[0x42; 4096]);
        SMOOTH.set(None);
        req.options |= super::super::BCPACK;
        assert!(serve_with_limit(&req, MIB).is_none());
    }

    #[test]
    fn source_ranges_and_output_limits_distinguish_entries() {
        let original = key(1);
        let mut other = original;
        if let Source::File { ref mut offset, .. } = other.source {
            *offset = 65536;
        }
        assert_ne!(original, other);
        if let Source::File {
            ref mut offset,
            ref mut bytes,
            ..
        } = other.source
        {
            *offset = 0;
            *bytes += 1;
        }
        assert_ne!(original, other);
        assert_ne!(original, key(2));
    }
}

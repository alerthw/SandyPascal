//! The buffers of copies of title memory in the PC's memory
//! (`crate::shadow`'s mirrored copies), in slots that are used again.
//!
//! About once a minute, while the player drives fast, the title makes some
//! hundred small buffers at once, copies each into memory the GPU owns and
//! lets them go. Each needs a copy at its first use, made on the thread that
//! translates the list, and the frame waits for that list. In slots used
//! only once ([`super::shadow_buffer`]) the heaps fill up and stay for the
//! few copies still alive in them, until [`super::may_grow`] refuses another
//! heap. From then on each source was a committed buffer of its own: about
//! 190 us of processor time and twice that on the clock, so 330 of them held
//! a frame up for 130 ms. In a slot a buffer takes less than ten.
//!
//! What a slot held is cleared as the next copy takes it, by the processor:
//! a refresh writes the title's bytes only, and past them a copy reads as
//! zeros. A slot is free again once the host has destroyed the buffer in it
//! and the submissions running then are over ([`SlotTag`]).
//!
//! With [`crate::live::Live::CopyBursts`] off copies are made as before.
//! Those made here live on and give their slots back.

use std::time::Duration;

use super::*;

/// The thread that finds no room makes the heap, in about 0.4 ms: so it is
/// small. It holds 500 copies of the smallest kind.
const MIRROR_HEAP: u64 = 4 << 20;
/// How long an empty heap waits for the next burst, and while the PC is
/// short of memory (`crate::ram`).
const IDLE_MS: u64 = 60_000;
const IDLE_SHORT_MS: u64 = 10_000;

// The heaps here have a bound of their own: neither the card's budget counts
// for them, nor what the other way holds of the PC's memory.
static MIRROR_COUNTS: Counts = Counts {
    live: AtomicU64::new(0),
    kept: AtomicU64::new(0),
    reserved: AtomicU64::new(0),
};
static MIRROR_SLABS: ReuseSlabs<ID3D12Heap> = ReuseSlabs::new(&MIRROR_COUNTS, || false, true);

/// The bytes of the buffer of a copy of `len` bytes of title memory: `len`
/// on 64 KiB, and for the `source` of a copy between buffers, with `pages`,
/// as [`grain`] has it for the small copies on the card. Such a source is
/// seldom more than some hundred bytes and hardly ever bound, while a root
/// view of any other copy may read on past the title's bytes.
fn width(len: u64, source: bool, pages: bool) -> u64 {
    grain_on(len, source && pages)
}

/// A slot of `size` bytes ([`width`]), in a heap `make` makes where none has
/// room. Heaps on 64 KiB that a load filled and a copy or two each keep can
/// take up the whole bound: slots on pages then get no heap, and a free slot
/// on 64 KiB does, in place of a committed buffer for each copy of a burst.
fn slot<H: Clone>(slabs: &'static ReuseSlabs<H>, size: u64, make: impl FnOnce(u64) -> Option<H>) -> Option<Slot<H>> {
    if let Some(slot) = slabs.allocate(PoolKind::Uploaded, size, MIRROR_HEAP, true, |_| true, make) {
        return Some(slot);
    }
    if size >= ALIGN {
        return None;
    }
    slabs.allocate(PoolKind::Uploaded, ALIGN, MIRROR_HEAP, true, |_| false, |_| None)
}

/// A mapped buffer for the copy of `len` bytes of title memory, all zero,
/// and whether its slot was used before. `source`: the copy is asked for as
/// the source of a copy between buffers. None for more than 1 MiB, without
/// slabs, and where neither a slot nor a heap is to be had.
pub(crate) fn buffer(len: u64, source: bool) -> Option<(ID3D12Resource, *mut u8, bool)> {
    if len > LARGEST || !shadow_slabs() {
        return None;
    }
    let host = crate::host::host()?;
    let pages = crate::host::tight_alignment();
    if pages {
        MIRROR_SLABS.pages.store(true, Relaxed);
    }
    // (The pool is that of copies whose bytes come from title memory.)
    let slot = slot(&MIRROR_SLABS, width(len, source, pages), |capacity| {
        SINCE[How::Heap as usize].fetch_add(1, Relaxed);
        make(true, &MIRROR_COUNTS, capacity)
    })?;
    let (size, used) = (slot.bytes, slot.needs_zero);
    let buffer = host.uav_buffer_from_as(&slot.heap, slot.offset, size, slot.pages)?;
    let mut data = std::ptr::null_mut();
    // SAFETY: a live buffer in memory the CPU maps, mapped whole. (Refused,
    // the buffer goes before its slot does.)
    unsafe { buffer.Map(0, None, Some(&mut data)) }.ok()?;
    if data.is_null() {
        return None;
    }
    if used {
        // SAFETY: the `size` bytes just mapped, which nothing else uses.
        unsafe { data.cast::<u8>().write_bytes(0, size as usize) };
    }
    if !tag(&buffer, slot) {
        return None;
    }
    crate::host::note_buffer("shared", &buffer, size);
    Some((buffer, data.cast(), used))
}

/// Once a second: empty heaps no copy has needed for a while go, on the
/// release thread.
pub(super) fn sweep() {
    let short = crate::ram::giving();
    let ms = if short { IDLE_SHORT_MS } else { IDLE_MS };
    let gone = MIRROR_SLABS.sweep(|stamp| crate::host::long_ago(stamp, ms, 60));
    if short {
        crate::ram::gave(crate::ram::Source::Heaps, gone.iter().map(|heap| heap.size).sum());
    }
    crate::host::release_each(gone, |heap| heap.size);
}

/// Where a copy in the PC's memory got its buffer from.
#[derive(Clone, Copy)]
pub(crate) enum How {
    /// A slot used before, cleared.
    Again,
    /// A slot nothing had used, on either way of the switch.
    Fresh,
    /// A committed buffer of its own.
    Committed,
    /// (No copy: a heap made for these slots.)
    Heap,
}

/// Since the last look: how many, by [`How`], and the nanoseconds the copies'
/// buffers took.
static SINCE: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
const NANOS: usize = How::Heap as usize + 1;

/// A copy's buffer was made in `took`.
pub(crate) fn made(how: How, took: Duration) {
    SINCE[how as usize].fetch_add(1, Relaxed);
    SINCE[NANOS].fetch_add(took.as_nanos() as u64, Relaxed);
}

/// What [`take`] found.
pub(crate) struct Taken(pub(crate) [u64; 5]);

/// The copies made in the PC's memory since the last look, if any were.
pub(crate) fn take() -> Option<Taken> {
    let taken = SINCE.each_ref().map(|n| n.swap(0, Relaxed));
    taken[..NANOS].iter().any(|&n| n != 0).then_some(Taken(taken))
}

impl Taken {
    /// The line of a long frame of `dt_us` microseconds, with
    /// `LARP_LOG_HITCH_DETAIL=1`.
    pub(crate) fn say(&self, dt_us: u32) {
        let [again, fresh, committed, heaps, nanos] = self.0;
        tracing::warn!(
            dt_ms = format_args!("{:.1}", f64::from(dt_us) / 1e3),
            copy_bursts = crate::live::on(crate::live::Live::CopyBursts),
            again,
            fresh,
            committed,
            made_ms = format_args!("{:.2}", nanos as f64 / 1e6),
            heaps,
            slots_live_kb = MIRROR_COUNTS.live.load(Relaxed) >> 10,
            slots_kept_mb = MIRROR_COUNTS.kept.load(Relaxed) >> 20,
            "copies of title memory made for long frame"
        );
    }
}

/// The bytes of the slots in use.
#[cfg(test)]
pub(crate) fn live() -> u64 {
    MIRROR_COUNTS.live.load(Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slabs(pages: bool) -> &'static ReuseSlabs<u64> {
        let slabs = Box::leak(Box::new(ReuseSlabs::new(Box::leak(Box::default()), || false, true)));
        slabs.pages.store(pages, Relaxed);
        slabs
    }

    /// `count` sources of `len` bytes, alive together, and the heaps made
    /// for them.
    fn burst(slabs: &'static ReuseSlabs<u64>, count: usize, len: u64) -> (Vec<Slot<u64>>, usize) {
        burst_as(slabs, count, width(len, true, slabs.pages.load(Relaxed)))
    }

    fn burst_as(slabs: &'static ReuseSlabs<u64>, count: usize, size: u64) -> (Vec<Slot<u64>>, usize) {
        let mut heaps = 0;
        let slots = (0..count)
            .map(|_| {
                slot(slabs, size, |_| {
                    heaps += 1;
                    Some(crate::host::fresh_id())
                })
            })
            .collect::<Option<_>>()
            .expect("a slot for every source");
        (slots, heaps)
    }

    #[test]
    fn bursts_of_small_sources_share_one_heap_time_after_time() {
        let slabs = slabs(true);
        for turn in 0..4 {
            let (slots, heaps) = burst(slabs, 390, 200);
            assert_eq!(heaps, usize::from(turn == 0), "turn {turn}");
            assert_eq!(slabs.counts.live.load(Relaxed), 390 * 2 * PAGE);
            drop(slots);
            assert_eq!(slabs.counts.kept.load(Relaxed), MIRROR_HEAP);
        }
    }

    /// One copy of each burst stays alive: what filled the heaps for good
    /// where slots were used only once.
    #[test]
    fn a_copy_kept_of_every_burst_does_not_cost_a_heap() {
        for pages in [true, false] {
            let slabs = slabs(pages);
            let mut kept = Vec::new();
            let mut made = 0;
            for _ in 0..60 {
                let (mut slots, heaps) = burst(slabs, 330, 200);
                made += heaps;
                kept.push(slots.swap_remove(7));
            }
            // 330 on 64 KiB are 21 MB, and the 60 kept 4 more.
            assert_eq!(made, if pages { 1 } else { 7 }, "pages {pages}");
            assert_eq!(slabs.counts.kept.load(Relaxed), made as u64 * MIRROR_HEAP);
        }
    }

    #[test]
    fn a_burst_finds_room_where_a_load_left_heaps_up_to_the_bound() {
        let slabs = slabs(true);
        let (mut load, _) = burst_as(slabs, (40 * MIRROR_HEAP / ALIGN) as usize, ALIGN);
        // One copy stays in each heap.
        let mut at = 0;
        load.retain(|_| {
            at += 1;
            at % (MIRROR_HEAP / ALIGN) == 1
        });
        assert_eq!((load.len(), slabs.counts.kept.load(Relaxed)), (40, 40 * MIRROR_HEAP));
        let (slots, heaps) = burst(slabs, 470, 200);
        assert_eq!(heaps, 0);
        assert!(slots.iter().all(|slot| slot.needs_zero && !slot.pages && slot.bytes == ALIGN));
        // Heaps on pages again once those are gone.
        drop((slots, load));
        assert_eq!(slabs.sweep(|_| true).len(), 40);
        let (slots, heaps) = burst(slabs, 470, 200);
        assert_eq!(heaps, 1);
        assert!(slots.iter().all(|slot| slot.pages && slot.bytes == 2 * PAGE));
    }

    #[test]
    fn empty_heaps_wait_for_the_next_burst_and_go_when_idle() {
        let slabs = slabs(false);
        let (slots, heaps) = burst(slabs, 330, 200);
        assert_eq!(heaps, 6);
        drop(slots);
        assert!(slabs.sweep(|_| false).is_empty());
        let (mut slots, more) = burst(slabs, 330, 200);
        assert_eq!((more, slabs.counts.kept.load(Relaxed)), (0, 6 * MIRROR_HEAP));
        // A heap in use is never let go.
        slots.truncate(1);
        assert_eq!(slabs.sweep(|_| true).len(), 5);
        assert_eq!(slabs.counts.kept.load(Relaxed), MIRROR_HEAP);
        drop(slots);
        assert_eq!(slabs.sweep(|_| true).len(), 1);
        assert_eq!((slabs.counts.kept.load(Relaxed), slabs.counts.reserved.load(Relaxed)), (0, 0));
    }

    /// Copies of all sizes and lifetimes against a record of who has each
    /// page: no page has two owners, and a slot with a page that had one
    /// before is always told to need clearing.
    #[test]
    fn a_page_has_one_owner_and_a_used_one_is_always_cleared() {
        let slabs = slabs(true);
        let mut random = 0x9e37_79b9_u64;
        let mut next = move |below: u64| {
            random = random.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (random >> 33) % below
        };
        let mut pages: std::collections::HashMap<(u64, u64), bool> = Default::default();
        let mut alive: Vec<Slot<u64>> = Vec::new();
        let (mut again, mut most) = (0, 0);
        for step in 0..20_000 {
            if !alive.is_empty() && (alive.len() > 400 || next(3) == 0) {
                let gone = alive.swap_remove(next(alive.len() as u64) as usize);
                for page in (gone.offset..gone.offset + gone.bytes).step_by(PAGE as usize) {
                    assert_eq!(pages.insert((gone.heap_id, page), false), Some(true));
                }
                continue;
            }
            let len = match next(10) {
                0 => 1 + next(LARGEST),
                1 | 2 => 1 + next(ALIGN),
                _ => 1 + next(2000),
            };
            let size = width(len, next(4) != 0, true);
            let slot = slabs
                .allocate(PoolKind::Uploaded, size, MIRROR_HEAP, true, |_| true, |_| Some(crate::host::fresh_id()))
                .expect("within the bound");
            assert_eq!((slot.bytes, slot.pages), (size, size < ALIGN), "step {step}");
            let mut before = false;
            for page in (slot.offset..slot.offset + slot.bytes).step_by(PAGE as usize) {
                let owned = pages.insert((slot.heap_id, page), true);
                assert_ne!(owned, Some(true), "a page with two owners at step {step}");
                before |= owned.is_some();
            }
            assert!(slot.needs_zero || !before, "a used page handed out as fresh at step {step}");
            again += usize::from(slot.needs_zero);
            alive.push(slot);
            let (live, kept) = (slabs.counts.live.load(Relaxed), slabs.counts.kept.load(Relaxed));
            most = most.max(live);
            assert!(kept <= 2 * most + SLACK + MIRROR_HEAP, "{kept} kept for {most} at step {step}");
        }
        assert!(again > 1000, "{again}");
        drop(alive);
        assert_eq!(slabs.counts.live.load(Relaxed), 0);
        slabs.sweep(|_| true);
        assert_eq!(slabs.counts.reserved.load(Relaxed), 0);
    }

    #[test]
    fn only_a_small_source_is_sized_on_pages() {
        assert_eq!(width(200, true, true), 2 * PAGE);
        assert_eq!(width(PAGE + 1, true, true), 3 * PAGE);
        // Any other copy, and any where the host has no tight alignment.
        assert_eq!(width(200, false, true), ALIGN);
        assert_eq!(width(200, true, false), ALIGN);
        // No less room past its end than on 64 KiB.
        assert_eq!(width(ALIGN - PAGE + 1, true, true), ALIGN);
        assert_eq!(width(3 * ALIGN + 1, true, true), 4 * ALIGN);
    }

    #[test]
    fn copies_are_counted_by_where_their_buffer_came_from() {
        // (Other tests of the process may make copies too.)
        let _ = take();
        made(How::Again, Duration::from_micros(5));
        made(How::Committed, Duration::from_micros(200));
        let Taken([again, _, committed, _, nanos]) = take().expect("two were made");
        assert!(again >= 1 && committed >= 1 && nanos >= 205_000);
    }

    #[test]
    #[ignore = "requires a D3D12 hardware device, run alone"]
    fn a_slot_used_again_reads_as_zeros_to_the_cpu_and_the_card() {
        use crate::hostmem::Pool;
        let host = crate::host::host().expect("D3D12 device");
        let pages = crate::host::tight_alignment();
        let readback = host.read_back_buffer(Pool::Copies, ALIGN).unwrap();
        let check = |buffer: &ID3D12Resource, size: u64, expected: u8| {
            host.slab_test_copy(buffer, &readback, size);
            let mut data = std::ptr::null_mut();
            // SAFETY: mapped whole, and the copy into it is over.
            unsafe {
                readback.Map(0, None, Some(&mut data)).unwrap();
                let wrong = std::slice::from_raw_parts(data.cast::<u8>(), size as usize).iter().position(|&v| v != expected);
                readback.Unmap(0, None);
                assert_eq!(wrong, None, "the card reads another byte than {expected:#x}");
            }
        };
        // Slots on pages, where there are any, then on 64 KiB.
        for source in [true, false].into_iter().filter(|&source| pages || !source) {
            let width = width(200, source, pages);
            let (first, data, used) = buffer(200, source).unwrap();
            assert!(!used, "run this test alone");
            // SAFETY: a live buffer.
            let (at, desc) = unsafe { (first.GetGPUVirtualAddress(), first.GetDesc()) };
            assert_eq!(desc.Width, width);
            // SAFETY: `width` mapped bytes.
            unsafe { data.write_bytes(0xa5, width as usize) };
            check(&first, width, 0xa5);
            // Fresh room goes first: the rest of its heap is taken.
            let pins: Vec<_> = (0..MIRROR_HEAP / width).map(|_| buffer(200, source).unwrap()).collect();
            assert!(pins.iter().all(|(.., used)| !used));
            let before = MIRROR_COUNTS.live.load(Relaxed);
            drop(first);
            assert_eq!(MIRROR_COUNTS.live.load(Relaxed), before - width, "the slot is free with its buffer");
            let (again, data, used) = buffer(200, source).unwrap();
            assert!(used);
            // SAFETY: a live buffer and its `width` mapped bytes.
            unsafe {
                assert_eq!(again.GetGPUVirtualAddress(), at);
                assert!(std::slice::from_raw_parts(data, width as usize).iter().all(|&v| v == 0));
            }
            check(&again, width, 0);
            drop((pins, again));
            assert_eq!(MIRROR_COUNTS.live.load(Relaxed), 0);
        }
        assert_eq!(host.log_messages(), None);
        // SAFETY: a plain query.
        unsafe { host.device.GetDeviceRemovedReason() }.unwrap();
    }
}

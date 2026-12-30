//! A burst as the title makes one about once a minute while the player
//! drives: some hundred small buffers, each new to the layer, copied in one
//! list into memory the GPU owns, then let go.

use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

use super::copy_owned;
use crate::host::{Host, HostList};
use crate::hostmem::Pool;
use crate::live::{self, Live};
use crate::ownedslab::{self, mirrors};
use crate::{regions, shadow, wcheap};

const OWNED: usize = 1 << 20;
const COPIES: usize = 320;

/// A title buffer the GPU owns from its creation on (as the fixture of
/// `crate::copyback::readbacks`).
struct Owned(*mut [u8]);

impl Owned {
    fn new() -> Self {
        let owned = Self(Box::into_raw(vec![0; OWNED].into_boxed_slice()));
        let at = owned.at() as usize;
        regions::reserved(at, OWNED, 0x2000, 0x183, 0x22004, false);
        wcheap::creating(0x80, 0x10, true, false);
        shadow::register(1, owned.at(), OWNED as u64);
        wcheap::create_ended(true);
        assert!(regions::owned(at, OWNED));
        owned
    }

    fn at(&self) -> u64 {
        self.0.cast::<u8>() as u64
    }

    /// What the card holds of it.
    fn bytes(&self, host: &Host) -> Vec<u8> {
        let copy = shadow::find(self.at(), OWNED as u64).unwrap();
        let readback = host.read_back_buffer(Pool::Copies, OWNED as u64).unwrap();
        let list = host.new_list().unwrap();
        list.note_gpu_work();
        // SAFETY: an open list, and buffers that outlive its submission.
        unsafe { list.list.CopyBufferRegion(&readback, 0, &copy.buffer, copy.offset(self.at()), OWNED as u64) };
        list.close();
        host.wait_for_test(&[&list]);
        list.release();
        let mut data = std::ptr::null_mut();
        // SAFETY: mapped whole, and the copy into it is over.
        unsafe {
            readback.Map(0, None, Some(&mut data)).unwrap();
            let bytes = std::slice::from_raw_parts(data.cast::<u8>(), OWNED).to_vec();
            readback.Unmap(0, None);
            bytes
        }
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        wcheap::released(self.at() as usize, 2);
        // SAFETY: the box made in `new`.
        drop(unsafe { Box::from_raw(self.0) });
    }
}

/// Small title buffers of their own, one behind another as in the title's
/// heap, and where in the destination each goes.
struct Sources {
    memory: Vec<u8>,
    /// Start, length, and the destination's offset.
    buffers: Vec<(u64, u64, u64)>,
    first: usize,
}

impl Sources {
    fn new(seed: u32) -> Self {
        static RESOURCES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0x1000);
        let first = RESOURCES.fetch_add(COPIES, std::sync::atomic::Ordering::Relaxed);
        let mut random = seed.wrapping_mul(0x9e37_79b9) | 1;
        let mut next = || {
            random ^= random << 13;
            random ^= random >> 17;
            random ^= random << 5;
            random
        };
        let lengths: Vec<u64> = (0..COPIES).map(|_| 16 + 4 * u64::from(next() % 500)).collect();
        let total: u64 = lengths.iter().map(|len| len.next_multiple_of(256)).sum();
        let memory: Vec<u8> = (0..total).map(|_| next() as u8 | 1).collect();
        let (mut from, mut into) = (memory.as_ptr() as u64, 0);
        let mut buffers = Vec::new();
        for (i, len) in lengths.into_iter().enumerate() {
            shadow::register(first + i, from, len);
            buffers.push((from, len, into));
            from += len.next_multiple_of(256);
            // (Every other copy ends where the next begins.)
            into += len + 64 * (i as u64 % 2);
        }
        assert!(into <= OWNED as u64);
        Self { memory, buffers, first }
    }

    fn copy(&self, list: &HostList, dst: u64, some: std::ops::Range<usize>) {
        for &(src, len, into) in &self.buffers[some] {
            assert!(copy_owned(list, dst + into, src, len));
        }
    }

    /// The title lets the buffers go.
    fn release(&self) {
        for (i, &(start, ..)) in self.buffers.iter().enumerate() {
            shadow::unregister(self.first + i, start);
        }
    }

    /// The destination's bytes behind the burst, over `before`.
    fn over(&self, mut before: Vec<u8>) -> Vec<u8> {
        for &(src, len, into) in &self.buffers {
            let from = (src - self.memory.as_ptr() as u64) as usize;
            before[into as usize..][..len as usize].copy_from_slice(&self.memory[from..][..len as usize]);
        }
        before
    }
}

/// The slabs whose slots are used only once as the title leaves them after
/// some minutes: four heaps, each kept by one copy, and no more allowed.
fn worn_out() -> Vec<(ID3D12Resource, ownedslab::Placed)> {
    let mut kept = Vec::new();
    for i in 0..4 * 256 {
        let copy = ownedslab::shadow_buffer(1 << 16, true).expect("a slot in a heap");
        if i % 256 == 9 {
            kept.push(copy);
        }
    }
    assert!(ownedslab::shadow_buffer(1 << 16, true).is_none(), "one more heap was allowed");
    kept
}

#[test]
#[ignore = "requires a D3D12 hardware device, run alone"]
fn a_burst_brings_the_same_bytes_with_the_switch_on_and_off() {
    let report = std::env::var_os("BURST_TIMES");
    if report.is_some() {
        // SAFETY: a process of its own, and nothing else runs yet.
        unsafe { std::env::remove_var("LARP_D3D12_DEBUG") };
    }
    let host = crate::host::host().expect("D3D12 device");
    let _worn_out = worn_out();
    let owned = Owned::new();
    let mut expected = vec![0; OWNED];
    let mut said = String::new();
    let mut used_again = 0;
    // Off, on, and flipped in the middle of the burst, more than once: the
    // slots are used again from the second time on.
    for turn in 0..12 {
        let ways = [[false, false], [true, true], [false, true], [true, false]][turn % 4];
        let sources = Sources::new(turn as u32 + 1);
        let list = host.new_list().unwrap();
        let _ = mirrors::take();
        let started = Instant::now();
        for (half, on) in ways.into_iter().enumerate() {
            live::set(Live::CopyBursts, on);
            sources.copy(&list, owned.at(), half * COPIES / 2..(half + 1) * COPIES / 2);
        }
        let recorded = started.elapsed();
        let [again, fresh, committed, heaps, nanos] = mirrors::take().unwrap().0;
        assert_eq!(again + fresh, ways.iter().filter(|on| **on).count() as u64 * COPIES as u64 / 2);
        assert_eq!(committed, COPIES as u64 - again - fresh);
        used_again += again;
        list.close();
        let closed = started.elapsed();
        host.wait_for_test(&[&list]);
        let ran = started.elapsed();
        list.release();
        expected = sources.over(expected);
        assert!(owned.bytes(host) == expected, "turn {turn}, {ways:?}");
        // Let go with the switch the other way round.
        live::set(Live::CopyBursts, !ways[1]);
        let started = Instant::now();
        sources.release();
        let released = started.elapsed();
        assert_eq!(mirrors::live(), 0, "turn {turn}: every slot is free again");
        assert_eq!(host.log_messages(), None, "turn {turn}");
        let us = |time: Duration| time.as_secs_f64() * 1e6 / COPIES as f64;
        said += &format!(
            "{ways:?} us a copy: recorded {:.1} (its buffer {:.1}), closed {:.1}, submitted and run {:.1}, let go {:.1}; \
             again {again} fresh {fresh} committed {committed} heaps {heaps}\n",
            us(recorded), nanos as f64 / 1e3 / COPIES as f64, us(closed - recorded), us(ran - closed), us(released),
        );
    }
    assert!(used_again > COPIES as u64, "{used_again}");
    live::set(Live::CopyBursts, true);
    eprint!("{said}");
    if let Some(report) = report {
        std::fs::write(report, said).unwrap();
    }
    // SAFETY: a plain query.
    unsafe { host.device.GetDeviceRemovedReason() }.unwrap();
}

/// The title lets a burst's buffers go and makes the next burst while the
/// card may still be reading the first.
#[test]
#[ignore = "requires a D3D12 hardware device, run alone"]
fn what_a_running_submission_reads_is_not_the_next_bursts() {
    let host = crate::host::host().expect("D3D12 device");
    live::set(Live::CopyBursts, true);
    let owned = Owned::new();
    let bursts = [Sources::new(1), Sources::new(2)];
    let lists = [host.new_list().unwrap(), host.new_list().unwrap()];
    bursts[0].copy(&lists[0], owned.at(), 0..COPIES);
    lists[0].close();
    let first = mirrors::live();
    let mut second = 0;
    host.wait_for_test_with(&[&lists[0]], || {
        bursts[0].release();
        assert_eq!(mirrors::live(), first, "the list holds its copies");
        bursts[1].copy(&lists[1], owned.at(), 0..COPIES);
        lists[1].close();
        second = mirrors::live() - first;
        // One that no list holds: it too waits for what runs now.
        let (loose, ..) = mirrors::buffer(200, true).unwrap();
        let all = mirrors::live();
        assert!(all > first + second);
        drop(loose);
        assert_eq!(mirrors::live(), all, "a slot came back under a running submission");
    });
    lists[0].release();
    assert!(first > 0 && second > 0);
    assert_eq!(mirrors::live(), second, "of the first burst nothing is left");
    host.wait_for_test(&[&lists[1]]);
    lists[1].release();
    bursts[1].release();
    assert_eq!(mirrors::live(), 0);
    let expected = bursts[1].over(bursts[0].over(vec![0; OWNED]));
    assert!(owned.bytes(host) == expected);
    assert_eq!(host.log_messages(), None);
    // SAFETY: a plain query.
    unsafe { host.device.GetDeviceRemovedReason() }.unwrap();
}

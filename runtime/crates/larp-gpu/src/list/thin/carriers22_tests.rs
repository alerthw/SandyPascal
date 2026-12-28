use super::*;
use crate::list::thin::{AHEAD_PINNED, AheadRecordings, defer_submission, front, held};
use crate::submitahead;
use std::sync::atomic::AtomicBool;

fn cand(kind: u32, words: usize, value_order: bool, eligible: bool) -> Candidate {
    Candidate { kind, words, value_order, eligible }
}

fn sealed_rec(kind: u32, words: usize) -> Arc<Recording> {
    let r = Arc::new(Recording::new(kind));
    let mut chunk = vec![0u64; words.max(1)];
    chunk[0] = (0u64 << 16) | super::super::CLOSE;
    let mut inner = held(&r.inner);
    inner.chunks.push_back(chunk);
    inner.scheduled = true;
    drop(inner);
    r.queued_words.store(words.max(1), Relaxed);
    r.handed.store(1, Relaxed);
    r
}

#[test]
fn enabled_respects_kill_switch_and_safety_modes() {
    for raw in [None, Some(""), Some("1"), Some("on"), Some("true")] {
        assert!(parse_enabled(raw, false, false, false));
        assert!(!parse_enabled(raw, true, false, false));
        assert!(!parse_enabled(raw, false, true, false));
        assert!(!parse_enabled(raw, false, false, true));
    }
    for raw in [Some("0"), Some("off"), Some("FALSE"), Some(" no ")] {
        assert!(!parse_enabled(raw, false, false, false));
    }
}

#[test]
fn plan_runs_respects_value_order_kind_eligibility_and_caps() {
    let items = [
        cand(0, 100, false, true),
        cand(0, 120, false, true),
        cand(0, 130, false, true),
        cand(0, 100, true, true),   // value_order splits
        cand(0, 100, false, true),
        cand(2, 100, false, true),  // queue kind splits
        cand(2, 100, false, true),
        cand(2, 100, false, false), // ineligible splits
        cand(0, 400, false, true),
        cand(0, 200, false, true),  // exceeds word cap 500
    ];
    let runs = plan_runs(&items, 4, 500);
    assert_eq!(runs, vec![0..3, 5..7]);
}

#[test]
fn plan_runs_enforces_max_segments_and_skips_oversized_items() {
    let items = [
        cand(0, 100, false, true),
        cand(0, 100, false, true),
        cand(0, 100, false, true),
        cand(0, 100, false, true),
        cand(0, 100, false, true),
        cand(0, 9999, false, true),
        cand(0, 100, false, true),
    ];
    let runs = plan_runs(&items, 3, 1000);
    assert_eq!(runs, vec![0..3, 3..5]);
}

#[test]
fn absorb_runs_merges_queued_siblings_and_multi_chunk_within_cap() {
    let mut queue = scheduler19::Ready::new();
    let r0 = sealed_rec(0, 100);
    let r1 = sealed_rec(0, 150);
    let r2 = sealed_rec(0, 200);
    let r3 = sealed_rec(0, 80); // 2 chunks — now eligible (<= MAX_CARRIER_CHUNKS)
    held(&r3.inner).chunks.push_back(vec![1u64; 10]);
    let r4 = sealed_rec(0, 90);
    let r5 = sealed_rec(0, 110); // MAX_CARRIER_CHUNKS + 1 chunks — must split
    for _ in 0..MAX_CARRIER_CHUNKS {
        held(&r5.inner).chunks.push_back(vec![1u64; 5]);
    }
    for r in [&r0, &r1, &r2, &r3, &r4, &r5] {
        queue.enqueue(r.clone());
    }
    let recs = vec![r0.clone(), r1.clone(), r2.clone(), r3.clone(), r4.clone(), r5.clone()];
    let meta = vec![
        cand(0, 100, false, true),
        cand(0, 150, false, true),
        cand(0, 200, false, true),
        cand(0, 90, false, true),
        cand(0, 90, false, true),
        cand(0, 110 + MAX_CARRIER_CHUNKS * 5, false, true),
    ];
    absorb_runs(&mut queue, &recs, &meta);

    assert_eq!(max_segments_for(6), 2);
    assert_eq!(max_segments_for(26), 4);
    assert_eq!(max_segments_for(48), 7);
    assert_eq!(max_segments_for(84), 12);

    assert!(!r0.carried.load(Acquire));
    assert!(r1.carried.load(Acquire));
    assert!(!r2.carried.load(Acquire)); // dynamic max_segs=2
    assert!(r3.carried.load(Acquire)); // 2-chunk tail merged into r2
    assert!(!r4.carried.load(Acquire));
    assert!(!r5.carried.load(Acquire)); // > MAX_CARRIER_CHUNKS tail splits

    assert_eq!(r0.queued_words.load(Relaxed), 250);
    assert_eq!(r2.queued_words.load(Relaxed), 290);
    assert_eq!(held(&r0.inner).carrier_tail.len(), 1);
    assert!(Arc::ptr_eq(&held(&r0.inner).carrier_tail[0], &r1));
    assert_eq!(held(&r2.inner).carrier_tail.len(), 1);
    assert!(Arc::ptr_eq(&held(&r2.inner).carrier_tail[0], &r3));
}

#[test]
fn hold_enabled_and_held_recordings_merge_and_release_cleanly() {
    assert!(parse_hold_enabled(None, true));
    assert!(parse_hold_enabled(Some("1"), true));
    assert!(!parse_hold_enabled(Some("0"), true));
    assert!(!parse_hold_enabled(Some("1"), false));

    let make_held = |words: usize| {
        let r = Arc::new(Recording::new(0));
        let mut chunk = vec![0u64; words.max(1)];
        chunk[0] = super::super::CLOSE;
        let mut inner = held(&r.inner);
        inner.chunks.push_back(chunk);
        inner.held_for_carrier = true;
        r.held_atomic.store(true, Release);
        drop(inner);
        r.queued_words.store(words.max(1), Relaxed);
        r.handed.store(1, Relaxed);
        r
    };

    let mut queue = scheduler19::Ready::new();
    let h0 = make_held(64);
    let h1 = make_held(96);
    let recs = vec![h0.clone(), h1.clone()];
    let meta = vec![cand(0, 64, false, true), cand(0, 96, false, true)];
    absorb_runs(&mut queue, &recs, &meta);

    // Held head merged held tail and moved into READY with combined weight.
    assert!(!h0.carried.load(Acquire));
    assert!(h1.carried.load(Acquire));
    assert!(!h0.held_atomic.load(Acquire));
    assert!(!h1.held_atomic.load(Acquire));
    assert!(h0.ready_position.queued());
    assert_eq!(h0.queued_words.load(Relaxed), 160);
    assert_eq!(held(&h0.inner).carrier_tail.len(), 1);

    // A standalone held recording can always be claimed synchronously (deadlock-free).
    let lone = make_held(32);
    assert!(lone.claim());
    assert!(!lone.held_atomic.load(Acquire));
    assert!(!lone.claim());
}

#[test]
fn absorb_runs_skips_running_and_value_order_barriers() {
    let mut queue = scheduler19::Ready::new();
    let r0 = sealed_rec(0, 50);
    let r1 = sealed_rec(0, 60);
    let r2 = sealed_rec(0, 70);
    let r3 = sealed_rec(0, 80);
    held(&r1.inner).running = true;
    for r in [&r0, &r1, &r2, &r3] {
        queue.enqueue(r.clone());
    }
    let recs = vec![r0.clone(), r1.clone(), r2.clone(), r3.clone()];
    let meta = vec![
        cand(0, 50, false, true),
        cand(0, 60, false, true),
        cand(0, 70, true, true), // value_order
        cand(0, 80, false, true),
    ];
    absorb_runs(&mut queue, &recs, &meta);
    assert!(!r0.carried.load(Acquire));
    assert!(!r1.carried.load(Acquire));
    assert!(!r2.carried.load(Acquire));
    assert!(!r3.carried.load(Acquire));
    assert!(held(&r0.inner).carrier_tail.is_empty());
}

#[test]
#[ignore = "standalone D3D12, LARP_DEFER_LISTS=1 LARP_SUBMIT_AHEAD=1 LARP_THIN_SUBMIT_AHEAD=1 LARP_CARRIERS=1"]
fn carriers_match_separate_lists_on_gpu() {
    use super::super::ahead_device_test;
    use crate::hostmem::Pool as MemoryPool;
    use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

    let host = crate::host::host().unwrap();
    assert!(enabled(), "LARP_CARRIERS=1 must be enabled for this hardware test");
    let count = 24usize;
    let words: Vec<u32> = (0..count as u32).map(|i| (i.wrapping_mul(0x9e37_79b1)) ^ 0x51a7_c0de).collect();
    let bytes = (words.len() * 4) as u64;
    let (src, ptr) = host.upload_buffer(MemoryPool::Bind, bytes).unwrap();
    let dst: ID3D12Resource = host.read_back_buffer(MemoryPool::Bind, bytes).unwrap();
    // SAFETY: mapped upload buffer covers `bytes`.
    unsafe { std::ptr::copy_nonoverlapping(words.as_ptr().cast::<u8>(), ptr, bytes as usize) };
    let _ = ahead_device_test::set_resources(src, dst.clone());

    let mut fronts: Vec<_> = (0..count)
        .map(|_| crate::list::boxed(0, std::ptr::null(), crate::list::Made::Front))
        .collect();
    let ptrs: Vec<_> = fronts
        .iter_mut()
        .map(|b| std::ptr::from_mut(&mut **b).cast_const().cast())
        .collect();

    // Hold workers briefly behind OPEN=false so the entire submission is eligible for carrier merging.
    ahead_device_test::set_open(false);
    let before_host = HOST_LISTS.load(Relaxed);
    let before_merged = MERGED_SEGS.load(Relaxed);
    for (i, &p) in ptrs.iter().enumerate() {
        let f = front(p);
        f.begin(0, std::ptr::null());
        // Include an empty state-only segment inside the chain to prove boundary safety.
        if i != 5 && i != 13 {
            f.put(ahead_device_test::COPY, &[(i * 4) as u64]);
        }
        f.close();
    }
    let batch: AheadRecordings = defer_submission(&ptrs).expect("carrier submission deferred");
    let merged = MERGED_SEGS.load(Relaxed) - before_merged;
    let host_sent = HOST_LISTS.load(Relaxed) - before_host;
    assert!(merged > 0, "expected SandyCarriers to merge segments (merged={merged}, host_sent={host_sent})");
    assert!(host_sent < count as u64, "expected fewer host lists than title lists");

    // Verify detached slice count matches host_sent, and GPU executes every copied word accurately.
    ahead_device_test::set_open(true);
    let mut detached_count = 0usize;
    submitahead::push_call(move || {
        let (taken, order) = batch.detach(|backs| {
            detached_count = backs.len();
            assert_eq!(detached_count as u64, host_sent);
            crate::list::detach(backs)
        });
        crate::host::host().unwrap().execute_late(taken, order, 0, [0; 2]);
    });
    submitahead::drain(submitahead::Drain::Present);
    crate::host::settle_for_fence();
    drop(fronts);
    assert_eq!(AHEAD_PINNED.load(Relaxed), 0);

    // SAFETY: GPU completed writing to `dst`.
    unsafe {
        host.device.GetDeviceRemovedReason().unwrap();
        let mut mapped = std::ptr::null_mut();
        dst.Map(0, None, Some(&mut mapped)).unwrap();
        let out = std::slice::from_raw_parts(mapped.cast::<u32>(), words.len());
        for i in 0..count {
            let expected = if i == 5 || i == 13 { 0 } else { words[i] };
            assert_eq!(out[i], expected, "mismatch at segment {i}");
        }
        dst.Unmap(0, None);
    }
    ahead_device_test::clear_resources();
    let _ = AtomicBool::new(false);
}

use super::*;

fn rec(words: usize) -> Arc<Recording> {
    let r = Arc::new(Recording::new(0));
    r.queued_words.store(words, Relaxed);
    r
}

fn check(q: &Index) {
    for (i, node) in q.nodes.iter().enumerate() {
        assert_eq!(q.position(&node.recording), Some(i));
        assert_eq!(node.key, Priority::read(&node.recording, node.key.age.0));
        if i > 0 {
            assert!(q.nodes[(i - 1) / 2].key >= node.key);
        }
    }
}

#[test]
fn urgent_precedes_deadline_then_work_then_age() {
    let mut q = Index::new();
    let r = [rec(5000), rec(5), rec(5), rec(7), rec(1), rec(1)];
    for item in &r {
        q.enqueue(item.clone());
    }
    for (i, seq) in [(1, 4), (2, 4), (3, 4), (4, 3)] {
        r[i].submit_seq.store(seq, Release);
        assert!(q.refresh(&r[i]));
        check(&q);
    }
    r[5].urgent.store(true, Release);
    q.refresh(&r[5]);
    for i in [5, 4, 3, 1, 2, 0] {
        assert!(Arc::ptr_eq(&q.take(0), &r[i]));
        assert!(!r[i].ready_position.queued());
        check(&q);
    }
}

#[test]
fn batch_claim_ignores_foreign_urgent_work_and_duplicates() {
    let mut q = Ready::new();
    let a = rec(0);
    let b = rec(42);
    let other = rec(100);
    other.urgent.store(true, Release);
    for r in [&a, &other, &b] {
        q.index.enqueue(r.clone());
    }
    let batch = [a.clone(), b.clone(), b.clone()];
    assert!(Arc::ptr_eq(&q.batch(&batch, true).unwrap(), &b));
    assert!(Arc::ptr_eq(&q.batch(&batch, false).unwrap(), &a));
    assert!(q.batch(&batch, false).is_none());
    assert!(Arc::ptr_eq(&q.index.take(0), &other));
}

#[test]
fn promotion_while_in_flight_survives_requeue() {
    let mut q = Ready::new();
    let r = rec(1);
    assert!(q.batch(std::slice::from_ref(&r), true).is_none());
    q.index.enqueue(rec(1000));
    q.index.enqueue(r.clone());
    let taken = q.next(2).unwrap();
    assert!(!taken.2);
    assert!(Arc::ptr_eq(&taken.0, &r));
    assert!(!q.index.refresh(&r));
    q.index.enqueue(r.clone());
    assert!(Arc::ptr_eq(&q.index.take(0), &r));
}

#[test]
fn priority_repair_when_weight_changes_in_both_directions() {
    let mut q = Index::new();
    let items: Vec<_> = (1..=100).map(rec).collect();
    for r in &items {
        q.enqueue(r.clone());
    }
    for (i, r) in items.iter().enumerate() {
        r.queued_words.store(200 - i, Relaxed);
        q.refresh(r);
        check(&q);
        r.queued_words.store(0, Relaxed);
        q.refresh(r);
        check(&q);
    }
    for r in items {
        assert!(Arc::ptr_eq(&q.take(0), &r));
    }
}

#[test]
fn stale_position_never_selects_an_unrelated_recording() {
    let a = rec(5);
    let b = rec(7);
    let mut q = Index::new();
    q.enqueue(a.clone());
    b.ready_position.set(0);
    assert_eq!(q.position(&b), None);
    assert!(!q.refresh(&b));
    b.ready_position.set(999);
    assert_eq!(q.position(&b), None);
    assert!(Arc::ptr_eq(&q.take(0), &a));
}

#[test]
fn workload_matches_stable_full_scan_across_twenty_thousand_edits() {
    let mut seed = 0x4517a57u64;
    let mut random = || {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        (seed >> 32) as usize
    };
    let mut q = Index::new();
    let mut oracle: Vec<Arc<Recording>> = Vec::new();
    for _ in 0..20_000 {
        let op = random() % 8;
        if oracle.is_empty() || (op < 3 && oracle.len() < 192) {
            let r = rec(random() % 16);
            q.enqueue(r.clone());
            oracle.push(r);
        } else {
            let k = random() % oracle.len();
            match op {
                3 => {
                    let slot = q.position(&oracle[k]).unwrap();
                    assert!(Arc::ptr_eq(&q.take(slot), &oracle.remove(k)));
                }
                4..=6 => {
                    let r = &oracle[k];
                    match op {
                        4 => {
                            r.submit_seq.fetch_min((random() % 17) as u64, Release);
                        }
                        5 => r.urgent.store(true, Release),
                        _ => r.queued_words.store(random() % 32, Relaxed),
                    }
                    q.refresh(r);
                }
                _ => {
                    let winner = oracle
                        .iter()
                        .enumerate()
                        .max_by_key(|(i, r)| {
                            (
                                r.urgent.load(Relaxed),
                                Reverse(r.submit_seq.load(Relaxed)),
                                r.queued_words.load(Relaxed),
                                Reverse(*i),
                            )
                        })
                        .unwrap()
                        .0;
                    assert!(Arc::ptr_eq(&q.take(0), &oracle.remove(winner)));
                }
            }
        }
        check(&q);
        assert_eq!(oracle.len(), q.nodes.len());
    }
}

#[test]
fn six_workers_and_submitter_claim_each_recording_once() {
    let mut q = Index::new();
    let records: Vec<_> = (0..512).map(rec).collect();
    for r in &records {
        r.urgent.store(true, Release);
        q.enqueue(r.clone());
    }
    let queue = std::sync::Mutex::new(q);
    let seen: Vec<_> = (0..512).map(|_| AtomicUsize::new(0)).collect();
    let start = std::sync::Barrier::new(7);
    std::thread::scope(|scope| {
        for id in 0..7 {
            let (queue, seen, records, start) = (&queue, &seen, &records, &start);
            scope.spawn(move || {
                start.wait();
                loop {
                    let item = {
                        let mut guard = queue.lock().unwrap();
                        if guard.nodes.is_empty() {
                            break;
                        }
                        if id == 6 {
                            guard.claim_batch(records).unwrap()
                        } else {
                            guard.take(0)
                        }
                    };
                    let key = item.queued_words.load(Relaxed);
                    assert_eq!(seen[key].fetch_add(1, Relaxed), 0);
                }
            });
        }
    });
    assert!(seen.iter().all(|n| n.load(Relaxed) == 1));
    assert!(records.iter().all(|r| !r.ready_position.queued()));
}

#[test]
fn limits_only_speculation_and_releases_slots() {
    let mut q = Ready::new();
    q.sample(96., 97., false, false);
    assert_eq!(q.pressure.limit(6), 5); // Hybrid 25: non-audio peak steps smoothly 0 -> 1
    q.sample(96., 97., false, false);
    assert_eq!(q.pressure.limit(6), 4); // sustained peak reaches reduction = 2
    let r = rec(1);
    q.index.enqueue(r.clone());
    for i in 2..10 {
        q.index.enqueue(rec(i));
    }
    for _ in 0..4 {
        assert!(q.next(6).unwrap().2);
    }
    assert!(q.next(6).is_none());
    r.submit_seq.store(0, Release);
    q.refresh(&r);
    assert!(!q.next(6).unwrap().2);
    q.finish(false);
    assert!(q.next(6).is_none());
    q.finish(true);
    assert!(q.next(6).unwrap().2);
    assert_eq!(q.pressure.limit(1), 1);
    assert_eq!(q.pressure.limit(2), 1);
    let (stats, _) = q.report();
    assert_eq!(stats.throttled, 2);
    assert_eq!(stats.submitted, 1);
    assert_eq!(q.report().0.submitted, 0);
}

#[test]
fn cool_down_requires_three_consecutive_low_samples_per_step() {
    let mut p = Pressure::new();
    p.update(90., 91., false);
    assert_eq!(p.limit(6), 6);
    p.update(90., 91., false);
    assert_eq!(p.limit(6), 5);
    p.update(70., 96., false);
    assert_eq!(p.limit(6), 4);
    for _ in 0..2 {
        p.update(60., 70., false);
    }
    p.update(f64::NAN, 70., false);
    p.update(70., 70., false);
    assert_eq!(p.limit(6), 4);
    for _ in 0..5 {
        p.update(70., 70., false);
    }
    assert_eq!(p.limit(6), 6);
}

#[test]
fn audio_overrun_holds_back_speculation_even_on_idle_cpu() {
    let mut p = Pressure::new();
    p.update(20., 40., true);
    for _ in 0..5 {
        p.update(20., 40., false);
        assert_eq!(p.limit(6), 4);
    }
    p.update(20., 40., false);
    assert_eq!(p.limit(6), 5);
}

#[test]
fn scratch_reentrant_use_keeps_outer_storage_and_releases_arcs() {
    let mut outer = Scratch::get();
    let r = rec(0);
    outer.pending.push(r.clone());
    outer.backs.push(std::ptr::null());
    let inner = Scratch::get();
    assert!(inner.pending.is_empty() && inner.backs.is_empty());
    inner.recycle();
    assert_eq!(Arc::strong_count(&r), 2);
    outer.recycle();
    assert_eq!(Arc::strong_count(&r), 1);
    let next = Scratch::get();
    assert!(next.pending.is_empty() && next.backs.is_empty());
}

#[test]
fn config_respects_explicit_legacy_and_diagnostic_modes() {
    assert_eq!(Mode::parse(None, true, false, false), Mode::Adaptive);
    assert_eq!(Mode::parse(None, true, false, true), Mode::Audio);
    assert_eq!(Mode::parse(Some("audio"), true, false, false), Mode::Audio);
    assert_eq!(Mode::parse(Some("adaptive"), true, false, true), Mode::Adaptive);
    assert_eq!(Mode::parse(Some("index"), true, false, true), Mode::Indexed);
    assert_eq!(Mode::parse(Some("0"), true, false, true), Mode::Legacy);
    assert_eq!(Mode::parse(None, false, false, true), Mode::Legacy);
    assert_eq!(Mode::parse(None, true, true, true), Mode::Legacy);
}

#[test]
fn audio_mode_keeps_full_workers_until_real_audio_pressure() {
    let mut p = Pressure::new();
    for _ in 0..10 {
        p.update_mode(95.0, 97.5, false, true);
        assert_eq!(p.limit(8), 8, "healthy audio must never throttle Thin workers at 95-97.5% CPU");
    }
    // Real audio overrun still drops immediately to reduction = 2.
    p.update_mode(60.0, 70.0, true, true);
    assert_eq!(p.limit(8), 6);
    for _ in 0..4 {
        p.update_mode(60.0, 70.0, false, true);
    }
    assert_eq!(p.limit(8), 8, "recovers immediately once audio hold expires");
}

#[test]
fn sealed_batch_skips_completed_work_and_does_not_leak_waiters() {
    let r = rec(0);
    r.mark_empty_done();
    let mut batch = vec![r.clone()];
    let mut stats = Breakdown::default();
    finish_sealed(&mut batch, &mut stats);
    assert!(batch.is_empty());
    assert_eq!(stats.waits, 0);
    assert_eq!(r.waiters.load(Acquire), 0);
}

#[test]
fn sealed_batch_waits_for_close_even_after_a_partial_wake() {
    let a = rec(0);
    let b = rec(0);
    std::thread::scope(|scope| {
        let handle = scope.spawn(|| {
            let mut batch = vec![a.clone(), b.clone()];
            let mut stats = Breakdown::default();
            finish_sealed(&mut batch, &mut stats);
            assert!(batch.is_empty());
            assert!(a.done() && b.done());
            assert_eq!(stats.waits, 1);
            assert_eq!(stats.timeouts, 0);
        });
        let start = Instant::now();
        while a.waiters.load(Acquire) == 0 && start.elapsed() < Duration::from_secs(5) {
            std::thread::yield_now();
        }
        let registered = a.waiters.load(Acquire);
        b.mark_empty_done();
        a.moved.notify_all();
        std::thread::sleep(Duration::from_millis(4));
        let early = handle.is_finished();
        a.mark_empty_done();
        handle.join().unwrap();
        assert!(!early);
        assert_eq!(registered, 1);
    });
    assert_eq!(a.waiters.load(Acquire), 0);
}

#[test]
fn completion_racing_registration_does_not_miss_close() {
    for _ in 0..128 {
        let r = rec(0);
        std::thread::scope(|scope| {
            scope.spawn(|| r.mark_empty_done());
            wait_closed(&r, &mut Breakdown::default());
        });
        assert!(r.done());
        assert_eq!(r.waiters.load(Acquire), 0);
    }
}

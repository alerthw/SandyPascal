use super::*;

const NAME: Name = Name {
    path: 3,
    index: 2,
    first: 0,
};

const KEY: [u32; 14] = [3, 0, 0, 0, 64, 0, 64, 0x10001, 28, 1, 0, 1, 0, 0];

/// A handle that shows `source`.
fn shows(source: &Arc<Hosted>, shape: &Arc<Shape>, loaded: bool) -> Record {
    Record {
        range: Range {
            kind: Kind::Whole,
            texinfo: 0,
            class: 0,
            desc: KEY,
            first: 0,
            size: 16384,
            cpu_read: false,
            shifted: false,
            content: None,
        },
        key: KEY,
        shown: Some((0, shape.clone(), source.clone())),
        shown_name: (!loaded).then_some(NAME),
        shown_whole: true,
        shown_hashes: None,
        target: 0,
        changes: VecDeque::new(),
        next_change: 0,
        cpu_slices: BTreeMap::new(),
        cpu_image: None,
        loaded: loaded.then(|| {
            Box::new(Loading {
                field: true,
                told: true,
                objects: 0,
                row_prefix: None,
                row_epoch: 0,
                readback: Readback::Card(source.clone(), None),
                landing: None,
            })
        }),
    }
}

fn fixture(aliases: usize, loaded: bool) -> (Mips, Arc<Hosted>, Vec<u64>) {
    let mut m = Mips::default();
    let shape = crate::texevents::handle_shape(&KEY, 0).unwrap();
    let source = Hosted::for_compaction_test(7);
    source.set_sent(1);
    let handles = (0..aliases).map(|_| insert(&mut m, shows(&source, &shape, loaded))).collect();
    if !loaded {
        assert!(m.store.enter(NAME, KEY, &source, None));
        m.store.by_name.get_mut(&NAME).unwrap().users = aliases as u32;
    }
    (m, source, handles)
}

fn plan(m: Mips) -> (Mips, Placement) {
    let lock = RwLock::new(Some(m));
    let order = candidates(&lock, &[7], Caller::Worker).unwrap();
    let mut batch = place(order, |_| {
        assert!(
            lock.try_write().is_ok(),
            "placement must not hold the handles lock"
        );
        Attempt::Placed(Hosted::for_compaction_test(9), 3, 65_536)
    });
    assert_eq!(batch.len(), 1);
    (lock.into_inner().unwrap().unwrap(), batch.pop().unwrap())
}

#[test]
fn shared_texture_has_one_copy_and_switches_every_handle_and_store_together() {
    let (m, old, handles) = fixture(3, false);
    let (mut m, p) = plan(m);
    assert!(still_movable(&mut m, &p.source));
    let mut seen = Vec::new();
    publish(&mut m, &p, |handle, _, _, _, new, ops| {
        assert!(Arc::ptr_eq(&new, &p.destination));
        if seen.is_empty() {
            let [
                Op::Copy {
                    from,
                    into,
                    subresources,
                },
            ] = ops.as_slice()
            else {
                panic!("one copy")
            };
            assert!(Arc::ptr_eq(from, &old) && Arc::ptr_eq(into, &new));
            assert_eq!(subresources, &[(0, 0), (1, 1), (2, 2)]);
        } else {
            assert!(ops.is_empty());
        }
        seen.push(handle);
    });
    assert_eq!(seen, handles);
    for handle in handles {
        let shown = record(&mut m, handle).unwrap().shown.as_ref().unwrap();
        assert!(Arc::ptr_eq(&shown.2, &p.destination));
    }
    assert!(Arc::ptr_eq(&m.store.by_name[&NAME].hosted, &p.destination));
    assert!(!still_movable(&mut m, &p.source));
}

#[test]
fn stale_group_is_abandoned_if_one_alias_or_store_user_changes() {
    for race in 0..7 {
        let (m, _, handles) = fixture(2, false);
        let (mut m, p) = plan(m);
        let last = record(&mut m, handles[1]).unwrap();
        match race {
            0 => m.slots[1].generation += 1,
            1 => last.shown = None,
            2 => last.shown.as_mut().unwrap().2 = Hosted::for_compaction_test(7),
            3 => last.next_change += 1,
            4 => last.shown_name = None,
            5 => m.store.by_name.get_mut(&NAME).unwrap().users += 1,
            _ => m.store.by_name.get_mut(&NAME).unwrap().hosted = Hosted::for_compaction_test(7),
        }
        assert!(!still_movable(&mut m, &p.source), "race {race}");
    }
}

#[test]
fn loaded_handle_rejects_transient_objects_unfinished_uploads_and_old_readback_sources() {
    for race in 0..5 {
        let (m, _, handles) = fixture(1, true);
        let (mut m, p) = plan(m);
        assert!(still_movable(&mut m, &p.source));
        let l = record(&mut m, handles[0]).unwrap().loaded.as_mut().unwrap();
        match race {
            0 => l.objects = 1,
            1 => l.invalidate_rows(),
            2 => l.landing = Some(Arc::new(Landing::default())),
            3 => l.readback = Readback::Unavailable,
            _ => l.readback = Readback::Card(Hosted::for_compaction_test(7), None),
        }
        assert!(!still_movable(&mut m, &p.source), "race {race}");
    }
}

#[test]
fn blocked_driver_does_not_hold_handles_and_split_drain_can_retry_a_busy_batch() {
    let (m, old, handles) = fixture(1, true);
    let lock = RwLock::new(Some(m));
    let ready = Mutex::new(Vec::new());
    let (started, wait) = mpsc::channel();
    let (resume, blocked) = mpsc::channel();
    std::thread::scope(|s| {
        let lock = &lock;
        let ready = &ready;
        let worker = s.spawn(move || {
            let order = candidates(lock, &[7], Caller::Worker).unwrap();
            let batch = place(order, |_| {
                started.send(()).unwrap();
                blocked.recv().unwrap();
                Attempt::Placed(Hosted::for_compaction_test(9), 1, 65536)
            });
            *ready.lock().unwrap() = batch;
        });
        wait.recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        let guard = lock.try_write();
        resume.send(()).unwrap();
        let mut guard = guard.expect("storage worker must be able to change the source");
        record(guard.as_mut().unwrap(), handles[0])
            .unwrap()
            .loaded
            .as_mut()
            .unwrap()
            .objects = 1;
        worker.join().unwrap();
        assert!(!publish_ready(ready, lock));
        assert_eq!(ready.lock().unwrap().len(), 1);
        drop(guard);
        assert!(publish_ready(ready, lock));
    });
    assert!(ready.into_inner().unwrap().is_empty());
    let mut m = lock.into_inner().unwrap().unwrap();
    let r = record(&mut m, handles[0]).unwrap();
    assert!(Arc::ptr_eq(&r.shown.as_ref().unwrap().2, &old));
    assert!(r.loaded.as_ref().unwrap().readback.on_card(&old));
}

#[test]
fn worker_completes_its_scan_after_contention_while_submission_skips_it() {
    let (m, _, _) = fixture(1, true);
    let lock = RwLock::new(Some(m));
    let guard = lock.write().unwrap();
    std::thread::scope(|s| {
        let (signal, started) = mpsc::channel();
        let lock = &lock;
        let scan = s.spawn(move || {
            assert!(candidates(lock, &[7], Caller::Submission).is_none());
            signal.send(()).unwrap();
            candidates(lock, &[7], Caller::Worker).unwrap()
        });
        started
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        drop(guard);
        assert_eq!(scan.join().unwrap().len(), 1);
    });
}

#[test]
fn calm_compaction_slices_and_submission_deadline_bound_work_and_allow_concurrent_readers() {
    let (m, _, _) = fixture(1, true);
    let lock = RwLock::new(Some(m));
    // A concurrent reader (e.g. view_of or dstorage destination lookup) must
    // not block candidates() when no kept textures need dropping.
    let reader = lock.read().unwrap();
    let order = candidates(&lock, &[7], Caller::Submission).expect("shared read scan");
    assert_eq!(order.len(), 1);
    drop(reader);

    let calm = Limits::for_pass(Caller::Worker, Pressure::default());
    assert_eq!(calm.max_textures, COMPACT_CALM_TEXTURES);
    assert_eq!(calm.max_bytes, COMPACT_CALM_BYTES);
    assert!(calm.deadline.is_none());

    let pressure = Limits::for_pass(
        Caller::Submission,
        Pressure {
            level: 1,
            over_target: false,
            at_budget: false,
        },
    );
    assert_eq!(pressure.max_textures, COMPACT_MOST_TEXTURES);
    assert_eq!(pressure.max_bytes, COMPACT_MOST_BYTES);
    assert!(pressure.deadline.is_some());

    // An already-expired deadline stops after at most one placement so a sync
    // pass cannot stall the submission thread across dozens of relocations.
    let many: Vec<Group> = (0..20)
        .map(|_| Group {
            rank: 0,
            hosted: Hosted::for_compaction_test(7),
            name: None,
            handles: Vec::new(),
        })
        .collect();
    let expired = Limits {
        max_textures: COMPACT_MOST_TEXTURES,
        max_bytes: COMPACT_MOST_BYTES,
        deadline: Some(std::time::Instant::now() - std::time::Duration::from_millis(1)),
    };
    let placed = place_limited(many, expired, |_| {
        Attempt::Placed(Hosted::for_compaction_test(9), 1, 4096)
    });
    assert_eq!(placed.len(), 1);
}

#[test]
fn per_look_limits_include_abandoned_placements_but_exclude_unsupported_formats() {
    let order = || {
        (0..100)
            .map(|_| Group {
                rank: 0,
                hosted: Hosted::for_compaction_test(7),
                name: None,
                handles: Vec::new(),
            })
            .collect()
    };
    let allocate = |bytes| Attempt::Placed(Hosted::for_compaction_test(9), 1, bytes);
    assert_eq!(place(order(), |_| allocate(1)).len(), COMPACT_MOST_TEXTURES);
    assert_eq!(place(order(), |_| allocate(20 << 20)).len(), 1);
    assert!(place(order(), |_| allocate(COMPACT_MOST_BYTES + 1)).is_empty());
    assert_eq!(
        place(order(), |_| allocate(COMPACT_MOST_BYTES / 2)).len(),
        2
    );
    let mut tries = 0;
    assert!(
        place(order(), |_| {
            tries += 1;
            if tries <= 6 {
                Attempt::Skip
            } else {
                Attempt::Refused
            }
        })
        .is_empty()
    );
    assert_eq!(tries, 6 + COMPACT_MOST_REFUSED);
}

/// A table of `handles`, each with a texture of its own, in heaps 0 to 127.
fn many(handles: usize) -> Mips {
    let mut m = Mips::default();
    let shape = crate::texevents::handle_shape(&KEY, 0).unwrap();
    for i in 0..handles {
        let source = Hosted::for_compaction_test(i as u64 * 37 % 128);
        source.set_sent(1);
        insert(&mut m, shows(&source, &shape, true));
    }
    m
}

#[test]
fn a_walk_in_pieces_finds_what_a_whole_one_does() {
    // (A piece ends at a look at the clock: at none, at the last, behind it.)
    for (handles, gaps) in [(0, 0), (1, 0), (LOOK, 0), (3 * LOOK, 2), (3 * LOOK + 5, 3)] {
        let lock = RwLock::new(Some(many(handles)));
        let sparse: Vec<u64> = (0..64).rev().collect();
        let found = |piece| {
            let mut times = 0;
            let groups = walk(&lock, &sparse, Caller::Submission, piece, || {
                assert!(lock.try_write().is_ok(), "nobody has the table between two pieces");
                times += 1;
            });
            let groups = groups.unwrap().iter().map(|g| (g.rank, g.hosted.heap(), g.handles[0].handle)).collect::<Vec<_>>();
            (groups, times)
        };
        let (whole, none) = found(None);
        assert_eq!((whole.len(), none), ((0..handles).filter(|i| i * 37 % 128 < 64).count(), 0));
        assert_eq!(found(Some(std::time::Duration::ZERO)), (whole, gaps));
    }
    assert!(walk(&RwLock::new(None), &[7], Caller::Submission, None, || ()).is_none());
}

#[test]
fn what_changes_between_two_pieces_is_found_out() {
    let sparse: Vec<u64> = (0..128).collect();
    // A handle goes and another shows its texture in its place: one the walk
    // is past, and one it comes to.
    let lock = RwLock::new(Some(many(3 * LOOK)));
    let (past, ahead) = (5, 2 * LOOK + 5);
    let mut first = true;
    let groups = walk(&lock, &sparse, Caller::Submission, Some(std::time::Duration::ZERO), || {
        if std::mem::take(&mut first) {
            let mut guard = lock.write().unwrap();
            for at in [past, ahead] {
                guard.as_mut().unwrap().slots[at].generation += 1;
            }
        }
    });
    let mut m = lock.into_inner().unwrap().unwrap();
    let groups = groups.unwrap();
    assert_eq!(groups.len(), 3 * LOOK);
    let stale: Vec<_> = groups.iter().filter(|g| !still_movable(&mut m, g)).map(|g| g.handles[0].handle).collect();
    assert_eq!(stale, [handle_of(past as u32, 1)]);

    // One more handle shows a shared texture, in a place the walk is past.
    let (mut m, source, handles) = fixture(2 * LOOK, false);
    let r = m.slots[past].record.take().unwrap();
    m.store.by_name.get_mut(&NAME).unwrap().users -= 1;
    let lock = RwLock::new(Some(m));
    let look = |more: bool| {
        let mut r = more.then(|| shows(&source, &r.shown.as_ref().unwrap().1, false));
        walk(&lock, &[7], Caller::Submission, Some(std::time::Duration::ZERO), || {
            if let Some(r) = r.take() {
                let mut guard = lock.write().unwrap();
                let m = guard.as_mut().unwrap();
                m.slots[past].record = Some(r);
                m.store.by_name.get_mut(&NAME).unwrap().users += 1;
            }
        })
        .unwrap()
    };
    assert_eq!(look(false)[0].handles.len(), handles.len() - 1);
    assert!(look(true).is_empty());
    assert_eq!(look(false)[0].handles.len(), handles.len());
}

#[test]
fn what_the_worker_waits_for_the_table_is_not_its_time_with_it() {
    let took = std::time::Duration::from_millis(20);
    let mut stretch = Some(Stretch { began: Instant::now(), _lent: None });
    let began = stretch.as_ref().unwrap().began;
    Stretch::behind(&mut stretch, || std::thread::sleep(took));
    assert!(stretch.as_ref().unwrap().began >= began + took);
    assert_eq!(Stretch::behind(&mut None, || 7), 7);
}

/// By hand: how long others stand at the table while the worker walks over it,
/// beside a program that fills the processors, with the switch off and on.
#[test]
#[ignore = "fills the processors for 20 seconds"]
fn nobody_stands_behind_the_walk_on_full_processors() {
    use std::time::Duration;
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority};
    let work = |time: Duration| {
        let began = Instant::now();
        while began.elapsed() < time {
            std::hint::spin_loop();
        }
    };
    let priority = |level: i32| assert_ne!(unsafe { SetThreadPriority(GetCurrentThread(), level) }, 0);
    let handles = std::env::var("LARP_TEST_HANDLES").ok().and_then(|n| n.parse().ok()).unwrap_or(8000);
    let lock = RwLock::new(Some(many(handles)));
    let sparse: Vec<u64> = (0..64).collect();
    for on in [false, true, false, true] {
        crate::live::set(Live::Locks, on);
        let stop = AtomicBool::new(false);
        let (mut waits, mut walks) = std::thread::scope(|s| {
            for i in 0..14 {
                let (stop, work) = (&stop, &work);
                s.spawn(move || {
                    priority(i % 2);
                    while !stop.load(Relaxed) {
                        work(Duration::from_micros(1500));
                        std::thread::sleep(Duration::from_micros(200));
                    }
                });
            }
            let others: Vec<_> = (0..4)
                .map(|_| {
                    s.spawn(|| {
                        priority(1);
                        let mut waits = Vec::new();
                        while !stop.load(Relaxed) {
                            std::thread::sleep(Duration::from_millis(1));
                            let began = Instant::now();
                            drop(table::write(&lock));
                            waits.push(began.elapsed());
                        }
                        waits
                    })
                })
                .collect();
            let walker = s.spawn(|| {
                priority(OWN);
                let mut walks = Vec::new();
                while !stop.load(Relaxed) {
                    std::thread::sleep(Duration::from_millis(45));
                    let began = Instant::now();
                    assert!(!candidates(&lock, &sparse, Caller::Worker).unwrap().is_empty());
                    walks.push(began.elapsed());
                }
                walks
            });
            std::thread::sleep(Duration::from_secs(5));
            stop.store(true, Relaxed);
            let waits: Vec<_> = others.into_iter().flat_map(|t| t.join().unwrap()).collect();
            (waits, walker.join().unwrap())
        });
        waits.sort_unstable();
        walks.sort_unstable();
        let at = |v: &[Duration], share: f64| v[((v.len() - 1) as f64 * share) as usize];
        eprintln!(
            "locks={}: {} waits: middle {:?}, 99 % {:?}, 99.9 % {:?}, longest {:?}, together {:?}; {} walks: middle {:?}, longest {:?}",
            on as u8,
            waits.len(),
            at(&waits, 0.5),
            at(&waits, 0.99),
            at(&waits, 0.999),
            at(&waits, 1.0),
            waits.iter().sum::<Duration>(),
            walks.len(),
            at(&walks, 0.5),
            at(&walks, 1.0),
        );
    }
}

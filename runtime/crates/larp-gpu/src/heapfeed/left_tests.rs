//! What a take leaves behind ([`leaves_unfinished`]), on plain memory: the
//! shards, the numbers and the take are the real ones, the card is a slice
//! that gets the copies in the order [`send`] hands them over.

use std::collections::BTreeMap;
use std::sync::mpsc::channel;
use std::time::Duration;

use super::*;
use crate::staging::Made;

/// These tests' takes and announcements count in [`GENERATION`], as those of
/// one test of `super::tests` do: one at a time.
pub(super) static GENERATIONS: Mutex<()> = Mutex::new(());

fn alone() -> std::sync::MutexGuard<'static, ()> {
    GENERATIONS.lock().unwrap_or_else(|e| e.into_inner())
}

const NOWHERE: &dyn Fn(usize, usize) -> bool = &|_, _| false;

/// The title's side: its memory from `start` on, and the feed's shards.
struct Feeding {
    start: usize,
    shards: Shards,
    /// The upload memory given out, by its address, until its copy has run.
    uploads: Mutex<BTreeMap<usize, Vec<u8>>>,
}

impl Feeding {
    fn new(start: usize) -> Feeding {
        Feeding { start, shards: std::array::from_fn(|_| Mutex::new(Shard::new())), uploads: Mutex::default() }
    }

    /// Bytes `[from, to)` of the heap announced through shard `index` as a
    /// large write, not taken yet.
    fn begin(&self, index: usize, (from, to): (usize, usize)) -> Pending {
        let mut upload = vec![0u8; to - from];
        let mut made = Some(Made::plain(&mut upload));
        self.uploads.lock().unwrap().insert(upload.as_ptr() as usize, upload);
        let mut shard = self.shards[index].lock().unwrap();
        let staged = shard.stage(index, self.start, self.start + from, to - from, Event::WriteBack, &mut made);
        staged.ok().expect("there was upload memory")
    }

    /// An announcement as [`written`] makes it: over when it returns.
    fn announce(&self, index: usize, (from, to): (usize, usize)) {
        let small = to - from <= SMALL_MAX && {
            let mut shard = self.shards[index].lock().unwrap();
            shard.snapshot(index, self.start, self.start + from, to - from, Event::WriteBack)
        };
        if !small {
            self.begin(index, (from, to)).take();
        }
    }
}

/// The submitting thread's side, and the card.
struct Submitting {
    sc: SubmitCoalescer,
    number: u64,
    card: Vec<u8>,
    /// How many copies of the last take no longer went up, their upload memory
    /// kept until its waits were over.
    unused: usize,
}

impl Submitting {
    fn new(heap: usize) -> Submitting {
        Submitting { sc: SubmitCoalescer::new(), number: 0, card: vec![0; heap], unused: 0 }
    }

    /// One take in the steps of [`send`], its copies then run on the card.
    /// Returns whether it waited for its whole generation.
    fn take(&mut self, feed: &Feeding, leave: bool, written: &dyn Fn(usize, usize) -> bool) -> bool {
        self.number += 1;
        let (mut queued, mut again) = (Vec::new(), Vec::new());
        let (generation, ..) = take_all(&feed.shards, self.number, &mut queued, &mut self.sc, leave);
        let awaited = self.sc.take_written(&feed.shards, self.number, feed.start, written);
        let unused = self.sc.settle_left(&mut queued, feed.start, &mut again);
        if let Some(generation) = generation {
            writers_done(generation);
        }
        for (taking, number) in awaited {
            taking.wait(number);
        }
        self.unused = unused.len();
        for (dst, at, len) in again {
            take(feed.start + at as usize, dst as *mut u8, len);
        }
        let small = self.sc.writes.iter().map(|w| (w.seq, w.at as usize, shard_bytes(&self.sc.scratch_pool, w)));
        let mut copies: Vec<(u64, usize, &[u8])> = small.collect();
        let mut uploads = feed.uploads.lock().unwrap();
        let mut run = Vec::new();
        for q in &queued {
            let Upload::Direct { data, .. } = q.source else { unreachable!() };
            run.push(*uploads.range(..=data).next_back().unwrap().0);
            // SAFETY: a part of an upload that `uploads` keeps, its bytes in.
            let bytes = unsafe { std::slice::from_raw_parts(data as *const u8, q.len as usize) };
            copies.push((q.seq, q.at as usize, bytes));
        }
        copies.sort_by_key(|c| c.0);
        for (_, at, bytes) in copies {
            self.card[at..at + bytes.len()].copy_from_slice(bytes);
        }
        for upload in run {
            uploads.remove(&upload);
        }
        generation.is_some()
    }
}

/// Puts `byte` in the upload memory of `pending`, as if its copy had read the
/// title's before it was written again.
fn fill_by_hand(pending: &Pending, byte: u8) {
    // SAFETY: the upload memory of that announcement, `len` bytes.
    unsafe { std::ptr::write_bytes(pending.dst, byte, pending.len) };
}

/// Ends an announcement filled by hand.
fn end(pending: Pending) {
    WRITER_WAITERS.leave(pending.place.expect("a place was free"), crate::fence::wake_address);
    WRITER_WAITERS.finish(pending.writer, crate::fence::wake_address);
}

const HEAP: usize = 64 << 10;

fn all(bytes: &[u8], byte: u8) -> bool {
    bytes.iter().all(|&b| b == byte)
}

#[test]
fn a_take_leaves_a_copy_without_its_bytes_and_a_later_one_has_it() {
    let _alone = alone();
    let title = vec![1u8; HEAP];
    let (feed, mut submit) = (Feeding::new(title.as_ptr() as usize), Submitting::new(HEAP));
    let pending = feed.begin(0, (0, 32 << 10));
    feed.announce(1, (32 << 10, HEAP));
    for _ in 0..2 {
        assert!(!submit.take(&feed, true, NOWHERE), "waited");
        assert_eq!(submit.sc.left.len(), 1);
        assert!(all(&submit.card[..32 << 10], 0) && all(&submit.card[32 << 10..], 1));
    }
    pending.take();
    assert!(!submit.take(&feed, true, NOWHERE));
    assert!(submit.sc.left.is_empty() && all(&submit.card, 1));
}

/// A long announcement has read bytes that others then wrote and announced,
/// large and small. Those go up first, and the long one must not undo them.
#[test]
fn what_went_up_ahead_of_a_left_copy_is_not_undone_by_it() {
    let _alone = alone();
    let mut title = vec![1u8; HEAP];
    let (feed, mut submit) = (Feeding::new(title.as_ptr() as usize), Submitting::new(HEAP));
    let long = feed.begin(0, (4096, HEAP));
    fill_by_hand(&long, 1);
    title[8 << 10..20 << 10].fill(2);
    feed.announce(1, (8 << 10, 20 << 10));
    title[40 << 10..41 << 10].fill(3);
    feed.announce(2, (40 << 10, 41 << 10));
    // Across the long one's first byte.
    title[4000..4200].fill(4);
    feed.announce(2, (4000, 4200));
    let newer = |card: &[u8]| all(&card[8 << 10..20 << 10], 2) && all(&card[40 << 10..41 << 10], 3) && all(&card[4000..4200], 4);
    submit.take(&feed, true, NOWHERE);
    assert!(newer(&submit.card) && submit.card[30 << 10] == 0);
    end(long);
    submit.take(&feed, true, NOWHERE);
    assert!(newer(&submit.card));
    assert_eq!(submit.card[4096..], title[4096..]);
}

/// Two long announcements of the same bytes, the older one over last.
#[test]
fn copies_left_behind_keep_their_order() {
    let _alone = alone();
    let mut title = vec![1u8; HEAP];
    let (feed, mut submit) = (Feeding::new(title.as_ptr() as usize), Submitting::new(HEAP));
    let older = feed.begin(0, (0, HEAP));
    fill_by_hand(&older, 1);
    title[..HEAP / 2].fill(2);
    let newer = feed.begin(1, (0, HEAP / 2));
    submit.take(&feed, true, NOWHERE);
    assert_eq!(submit.sc.left.len(), 2);
    newer.take();
    submit.take(&feed, true, NOWHERE);
    assert_eq!((submit.sc.left.len(), submit.card[0], submit.card[HEAP - 1]), (1, 2, 0));
    end(older);
    submit.take(&feed, true, NOWHERE);
    assert!(all(&submit.card[..HEAP / 2], 2), "the older one's bytes over the newer one's");
    assert!(all(&submit.card[HEAP / 2..], 1), "what only the older one announced");
}

#[test]
fn a_left_copy_keeps_off_what_is_the_cards_own_by_then() {
    let _alone = alone();
    let title = vec![1u8; HEAP];
    let (feed, mut submit) = (Feeding::new(title.as_ptr() as usize), Submitting::new(HEAP));
    let pending = feed.begin(3, (100, HEAP));
    submit.take(&feed, true, NOWHERE);
    let own = [(5000, 9000), (60_000, HEAP)];
    submit.sc.cards_own = Some(Arc::new(own.iter().map(|&(a, b)| (feed.start + a, feed.start + b)).collect()));
    submit.card.fill(9);
    pending.take();
    submit.take(&feed, true, NOWHERE);
    for (i, &byte) in submit.card.iter().enumerate() {
        let kept = i < 100 || own.iter().any(|&(a, b)| (a..b).contains(&i));
        assert_eq!(byte, if kept { 9 } else { 1 }, "byte {i}");
    }
}

/// All of a copy left behind has become the card's own, and a take needs it
/// back while its title thread is still writing: the old way of the switch
/// (`leave` false) or lists that write there. Nothing goes up, and the upload
/// memory is kept until that thread is done.
#[test]
fn upload_memory_of_a_copy_that_no_longer_goes_up_outlives_its_writer() {
    let _alone = alone();
    let title = vec![1u8; HEAP];
    for leave in [false, true] {
        let (feed, mut submit) = (Feeding::new(title.as_ptr() as usize), Submitting::new(HEAP));
        while_copying(
            |queued| {
                let pending = feed.begin(2, (8192, HEAP));
                queued();
                pending.take();
            },
            || {
                assert!(!submit.take(&feed, true, NOWHERE));
                assert_eq!((submit.sc.left.len(), submit.unused), (1, 0));
                submit.sc.cards_own = Some(Arc::new(vec![(feed.start + 4096, feed.start + HEAP)]));
                assert_eq!(submit.take(&feed, leave, &|_, _| true), !leave);
                assert!(submit.sc.left.is_empty() && all(&submit.card, 0));
                assert_eq!(submit.unused, 1, "let go before the writer was waited for");
                let uploads = feed.uploads.lock().unwrap();
                assert!(all(uploads.values().next().unwrap(), 1), "not waited for");
            },
        );
    }
}

/// The lists right behind the take write into a copy's range on the card.
/// Later that copy would undo what they wrote: it goes up ahead of them.
#[test]
fn a_copy_the_lists_write_into_is_waited_for_alone() {
    let _alone = alone();
    let title = vec![1u8; HEAP];
    let (feed, mut submit) = (Feeding::new(title.as_ptr() as usize), Submitting::new(HEAP));
    let other = feed.begin(4, (8192, 16384));
    let (queued, is_queued) = channel();
    std::thread::scope(|scope| {
        let feed = &feed;
        scope.spawn(move || {
            let pending = feed.begin(4, (0, 8192));
            queued.send(()).unwrap();
            std::thread::sleep(Duration::from_millis(30));
            pending.take();
        });
        is_queued.recv().unwrap();
        let lists = (feed.start + 7000, feed.start + 8000);
        assert!(!submit.take(feed, true, &|from, to| from < lists.1 && lists.0 < to));
    });
    assert!(all(&submit.card[..8192], 1), "not waited for");
    assert_eq!((submit.sc.left.len(), submit.card[8192]), (1, 0), "the other one is of no concern to them");
    other.take();
    submit.take(&feed, true, NOWHERE);
    assert!(all(&submit.card[..16384], 1));
}

/// Runs `copying` on a title thread, which says when it has queued, and
/// `take` once it has; the thread then goes on after a while.
fn while_copying(copying: impl FnOnce(&dyn Fn()) + Send, take: impl FnOnce()) {
    let (queued, is_queued) = channel();
    std::thread::scope(|scope| {
        scope.spawn(move || {
            copying(&|| {
                queued.send(()).unwrap();
                std::thread::sleep(Duration::from_millis(30));
            })
        });
        is_queued.recv().unwrap();
        take();
    });
}

#[test]
fn a_flip_of_the_switch_waits_for_what_was_left_behind() {
    let _alone = alone();
    let title = vec![1u8; HEAP];
    let (feed, mut submit) = (Feeding::new(title.as_ptr() as usize), Submitting::new(HEAP));
    while_copying(
        |queued| {
            let pending = feed.begin(5, (0, HEAP));
            queued();
            pending.take();
        },
        || {
            assert!(!submit.take(&feed, true, NOWHERE));
            assert_eq!(submit.sc.left.len(), 1);
            assert!(submit.take(&feed, false, NOWHERE), "the old way waits");
            assert!(submit.sc.left.is_empty() && all(&submit.card, 1));
        },
    );
}

/// Two announcements merged while the switch was off, the first one over: a
/// list may be waiting for its bytes, so the pair is not left behind.
#[test]
fn a_pair_merged_before_a_flip_is_waited_for() {
    let _alone = alone();
    let title = vec![1u8; HEAP];
    let (feed, mut submit) = (Feeding::new(title.as_ptr() as usize), Submitting::new(HEAP));
    // (A number of its own, for the half that is over.)
    feed.announce(1, (HEAP - 100, HEAP));
    while_copying(
        |queued| {
            let pending = feed.begin(6, (0, 16384));
            {
                let mut shard = feed.shards[6].lock().unwrap();
                let pair = shard.queued.last_mut().unwrap();
                (pair.seq, pair.pieces) = (pair.seq - 1, 2);
            }
            queued();
            pending.take();
        },
        || {
            assert!(submit.take(&feed, true, NOWHERE));
            assert!(submit.sc.left.is_empty() && all(&submit.card[..16384], 1));
        },
    );
}

#[test]
fn a_copy_that_found_no_place_is_waited_for() {
    let _alone = alone();
    let title = vec![1u8; HEAP];
    let (feed, mut submit) = (Feeding::new(title.as_ptr() as usize), Submitting::new(HEAP));
    while_copying(
        |queued| {
            let placed: Vec<_> = (0..TAKING_PLACES).map(|i| feed.begin(7, (i * 512, i * 512 + 512))).collect();
            let unplaced = feed.begin(7, (HEAP / 2, HEAP));
            assert!(placed.iter().all(|p| p.place.is_some()) && unplaced.place.is_none());
            queued();
            placed.into_iter().chain([unplaced]).for_each(Pending::take);
        },
        || {
            assert!(submit.take(&feed, true, NOWHERE));
            assert!(all(&submit.card[HEAP / 2..], 1));
        },
    );
    // Only that take: the places are free again.
    assert!(!submit.take(&feed, true, NOWHERE));
    assert!(submit.sc.left.is_empty() && all(&submit.card[..TAKING_PLACES * 512], 1));
}

/// A take asleep on one copy is woken when that copy's bytes are there, and no
/// wake is made while nobody waits.
#[test]
fn leaving_a_place_wakes_the_take_that_waits_for_it() {
    let (waiters, taking) = (WriterWaiters(AtomicUsize::new(0)), Taking::new());
    let place = &taking.0[3];
    place.store(8, Ordering::SeqCst);
    waiters.leave(place, |_| panic!("nobody waits"));
    assert_eq!(place.load(Ordering::SeqCst), 0);
    place.store(8, Ordering::SeqCst);
    let mut woken = None;
    std::thread::scope(|scope| {
        let waiting = scope.spawn(|| waiters.wait_left(place, 8));
        while waiters.0.load(Ordering::SeqCst) == 0 {
            std::thread::yield_now();
        }
        waiters.leave(place, |at| {
            woken = Some(at);
            crate::fence::wake_address(at);
        });
        waiting.join().unwrap();
    });
    assert_eq!(woken, Some(place.as_ptr().cast_const().cast()));
    assert_eq!(waiters.0.load(Ordering::SeqCst), 0);
    // The place taken again by a later copy: the earlier one has left it.
    place.store(12, Ordering::SeqCst);
    waiters.wait_left(place, 8);
}

fn next(random: &mut u64) -> usize {
    *random ^= *random << 13;
    *random ^= *random >> 7;
    *random ^= *random << 17;
    (*random >> 8) as usize
}

/// Lets the threads that wait for a take run to their end, however the takes end.
struct NoMoreTakes<'a>(&'a AtomicU64);

impl Drop for NoMoreTakes<'_> {
    fn drop(&mut self) {
        self.0.store(u64::MAX, Ordering::Release);
    }
}

/// Threads write and announce parts of their own while one announces the whole
/// heap over and over, as the frame heaps' write-back job does, and takes go
/// either way of the switch, with lists that write here and there. What was
/// announced before a take is on the card with it, nothing later undoes it,
/// the card's own bytes stay, and in the end the card is title memory.
#[test]
fn what_was_announced_before_a_take_is_on_the_card_with_it() {
    let _alone = alone();
    const WORDS: usize = 48 << 10;
    const PARTS: usize = 4;
    const EACH: usize = WORDS / PARTS;
    // (One byte of a word changes: a read beside the write is old or new.)
    const ROUNDS: u64 = 250;
    const OWN: (usize, usize) = (20_000 * 8, 21_000 * 8);
    let words = || (0..WORDS).map(|_| AtomicU64::new(0)).collect::<Vec<_>>();
    let (title, told) = (words(), words());
    let (feed, mut submit) = (Feeding::new(title.as_ptr() as usize), Submitting::new(WORDS * 8));
    submit.sc.cards_own = Some(Arc::new(vec![(feed.start + OWN.0, feed.start + OWN.1)]));
    submit.card[OWN.0..OWN.1].fill(0xee);
    let own = |word: usize| (OWN.0..OWN.1).contains(&(word * 8));
    let on_card = |card: &[u8], word: usize| u64::from_ne_bytes(card[word * 8..][..8].try_into().unwrap());
    let writing = AtomicUsize::new(PARTS);
    // A round for each take: the threads would be done before a few of them.
    let takes = AtomicU64::new(0);
    let mut left = 0;
    std::thread::scope(|scope| {
        let _ended = NoMoreTakes(&takes);
        for part in 0..PARTS {
            let (title, told, feed, writing, takes) = (&title, &told, &feed, &writing, &takes);
            scope.spawn(move || {
                let mut random = 0x9e37_79b9 + part as u64;
                for round in 1..=ROUNDS {
                    while takes.load(Ordering::Acquire) + 1 < round {
                        std::thread::yield_now();
                    }
                    let from = part * EACH + next(&mut random) % (EACH - 1);
                    let most = [1, 60, 500, 513, 3000, 9000][next(&mut random) % 6];
                    let words = from..(from + most).min((part + 1) * EACH);
                    for word in &title[words.clone()] {
                        word.store(round, Ordering::Relaxed);
                    }
                    for piece in outside(words.start * 8, words.end * 8, &[OWN]) {
                        feed.announce(part, piece);
                    }
                    for word in &told[words] {
                        word.store(round, Ordering::Release);
                    }
                }
                writing.fetch_sub(1, Ordering::Release);
            });
        }
        scope.spawn(|| {
            while writing.load(Ordering::Acquire) > 0 {
                for piece in outside(0, WORDS * 8, &[OWN]) {
                    let pending = feed.begin(PARTS, piece);
                    // Until a take has met it, as they do the megabytes of the
                    // real job; one that waits for it has to wait no longer.
                    let (before, begun) = (takes.load(Ordering::Acquire), std::time::Instant::now());
                    while takes.load(Ordering::Acquire) == before && begun.elapsed() < Duration::from_millis(1) {
                        std::thread::yield_now();
                    }
                    pending.take();
                }
            }
        });
        let mut random = 0x2545_f491;
        loop {
            let over = writing.load(Ordering::Acquire) == 0;
            let need: Vec<u64> = told.iter().map(|word| word.load(Ordering::Acquire)).collect();
            let at = feed.start + next(&mut random) % (WORDS * 8);
            let lists = if next(&mut random).is_multiple_of(4) { (at, at + 4096) } else { (0, 0) };
            let leave = !next(&mut random).is_multiple_of(4);
            submit.take(&feed, leave, &|from, to| from < lists.1 && lists.0 < to);
            for (word, &need) in need.iter().enumerate().filter(|&(word, _)| !own(word)) {
                let got = on_card(&submit.card, word);
                assert!(got >= need, "word {word} is of round {got} at take {}, announced: {need}", submit.number);
            }
            takes.fetch_add(1, Ordering::Release);
            left += submit.sc.left.len();
            if over {
                break;
            }
        }
    });
    submit.take(&feed, true, NOWHERE);
    assert!(submit.sc.left.is_empty() && feed.uploads.lock().unwrap().is_empty());
    for (word, title) in title.iter().enumerate() {
        let expected = if own(word) { u64::from_ne_bytes([0xee; 8]) } else { title.load(Ordering::Relaxed) };
        assert_eq!(on_card(&submit.card, word), expected, "word {word} in the end");
    }
    assert!(left > 0, "none of {} takes met an unfinished copy", submit.number);
}

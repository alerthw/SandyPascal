//! Which binds ask what a draw state remembers of the binds before in its
//! list, and whose memory it is remembered in (`Live::Translation`).
//!
//! Three of its memos ([`Kind`]) answer a bind with what an earlier one with
//! the very same tables came to. The title fills new tables for almost every
//! draw: of 1,930, 1,410 and 650 asks a frame 59, 50 and 36 had an answer,
//! and nearly every other one left an entry of half a kilobyte or more that
//! nothing read. So a score is kept by what asks (the stage, the layout of
//! the table, the bundle), and one whose asks find nothing goes without: it
//! neither asks nor leaves an entry.
//!
//! What a bind comes to is the same either way. One that does not ask does
//! what it does after an ask that found nothing, and the memos' own terms
//! for an answer (the list, its epochs, the counts of what was written and
//! moved) are looked at by each ask, however many went by without one.
//!
//! Every state had memory of its own for these three and for [`StagedMemo`],
//! a third of a megabyte, and 130 states and more take turns: at its next
//! list it was in no cache of the processor any more, and a new state's (two
//! a frame) came page by page from the system. Now a list borrows it from its
//! first ask to its close, and the thread's next list goes on in it
//! ([`lend`], [`State::give_back_memos`]). What is still in it answers
//! nobody: each entry names the generation of its memo, which goes with the
//! memory and is another one as soon as that changes hands ([`Lent`]).

use std::cell::RefCell;
use std::sync::Mutex;
use std::sync::atomic::AtomicI8;

use super::*;
use crate::live::{self, Live};

/// The memos asked only where that pays.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub(super) enum Kind {
    /// [`PromotedStageCache`], by the stage.
    Stages,
    /// [`TransientTableCache`], by the layout and the root slot.
    Tables,
    /// [`BundleRecordCache`], by the bundle.
    Bundles,
}

const KINDS: usize = Kind::Bundles as usize + 1;
const NAMES: [&str; KINDS] = ["stages", "tables", "bundles"];

/// The scores of each kind a thread keeps: two keys that meet share one.
const KEYS: usize = 2048;
/// A key starts at 0. An ask without an answer takes one, down to `SILENT`,
/// where it asks no more; an answer adds `FOUND`, up to `MOST`. (An answer
/// saves six to eight times what an ask without one costs, the entry it
/// leaves included.)
const SILENT: i8 = -8;
const FOUND: i8 = 8;
const MOST: i8 = 56;

/// Of each kind: asks, those of them with an answer, and binds that did not
/// ask.
const COUNTS: usize = 3;

/// A thread's own scores and its counts since the start. (Shared by threads
/// that got the same shard: a score or a count lost between two of them does
/// no harm.)
#[repr(align(128))]
struct Scores {
    scores: [[AtomicI8; KEYS]; KINDS],
    counts: [[AtomicU64; COUNTS]; KINDS],
}

static SCORES: [Scores; DRAW_COUNTER_SHARDS] = [const { Scores::new() }; DRAW_COUNTER_SHARDS];

const MIX: u64 = 0x9E37_79B9_7F4A_7C15;

/// One list in sixteen asks for every key, so that a key whose asks found
/// nothing can show that they do now. A whole list, as no list finds what
/// another left; by the hash of its number, or they would be the same few
/// lists of every frame.
#[inline]
fn on_trial(list: u64) -> bool {
    list.wrapping_mul(MIX) >> 60 == 0
}

impl Scores {
    const fn new() -> Self {
        Self {
            scores: [const { [const { AtomicI8::new(0) }; KEYS] }; KINDS],
            counts: [const { [const { AtomicU64::new(0) }; COUNTS] }; KINDS],
        }
    }

    #[inline]
    fn score(&self, kind: Kind, key: u64) -> &AtomicI8 {
        const _: () = assert!(KEYS.is_power_of_two());
        &self.scores[kind as usize][(key.wrapping_mul(MIX) >> (64 - KEYS.trailing_zeros())) as usize]
    }

    // (Not an atomic addition: only this thread counts here.)
    #[inline]
    fn count(&self, kind: Kind, what: usize) {
        let count = &self.counts[kind as usize][what];
        count.store(count.load(Ordering::Relaxed).wrapping_add(1), Ordering::Relaxed);
    }

    #[inline]
    fn asks(&self, kind: Kind, key: u64, list: u64, on: impl FnOnce() -> bool) -> bool {
        if self.score(kind, key).load(Ordering::Relaxed) > SILENT || on_trial(list) || !on() {
            return true;
        }
        self.count(kind, 2);
        false
    }

    #[inline]
    fn told(&self, kind: Kind, key: u64, found: bool) {
        self.count(kind, 0);
        if found {
            self.count(kind, 1);
        }
        let score = self.score(kind, key);
        let was = score.load(Ordering::Relaxed);
        let now = if found { (was + FOUND).min(MOST) } else { (was - 1).max(SILENT) };
        if now != was {
            score.store(now, Ordering::Relaxed);
        }
    }
}

/// Whether a bind of `key` in the host list numbered `list` asks the memo,
/// and leaves there what it comes to.
#[inline]
pub(super) fn asks(kind: Kind, key: u64, list: u64) -> bool {
    SCORES[my_shard()].asks(kind, key, list, || live::on(Live::Translation))
}

/// Whether an ask of `key` had an answer.
#[inline]
pub(super) fn told(kind: Kind, key: u64, found: bool) {
    SCORES[my_shard()].told(kind, key, found);
}

/// Memories a list took over from one before it, and those made for want of
/// one.
static LENT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// A memo that can go on in the memory another list's was in.
pub(super) trait Lent: Default {
    fn has_memory(&self) -> bool;

    /// It has none and is about to be written.
    fn wants_memory(&self) -> bool {
        !self.has_memory()
    }

    fn make_memory(&mut self);

    /// Goes on in the memory of `from`, whose entries answer nobody any more.
    fn take_over(&mut self, from: Self);

    /// The memo as it is, its memory with it, and in its place a new one.
    fn leave(&mut self) -> Self {
        std::mem::take(self)
    }

    fn of(left: &mut Left) -> &mut Vec<Self>;
}

/// The memos of closed lists.
pub(super) struct Left {
    staged: Vec<StagedMemo>,
    stages: Vec<PromotedStageCache>,
    tables: Vec<TransientTableCache>,
    bundles: Vec<BundleRecordCache>,
}

impl Left {
    const fn new() -> Self {
        Self { staged: Vec::new(), stages: Vec::new(), tables: Vec::new(), bundles: Vec::new() }
    }
}

thread_local! {
    /// The one of each kind this thread used last: the likeliest to be in its
    /// caches.
    static OWN: RefCell<Left> = const { RefCell::new(Left::new()) };
}

/// What finds no place there, for threads that open lists others close. At
/// most [`LEFT_MOST`] of each kind, more than lists are recorded at once; the
/// memory of those beyond is freed.
static LEFT: Mutex<Left> = Mutex::new(Left::new());
const LEFT_MOST: usize = 32;

/// Sees to it that `memo`, which is about to be written, has memory: that of
/// a closed list if there is one. (Switched off it makes its own, as it is
/// written.)
#[inline]
pub(super) fn lend<T: Lent>(memo: &mut T) {
    if memo.wants_memory() && live::on(Live::Translation) {
        lend_now(memo);
    }
}

#[cold]
fn lend_now<T: Lent>(memo: &mut T) {
    let own = OWN.try_with(|own| T::of(&mut own.borrow_mut()).pop()).ok().flatten();
    match own.or_else(|| T::of(&mut LEFT.lock().unwrap_or_else(|e| e.into_inner())).pop()) {
        Some(from) => {
            memo.take_over(from);
            LENT[0].fetch_add(1, Ordering::Relaxed);
        }
        None => {
            memo.make_memory();
            LENT[1].fetch_add(1, Ordering::Relaxed);
        }
    }
}

fn give_back<T: Lent>(memo: &mut T) {
    if !memo.has_memory() {
        return;
    }
    let mut left = Some(memo.leave());
    let _ = OWN.try_with(|own| {
        let mut own = own.borrow_mut();
        let own = T::of(&mut own);
        let before = own.pop();
        own.extend(left.take());
        left = before;
    });
    if let Some(memo) = left {
        let mut all = LEFT.lock().unwrap_or_else(|e| e.into_inner());
        let all = T::of(&mut all);
        if all.len() < LEFT_MOST {
            all.push(memo);
        }
    }
}

impl State {
    /// The recording ends: the memory its memos are in is the next list's. (A
    /// bind that still comes, of a recording that goes on in the same host
    /// list, finds them empty.)
    pub(super) fn give_back_memos(&mut self) {
        if live::on(Live::Translation) {
            give_back(&mut self.staged_memo);
            give_back(&mut self.promoted_stage_cache);
            give_back(&mut self.transient_tables);
            give_back(&mut self.bundle_records);
        }
    }
}

impl Lent for StagedMemo {
    fn has_memory(&self) -> bool {
        self.data.0.is_some()
    }

    fn wants_memory(&self) -> bool {
        self.enabled && !self.has_memory()
    }

    fn make_memory(&mut self) {
        self.data.make();
    }

    fn take_over(&mut self, from: Self) {
        *self = Self { scope: self.scope, enabled: self.enabled, ..from };
        self.invalidate();
    }

    fn of(left: &mut Left) -> &mut Vec<Self> {
        &mut left.staged
    }
}

impl Lent for PromotedStageCache {
    fn has_memory(&self) -> bool {
        self.sets.is_some()
    }

    fn make_memory(&mut self) {
        self.sets.get_or_insert_with(Self::new_sets);
    }

    fn take_over(&mut self, from: Self) {
        *self = Self { transient_fill_gen: self.transient_fill_gen, ..from };
        self.invalidate();
    }

    fn leave(&mut self) -> Self {
        // (The fills are the state's to count, whatever memory it has.)
        let fills = self.transient_fill_gen;
        std::mem::replace(self, Self { transient_fill_gen: fills, ..Self::default() })
    }

    fn of(left: &mut Left) -> &mut Vec<Self> {
        &mut left.stages
    }
}

impl Lent for TransientTableCache {
    fn has_memory(&self) -> bool {
        matches!(&self.storage, TransientStorage::Compact(sets) if !sets.is_empty())
    }

    fn wants_memory(&self) -> bool {
        // (The older form's entries have memory of their own.)
        matches!(&self.storage, TransientStorage::Compact(sets) if sets.is_empty())
    }

    fn make_memory(&mut self) {
        self.new_generation();
    }

    fn take_over(&mut self, from: Self) {
        *self = from;
        self.scope = None;
        self.new_generation();
    }

    fn of(left: &mut Left) -> &mut Vec<Self> {
        &mut left.tables
    }
}

impl Lent for BundleRecordCache {
    fn has_memory(&self) -> bool {
        self.sets.is_some()
    }

    fn make_memory(&mut self) {
        self.sets.get_or_insert_with(Self::new_sets);
    }

    fn take_over(&mut self, from: Self) {
        *self = from;
        self.clear();
    }

    fn of(left: &mut Left) -> &mut Vec<Self> {
        &mut left.bundles
    }
}

/// The frame line's part: the asks of each kind and what became of them.
pub(crate) fn line(frames: f64) {
    static LAST: std::sync::Mutex<[[u64; COUNTS]; KINDS]> = std::sync::Mutex::new([[0; COUNTS]; KINDS]);
    let now: [[u64; COUNTS]; KINDS] = std::array::from_fn(|kind| {
        std::array::from_fn(|what| SCORES.iter().map(|s| s.counts[kind][what].load(Ordering::Relaxed)).sum())
    });
    let last = std::mem::replace(&mut *LAST.lock().unwrap_or_else(|e| e.into_inner()), now);
    let [taken_over, made] = LENT.each_ref().map(|n| n.swap(0, Ordering::Relaxed) as f64 / frames);
    if frames <= 0.0 || now == last {
        return;
    }
    let parts: Vec<String> = (0..KINDS)
        .map(|kind| {
            let [asked, found, without] =
                std::array::from_fn(|what| now[kind][what].wrapping_sub(last[kind][what]) as f64 / frames);
            format!("{} {asked:.0} asked, {found:.0} found, {without:.0} went without", NAMES[kind])
        })
        .collect();
    tracing::info!(
        "draws: what a list's binds before answered, a frame: {}; {taken_over:.1} memories taken over from closed lists, \
         {made:.1} made",
        parts.join("; ")
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::descriptor::stage::run_isolated;
    use crate::pipeline::host::BundlePlan;
    use super::super::{promoted_stage_cache_tests::make_epoch, tests::transient_fixture};

    /// A list's number on trial, and one that is not.
    fn lists() -> (u64, u64) {
        ((1..).find(|&n| on_trial(n)).unwrap(), (1..).find(|&n| !on_trial(n)).unwrap())
    }

    #[test]
    fn a_key_that_finds_nothing_asks_no_more_until_a_list_on_trial_finds_something() {
        let (trial, list) = lists();
        let s = Box::new(Scores::new());
        let asks = |list| s.asks(Kind::Tables, 77, list, || true);
        for _ in SILENT..0 {
            assert!(asks(list));
            s.told(Kind::Tables, 77, false);
        }
        assert!(!asks(list));
        assert!(asks(trial));
        // Another kind has a score of its own.
        assert!(s.asks(Kind::Stages, 77, list, || true));
        s.told(Kind::Tables, 77, false);
        assert!(!asks(list), "an ask on trial that finds nothing changes nothing");
        s.told(Kind::Tables, 77, true);
        assert!(asks(list));
        assert_eq!(s.counts[Kind::Tables as usize].each_ref().map(|c| c.load(Ordering::Relaxed)), [10, 1, 2]);
        assert_eq!(s.counts[Kind::Stages as usize].each_ref().map(|c| c.load(Ordering::Relaxed)), [0; 3]);
    }

    #[test]
    fn one_answer_in_nine_keeps_a_key_asking() {
        let (_, list) = lists();
        let s = Box::new(Scores::new());
        for i in 0..900 {
            assert!(s.asks(Kind::Stages, 5, list, || true), "at ask {i}");
            s.told(Kind::Stages, 5, i % 9 == 7);
        }
        // However many answers it had, it is quiet soon after the last one.
        for _ in 0..200 {
            s.told(Kind::Stages, 5, true);
        }
        let more = (0..).take_while(|_| {
            let asks = s.asks(Kind::Stages, 5, list, || true);
            s.told(Kind::Stages, 5, false);
            asks
        });
        assert_eq!(more.count(), (MOST - SILENT) as usize);
    }

    #[test]
    fn switched_off_every_bind_asks() {
        let (_, list) = lists();
        let s = Box::new(Scores::new());
        for _ in 0..20 {
            assert!(s.asks(Kind::Bundles, 9, list, || false));
            s.told(Kind::Bundles, 9, false);
        }
        assert!(!s.asks(Kind::Bundles, 9, list, || true), "the scores are kept while it is off");
        assert!(s.asks(Kind::Bundles, 9, list, || false));
    }

    #[test]
    fn every_place_in_a_frame_comes_to_be_on_trial() {
        // Frames of as many lists each: each place among them has its turn.
        for lists in [34, 44, 64, 89, 128] {
            for place in 0..lists {
                let first = (0..).position(|frame| on_trial(frame * lists + place + 1)).unwrap();
                assert!(first < 200, "place {place} of {lists}: first in frame {first}");
            }
        }
        let trials = (1..=160_000).filter(|&n| on_trial(n)).count();
        assert!((9_900..=10_100).contains(&trials), "{trials}");
    }

    /// What the tests ask of each memo: an entry, left and looked for under
    /// terms that never change.
    trait Asked: Lent {
        fn fresh() -> Self {
            Self::default()
        }

        /// Leaves the entry, `late`: under the last number its count has.
        fn fill(&mut self, late: bool);
        fn finds(&mut self) -> bool;
        /// Where its memory lies.
        fn place(&self) -> Option<usize>;
    }

    const SCOPE: StagedScope = StagedScope { heap_key: 1, list_id: 2, live_serial: 3, moved: 4, seq: 5, published: 6 };
    const RECORD: crate::descriptor::Record = crate::descriptor::Record { i: 7, generation: 3, carried: [1, 2, 3, 4, 5] };
    const RECORDS: [[u64; 4]; 2] = [[1, 2, 3, 4], [0; 4]];

    impl Asked for StagedMemo {
        fn fresh() -> Self {
            let mut memo = Self { enabled: true, ..Self::default() };
            memo.sync(SCOPE, true);
            memo
        }

        fn fill(&mut self, late: bool) {
            if late {
                (self.epoch, self.first_valid) = (u16::MAX, u16::MAX);
            }
            self.insert(&RECORD, 10, false, 0, 0);
        }

        fn finds(&mut self) -> bool {
            let mut seen = Seen::default();
            seen.named.set(0);
            self.sync(SCOPE, true);
            self.repeat(&RECORD, (10, 1), &mut seen, false, None, |_, _, _| None).is_some()
        }

        fn place(&self) -> Option<usize> {
            self.data.0.as_deref().map(|data| std::ptr::from_ref(data) as usize)
        }
    }

    impl Asked for PromotedStageCache {
        fn fill(&mut self, late: bool) {
            let epoch = make_epoch();
            self.sync_epoch(epoch);
            if late {
                self.generation = u32::MAX;
            }
            let mut pending = PendingStage::new(epoch, [PromotedTableSnapshot::default(); PROMOTED_STAGE_MAX_TABLES], 0);
            pending.push(PromotedStageArg { value: 1, param: 1, kind: Arg::Srv }, true);
            assert!(self.finish(&pending, 0, 5, 6, false, epoch.texture_writes, epoch.stage_moved, None));
        }

        fn finds(&mut self) -> bool {
            self.sync_epoch(make_epoch());
            self.lookup(5, 6, false, &[], &[]).is_some()
        }

        fn place(&self) -> Option<usize> {
            self.sets.as_deref().map(|sets| sets.as_ptr() as usize)
        }
    }

    impl Asked for TransientTableCache {
        fn fresh() -> Self {
            Self { storage: TransientStorage::Compact(Vec::new()), ..Self::default() }
        }

        fn fill(&mut self, late: bool) {
            let (built, seen, scope) = transient_fixture();
            self.sync(8, scope, true);
            if late {
                self.generation = u32::MAX;
            }
            let hash = Self::hash(built.layout, built.count, &built.entries, &built.records);
            self.remember(hash, &built, (10, 2), 99, &seen);
        }

        fn finds(&mut self) -> bool {
            let (built, _, scope) = transient_fixture();
            self.sync(8, scope, true);
            let hash = Self::hash(built.layout, built.count, &built.entries, &built.records);
            self.lookup(hash, built.layout, built.count, &built.entries, &built.records, (10, 2)).is_some()
        }

        fn place(&self) -> Option<usize> {
            match &self.storage {
                TransientStorage::Compact(sets) => (!sets.is_empty()).then(|| sets.as_ptr() as usize),
                TransientStorage::Legacy(_) => None,
            }
        }
    }

    impl Asked for BundleRecordCache {
        fn fill(&mut self, late: bool) {
            self.sync(make_epoch());
            if late {
                self.generation = u32::MAX;
            }
            self.insert(7, plan(), &RECORDS, 42, 3);
        }

        fn finds(&mut self) -> bool {
            self.sync(make_epoch());
            self.lookup(7, plan(), &RECORDS).is_some()
        }

        fn place(&self) -> Option<usize> {
            self.sets.as_deref().map(|sets| sets.as_ptr() as usize)
        }
    }

    fn plan() -> &'static BundlePlan {
        static PLAN: std::sync::LazyLock<BundlePlan> =
            std::sync::LazyLock::new(|| BundlePlan { param: 3, count: 2, entries: vec![(0, 0, 0, 0, 11), (1, 0xFF, 0, 1, 2)] });
        &PLAN
    }

    fn lent_on<T: Asked>() {
        for late in [false, true] {
            let (mut one, mut next) = (T::fresh(), T::fresh());
            assert!(!one.has_memory() && !next.has_memory());
            one.make_memory();
            one.fill(late);
            assert!(one.has_memory() && one.finds());
            let place = one.place();
            next.take_over(one.leave());
            // (At the last number of its count one of them gives it up.)
            assert!(next.place() == place || late && !next.has_memory());
            assert!(!next.finds(), "late {late}: what another list left has answered");
            assert!(!one.has_memory() && !one.finds());
            for memo in [&mut next, &mut one] {
                memo.fill(false);
                assert!(memo.finds());
            }
        }
    }

    #[test]
    fn what_a_list_left_in_its_memory_answers_none_after_it() {
        lent_on::<StagedMemo>();
        lent_on::<PromotedStageCache>();
        lent_on::<TransientTableCache>();
        lent_on::<BundleRecordCache>();
    }

    fn lend_all(state: &mut State) -> [Option<usize>; 4] {
        lend(&mut state.staged_memo);
        lend(&mut state.promoted_stage_cache);
        lend(&mut state.transient_tables);
        lend(&mut state.bundle_records);
        places(state)
    }

    fn places(state: &State) -> [Option<usize>; 4] {
        [state.staged_memo.place(), state.promoted_stage_cache.place(), state.transient_tables.place(), state.bundle_records.place()]
    }

    #[test]
    fn the_next_list_goes_on_in_the_memory_of_the_last() {
        // (The switch is the process's, and so is what other threads left.)
        if run_isolated("draw::memos::tests::the_next_list_goes_on_in_the_memory_of_the_last") {
            return;
        }
        let none = [None; 4];
        let all_other = |a: [Option<usize>; 4], b: [Option<usize>; 4]| a.iter().zip(&b).all(|(a, b)| a.is_some() && a != b);
        let (mut one, mut two) = (State::default(), State::default());
        assert_eq!(places(&one), none);
        one.set_table_noted(false, 0, 0x1000, Some(1));
        let fills = one.promoted_stage_cache.transient_fill_gen;
        let first = lend_all(&mut one);
        assert!(all_other(first, none));
        assert_eq!(lend_all(&mut one), first, "it has its own");
        // Two lists open on one thread have a memory each.
        let second = lend_all(&mut two);
        assert!(all_other(second, first));
        one.give_back_memos();
        assert_eq!(places(&one), none);
        assert_eq!(one.promoted_stage_cache.transient_fill_gen, fills);
        assert_eq!(lend_all(&mut one), first);
        assert_eq!(one.promoted_stage_cache.transient_fill_gen, fills);
        // The thread keeps the last. Another gets the one before it.
        one.give_back_memos();
        two.give_back_memos();
        assert_eq!(std::thread::spawn(|| lend_all(&mut State::default())).join().unwrap(), first);
        assert_eq!(lend_all(&mut one), second);

        // Switched off, a list keeps the memory it has, and one without makes
        // its own as it is written, which is given back like any other.
        live::set(Live::Translation, false);
        one.give_back_memos();
        assert_eq!(places(&one), second);
        assert_eq!(lend_all(&mut two), none);
        two.bundle_records.fill(false);
        assert!(two.bundle_records.finds());
        let own = two.bundle_records.place();
        two.give_back_memos();
        assert_eq!(two.bundle_records.place(), own);
        live::set(Live::Translation, true);
        assert_eq!(lend_all(&mut two)[3], own);
        assert!(two.bundle_records.finds());
        two.give_back_memos();
        assert_eq!(places(&two), none);
        assert!(!two.bundle_records.finds());
    }

    #[test]
    fn no_more_memory_is_kept_than_lists_are_open_at_once() {
        if run_isolated("draw::memos::tests::no_more_memory_is_kept_than_lists_are_open_at_once") {
            return;
        }
        let mut states: Vec<State> = (0..LEFT_MOST + 5).map(|_| State::default()).collect();
        states.iter_mut().for_each(|s| lend(&mut s.bundle_records));
        states.iter_mut().for_each(State::give_back_memos);
        assert!(states.iter().all(|s| !s.bundle_records.has_memory()));
        assert_eq!(LEFT.lock().unwrap().bundles.len(), LEFT_MOST);
    }

    /// What the memos cost a list, in lists like those of the title's fast
    /// drives: their asks and sizes, each list in the next of 130 states,
    /// and what else a bind reads in between.
    #[test]
    #[ignore = "benchmark"]
    fn benchmark_a_lists_memos() {
        const STATES: usize = 130;
        const BINDS: u64 = 44;
        const REGION: (u32, u32) = (10, 32);
        let plans: Vec<BundlePlan> = (0..150)
            .map(|_| BundlePlan { param: 3, count: 7, entries: (0..7).map(|i| (i, 0xFF, 0, i.into(), 2)).collect() })
            .collect();
        let (mut table, mut seen, _) = transient_fixture();
        (0..32).for_each(|n| seen.named.set(n));
        table.count = 21;
        table.words = (0..21).map(|k| if k % 3 == 0 { 10 + k } else { 99 }).collect();
        table.entries = (0..7).map(|i| 3 * i | crate::tablefill::SRV << crate::tablefill::CLASS_SHIFT).collect();
        table.at = (0..21).map(|k| if k % 3 == 0 { k / 3 + 1 } else { 0 }).collect();
        table.records = vec![[1, 2, 3, 4]; 7];
        table.owe();
        // (Those of the lists switched off keep their memory.)
        let mut states: [Vec<Box<State>>; 2] = std::array::from_fn(|_| (0..STATES).map(|_| Box::default()).collect());
        states.iter_mut().flatten().for_each(|s| s.staged_memo.enabled = true);
        let other = vec![1u64; 8 << 20];
        let (mut n, mut list, mut place, mut sum) = (0x9E37_79B9_7F4A_7C15u64, 0u64, 0usize, 0u64);
        let mut lists = |memos: Option<bool>, count: usize| {
            live::set(Live::Translation, memos == Some(true));
            let start = std::time::Instant::now();
            for _ in 0..count {
                list += 1;
                let state = &mut states[usize::from(memos == Some(true))][list as usize % STATES];
                let scope = StagedScope { list_id: list, ..SCOPE };
                let epoch = PromotedStageEpoch { list_id: list, ..make_epoch() };
                let mut last = 0;
                for bind in 0..BINDS {
                    // Sixteen kilobytes that no cache holds.
                    for _ in 0..256 {
                        place = (place + 8) % other.len();
                        sum += other[place];
                    }
                    n ^= n << 13;
                    n ^= n >> 7;
                    n ^= n << 17;
                    let stage = (1 + n % 600) << 12;
                    // One table and bundle in 28 is the one before.
                    let tables = if n >> 40 & 31 == 0 { last } else { n };
                    last = tables;
                    if memos.is_none() {
                        continue;
                    }
                    if bind == 0 {
                        lend(&mut state.staged_memo);
                        state.staged_memo.sync(scope, true);
                    }
                    if asks(Kind::Stages, stage, list) {
                        lend(&mut state.promoted_stage_cache);
                        let memo = &mut state.promoted_stage_cache;
                        memo.sync_epoch(epoch);
                        let found = memo.lookup(stage as usize, 6, false, &[], &[]).is_some();
                        told(Kind::Stages, stage, found);
                        if !found {
                            let none = [PromotedTableSnapshot::default(); PROMOTED_STAGE_MAX_TABLES];
                            let mut pending = PendingStage::new(epoch, none, 0);
                            (0..8).for_each(|param| pending.push(PromotedStageArg { value: n, param, kind: Arg::Srv }, true));
                            memo.finish(&pending, 0, stage as usize, 6, false, epoch.texture_writes, epoch.stage_moved, None);
                        }
                    }
                    let layout = (1 + tables % 300) << 6;
                    if bind % 11 < 8 && asks(Kind::Tables, layout, list) {
                        lend(&mut state.transient_tables);
                        (table.layout, table.records[0][0]) = (layout, tables);
                        let memo = &mut state.transient_tables;
                        memo.sync(8, scope, true);
                        let hash = TransientTableCache::hash(layout, 21, &table.entries, &table.records);
                        let found = memo.lookup(hash, layout, 21, &table.entries, &table.records, REGION).is_some();
                        told(Kind::Tables, layout, found);
                        if !found {
                            memo.remember(hash, &table, REGION, 99, &seen);
                        }
                    }
                    let plan = &plans[(tables % 150) as usize];
                    let key = std::ptr::from_ref(plan) as usize;
                    if bind % 3 == 0 && asks(Kind::Bundles, key as u64, list) {
                        lend(&mut state.bundle_records);
                        let mut records = [[1, 2, 3, 4]; 7];
                        records[0][0] = tables;
                        let memo = &mut state.bundle_records;
                        let at = BundleRecordCache::set(key, 1, &records);
                        memo.sync(epoch);
                        let found = memo.lookup(at, plan, &records).is_some();
                        told(Kind::Bundles, key as u64, found);
                        if !found {
                            memo.insert(at, plan, &records, 42, 0);
                        }
                    }
                    for k in 0..4 {
                        let r = crate::descriptor::Record { i: (n >> (8 * k)) as u32 & 0xFFF, generation: 3, carried: [0; 5] };
                        if state.staged_memo.repeat(&r, REGION, &mut seen, false, None, |_, _, _| None).is_none() {
                            state.staged_memo.insert(&r, 10 + k, false, 0, 0);
                        }
                    }
                }
                state.give_back_memos();
            }
            start.elapsed().as_secs_f64() * 1e6 / count as f64
        };
        let counts = || SCORES[my_shard()].counts.each_ref().map(|k| k.each_ref().map(|c| c.load(Ordering::Relaxed)));
        const WAYS: [(&str, Option<bool>); 3] = [("without", None), ("switched off", Some(false)), ("switched on", Some(true))];
        const ROUNDS: usize = 15;
        // (The states' memory is made, the scores have settled.)
        WAYS.iter().for_each(|&(_, memos)| _ = lists(memos, 8 * STATES));
        let mut times = [const { Vec::new() }; WAYS.len()];
        let mut asked = [[[0; COUNTS]; KINDS]; WAYS.len()];
        for round in 0..ROUNDS * WAYS.len() {
            let way = round % WAYS.len();
            let before = counts();
            times[way].push(lists(WAYS[way].1, 2 * STATES));
            for (sum, (now, was)) in asked[way].iter_mut().flatten().zip(counts().iter().flatten().zip(before.iter().flatten())) {
                *sum += now - was;
            }
        }
        let took = times.map(|mut t| {
            t.sort_by(f64::total_cmp);
            t[ROUNDS / 2]
        });
        for (way, (name, _)) in WAYS.iter().enumerate() {
            let asked = asked[way].map(|kind| kind.map(|n| (n * 10 / (ROUNDS * 2 * STATES) as u64) as f64 / 10.0));
            eprintln!("{name}: {:.1} us a list; {NAMES:?} asked, found, without: {asked:?}", took[way]);
        }
        std::hint::black_box(sum);
        eprintln!("the memos of a list: {:.1} us switched off, {:.1} us on", took[1] - took[0], took[2] - took[0]);
    }

    /// What it saves to ask ahead for the views of a bundle
    /// ([`StagedMemo::prefetch_all`]), of more views than a cache holds.
    #[cfg(target_arch = "x86_64")]
    #[test]
    #[ignore = "benchmark"]
    fn benchmark_a_bundles_views() {
        use crate::descriptor::stage::{self, ProbeOrTake};
        const VIEWS: u32 = 60_000;
        const BUNDLES: usize = 60_000;
        let records = stage::indexed_test_records(VIEWS);
        let mut n = 0x9E37_79B9_7F4A_7C15u64;
        let bundles: Vec<[[u64; 4]; 7]> = (0..BUNDLES)
            .map(|_| {
                std::array::from_fn(|_| {
                    n ^= n << 13;
                    n ^= n >> 7;
                    n ^= n << 17;
                    records[(n >> 32) as usize % records.len()]
                })
            })
            .collect();
        let mut live = stage::Live::default();
        live.begin();
        let mut memo = StagedMemo { enabled: true, ..Default::default() };
        let mut seen = Seen::default();
        let mut found = 0u32;
        let mut took = [Vec::new(), Vec::new()];
        for round in 0..14 {
            let ahead = round % 2 == 1;
            let start = std::time::Instant::now();
            for (i, bundle) in bundles.iter().enumerate() {
                if i % 24 == 0 {
                    memo.invalidate();
                }
                if ahead {
                    memo.prefetch_all(bundle);
                }
                for &words in bundle {
                    let Some(DecodedRecord::Staged(r)) = crate::descriptor::record_from_words(words) else { panic!() };
                    if memo.repeat(&r, (0, 0), &mut seen, false, None, |_, _, _| None).is_some() {
                        continue;
                    }
                    let ProbeOrTake::Fast(fast) = stage::probe_or_take(&r, &live, |_| (0, 0), |_| None::<()>) else { panic!() };
                    found += u32::from(matches!(fast.taken.view(), View::Shader(..)) && fast.taken.texture().is_none());
                    memo.insert(&r, fast.index, fast.texture, fast.shape, fast.shift);
                }
            }
            took[usize::from(ahead)].push(start.elapsed().as_secs_f64() * 1e9 / (BUNDLES * 7) as f64);
        }
        live.end();
        assert_eq!(found as usize, 14 * BUNDLES * 7);
        let [without, with] = took.map(|mut t| {
            t.sort_by(f64::total_cmp);
            t[t.len() / 2]
        });
        eprintln!("a view of a bundle: {without:.0} ns one after the other, {with:.0} ns asked for ahead");
    }

    /// What it saves to ask for a table as it is set
    /// (`crate::descriptor::prefetch_table`), each read a third of a
    /// microsecond later: a frame's tables, which another thread has just
    /// filled, and with as much else read since that no cache has them.
    #[cfg(target_arch = "x86_64")]
    #[test]
    #[ignore = "benchmark"]
    fn benchmark_a_tables_records() {
        const TABLES: usize = 4000;
        const FRAMES: usize = 8;
        let mut memory = vec![[0u64; 4]; 8 * TABLES * FRAMES];
        let start = memory.as_mut_ptr() as u64;
        // The next one read is the next in memory, or another.
        let table = |round: usize, i: usize, step: usize| start + ((round % FRAMES * TABLES + i * step % TABLES) * 8 * 32) as u64;
        let other = vec![1u64; 6 << 20];
        let entries: Vec<u32> = (0..7).collect();
        let mut records = [[0u64; 4]; 7];
        let mut x = 3u64;
        for (cold, step) in [(false, 1), (true, 1), (true, 1531)] {
            let mut took = [const { Vec::new() }; 3];
            for round in 0..60 {
                std::thread::scope(|s| {
                    s.spawn(|| {
                        for i in 0..TABLES {
                            for k in 0..8 {
                                let words = [0x4000 + i as u32 * 256, 0, 256, 0];
                                crate::descriptor::create_cbv(std::ptr::null_mut(), &words, table(round, i, 1) + 32 * k);
                            }
                        }
                    });
                });
                if cold {
                    x |= other.iter().step_by(8).sum::<u64>();
                }
                let way = round % 3;
                let start = std::time::Instant::now();
                for i in 0..TABLES {
                    if way == 2 {
                        crate::descriptor::prefetch_table(table(round, i, step));
                    }
                    // What comes between the two.
                    (0..400).for_each(|_| x = std::hint::black_box(x.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1));
                    if way != 0 {
                        crate::descriptor::read_records_table_batch(table(round, i, step), &entries, crate::tablefill::INDEX, &mut records);
                        assert_ne!(std::hint::black_box(records)[6], [0; 4]);
                    }
                }
                took[way].push(start.elapsed().as_secs_f64() * 1e9 / TABLES as f64);
            }
            let [between, without, with] = took.map(|mut t| {
                t.sort_by(f64::total_cmp);
                t[t.len() / 2]
            });
            let (without, with) = (without - between, with - between);
            let place = if cold { "in no cache" } else { "just filled" };
            eprintln!("a table's records, {place}, step {step}: {without:.0} ns, asked for as it is set {with:.0} ns ({between:.0} ns between)");
        }
    }
}

//! Which of the queued operations a submission takes (`Live::TextureCopies`).
//!
//! A submission took all that was queued. When the reads of a burst land
//! together, that is hundreds of textures in one list, some 10 us each on the
//! submitting thread. But the title shows a texture at its next residency
//! update, up to four frames after its reads landed: until then no list can
//! read it. So a frame copies the textures somebody asked for, then the
//! others in the order they came for as long as they fit in [`BUDGET`], and
//! the rest waits, [`WAIT`] frames at most.
//!
//! What must hold: a texture's copies are ahead of every list that can read
//! it. A list reads it through a descriptor, and whoever makes one of a
//! texture that no drain has filled asks for the texture in the same step
//! ([`Hosted::texture`]). One made for a bind or by the title's copy is there
//! before the submission of the list that reads it starts, and the take ahead
//! of that list finds the texture asked for. One made by the drain itself,
//! after its take, has the drain take again before the lists go
//! ([`asked_for`], `Host::texture_send`).
//!
//! What is seen meanwhile: a slot that shows other levels of the texture goes
//! on showing them until the copies have run (`crate::texevents::hold`), as
//! before; one that has nothing to show asks for the texture there. A texture
//! that waits behind its handle's entry is seen by nobody. Asked for from the
//! start are the loaded handles' textures, which show at once and whose
//! exchanges are counted ([`TAKEN`]), and without lists made ahead those that
//! hold the card's scratch memory until they are copied ([`Op::GpuUpload`]).
//!
//! The operations of one texture stay in their order: what comes for one that
//! waits waits with it. Levels copied out of a texture that waits have that
//! one go first. Two textures do not depend on each other's order otherwise:
//! of those shown at one handle one after the other the later one stays,
//! whichever is sent first (`crate::texevents::handles_sent`).
//!
//! **Lists made ahead** (`Live::TextureSends`). What a texture costs the
//! submitting thread is the recording of its copies: over a microsecond for
//! each of its eight or nine levels, on any kind of list. The bursts that
//! waiting cannot spread are those somebody asks for: a whole job of the
//! title's update shows its textures in one frame, and each slot that has
//! nothing else to show asks for its texture there. But half of them or more
//! have waited since the frame before. So a take leaves all that may wait
//! to a thread of the layer's own, which records them in lists of
//! [`BATCH`] textures ([`Batch`]), and a submission only sends the lists: the
//! made ones up to the frame's share, and any that has a texture asked for or
//! has waited as long as it may. If such a one is not made yet the submitting
//! thread records it, as it does everything with the switch off. It also
//! begins early with those the other thread does not come to ([`STUCK`]).
//!
//! A list stands on its own, so that it may go with any submission: it has
//! every operation of its textures, and copies only out of textures that are
//! on the card. A texture of which a part is still to come, or that is copied
//! out of one that waits, waits beside the lists until that is over, no longer
//! than before; if it holds the card's scratch memory it does not wait there
//! but goes at once, as with the switch off. What comes for a texture of a
//! list goes behind that list.

use std::collections::hash_map::Entry;
use std::time::Duration;

use super::*;

/// The time of the submitting thread the copies nobody asked for may take in
/// one frame: half of what its texture work has (`crate::texevents::turns`),
/// as the slots are made after them.
const BUDGET: Duration = Duration::from_millis(2);
/// The frames a texture's operations wait at most, after the frame whose
/// submission left them.
const WAIT: u64 = 2;
/// The least and the most textures the budget is taken for, whatever one
/// took lately.
const TEXTURES: (usize, usize) = (64, 512);
/// The textures of a list made ahead at most. One that is asked for takes the
/// others of its list with it.
const BATCH: usize = 32;
/// The textures whose lists a frame sends unasked at least: each takes the
/// card 2 to 14 us, by its size. One that is on the card before its slot is
/// made needs no hold and no second making of the slot.
const UNASKED: usize = 320;
/// The lists given to the thread that makes them and not begun, at most.
const GIVEN: usize = 64;
/// One that came this long ago and is not made is of a thread that gets no
/// processor: it makes 1,500 textures in the time.
const STUCK: Duration = Duration::from_millis(20);
/// With no present for this long the next frame is taken to begin: a load
/// that presents seldom is not to pile up upload memory.
const LONGEST: Duration = Duration::from_millis(100);

/// The textures asked for since the last take, by address (one that is gone
/// since asks for nothing).
static WANTED: Mutex<Vec<usize>> = Mutex::new(Vec::new());

/// The copies of `hosted` are to go with the next take ([`Hosted::want`]).
pub(crate) fn wanted(hosted: &Hosted) {
    WANTED.lock().unwrap_or_else(|e| e.into_inner()).push(std::ptr::from_ref(hosted) as usize);
}

impl Op {
    /// The texture it fills or shows.
    fn texture(&self) -> &Arc<Hosted> {
        match self {
            Op::Upload { into, .. } | Op::GpuUpload { into, .. } | Op::Copy { into, .. } => into,
            Op::Shows { hosted, .. } => hosted,
        }
    }
}

fn at(hosted: &Arc<Hosted>) -> usize {
    Arc::as_ptr(hosted) as usize
}

/// What goes ahead of a submission: lists made ahead, then the operations
/// that are recorded with it, which may copy out of those lists' textures.
pub(crate) struct Going {
    pub(crate) batches: Vec<Arc<Batch>>,
    pub(crate) ops: Vec<Op>,
}

/// Textures that wait together, with every operation of theirs, and the list
/// of their copies once it is made.
pub(crate) struct Batch<L = crate::host::MipList> {
    ops: Vec<Op>,
    /// How many textures it shows.
    shows: usize,
    list: Mutex<Making<L>>,
}

/// Where a list made ahead stands.
enum Making<L> {
    Waits,
    /// The thread is at it.
    Begun,
    /// None: it could not be made.
    Made(Option<L>),
    /// Its submission has come.
    Gone,
}

/// What the submission a list goes with finds of it.
pub(crate) enum Found<L = crate::host::MipList> {
    Made(L),
    /// It is to be recorded now.
    ToRecord,
    /// The thread is at it: soon made.
    Begun,
}

impl<L> Batch<L> {
    fn new(ops: Vec<Op>) -> Self {
        let shows = ops.iter().filter(|op| matches!(op, Op::Shows { .. })).count();
        Batch { ops, shows, list: Mutex::new(Making::Waits) }
    }

    pub(crate) fn ops(&self) -> &[Op] {
        &self.ops
    }

    fn list(&self) -> std::sync::MutexGuard<'_, Making<L>> {
        self.list.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn made(&self) -> bool {
        matches!(*self.list(), Making::Made(_))
    }

    /// On the thread that makes the lists: this one by `record`, if its
    /// submission has not come. If that comes meanwhile and does not wait for
    /// the list, the list comes back.
    fn make(&self, record: impl FnOnce(&[Op]) -> Option<L>) -> Option<L> {
        {
            let mut list = self.list();
            if !matches!(*list, Making::Waits) {
                return None;
            }
            *list = Making::Begun;
        }
        // (Nothing is locked while it is recorded.)
        let made = record(&self.ops);
        let mut list = self.list();
        if !matches!(*list, Making::Begun) {
            return made;
        }
        *list = Making::Made(made);
        None
    }

    /// For the submission it goes with. One the thread is at is left to it
    /// the first time (`now` not set), and has to go the second.
    pub(crate) fn take(&self, now: bool) -> Found<L> {
        let mut list = self.list();
        if !now && matches!(*list, Making::Begun) {
            return Found::Begun;
        }
        match std::mem::replace(&mut *list, Making::Gone) {
            Making::Made(Some(made)) => {
                AHEAD.fetch_add(self.shows, Relaxed);
                Found::Made(made)
            }
            _ => {
                LATE.fetch_add(self.shows, Relaxed);
                Found::ToRecord
            }
        }
    }
}

/// Since [`counts`]: the textures whose list was made when its submission
/// came, those whose was not, and the time the lists took their thread, in
/// microseconds.
static AHEAD: AtomicUsize = AtomicUsize::new(0);
static LATE: AtomicUsize = AtomicUsize::new(0);
static MAKING_US: AtomicUsize = AtomicUsize::new(0);

/// The thread that makes lists ahead.
fn maker() -> Option<&'static Ahead<Arc<Batch>>> {
    static MAKER: OnceLock<Option<Ahead<Arc<Batch>>>> = OnceLock::new();
    MAKER
        .get_or_init(|| {
            Ahead::start("larp-mips-lists", GIVEN, |batch: Arc<Batch>| {
                static FIRST: std::sync::Once = std::sync::Once::new();
                FIRST.call_once(crate::host::frame_helper);
                let _zone = larp_tracy::zone!("mips: a list made ahead");
                let began = Instant::now();
                let Some(host) = crate::host::host() else { return };
                if let Some(unsent) = batch.make(|ops| host.mips_ahead(ops)) {
                    host.mips_unsent(unsent);
                }
                MAKING_US.fetch_add(began.elapsed().as_micros() as usize, Relaxed);
            })
        })
        .as_ref()
}

/// A list made ahead, or to be.
struct Listed {
    /// Its place among them all.
    number: u64,
    batch: Arc<Batch>,
    came: Instant,
    /// The last frame it may wait in.
    by: u64,
    /// One of its textures holds scratch memory of the card: it goes once it
    /// is made, whatever the frame sent.
    scratch: bool,
    /// The thread that makes it has it.
    given: bool,
    /// It goes with this submission, made or not.
    goes: bool,
}

/// What earlier takes left, and what this frame has taken.
struct Later {
    /// In the order queued.
    ops: Vec<Op>,
    /// The textures of `ops`, each with the last frame it may wait in.
    waits: FastMap<usize, u64>,
    /// The lists made ahead, in the order their textures came, those
    /// textures, each with the number of its list, and the last number.
    lists: VecDeque<Listed>,
    listed: FastMap<usize, u64>,
    numbered: u64,
    /// Frames as counted here; the present and the time the last began at.
    frame: u64,
    began: Option<(u64, Instant)>,
    /// Textures taken in this frame.
    taken: usize,
    /// What a texture took lately, in microseconds.
    each: f32,
    /// Since [`counts`]: textures taken, and those that waited and were asked
    /// for.
    copied: usize,
    asked_for: usize,
}

static LATER: Mutex<Later> = Mutex::new(Later::new());

impl Later {
    const fn new() -> Self {
        Later {
            ops: Vec::new(),
            waits: FastMap::with_hasher(FastHash::new()),
            lists: VecDeque::new(),
            listed: FastMap::with_hasher(FastHash::new()),
            numbered: 0,
            frame: 0,
            began: None,
            taken: 0,
            each: 12.0,
            copied: 0,
            asked_for: 0,
        }
    }

    /// Whether a frame begins with this take, after `present` presents.
    fn begins(&mut self, present: u64, now: Instant) -> bool {
        if self.began.is_some_and(|(at, since)| at == present && now.saturating_duration_since(since) < LONGEST) {
            return false;
        }
        self.began = Some((present, now));
        self.frame += 1;
        self.taken = 0;
        true
    }

    /// How many textures a frame takes for the budget.
    fn most(&self) -> usize {
        ((BUDGET.as_micros() as f32 / self.each) as usize).clamp(TEXTURES.0, TEXTURES.1)
    }

    /// A list of `textures` took `took` of the submitting thread.
    fn took(&mut self, textures: usize, took: Duration) {
        // (Of a short list most is the list's own; one that met a wait is
        // not to count for more than a slow one.)
        if textures >= 16 {
            let each = (took.as_micros() as f32 / textures as f32).min(50.0);
            self.each += (each - self.each) / 8.0;
        }
    }

    /// The operations that go ahead of this submission, of `new` and those
    /// left before. `asked`: the textures asked for since the last take.
    /// `begins`: this is the first of a frame. `all`: whatever there is.
    fn take(&mut self, mut new: Vec<Op>, asked: &[usize], begins: bool, all: bool) -> Vec<Op> {
        if self.ops.is_empty() && (all || self.taken + new.len() <= self.most()) {
            let textures = new.iter().filter(|op| matches!(op, Op::Shows { .. })).count();
            self.taken += textures;
            self.copied += textures;
            return new;
        }
        // What waits is gone through once a frame, and when one of its
        // textures is asked for or copied from. Else it goes on waiting, and
        // of what came since the frame takes its share: a burst lands ahead
        // of any of a frame's submissions, and of several of them.
        if !all && !begins && !asked.iter().any(|texture| self.waits.contains_key(texture)) {
            match self.sort(new, asked, false, false) {
                Ok(now) => return now,
                Err(back) => new = back,
            }
        }
        self.asked_for += asked.iter().filter(|texture| self.waits.remove(*texture).is_some()).count();
        let mut whole = std::mem::take(&mut self.ops);
        whole.append(&mut new);
        self.sort(whole, asked, true, all).unwrap_or_else(|back| back)
    }

    /// Takes of `ops` what goes now and leaves the rest. They are all there
    /// are (`whole`), or those that came since the last take: then what was
    /// left before stays, and they come back as they are if one that goes
    /// needs it.
    fn sort(&mut self, ops: Vec<Op>, asked: &[usize], whole: bool, all: bool) -> Result<Vec<Op>, Vec<Op>> {
        let mut goes: FastMap<usize, bool> = asked.iter().map(|&texture| (texture, true)).collect();
        // Those that may wait, in their order, with the last frame of each.
        let mut free = Vec::new();
        for op in &ops {
            let texture = op.texture();
            if let Entry::Vacant(entry) = goes.entry(at(texture)) {
                let before = self.waits.get(&at(texture)).copied();
                let by = before.unwrap_or(self.frame + WAIT);
                let go = all || !texture.may_wait() || by <= self.frame;
                if go && !whole && before.is_some() {
                    // (Asked for just now: what waits of it goes first.)
                    return Err(ops);
                }
                entry.insert(go);
                if !go && (whole || before.is_none()) {
                    free.push((at(texture), by));
                }
            }
        }
        // For the budget's worth, or past it: half of what has to go by the
        // next frame, a third of what has to by the one after, with what this
        // frame took already. So a burst goes in even parts, and more than
        // the budget lets through does not pile up. (What came since the last
        // take has till the frame after the next: it adds to the third only.)
        let now = ops.iter().filter(|op| matches!(op, Op::Shows { hosted, .. } if goes[&at(hosted)])).count();
        let gone = self.taken + now;
        let soon = free.iter().filter(|(_, by)| *by <= self.frame + 1).count();
        let left = if whole { 0 } else { self.waits.len() };
        let share = self.most().max((soon + gone).div_ceil(2)).max((left + free.len() + gone).div_ceil(3));
        for (texture, _) in free.iter().take(share.saturating_sub(gone)) {
            goes.insert(*texture, true);
        }
        // From the last back: what a source is filled from comes before it.
        for op in ops.iter().rev() {
            if let Op::Copy { from, into, .. } = op
                && goes[&at(into)]
            {
                if !whole && self.waits.contains_key(&at(from)) {
                    return Err(ops);
                }
                if let Some(go) = goes.get_mut(&at(from)) {
                    *go = true;
                }
            }
        }
        if whole {
            self.waits.clear();
        }
        self.waits.extend(free.into_iter().filter(|(texture, _)| !goes[texture]));
        let mut now = Vec::with_capacity(ops.len());
        let before = self.taken;
        for op in ops {
            if goes[&at(op.texture())] {
                self.taken += usize::from(matches!(op, Op::Shows { .. }));
                now.push(op);
            } else {
                // (It landed. The limit on textures made early is for those
                // that wait for their reads: these would use it up, and the
                // next ones be made on the submitting thread.)
                op.texture().early_drained();
                self.ops.push(op);
            }
        }
        self.copied += self.taken - before;
        Ok(now)
    }

    /// As [`Later::take`] with lists made ahead. `give` hands one to the
    /// thread that makes them, unless that has enough to do.
    fn take_lists(
        &mut self,
        new: Vec<Op>,
        asked: &[usize],
        begins: bool,
        now: Instant,
        mut give: impl FnMut(&Arc<Batch>) -> bool,
    ) -> Going {
        // What waits beside the lists is gone through as often as before.
        let mut look = begins || !new.is_empty();
        for texture in asked {
            if let Some(number) = self.listed.remove(texture) {
                self.list_goes(number);
                self.asked_for += 1;
            } else if self.waits.remove(texture).is_some() {
                self.asked_for += 1;
                look = true;
            }
        }
        let ops = if look { self.part(new, now) } else { Vec::new() };
        let batches = self.lists_that_go(now);
        for list in self.lists.iter_mut().filter(|list| !list.given) {
            list.given = give(&list.batch);
            if !list.given {
                break;
            }
        }
        Going { batches, ops }
    }

    /// List `number` goes with this submission.
    fn list_goes(&mut self, number: u64) {
        let place = self.lists.partition_point(|list| list.number < number);
        if let Some(list) = self.lists.get_mut(place).filter(|list| list.number == number) {
            list.goes = true;
        }
    }

    /// Parts `new` and what waits beside the lists: what is recorded with
    /// this submission comes back, every whole texture that stands on its own
    /// goes into a list, and the rest waits on.
    fn part(&mut self, new: Vec<Op>, came: Instant) -> Vec<Op> {
        struct Texture {
            goes: bool,
            by: u64,
            /// Copied only out of textures that are on the card.
            alone: bool,
            shown: bool,
            /// It holds scratch memory of the card.
            scratch: bool,
            /// Its place among the new lists.
            list: Option<usize>,
        }
        struct New {
            ops: Vec<Op>,
            textures: usize,
            by: u64,
            scratch: bool,
        }
        let mut ops = std::mem::take(&mut self.ops);
        ops.extend(new);
        let mut textures: FastMap<usize, Texture> = FastMap::default();
        let mut copies = false;
        for op in &ops {
            // (What a source is filled from comes before the copy out of it.)
            let alone = match op {
                Op::Copy { from, .. } => {
                    copies = true;
                    from.ready() && !textures.contains_key(&at(from))
                }
                _ => true,
            };
            let hosted = op.texture();
            let texture = textures.entry(at(hosted)).or_insert_with(|| {
                let by = self.waits.get(&at(hosted)).copied().unwrap_or(self.frame + WAIT);
                // (What came for it before may be in a list: that goes too.)
                let goes = !hosted.may_wait() || by <= self.frame || self.listed.contains_key(&at(hosted));
                Texture { goes, by, alone: true, shown: false, scratch: false, list: None }
            });
            texture.alone &= alone;
            texture.shown |= matches!(op, Op::Shows { .. });
            texture.scratch |= matches!(op, Op::GpuUpload { .. });
        }
        // (There are three or four pieces of scratch memory in all, and one
        // that a level is still in is not used again: with none left the
        // processors detile. So only a list may keep one, till it is made.)
        for texture in textures.values_mut() {
            texture.goes |= texture.scratch && !(texture.alone && texture.shown);
        }
        if copies {
            // From the last back, as in [`Later::sort`].
            for op in ops.iter().rev() {
                if let Op::Copy { from, into, .. } = op
                    && textures[&at(into)].goes
                    && let Some(source) = textures.get_mut(&at(from))
                {
                    source.goes = true;
                }
            }
        }
        let mut now = Vec::new();
        let mut lists: Vec<New> = Vec::new();
        for op in ops {
            let hosted = op.texture();
            let Some(texture) = textures.get_mut(&at(hosted)) else { continue };
            if texture.goes {
                let source = if let Op::Copy { from, .. } = &op { Some(from) } else { None };
                for before in [Some(hosted), source].into_iter().flatten() {
                    if let Some(&number) = self.listed.get(&at(before)) {
                        self.list_goes(number);
                    }
                }
                let shows = usize::from(matches!(op, Op::Shows { .. }));
                self.taken += shows;
                self.copied += shows;
                now.push(op);
                continue;
            }
            // (It landed: as in [`Later::sort`].)
            hosted.early_drained();
            if !(texture.alone && texture.shown) {
                self.ops.push(op);
                continue;
            }
            let place = *texture.list.get_or_insert_with(|| {
                if lists.last().is_none_or(|list| list.textures == BATCH) {
                    lists.push(New { ops: Vec::new(), textures: 0, by: u64::MAX, scratch: false });
                }
                let last = lists.len() - 1;
                lists[last].textures += 1;
                lists[last].by = lists[last].by.min(texture.by);
                last
            });
            lists[place].scratch |= matches!(op, Op::GpuUpload { .. });
            lists[place].ops.push(op);
        }
        self.waits.clear();
        self.waits.extend(textures.iter().filter(|(_, t)| !t.goes && t.list.is_none()).map(|(&at, t)| (at, t.by)));
        for New { ops, by, scratch, .. } in lists {
            self.numbered += 1;
            for op in &ops {
                if let Op::Shows { hosted, .. } = op {
                    self.listed.insert(at(hosted), self.numbered);
                }
            }
            self.lists.push_back(Listed {
                number: self.numbered,
                batch: Arc::new(Batch::new(ops)),
                came,
                by: if scratch { by.min(self.frame + 1) } else { by },
                scratch,
                given: false,
                goes: false,
            });
        }
        now
    }

    /// The lists that go with this submission: those that have to, and of the
    /// others the made ones in their order, for as long as the frame has a
    /// share left.
    fn lists_that_go(&mut self, now: Instant) -> Vec<Arc<Batch>> {
        let (mut gone, mut soon, mut left) = (self.taken, 0, self.waits.len());
        for list in &mut self.lists {
            list.goes |= list.by <= self.frame || (list.scratch && list.batch.made());
            let shows = list.batch.shows;
            if list.goes {
                gone += shows;
            } else {
                left += shows;
                soon += if list.by <= self.frame + 1 { shows } else { 0 };
            }
        }
        // As in [`Later::sort`]: what is past the usual share in even parts.
        let half = (soon + gone).div_ceil(2);
        let share = UNASKED.max(half).max((left + gone).div_ceil(3));
        // Then, of those the thread does not come to, half of what has to go
        // by the next frame: they would all have to be recorded ahead of that
        // one's first submission.
        for (made, share) in [(true, share), (false, half)] {
            for list in self.lists.iter_mut().filter(|list| !list.goes) {
                let shows = list.batch.shows;
                let may = made || now.saturating_duration_since(list.came) >= STUCK;
                if may && gone + shows <= share && list.batch.made() == made {
                    list.goes = true;
                    gone += shows;
                }
            }
        }
        let mut going = Vec::new();
        let listed = &mut self.listed;
        self.lists.retain(|list| {
            if !list.goes {
                return true;
            }
            for op in list.batch.ops() {
                if let Op::Shows { hosted, .. } = op {
                    listed.remove(&at(hosted));
                }
            }
            going.push(list.batch.clone());
            false
        });
        self.copied += gone - self.taken;
        self.taken = gone;
        going
    }

    /// Every list there is goes: from here on none is made ahead.
    fn all_lists(&mut self) -> Vec<Arc<Batch>> {
        self.listed.clear();
        let all: Vec<Arc<Batch>> = self.lists.drain(..).map(|list| list.batch).collect();
        let shows: usize = all.iter().map(|batch| batch.shows).sum();
        self.taken += shows;
        self.copied += shows;
        all
    }
}

/// What goes ahead of the submission about to start, of `new`, just taken
/// from the queue, and what the takes before left.
pub(super) fn going(new: Vec<Op>) -> Going {
    use crate::live::{Live, on};
    // (With nothing left for another frame there is no time to make a list.)
    let maker = if on(Live::TextureSends) && on(Live::TextureCopies) { maker() } else { None };
    let Some(maker) = maker else {
        let batches = later().all_lists();
        return Going { batches, ops: take(new) };
    };
    // The textures not made yet: those that make lists begin with the first.
    prepare_burst(&new);
    let asked = asked();
    let mut later = later();
    let now = Instant::now();
    let begins = later.begins(crate::queue::presented(), now);
    later.take_lists(new, &asked, begins, now, |batch| maker.give(batch.clone()) == Given::Queued)
}

/// [`going`] with no list made ahead.
pub(super) fn take(new: Vec<Op>) -> Vec<Op> {
    let asked = asked();
    let all = !crate::live::on(crate::live::Live::TextureCopies);
    let mut later = later();
    let begins = later.begins(crate::queue::presented(), Instant::now());
    later.take(new, &asked, begins, all)
}

fn later() -> std::sync::MutexGuard<'static, Later> {
    LATER.lock().unwrap_or_else(|e| e.into_inner())
}

/// The textures asked for since the last take. Called before the textures'
/// own marks are read: one asked for after this is in the next take's list,
/// whether its mark is seen in this one or not.
fn asked() -> Vec<usize> {
    std::mem::take(&mut *WANTED.lock().unwrap_or_else(|e| e.into_inner()))
}

/// Whether a texture that waits was asked for since the last take: by a slot
/// the drain made or held since.
pub(crate) fn asked_for() -> bool {
    let later = later();
    !(later.waits.is_empty() && later.listed.is_empty())
        && WANTED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|texture| later.waits.contains_key(texture) || later.listed.contains_key(texture))
}

/// A list with the copies of `textures` took the submitting thread `took`.
pub(crate) fn took(textures: usize, took: Duration) {
    later().took(textures, took);
}

/// For the line of a long frame: textures since this was last asked.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    /// Whose copies went, and those of them that waited and were asked for.
    pub(crate) copied: usize,
    pub(crate) asked_for: usize,
    /// Whose list was made ahead, and whose was to be and was not made when
    /// it had to go.
    pub(crate) ahead: usize,
    pub(crate) late: usize,
    /// That wait now.
    pub(crate) wait: usize,
    /// The time lists made ahead took their thread, in microseconds.
    pub(crate) making_us: usize,
}

pub(crate) fn counts() -> Counts {
    let mut later = later();
    Counts {
        copied: std::mem::take(&mut later.copied),
        asked_for: std::mem::take(&mut later.asked_for),
        ahead: AHEAD.swap(0, Relaxed),
        late: LATE.swap(0, Relaxed),
        wait: later.waits.len() + later.listed.len(),
        making_us: MAKING_US.swap(0, Relaxed),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn textures(n: usize) -> Vec<Arc<Hosted>> {
        (0..n).map(|_| Hosted::for_compaction_test(0)).collect()
    }

    fn copy(from: &Arc<Hosted>, into: &Arc<Hosted>) -> Op {
        Op::Copy { from: from.clone(), into: into.clone(), subresources: Vec::new() }
    }

    fn shows(hosted: &Arc<Hosted>) -> Op {
        Op::Shows { handle: at(hosted) as u64, hosted: hosted.clone() }
    }

    /// The textures of a load: each filled (by a copy out of `source`, for
    /// want of a device), then shown.
    fn load(source: &Arc<Hosted>, of: &[Arc<Hosted>]) -> Vec<Op> {
        of.iter().flat_map(|t| [copy(source, t), shows(t)]).collect()
    }

    /// A texture on the card.
    fn source() -> Arc<Hosted> {
        let source = Hosted::for_compaction_test(0);
        source.set_sent(1);
        source
    }

    /// With room for 100 textures a frame.
    fn later() -> Later {
        let mut later = Later { each: BUDGET.as_micros() as f32 / 100.0, ..Later::new() };
        later.begins(0, Instant::now());
        later
    }

    /// The textures shown by `ops`, each filled before.
    fn shown(ops: &[Op]) -> Vec<usize> {
        let mut filled = Vec::new();
        let mut out = Vec::new();
        for op in ops {
            match op {
                Op::Copy { into, .. } => filled.push(at(into)),
                Op::Shows { hosted, .. } => {
                    assert!(filled.contains(&at(hosted)), "shown before it is filled");
                    out.push(at(hosted));
                }
                _ => unreachable!(),
            }
        }
        out
    }

    fn places(of: &[Arc<Hosted>]) -> Vec<usize> {
        of.iter().map(at).collect()
    }

    /// The takes of the submissions of frame `frame`, with `new` queued
    /// before the first.
    fn frame(later: &mut Later, frame: u64, new: Vec<Op>) -> Vec<Op> {
        let now = Instant::now();
        assert!(later.begins(frame, now));
        let mut ops = later.take(new, &[], true, false);
        for _ in 0..8 {
            assert!(!later.begins(frame, now));
            ops.append(&mut later.take(Vec::new(), &[], false, false));
        }
        ops
    }

    #[test]
    fn what_fits_in_the_budget_goes_at_once() {
        let (source, all) = (source(), textures(170));
        let mut later = later();
        assert_eq!(shown(&later.take(load(&source, &all[..50]), &[], false, false)), places(&all[..50]));
        assert!(later.ops.is_empty() && later.waits.is_empty());
        // The frame has room for as few operations again, then for the first
        // of what comes, then for none.
        assert_eq!(shown(&later.take(load(&source, &all[50..75]), &[], false, false)), places(&all[50..75]));
        assert_eq!(shown(&later.take(load(&source, &all[75..150]), &[], false, false)), places(&all[75..100]));
        assert!(later.take(load(&source, &all[150..]), &[], false, false).is_empty());
        assert_eq!((later.taken, later.waits.len(), later.ops.len()), (100, 70, 140));
        // The next frame has it for all that is left.
        assert_eq!(shown(&frame(&mut later, 1, Vec::new())), places(&all[100..]));
        assert!(later.ops.is_empty() && later.waits.is_empty());
    }

    #[test]
    fn a_burst_in_the_middle_of_a_frame_goes_in_even_parts_too() {
        let (source, all) = (source(), textures(950));
        let mut later = later();
        // Before it, the frame took a few.
        assert_eq!(shown(&later.take(load(&source, &all[..50]), &[], true, false)), places(&all[..50]));
        let mut out = shown(&later.take(load(&source, &all[50..]), &[], false, false));
        assert_eq!(out.len(), 267, "a third of the frame's, with what it took already");
        assert!(later.take(Vec::new(), &[], false, false).is_empty());
        for n in 1..3 {
            let took = shown(&frame(&mut later, n, Vec::new()));
            assert!((316..=317).contains(&took.len()), "{} in frame {n}", took.len());
            out.extend(took);
        }
        assert_eq!(out, places(&all[50..]), "in the order they came");
        assert!(later.ops.is_empty() && later.waits.is_empty());
    }

    #[test]
    fn a_burst_that_lands_ahead_of_several_submissions_goes_in_even_parts_too() {
        let (source, all) = (source(), textures(1200));
        let mut later = later();
        let mut parts = [0; 3];
        let mut seen = std::collections::HashSet::new();
        let mut count = |part: &mut usize, ops: Vec<Op>| {
            let took = shown(&ops);
            *part += took.len();
            took.into_iter().for_each(|texture| assert!(seen.insert(texture), "it goes once"));
        };
        assert!(later.take(Vec::new(), &[], true, false).is_empty());
        for new in all.chunks(200) {
            count(&mut parts[0], later.take(load(&source, new), &[], false, false));
        }
        assert_eq!((later.taken, later.waits.len(), later.ops.len()), (400, 800, 1600));
        count(&mut parts[1], frame(&mut later, 1, Vec::new()));
        count(&mut parts[2], frame(&mut later, 2, Vec::new()));
        assert_eq!(parts, [400; 3]);
        // One that comes while others wait, and is copied out of the last of
        // them, goes behind it.
        let all = textures(301);
        frame(&mut later, 3, load(&source, &all[..300]));
        assert_eq!(later.waits.len(), 200);
        later.taken = 0;
        let took = shown(&later.take(vec![copy(&all[299], &all[300]), shows(&all[300])], &[], false, false));
        assert!(!took.contains(&at(&all[300])) || took.contains(&at(&all[299])));
        let mut rest = took;
        (4..6).for_each(|n| rest.extend(shown(&frame(&mut later, n, Vec::new()))));
        let place = |t: &Arc<Hosted>| rest.iter().position(|texture| *texture == at(t)).unwrap();
        assert!(place(&all[299]) < place(&all[300]));
        assert!(later.ops.is_empty() && later.waits.is_empty());
    }

    #[test]
    fn what_waits_does_not_hold_back_making_textures_early() {
        if crate::descriptor::stage::run_isolated("mips::share::tests::what_waits_does_not_hold_back_making_textures_early") {
            return;
        }
        let undrained = || crate::texevents::early_undrained().0;
        let (source, all) = (source(), textures(400));
        all.iter().for_each(|t| t.made_early_for_test());
        assert_eq!(undrained(), 400);
        let mut later = later();
        let took = shown(&later.take(load(&source, &all), &[], false, false));
        assert_eq!((took.len(), later.waits.len()), (134, 266));
        // Those that go count until their copies are recorded.
        assert_eq!(undrained(), 134);
        all.iter().for_each(|t| t.drained());
        assert_eq!(undrained(), 0, "each is counted off once");
    }

    #[test]
    fn a_burst_goes_in_even_parts_and_none_waits_past_its_limit() {
        let (source, all) = (source(), textures(900));
        let mut later = later();
        let mut out = Vec::new();
        for (n, new) in [load(&source, &all), Vec::new(), Vec::new()].into_iter().enumerate() {
            let took = shown(&frame(&mut later, n as u64 + 1, new));
            assert_eq!(took.len(), 300);
            out.extend(took);
        }
        assert_eq!(out, places(&all), "in the order they came");
        assert!(later.ops.is_empty() && later.waits.is_empty());
    }

    #[test]
    fn more_than_the_budget_lets_through_does_not_pile_up() {
        let source = source();
        let mut later = later();
        for n in 1..40 {
            let took = shown(&frame(&mut later, n, load(&source, &textures(400)))).len();
            assert!(later.waits.len() <= 800, "{} wait", later.waits.len());
            assert!(later.waits.values().all(|by| *by > later.frame));
            assert_eq!(later.waits.len() * 2, later.ops.len());
            // It comes up to what lands a frame, and never above it.
            assert!(took <= 400 && (n < 12 || took >= 390), "{took} in frame {n}");
        }
    }

    #[test]
    fn a_texture_asked_for_goes_next_with_what_it_is_copied_from() {
        let (source, all) = (source(), textures(400));
        let mut later = later();
        // The last is copied out of the one before it.
        let mut ops = load(&source, &all[..399]);
        ops.extend([copy(&all[398], &all[399]), shows(&all[399])]);
        assert_eq!(frame(&mut later, 1, ops).len(), 2 * 134);
        assert_eq!(later.waits.len(), 266);
        all[399].want();
        assert!(!all[399].may_wait() && all[398].may_wait());
        let took = later.take(Vec::new(), &[at(&all[399])], false, false);
        assert_eq!(shown(&took), [at(&all[398]), at(&all[399])]);
        assert_eq!(later.waits.len(), 264);
        assert_eq!((later.copied, later.asked_for), (136, 1));
        // Asked for before its operations came: it does not wait.
        let new = textures(1);
        new[0].want();
        assert_eq!(shown(&later.take(load(&source, &new), &[], false, false)), places(&new));
        // Copied out of one that waits, which goes with it.
        let new = textures(1);
        new[0].want();
        let took = later.take(vec![copy(&all[300], &new[0]), shows(&new[0])], &[], false, false);
        assert_eq!(shown(&took), [at(&all[300]), at(&new[0])]);
        assert_eq!(later.waits.len(), 263);
    }

    #[test]
    fn what_comes_for_a_waiting_texture_waits_with_it() {
        let (source, all) = (source(), textures(301));
        let mut later = later();
        // The last is filled in two reads, and shown after the second.
        let mut ops = load(&source, &all[..300]);
        ops.push(copy(&source, &all[300]));
        frame(&mut later, 1, ops);
        assert!(later.take(vec![copy(&source, &all[300]), shows(&all[300])], &[], false, false).is_empty());
        let took: Vec<Op> = [2, 3].into_iter().flat_map(|n| frame(&mut later, n, Vec::new())).collect();
        assert_eq!(took.iter().filter(|op| Arc::ptr_eq(op.texture(), &all[300])).count(), 3);
        assert!(matches!(took.last(), Some(Op::Shows { hosted, .. }) if Arc::ptr_eq(hosted, &all[300])));
        assert!(later.ops.is_empty() && later.waits.is_empty());
    }

    #[test]
    fn a_mark_seen_before_its_asking_keeps_the_order() {
        let (source, all) = (source(), textures(400));
        let mut later = later();
        let mut ops = load(&source, &all[..399]);
        ops.push(copy(&source, &all[399]));
        frame(&mut later, 1, ops);
        // Another thread asks for it past the moment this take read who was
        // asked for: its last operations do not go ahead of its first.
        all[399].want();
        let took = later.take(vec![copy(&source, &all[399]), shows(&all[399])], &[], false, false);
        assert_eq!(took.iter().filter(|op| Arc::ptr_eq(op.texture(), &all[399])).count(), 3);
        assert_eq!(shown(&took), [at(&all[399])]);
        assert!(!later.waits.contains_key(&at(&all[399])));
    }

    #[test]
    fn a_texture_on_the_card_does_not_wait() {
        let source = source();
        let mut later = later();
        frame(&mut later, 1, load(&source, &textures(400)));
        // Found there, it only shows at another handle.
        assert_eq!(later.take(vec![shows(&source)], &[], false, false).len(), 1);
        assert_eq!(later.waits.len(), 266);
    }

    #[test]
    fn the_switch_off_lets_everything_go_in_order() {
        let (source, all) = (source(), textures(500));
        let mut later = later();
        let mut out = shown(&frame(&mut later, 1, load(&source, &all[..400])));
        assert_eq!(out.len(), 134);
        out.extend(shown(&later.take(load(&source, &all[400..]), &[], false, true)));
        assert_eq!(out, places(&all));
        assert!(later.ops.is_empty() && later.waits.is_empty());
        // And nothing waits from then on, whatever the frame took.
        assert_eq!(later.take(load(&source, &textures(300)), &[], false, true).len(), 600);
        assert!(later.ops.is_empty() && later.waits.is_empty());
    }

    #[test]
    fn a_long_time_with_no_present_counts_as_a_frame() {
        let mut later = later();
        let now = Instant::now();
        assert!(later.begins(7, now));
        assert!(!later.begins(7, now + LONGEST / 2));
        assert!(later.begins(7, now + LONGEST));
        assert!(!later.begins(7, now + LONGEST + LONGEST / 2));
        assert!(later.begins(8, now + LONGEST + LONGEST / 2));
    }

    #[test]
    fn the_budget_follows_what_a_texture_takes() {
        let mut later = later();
        assert_eq!(later.most(), 100);
        // A few textures tell nothing.
        later.took(4, Duration::from_millis(4));
        assert_eq!(later.most(), 100);
        (0..64).for_each(|_| later.took(100, Duration::from_millis(1)));
        assert!((190..=210).contains(&later.most()), "{}", later.most());
        (0..64).for_each(|_| later.took(1_000, Duration::from_micros(100)));
        assert_eq!(later.most(), TEXTURES.1);
        // One wait of 100 ms does not stand for a slow card.
        let before = later.each;
        later.took(20, Duration::from_millis(100));
        assert!(later.each < before + 7.0);
        (0..64).for_each(|_| later.took(20, Duration::from_millis(100)));
        assert_eq!(later.most(), TEXTURES.0);
    }

    /// The takes with lists made ahead, and the lists given to be made.
    struct Lists {
        later: Later,
        given: Vec<Arc<Batch>>,
        begins: bool,
        now: Instant,
    }

    fn joined(mut first: Vec<Op>, second: Vec<Op>) -> Vec<Op> {
        first.extend(second);
        first
    }

    impl Lists {
        fn new() -> Self {
            Lists { later: later(), given: Vec::new(), begins: true, now: Instant::now() }
        }

        fn frame(&mut self) {
            assert!(self.later.begins(self.later.frame, Instant::now()));
            self.begins = true;
        }

        /// The textures of the lists that go with the next submission, each
        /// filled before it is shown, and the operations recorded with it.
        fn take(&mut self, new: Vec<Op>, asked: &[usize]) -> (Vec<usize>, Vec<Op>) {
            let begins = std::mem::take(&mut self.begins);
            let given = &mut self.given;
            let going = self.later.take_lists(new, asked, begins, self.now, |batch| {
                given.push(batch.clone());
                true
            });
            (going.batches.iter().flat_map(|batch| shown(batch.ops())).collect(), going.ops)
        }

        /// The thread is through with the lists given so far.
        fn made(&mut self) {
            for batch in self.given.drain(..) {
                assert!(batch.make(|_| None).is_none());
            }
        }

        fn empty(&self) -> bool {
            let later = &self.later;
            later.ops.is_empty() && later.waits.is_empty() && later.lists.is_empty() && later.listed.is_empty()
        }
    }

    #[test]
    fn what_may_wait_is_left_to_lists_made_ahead() {
        let (source, all) = (source(), textures(100));
        let mut lists = Lists::new();
        let (listed, now) = lists.take(load(&source, &all), &[]);
        assert!(listed.is_empty() && now.is_empty());
        assert_eq!(lists.given.iter().map(|batch| batch.shows).collect::<Vec<_>>(), [32, 32, 32, 4]);
        assert_eq!((lists.later.listed.len(), lists.later.taken), (100, 0));
        // None is made yet: they wait. Then two are, whichever.
        assert!(lists.take(Vec::new(), &[]).0.is_empty());
        for list in [3, 1] {
            assert!(lists.given.remove(list).make(|_| None).is_none());
        }
        let mut out = lists.take(Vec::new(), &[]).0;
        assert_eq!(out, [places(&all[32..64]), places(&all[96..])].concat());
        lists.made();
        out.extend(lists.take(Vec::new(), &[]).0);
        assert_eq!(out[36..], places([&all[..32], &all[64..96]].concat().as_slice()));
        assert_eq!((lists.later.taken, lists.later.copied), (100, 100));
        assert!(lists.empty());
        // One that nobody made goes in its last frame all the same.
        lists.take(load(&source, &textures(5)), &[]);
        for left in [1, 0] {
            lists.frame();
            assert_eq!(lists.take(Vec::new(), &[]).0.len(), 5 * (1 - left));
        }
        assert!(lists.empty());
    }

    #[test]
    fn a_burst_of_lists_goes_in_even_parts() {
        let (source, all) = (source(), textures(1500));
        let mut lists = Lists::new();
        assert!(lists.take(load(&source, &all), &[]).0.is_empty());
        lists.made();
        let (mut parts, mut out) = (Vec::new(), Vec::new());
        for _ in 0..3 {
            let before = out.len();
            (0..9).for_each(|_| out.extend(lists.take(Vec::new(), &[]).0));
            parts.push(out.len() - before);
            lists.frame();
        }
        assert_eq!(parts, [480, 508, 512], "whole lists of 32, and a last one of 28");
        let mut all = places(&all);
        all.sort_unstable();
        out.sort_unstable();
        assert_eq!(out, all, "each goes once");
        assert!(lists.empty());
    }

    #[test]
    fn a_burst_nobody_makes_is_not_left_to_one_submission() {
        let (source, all) = (source(), textures(600));
        for made in [0, 3] {
            let mut lists = Lists::new();
            assert!(lists.take(load(&source, &all), &[]).0.is_empty());
            // It has till the frame after the next: time enough, so far.
            lists.now += 2 * STUCK;
            assert!(lists.take(Vec::new(), &[]).0.is_empty());
            lists.frame();
            lists.now -= STUCK + STUCK / 2;
            assert!(lists.take(Vec::new(), &[]).0.is_empty(), "the thread may be at them");
            // It got to a few.
            for batch in lists.given.drain(..made) {
                assert!(batch.make(|_| None).is_none());
            }
            assert_eq!(lists.take(Vec::new(), &[]).0.len(), made * 32);
            lists.now += STUCK;
            let parts: Vec<usize> = (0..3).map(|_| lists.take(Vec::new(), &[]).0.len()).collect();
            assert_eq!(parts, [288 - made * 32, 0, 0], "half, with those that were made");
            lists.frame();
            assert_eq!(lists.take(Vec::new(), &[]).0.len(), 312);
            assert!(lists.empty());
        }
    }

    #[test]
    fn one_asked_for_takes_its_list_with_it_made_or_not() {
        let (source, all) = (source(), textures(400));
        let mut lists = Lists::new();
        lists.take(load(&source, &all), &[]);
        all[40].want();
        assert_eq!(lists.take(Vec::new(), &[at(&all[40])]).0, places(&all[32..64]));
        assert_eq!((lists.later.copied, lists.later.asked_for), (32, 1));
        // Asked for on its way: nothing goes again.
        all[41].want();
        assert!(lists.take(Vec::new(), &[at(&all[41])]).0.is_empty());
        assert_eq!(lists.later.asked_for, 1);
        // One asked for before its operations come is recorded with the
        // submission, and so is one on the card already.
        let new = textures(1);
        new[0].want();
        let (listed, now) = lists.take(joined(load(&source, &new), vec![shows(&source)]), &[at(&new[0])]);
        assert!(listed.is_empty() && now.len() == 3);
    }

    #[test]
    fn a_texture_with_a_part_still_to_come_waits_beside_the_lists() {
        let (source, all) = (source(), textures(2));
        let mut lists = Lists::new();
        lists.take(vec![copy(&source, &all[0]), copy(&source, &all[1])], &[]);
        assert!(lists.given.is_empty() && lists.later.waits.len() == 2);
        // The rest of the first: it is whole.
        let (listed, now) = lists.take(vec![copy(&source, &all[0]), shows(&all[0])], &[]);
        assert!(listed.is_empty() && now.is_empty());
        assert_eq!(lists.given.iter().map(|batch| batch.ops().len()).collect::<Vec<_>>(), [3]);
        // The other goes with what there is of it in its last frame.
        lists.frame();
        assert!(lists.take(Vec::new(), &[]).1.is_empty());
        lists.frame();
        let (listed, now) = lists.take(Vec::new(), &[]);
        assert_eq!((listed, now.len()), (places(&all[..1]), 1));
        assert!(lists.empty());
    }

    #[test]
    fn one_with_scratch_memory_of_the_card_waits_for_its_list_alone() {
        let source = source();
        let detiled = |into: &Arc<Hosted>| Op::GpuUpload {
            into: into.clone(),
            subresource: 0,
            prepared: crate::detile_gpu::Prepared::for_test(super::super::loaded_tests::buffer()),
        };
        let listed = |lists: &mut Lists| lists.later.take_lists(Vec::new(), &[], false, Instant::now(), |_| true).batches.len();
        // Whole: it goes once its list is made, whatever the frame sent.
        let new = textures(1);
        let mut lists = Lists::new();
        lists.take(vec![detiled(&new[0]), shows(&new[0])], &[]);
        assert_eq!((lists.given.len(), listed(&mut lists)), (1, 0));
        lists.later.taken = 2 * UNASKED;
        lists.made();
        assert_eq!(listed(&mut lists), 1);
        assert!(lists.empty());
        // Made or not, in the next frame at the latest.
        lists.take(vec![detiled(&new[0]), shows(&new[0])], &[]);
        assert!(lists.later.begins(lists.later.frame, Instant::now()));
        assert_eq!(listed(&mut lists), 1);
        // With a part still to come, or copied out of one that waits, it can
        // be in no list: it goes at once, with what it is copied from.
        let new = textures(3);
        let mut lists = Lists::new();
        let mut ops = vec![detiled(&new[0]), copy(&source, &new[1]), shows(&new[1])];
        ops.extend([detiled(&new[2]), copy(&new[1], &new[2]), shows(&new[2])]);
        assert_eq!(lists.take(ops, &[]).1.len(), 6);
        assert!(lists.given.is_empty() && lists.empty());
    }

    #[test]
    fn what_is_copied_out_of_one_that_waits_goes_behind_its_list() {
        let (source, all) = (source(), textures(2));
        let next = |n: usize, of: &Arc<Hosted>| -> Vec<Op> {
            let next = Hosted::for_compaction_test(n as u64);
            vec![copy(of, &next), shows(&next)]
        };
        let mut lists = Lists::new();
        lists.take(joined(load(&source, &all), next(1, &all[0])), &[]);
        // (Its source is filled in the same take: it is in no list.)
        assert_eq!((lists.given.len(), lists.given[0].shows, lists.later.waits.len()), (1, 2, 1));
        // It is asked for: the source's list goes first.
        let Op::Copy { into, .. } = &lists.later.ops[0] else { unreachable!() };
        let into = into.clone();
        into.want();
        let (listed, now) = lists.take(Vec::new(), &[at(&into)]);
        assert_eq!(listed, places(&all));
        assert!(matches!(&now[..], [Op::Copy { from, .. }, Op::Shows { hosted, .. }] if Arc::ptr_eq(from, &all[0]) && Arc::ptr_eq(hosted, &into)));
        assert!(lists.empty());
        // Once the source is on the card, a list may copy out of it.
        all.iter().for_each(|texture| texture.set_sent(1));
        lists.given.clear();
        lists.take(next(2, &all[1]), &[]);
        assert_eq!(lists.given.len(), 1);
    }

    #[test]
    fn what_comes_for_a_texture_of_a_list_goes_behind_it() {
        let (source, all) = (source(), textures(40));
        let mut lists = Lists::new();
        lists.take(load(&source, &all), &[]);
        // Found by its name before it was sent, it shows at a second handle.
        let second = Op::Shows { handle: 7, hosted: all[35].clone() };
        let (listed, now) = lists.take(vec![second], &[]);
        assert_eq!(listed, places(&all[32..]));
        assert!(matches!(&now[..], [Op::Shows { handle: 7, .. }]));
        assert_eq!(lists.later.listed.len(), 32);
    }

    #[test]
    fn a_list_the_thread_had_no_room_for_is_given_again() {
        let (source, all) = (source(), textures(100));
        let mut later = later();
        let mut given = 0;
        for room in [1, 0, 2, 9] {
            let mut room = room;
            let new = if later.lists.is_empty() { load(&source, &all) } else { Vec::new() };
            later.take_lists(new, &[], false, Instant::now(), |_| {
                let takes = room > 0;
                (room, given) = (room - i32::from(takes), given + i32::from(takes));
                takes
            });
        }
        assert_eq!(given, 4);
        assert!(later.lists.iter().all(|list| list.given));
    }

    #[test]
    fn a_flip_of_the_switch_leaves_nothing_behind() {
        let (source, all) = (source(), textures(300));
        let mut lists = Lists::new();
        // Off: some are left beside the lists. On: they go into lists.
        let mut out = shown(&frame(&mut lists.later, 1, load(&source, &all[..200])));
        assert_eq!(out.len(), 100);
        assert!(lists.take(load(&source, &all[200..260]), &[]).0.is_empty());
        assert_eq!((lists.later.listed.len(), lists.later.waits.len()), (160, 0));
        // Off again: the lists all go, made or not, and what came is taken as
        // ever.
        assert!(lists.given.remove(0).make(|_| None).is_none());
        out.extend(lists.later.all_lists().iter().flat_map(|batch| shown(batch.ops())));
        assert_eq!(lists.later.taken, 260);
        assert!(lists.empty());
        out.extend(shown(&lists.later.take(load(&source, &all[260..]), &[], false, true)));
        assert_eq!(out, places(&all));
        assert!(lists.empty());
    }

    #[test]
    fn a_list_goes_once_whoever_records_it() {
        let batch = || Batch::<u32>::new(Vec::new());
        // Made in time.
        let list = batch();
        assert!(list.make(|_| Some(1)).is_none() && list.made());
        assert!(matches!(list.take(false), Found::Made(1)));
        // Its submission comes before the thread does.
        let list = batch();
        assert!(matches!(list.take(false), Found::ToRecord));
        assert!(list.make(|_| unreachable!()).is_none() && !list.made());
        // It comes while the thread is at it, which gets done, or does not.
        let list = batch();
        assert!(list.make(|_| matches!(list.take(false), Found::Begun).then_some(2)).is_none());
        assert!(matches!(list.take(true), Found::Made(2)));
        let list = batch();
        let unsent = list.make(|_| {
            assert!(matches!(list.take(false), Found::Begun) && matches!(list.take(true), Found::ToRecord));
            Some(3)
        });
        assert_eq!(unsent, Some(3));
        // It could not be made.
        let list = batch();
        assert!(list.make(|_| None).is_none() && list.made());
        assert!(matches!(list.take(false), Found::ToRecord));
    }

    /// With lists made ahead: the list of a texture that a slot made by the
    /// drain shows goes before the submission's own.
    #[test]
    fn a_drain_sends_the_list_its_slot_asks_for() {
        if crate::descriptor::stage::run_isolated("mips::share::tests::a_drain_sends_the_list_its_slot_asks_for") {
            return;
        }
        let (source, all) = (source(), textures(100));
        let take = |new| super::later().take_lists(new, &asked(), false, Instant::now(), |_| true);
        assert!(take(load(&source, &all)).batches.is_empty() && !asked_for());
        assert_eq!(counts().wait, 100);
        all[70].failed_for_test();
        assert!(all[70].texture(crate::texevents::Maker::Slot).is_none());
        assert!(asked_for());
        let going = take(Vec::new());
        assert_eq!(shown(going.batches[0].ops()), places(&all[64..96]));
        assert!(matches!(going.batches[0].take(false), Found::ToRecord));
        assert!(going.batches.len() == 1 && going.ops.is_empty() && !asked_for());
        assert_eq!(counts(), Counts { copied: 32, asked_for: 1, late: 32, wait: 68, ..Counts::default() });
    }

    /// The queue, the marks and the takes together: what a slot made by the
    /// drain asks for goes before the submission's lists.
    #[test]
    fn a_drain_takes_again_what_its_slots_ask_for() {
        if crate::descriptor::stage::run_isolated("mips::share::tests::a_drain_takes_again_what_its_slots_ask_for") {
            return;
        }
        let (source, all) = (source(), textures(900));
        queue(load(&source, &all));
        let first = shown(&super::super::take());
        assert_eq!(first, places(&all[..first.len()]));
        assert!(first.len() < 900 && !asked_for());
        // Asked for while it is on its way already: nothing to take again.
        all[0].want();
        assert!(!asked_for());
        // A view of one that waits (its making fails here, with no device).
        assert!(all[899].may_wait());
        all[899].failed_for_test();
        assert!(all[899].texture(crate::texevents::Maker::Slot).is_none());
        assert!(!all[899].may_wait() && asked_for());
        // (Others go with it if the time makes this the first of a frame.)
        assert!(shown(&super::super::take()).contains(&at(&all[899])));
        assert!(!asked_for());
        // A loaded handle's exchange never waits: it is counted as taken.
        let loaded = textures(1);
        queue([copy(&source, &loaded[0])]);
        OPS.lock().unwrap().show(1, loaded[0].clone(), true);
        assert!(shown(&super::super::take()).contains(&at(&loaded[0])));
        assert_eq!(TAKEN.load(Relaxed), 1);
    }
}

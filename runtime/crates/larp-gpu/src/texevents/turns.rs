//! Slots of mip handles that wait for their turn (`Live::TextureCopies`).
//!
//! When the levels of a texture change, the title writes the view of the
//! texture's slot again. In a fast drive its residency update does so for
//! hundreds of textures in one frame, and the drain ahead of the next
//! submission made the host slots of them all: up to 25 ms of one
//! submission. Of the title's own slot of a mip handle, such a write does
//! not have to be seen in that very frame ([`Write`]):
//!
//! - A texture that loads levels moves to another handle first, at the
//!   levels it has: nothing changes for the eye. Two frames later the title
//!   writes the slot again, from the first level it loaded, and lets the old
//!   handle go. Made at both writes, the first descriptor lived two frames.
//!   The slot waits for the second write and is made once.
//! - A slot written with other levels of the texture it shows keeps the
//!   levels it has for up to [`LEVELS_WAIT`] frames more.
//! - Before the title takes levels from a texture it writes the view without
//!   them, of the coarsest level alone if all are to go, and waits two frames
//!   or a few more: no list is to read memory it gives back. The host texture
//!   stays until the last list that may read it has run, whatever the view
//!   shows. As a rule the handle goes next: the descriptor without the levels
//!   lived for those few frames. So the slot keeps the levels it has
//!   ([`Write::Fewer`], `Live::TextureWork`), and is not made at all if the
//!   texture goes within [`FEWER_WAIT`] frames.
//!
//! What waits is made in the order it came, ahead of each submission, for
//! as long as the texture work of the frame has taken less than [`BUDGET`].
//! Frames are counted by the presents: the time from one to the next is what
//! a long frame is seen by.
//! The budget gives way to the limits: what waits is spread evenly over the
//! frames it has left ([`Turns::share`]), and what has none left is made at
//! once, however much came.
//!
//! A slot that shows nothing, another texture, or a texture whose memory the
//! title released does not wait here, nor does one the title may have given
//! to another texture without the layer being told: it is made at the next
//! drain, as every slot is with the switch off.
//!
//! A slot that waits shows what it showed. The host slot holds that texture
//! itself, so its memory stays; the registry goes on naming it, and once the
//! title releases it the texture is kept here rather than by a linger, which
//! would keep it for frames after the slot was made ([`let_go`]). The making
//! reads the record as it is then and judges it as any other ([`super::hold`]),
//! so whatever happened to the slot meanwhile is seen: one that a bind or a
//! copy made since, or that is another view's now, is left as it is
//! (`crate::descriptor::mirror_batch`).
//!
//! Lock order: [`TURNS`] is taken last, and nothing is made or let go under
//! it.

use std::collections::VecDeque;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use super::{Hosted, Registry, address, linger, lock, same_but_place, same_texture, with_registry};
use crate::descriptor::View;
use crate::host::FastMap;
use crate::live::{Live, on};
use crate::queue::presented;

/// The time of the submitting thread the texture work of one frame is to
/// stay under (`Host::texture_send`, over the frame's submissions).
const BUDGET: Duration = Duration::from_millis(4);
/// The frames a slot keeps the levels it had, after the frame of the write.
const LEVELS_WAIT: u64 = 2;
/// The frames a slot whose texture moved waits for the title's second write,
/// which comes two frames after the first. It shows the right levels all the
/// while: past this it takes its turn like the others.
const MOVES_WAIT: u64 = 4;
/// The frames a slot written without its finest levels waits for the release
/// of the texture: the title's two, those its job may have to wait for a read
/// or for its turn, and one to spare. It shows more than it has to all the
/// while.
const FEWER_WAIT: u64 = 8;
/// Slots made between two looks at the clock.
const CHUNK: usize = 16;
/// Slots made ahead of one submission while none of them has to be: the
/// card is not to wait for the share of a whole frame.
const MOST_AHEAD: usize = 64;

/// What the title's write of a slot's view asks of the drain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Write {
    /// The slot is made at the next drain, after the event's copy.
    Now,
    /// The slot shows other levels of the same texture.
    Levels,
    /// The slot shows these levels of the same texture, of another handle.
    Moves,
    /// The slot shows these levels of this very handle, and finer ones.
    Fewer,
    /// The slot shows this very view, and the record was this one already:
    /// a making for an earlier write of it is over or still to come.
    Same,
}

/// What a write of `view` at the title slot `handle`, its own, asks for;
/// `again`: the slot's own record was the same before.
///
/// The slot has shown the same texture all along if the two views are of one
/// texture at two residencies ([`same_texture`], [`same_but_place`]): a slot
/// the title freed since shows nothing (`super::slot_freed`).
pub(super) fn judge(r: &Registry, handle: u64, again: bool, view: &View) -> Write {
    let View::Placed(false, resource, desc) = view else { return Write::Now };
    let at = address(desc);
    let shown = r.by_handle.get(&handle).filter(|s| crate::mips::is_handle(at) && crate::mips::is_handle(s.address));
    let Some(shown) = shown else { return Write::Now };
    let key = crate::resource::placed_desc_key(resource);
    if same_but_place(&shown.key, &shown.view, &key, desc) {
        match shown.address == at {
            true if again => Write::Same,
            true => Write::Levels,
            false => Write::Moves,
        }
    } else if same_texture(&shown.key, &shown.view, &key, desc) {
        // (A description with its levels shifted numbers them anew.)
        let fewer = crate::resource::first_mip(desc) > crate::resource::first_mip(&shown.view);
        if fewer && shown.address == at && shown.key == key { Write::Fewer } else { Write::Levels }
    } else {
        Write::Now
    }
}

/// Whether a slot may wait at all. Without the hook of the title's free of a
/// view slot, a slot given to another texture of the same description would
/// be taken for the texture before it.
pub(super) fn may_wait() -> bool {
    on(Live::TextureCopies) && crate::slotfree::active()
}

/// A slot that waits.
#[derive(Default)]
struct Waiting {
    /// It waits for what the title does next, until this frame: for the
    /// second write, or if it shows more than was written (`fewer`), for the
    /// release of its texture.
    until: Option<u64>,
    fewer: bool,
    /// The texture it shows, if the title released its memory since.
    released: Option<Arc<Hosted>>,
}

/// A slot in a queue, and the last frame it may wait in.
struct Place {
    by: u64,
    handle: u64,
}

#[derive(Default)]
struct Turns {
    slots: FastMap<u64, Waiting>,
    /// Those that take their turn, in the order they came and so of their
    /// limits. Each has one place.
    turns: VecDeque<Place>,
    /// Those that wait for a second write, in the order of their limits. One
    /// that got it has its place here still, passed over once it is due.
    moves: VecDeque<Place>,
    /// Those that wait for the release of their texture, in the same way.
    fewer: VecDeque<Place>,
    /// The frame, what its texture work took in the submissions before this
    /// one, and how many slots of those that waited were made in it.
    frame: u64,
    spent: Duration,
    made: usize,
    worked: Worked,
}

/// The time one submission's texture work takes, by part, one after the other
/// (`Host::texture_send`): the handles' copies; the events' drain, with the
/// slots made in it; the flips of held slots; the slots whose turn it is, with
/// the copies they ask for and the ends of lingers.
pub(crate) struct Took {
    began: Instant,
    parts: [Duration; 4],
    /// Slots made at the events' drain.
    pub(crate) at_drain: usize,
}

impl Took {
    pub(crate) fn begins() -> Self {
        Took { began: Instant::now(), parts: [Duration::ZERO; 4], at_drain: 0 }
    }

    /// Part `part` ends, and the next begins.
    pub(crate) fn part(&mut self, part: usize) {
        let before: Duration = self.parts[..part].iter().sum();
        self.parts[part] = self.began.elapsed().saturating_sub(before);
    }
}

/// What the texture work came to since it was last asked for, at a present
/// (`LARP_LOG_HITCH_DETAIL`).
#[derive(Default)]
pub(crate) struct Worked {
    /// By part ([`Took`]), and the most one submission took.
    parts: [Duration; 4],
    most: Duration,
    at_drain: usize,
    /// Slots made in their turn, and those of them that had to be made.
    in_turn: usize,
    at_limit: usize,
    /// Writes that began a wait: for a turn, for a second write, or for the
    /// release of the texture; and those of the last that ended with it,
    /// nothing made.
    levels: usize,
    moves: usize,
    fewer: usize,
    fewer_gone: usize,
    /// Writes that asked for no making of their own: the slot waited, or it
    /// shows the view.
    joined: usize,
    same: usize,
    /// The slots that wait.
    waiting: usize,
}

impl Worked {
    fn submission(&mut self, took: &Took) {
        for (sum, part) in self.parts.iter_mut().zip(took.parts) {
            *sum += part;
        }
        self.most = self.most.max(took.parts.iter().sum());
        self.at_drain += took.at_drain;
    }

    /// The line of a long frame, of `dt_us`, with its `textures`.
    pub(crate) fn line(&self, dt_us: u32, textures: crate::mips::share::Counts) {
        let ms = |time: Duration| format!("{:.2}", time.as_secs_f64() * 1e3);
        let [copies, drain, flips, turns] = self.parts;
        tracing::warn!(
            dt_ms = format_args!("{:.1}", f64::from(dt_us) / 1e3),
            copies_ms = %ms(copies),
            drain_ms = %ms(drain),
            flips_ms = %ms(flips),
            turns_ms = %ms(turns),
            most_ms = %ms(self.most),
            textures_copied = textures.copied,
            textures_asked_for = textures.asked_for,
            textures_ahead = textures.ahead,
            textures_late = textures.late,
            textures_wait = textures.wait,
            lists_ahead_ms = format_args!("{:.2}", textures.making_us as f64 / 1e3),
            slots_at_drain = self.at_drain,
            slots_in_turn = self.in_turn,
            slots_at_limit = self.at_limit,
            slots_wait = self.waiting,
            writes_levels = self.levels,
            writes_moved = self.moves,
            writes_fewer = self.fewer,
            fewer_gone = self.fewer_gone,
            writes_joined = self.joined,
            writes_same = self.same,
            "texture work for long frame"
        );
    }
}

impl Turns {
    /// The slot at `handle` was written with a view that may wait. A slot
    /// that waits already keeps its place, as its making reads the newest
    /// record; only one that waited for this very write takes its turn now.
    fn wrote(&mut self, handle: u64, write: Write, frame: u64) {
        if let Some(slot) = self.slots.get(&handle) {
            self.worked.joined += 1;
            // (Without still more levels, it waits for its texture to go as
            // before.)
            if slot.until.is_some() && !(slot.fewer && write == Write::Fewer) {
                self.take_turn(handle, frame);
            }
            return;
        }
        let (queue, wait, count) = match write {
            Write::Moves => (&mut self.moves, MOVES_WAIT, &mut self.worked.moves),
            Write::Fewer => (&mut self.fewer, FEWER_WAIT, &mut self.worked.fewer),
            _ => (&mut self.turns, LEVELS_WAIT, &mut self.worked.levels),
        };
        let by = frame + wait;
        *count += 1;
        queue.push_back(Place { by, handle });
        let until = matches!(write, Write::Moves | Write::Fewer).then_some(by);
        self.slots.insert(handle, Waiting { until, fewer: write == Write::Fewer, released: None });
    }

    /// The slot at `handle`, which waited for what the title does next, waits
    /// for its turn from now on.
    fn take_turn(&mut self, handle: u64, frame: u64) {
        if let Some(slot) = self.slots.get_mut(&handle) {
            (slot.until, slot.fewer) = (None, false);
            self.turns.push_back(Place { by: frame + LEVELS_WAIT, handle });
        }
    }

    /// The title released `hosted`, which the slot at `handle` shows: kept
    /// until the slot is made if it waits (with what it kept before, which it
    /// shows no more), else an error with `hosted`. The title writes the slot
    /// before it releases what it showed: no second write is to come. One that
    /// waited for this very release waits no more: its record names nothing
    /// else to show, and it keeps the texture as any slot that does not wait.
    fn let_go(&mut self, handle: u64, hosted: Arc<Hosted>, frame: u64) -> Result<Option<Arc<Hosted>>, Arc<Hosted>> {
        let Some(slot) = self.slots.get_mut(&handle) else { return Err(hosted) };
        if slot.fewer {
            self.slots.remove(&handle);
            self.worked.fewer_gone += 1;
            return Err(hosted);
        }
        let before = slot.released.replace(hosted);
        if slot.until.is_some() {
            self.take_turn(handle, frame);
        }
        Ok(before)
    }

    /// How many slots this frame has to make whatever they take, those made
    /// in it already among them: half of what has to be made by the end of
    /// the next frame, a third of what has to be by the end of the one after.
    /// So a burst past what the budget lets through ends in even parts, and
    /// not in a large last one.
    fn share(&self, frame: u64) -> usize {
        let part = |left: u64| {
            let waiting = self.turns.partition_point(|p| p.by <= frame + left);
            (waiting + self.made).div_ceil(left as usize + 1)
        };
        (1..=LEVELS_WAIT).map(part).max().unwrap_or(0)
    }

    /// The next slots to make ahead of a submission, [`CHUNK`] at most, in
    /// `chunk`: `spent` so far in this submission, with `ahead` of them made.
    /// `all`: whatever waits; `fewer`: whether any may wait for the release of
    /// their texture.
    fn next(
        &mut self, all: bool, fewer: bool, frame: u64, spent: Duration, ahead: usize,
        chunk: &mut Vec<(u64, Option<Arc<Hosted>>)>,
    ) {
        if self.frame != frame {
            (self.frame, self.spent, self.made) = (frame, Duration::ZERO, 0);
        }
        let mut over = Vec::new();
        for (queue, now) in [(&mut self.moves, all), (&mut self.fewer, all || !fewer)] {
            while let Some(place) = queue.pop_front_if(|p| now || p.by <= frame) {
                over.push(place);
            }
        }
        for Place { by, handle } in over {
            if self.slots.get(&handle).is_some_and(|slot| slot.until == Some(by)) {
                self.take_turn(handle, frame);
            }
        }
        let due = self.turns.partition_point(|p| p.by <= frame);
        let most = if all {
            self.turns.len()
        } else if due != 0 {
            due
        } else if self.spent + spent < BUDGET || self.made < self.share(frame) {
            self.turns.len().min(MOST_AHEAD.saturating_sub(ahead))
        } else {
            0
        };
        for Place { handle, .. } in self.turns.drain(..most.min(CHUNK)) {
            let released = self.slots.remove(&handle).and_then(|slot| slot.released);
            chunk.push((handle, released));
        }
        self.made += chunk.len();
        self.worked.in_turn += chunk.len();
        self.worked.at_limit += chunk.len().min(due);
    }
}

static TURNS: LazyLock<Mutex<Turns>> = LazyLock::new(Default::default);

/// The title wrote the slot at `handle` with a view that may wait, or that
/// the slot shows.
pub(super) fn wrote(handle: u64, write: Write) {
    let mut turns = lock(&TURNS);
    // (Read under the lock: the queues stay in the order of their limits.)
    let frame = presented();
    match write {
        Write::Fewer if !on(Live::TextureWork) => turns.wrote(handle, Write::Levels, frame),
        Write::Levels | Write::Moves | Write::Fewer => turns.wrote(handle, write, frame),
        Write::Same | Write::Now => turns.worked.same += 1,
    }
}

/// The slot at `handle` shows `hosted`, whose memory the title released. If
/// the slot waits for its turn it keeps the texture till then, and [`make`]
/// has it linger if the slot still shows it after; else the texture is given
/// back, to linger from now on.
pub(crate) fn let_go(handle: u64, hosted: Arc<Hosted>) -> Option<Arc<Hosted>> {
    let kept = {
        let mut turns = lock(&TURNS);
        let frame = presented();
        turns.let_go(handle, hosted, frame)
    };
    // (What it kept before goes here, past the lock.)
    kept.err()
}

/// Ahead of submission `number`'s lists: the slots whose turn it is, after
/// the submission's other texture work, which `took` measures.
pub(crate) fn make(number: u64, took: &Took) {
    let all = !on(Live::TextureCopies);
    let fewer = on(Live::TextureWork);
    let mut chunk = Vec::new();
    let mut ahead = 0;
    loop {
        {
            let mut turns = lock(&TURNS);
            turns.next(all, fewer, presented(), took.began.elapsed(), ahead, &mut chunk);
            if chunk.is_empty() {
                return;
            }
        }
        ahead += chunk.len();
        let handles: Vec<u64> = chunk.iter().map(|(handle, _)| *handle).collect();
        crate::descriptor::mirror_batch(&handles);
        for (handle, hosted) in chunk.drain(..) {
            // (Held on it until the new texture's copy has run, or its
            // record has no texture to show: as any slot of a released
            // texture from here on.)
            if let Some(hosted) = hosted
                && with_registry(|r| r.lingering.get(&handle).is_some_and(|(_, shown)| Arc::ptr_eq(shown, &hosted)))
            {
                linger(handle, hosted, number);
            }
        }
    }
}

/// The texture work of a submission is over: the frame has so much less.
pub(crate) fn done(took: &Took) {
    let mut turns = lock(&TURNS);
    turns.spent += took.parts.iter().sum::<Duration>();
    turns.worked.submission(took);
}

/// What the texture work came to since this was last asked.
pub(crate) fn worked() -> Worked {
    let mut turns = lock(&TURNS);
    let waiting = turns.slots.len();
    Worked { waiting, ..std::mem::take(&mut turns.worked) }
}

#[cfg(test)]
mod tests {
    use super::super::{LINGERING, SHOWN, find, handle_released, slot_writing, slot_written, take, with_queue};
    use super::*;

    const SLOT: u64 = 0x7FFF_D00F_0040;
    const OLD: u64 = crate::mips::HANDLE | (1 << 24) | 0x701;
    const NEW: u64 = crate::mips::HANDLE | (1 << 24) | 0x702;

    /// A 2D view of the 64x64 texture at `address`, from level `first` on.
    fn view(address: u64, first: u32) -> View {
        let key = [3, 0, 0, 0, 64, 0, 64, 0x70001, 28, 1, 0, 1, 0, 0];
        let mut desc = [0; 16];
        desc[..6].copy_from_slice(&[28, 4, 5768, 0, first, 7 - first]);
        (desc[10], desc[11]) = (address as u32, (address >> 32) as u32);
        View::Placed(false, key, desc)
    }

    /// The texture at `address` is an entry of `r`.
    fn enter(r: &mut Registry, address: u64) -> Arc<Hosted> {
        let View::Placed(_, key, _) = view(address, 0) else { unreachable!() };
        let shape = Arc::new(super::super::make_shape(&key, 0, true).unwrap());
        let hosted = Hosted::for_compaction_test(0);
        hosted.enter();
        hosted.set_sent(1);
        r.entries.insert(address, super::super::Entry {
            key, first: 0, serial: 1, kind: super::super::LEVELS, shape, hosted: hosted.clone(), hash: None, frame: 0,
            #[cfg(feature = "diagnostics")]
            chain: Default::default(),
        });
        hosted
    }

    /// The slot at [`SLOT`] was made of `view`.
    fn show(r: &mut Registry, filter: &'static super::super::shown::Filter, view: &View) {
        let found = find(r, view);
        assert!(found.texture.is_ok());
        r.show(&filter.claim(SLOT), view, &found, None);
    }

    #[test]
    fn only_another_view_of_the_texture_the_slot_shows_may_wait() {
        let mut r = Registry::default();
        let filter: &'static super::super::shown::Filter = Box::leak(Box::new(super::super::shown::Filter::new()));
        // Nothing shown.
        assert_eq!(judge(&r, SLOT, false, &view(NEW, 2)), Write::Now);
        let hosted = enter(&mut r, OLD);
        show(&mut r, filter, &view(OLD, 2));
        // Another handle at the same levels, or at others.
        assert_eq!(judge(&r, SLOT, false, &view(NEW, 2)), Write::Moves);
        assert_eq!(judge(&r, SLOT, true, &view(NEW, 2)), Write::Moves);
        assert_eq!(judge(&r, SLOT, false, &view(NEW, 1)), Write::Levels);
        assert_eq!(judge(&r, SLOT, false, &view(NEW, 3)), Write::Levels);
        // The same handle at other levels, and as it is shown: written back
        // after another record, or the record it has.
        assert_eq!(judge(&r, SLOT, false, &view(OLD, 1)), Write::Levels);
        assert_eq!(judge(&r, SLOT, false, &view(OLD, 3)), Write::Fewer);
        assert_eq!(judge(&r, SLOT, true, &view(OLD, 6)), Write::Fewer);
        assert_eq!(judge(&r, SLOT, false, &view(OLD, 2)), Write::Levels);
        assert_eq!(judge(&r, SLOT, true, &view(OLD, 2)), Write::Same);
        // Another texture: its format, its size.
        let View::Placed(_, key, desc) = view(NEW, 2) else { unreachable!() };
        let (mut other, mut words) = (key, desc);
        (other[8], words[0]) = (71, 71);
        assert_eq!(judge(&r, SLOT, false, &View::Placed(false, other, words)), Write::Now);
        let mut other = key;
        other[4] = 128;
        assert_eq!(judge(&r, SLOT, false, &View::Placed(false, other, desc)), Write::Now);
        // Memory that is no handle's, and no texture.
        assert_eq!(judge(&r, SLOT, false, &view(0x1_0000_0000, 2)), Write::Now);
        assert_eq!(judge(&r, SLOT, false, &View::Placed(true, key, desc)), Write::Now);
        // Its memory was released: a linger's end may make it null.
        let Registry { by_handle, lingering, .. } = &mut r;
        by_handle.hand_over(SLOT, lingering, |shown| (shown, hosted));
        assert_eq!(judge(&r, SLOT, false, &view(NEW, 1)), Write::Now);
        r.forget_slot(SLOT);
    }

    #[test]
    fn a_slot_that_showed_placed_memory_does_not_wait() {
        let mut r = Registry::default();
        let filter: &'static super::super::shown::Filter = Box::leak(Box::new(super::super::shown::Filter::new()));
        enter(&mut r, 0x2_0000_0000);
        show(&mut r, filter, &view(0x2_0000_0000, 2));
        assert_eq!(judge(&r, SLOT, false, &view(NEW, 1)), Write::Now);
    }

    /// As [`make`] ahead of one submission, whose other texture work took
    /// `spent` and whose slots take `each`: the slots made.
    fn submission(t: &mut Turns, all: bool, frame: u64, mut spent: Duration, each: Duration) -> Vec<u64> {
        let mut made = Vec::new();
        let mut chunk = Vec::new();
        loop {
            t.next(all, true, frame, spent, made.len(), &mut chunk);
            assert!(chunk.len() <= CHUNK);
            if chunk.is_empty() {
                t.spent += spent;
                return made;
            }
            spent += each * chunk.len() as u32;
            made.extend(chunk.drain(..).map(|(handle, _)| handle));
        }
    }

    const NO_TIME: Duration = Duration::ZERO;

    #[test]
    fn a_slot_whose_texture_moved_is_made_once_after_the_second_write() {
        let mut t = Turns::default();
        t.wrote(1, Write::Moves, 10);
        for frame in 10..12 {
            assert!(submission(&mut t, false, frame, NO_TIME, NO_TIME).is_empty());
        }
        t.wrote(1, Write::Levels, 12);
        assert_eq!(submission(&mut t, false, 12, NO_TIME, NO_TIME), [1]);
        // Its first place is passed over, also with the slot waiting again.
        t.wrote(1, Write::Moves, 13);
        assert!(submission(&mut t, false, 10 + MOVES_WAIT, NO_TIME, NO_TIME).is_empty());
        assert_eq!((t.slots.len(), t.moves.len(), t.turns.len()), (1, 1, 0));
        // With no second write it takes its turn once the time is up.
        assert_eq!(submission(&mut t, false, 13 + MOVES_WAIT, NO_TIME, NO_TIME), [1]);
        assert!(t.slots.is_empty() && t.moves.is_empty() && t.turns.is_empty());
        let w = &t.worked;
        assert_eq!((w.moves, w.levels, w.joined, w.in_turn, w.at_limit), (2, 0, 1, 2, 0));
    }

    #[test]
    fn the_parts_of_a_submission_add_up_to_its_time() {
        let mut took = Took::begins();
        for part in 0..4 {
            std::thread::sleep(Duration::from_millis(2));
            took.part(part);
        }
        assert!(took.parts.iter().all(|part| *part >= Duration::from_millis(1)), "{:?}", took.parts);
        assert!(took.parts.iter().sum::<Duration>() <= took.began.elapsed());
        took.at_drain = 7;
        let mut worked = Worked::default();
        worked.submission(&took);
        worked.submission(&Took::begins());
        assert_eq!((worked.parts, worked.at_drain), (took.parts, 7));
        assert_eq!(worked.most, took.parts.iter().sum());
    }

    #[test]
    fn a_slot_written_again_keeps_its_place_and_its_limit() {
        let mut t = Turns::default();
        t.wrote(1, Write::Levels, 5);
        t.wrote(2, Write::Levels, 5);
        t.wrote(1, Write::Levels, 6);
        t.wrote(1, Write::Moves, 6);
        t.wrote(1, Write::Fewer, 6);
        assert_eq!(t.turns.len(), 2);
        // Over the budget and nothing asked for by the share of one frame.
        assert_eq!(submission(&mut t, false, 7, BUDGET, NO_TIME), [1, 2]);
        assert!(t.slots.is_empty() && t.moves.is_empty());
    }

    #[test]
    fn a_burst_ends_in_even_parts_when_the_budget_is_spent() {
        let mut t = Turns::default();
        (0..300).for_each(|slot| t.wrote(slot, Write::Levels, 1));
        let mut order = Vec::new();
        for frame in 1..=3 {
            let made: Vec<u64> = (0..8).flat_map(|_| submission(&mut t, false, frame, BUDGET, NO_TIME)).collect();
            // (Within a chunk of a third.)
            assert!((100 - CHUNK..=100 + CHUNK).contains(&made.len()), "{} in frame {frame}", made.len());
            order.extend(made);
        }
        assert!(order.into_iter().eq(0..300), "in the order they came, none left after two frames");
        assert!(t.slots.is_empty());
    }

    #[test]
    fn a_frame_stops_at_its_budget_and_a_submission_before_it() {
        let mut t = Turns::default();
        (0..1_200).for_each(|slot| t.wrote(slot, Write::Levels, 1));
        let each = Duration::from_micros(4);
        // 64 of 4 us a submission, until 1,000 have taken the 4 ms.
        let made: Vec<usize> = (0..40).map(|_| submission(&mut t, false, 1, NO_TIME, each).len()).collect();
        assert_eq!(made[..15], [MOST_AHEAD; 15]);
        let all: usize = made.iter().sum();
        assert!((1_000..1_000 + CHUNK).contains(&all), "{all}");
        // The next frame has a budget of its own: what other texture work
        // took of it is not there for the slots. (Its share is less.)
        let other = BUDGET - each * 100;
        assert_eq!(submission(&mut t, false, 2, other, each).len(), MOST_AHEAD);
        assert_eq!(submission(&mut t, false, 2, NO_TIME, each).len(), 100usize.next_multiple_of(CHUNK) - MOST_AHEAD);
        assert!(submission(&mut t, false, 2, NO_TIME, each).is_empty());
        // The rest is at its limit: made at once, past budget and count.
        let left = 1_200 - all - 100usize.next_multiple_of(CHUNK);
        assert!(left > MOST_AHEAD);
        assert_eq!(submission(&mut t, false, 3, BUDGET, each).len(), left);
        assert!(t.turns.is_empty() && t.slots.is_empty());
    }

    #[test]
    fn more_than_the_budget_lets_through_does_not_pile_up() {
        let mut t = Turns::default();
        let mut slots = 0u64..;
        for frame in 1..60 {
            slots.by_ref().take(500).for_each(|slot| t.wrote(slot, Write::Levels, frame));
            let made: usize = (0..40).map(|_| submission(&mut t, false, frame, BUDGET, NO_TIME).len()).sum();
            assert!(t.turns.front().is_none_or(|p| p.by > frame));
            assert!(t.turns.len() <= 1_000, "{} wait", t.turns.len());
            // It comes up to what is written a frame, and never above it by
            // more than a chunk: no frame pays for those before it.
            assert!(made <= 500 + CHUNK, "{made} in frame {frame}");
            assert!(frame < 10 || made >= 500 - CHUNK, "{made} in frame {frame}");
        }
    }

    #[test]
    fn everything_is_made_at_once_when_the_switch_is_off() {
        let mut t = Turns::default();
        (0..200).for_each(|slot| t.wrote(slot, [Write::Moves, Write::Levels, Write::Fewer][slot as usize % 3], 1));
        let hosted = Hosted::for_compaction_test(0);
        assert!(t.let_go(3, hosted.clone(), 1).is_ok_and(|before| before.is_none()));
        let mut made = submission(&mut t, true, 1, BUDGET, BUDGET);
        made.sort_unstable();
        assert!(made.into_iter().eq(0..200));
        assert!(t.slots.is_empty() && t.moves.is_empty() && t.fewer.is_empty() && t.turns.is_empty());
        assert_eq!(Arc::strong_count(&hosted), 1);
    }

    #[test]
    fn a_slot_written_without_levels_is_made_only_if_its_texture_stays() {
        let mut t = Turns::default();
        let hosted = Hosted::for_compaction_test(0);
        (1..=4).for_each(|slot| t.wrote(slot, Write::Fewer, 10));
        // Without still more of them it waits as before; with others, or at
        // another handle, it is made in its turn.
        t.wrote(1, Write::Fewer, 11);
        t.wrote(2, Write::Levels, 11);
        assert_eq!(submission(&mut t, false, 11, NO_TIME, NO_TIME), [2]);
        // The texture goes: given back, as for a slot that does not wait.
        assert!(t.let_go(1, hosted.clone(), 13).is_err());
        assert!(t.let_go(1, hosted.clone(), 13).is_err());
        assert_eq!((t.slots.len(), t.worked.fewer_gone), (2, 1));
        // Its place is passed over, also with the slot waiting again.
        t.wrote(1, Write::Fewer, 14);
        assert!(submission(&mut t, false, 9 + FEWER_WAIT, NO_TIME, NO_TIME).is_empty());
        assert_eq!(submission(&mut t, false, 10 + FEWER_WAIT, NO_TIME, NO_TIME), [3, 4]);
        // The switch is flipped: none waits for that any more.
        let mut chunk = Vec::new();
        t.next(false, false, 11 + FEWER_WAIT, NO_TIME, 0, &mut chunk);
        assert!(matches!(&chunk[..], [(1, None)]));
        assert!(t.slots.is_empty() && t.fewer.is_empty() && t.turns.is_empty());
        assert_eq!((t.worked.fewer, t.worked.in_turn, t.worked.levels), (5, 4, 0));
        assert_eq!(Arc::strong_count(&hosted), 1);
    }

    #[test]
    fn a_released_texture_is_kept_until_the_slot_is_made() {
        let mut t = Turns::default();
        let [a, b] = [0, 1].map(Hosted::for_compaction_test);
        // Not waiting: given back.
        assert!(t.let_go(1, a.clone(), 1).is_err_and(|back| Arc::ptr_eq(&back, &a)));
        // No write comes after the release: the slot takes its turn.
        t.wrote(1, Write::Moves, 1);
        assert!(t.let_go(1, a.clone(), 1).is_ok_and(|before| before.is_none()));
        assert_eq!(t.turns.len(), 1);
        // The slot was made by a bind meanwhile, and what it shows since is
        // released too: that one counts.
        assert!(t.let_go(1, b.clone(), 1).is_ok_and(|before| before.is_some_and(|before| Arc::ptr_eq(&before, &a))));
        assert_eq!(t.turns.len(), 1);
        let mut chunk = Vec::new();
        t.next(false, true, 1, NO_TIME, 0, &mut chunk);
        assert!(matches!(&chunk[..], [(1, Some(kept))] if Arc::ptr_eq(kept, &b)));
    }

    /// The whole way of a load: the texture moves, the levels show, the old
    /// handle goes.
    #[test]
    fn a_load_waits_past_the_drain_and_keeps_the_released_texture() {
        if crate::descriptor::stage::run_isolated(
            "texevents::turns::tests::a_load_waits_past_the_drain_and_keeps_the_released_texture",
        ) {
            return;
        }
        let write = |key: u64, view: &View| {
            let write = slot_writing(SLOT, key, Some(view));
            slot_written(SLOT, write);
            write
        };
        let old = with_registry(|r| {
            let old = enter(r, OLD);
            enter(r, NEW);
            show(r, &SHOWN, &view(OLD, 2));
            r.written.insert(SLOT, 1);
            old
        });
        // Without the hook of the free no slot waits.
        assert_eq!(write(2, &view(NEW, 2)), Write::Now);
        assert_eq!(take().unwrap().mirrors, [SLOT]);
        crate::slotfree::placed(1);
        assert_eq!(write(1, &view(OLD, 2)), Write::Levels);
        assert_eq!(write(1, &view(OLD, 2)), Write::Same);
        // (The turn that was asked for finds nothing to do.)
        assert!(take().is_none());
        lock(&TURNS).slots.clear();
        lock(&TURNS).turns.clear();

        assert_eq!(write(2, &view(NEW, 2)), Write::Moves);
        assert_eq!(write(3, &view(NEW, 1)), Write::Levels);
        assert_eq!(lock(&TURNS).turns.len(), 1);
        // A view the device was asked for never waits.
        assert_eq!(slot_writing(SLOT, 3, None), Write::Now);
        handle_released(OLD);
        let drained = take().unwrap();
        assert!(drained.mirrors.is_empty());
        assert_eq!(drained.unbind.len(), 1);
        for (handle, hosted) in drained.unbind {
            assert!(let_go(handle, hosted).is_none());
        }
        assert_eq!(LINGERING.load(std::sync::atomic::Ordering::Relaxed), 0);
        // (The registry's, the slot's here, and this test's.)
        assert_eq!(Arc::strong_count(&old), 3);
        // No host heap has the slot: still shown after its turn, it lingers.
        make(9, &Took::begins());
        assert!(lock(&TURNS).slots.is_empty());
        assert_eq!(LINGERING.load(std::sync::atomic::Ordering::Relaxed), 1);
        // One made of the new texture in its turn lets the old one go.
        with_registry(|r| show(r, &SHOWN, &view(NEW, 1)));
        assert_eq!(Arc::strong_count(&old), 2);
        with_queue(|q| assert!(q.mirrors.is_empty()));
    }

    /// The whole way of a drop: the view without the levels, then the handle
    /// goes.
    #[test]
    fn a_drop_makes_nothing_of_the_view_before_it() {
        if crate::descriptor::stage::run_isolated("texevents::turns::tests::a_drop_makes_nothing_of_the_view_before_it") {
            return;
        }
        crate::slotfree::placed(1);
        let shows = || {
            with_registry(|r| {
                let hosted = enter(r, OLD);
                show(r, &SHOWN, &view(OLD, 2));
                r.written.insert(SLOT, 1);
                hosted
            })
        };
        let written = || {
            let write = slot_writing(SLOT, 2, Some(&view(OLD, 6)));
            slot_written(SLOT, write);
            assert_eq!(write, Write::Fewer);
        };
        let old = shows();
        written();
        assert!(take().is_none());
        make(8, &Took::begins());
        assert_eq!(lock(&TURNS).slots.len(), 1);
        handle_released(OLD);
        for (handle, hosted) in take().unwrap().unbind {
            assert!(let_go(handle, hosted).is_some_and(|hosted| Arc::ptr_eq(&hosted, &old)), "it lingers from here on");
        }
        make(9, &Took::begins());
        {
            let turns = lock(&TURNS);
            assert!(turns.slots.is_empty());
            assert_eq!((turns.worked.fewer, turns.worked.fewer_gone, turns.worked.in_turn), (1, 1, 0));
        }
        // With the switch off it takes its turn, as with any other levels.
        shows();
        crate::live::set(Live::TextureWork, false);
        written();
        {
            let turns = lock(&TURNS);
            assert_eq!((turns.turns.len(), turns.worked.levels), (1, 1));
        }
        // One that waits when it is flipped does too.
        crate::live::set(Live::TextureWork, true);
        lock(&TURNS).wrote(SLOT + 32, Write::Fewer, presented());
        crate::live::set(Live::TextureWork, false);
        make(10, &Took::begins());
        let turns = lock(&TURNS);
        assert!(turns.slots.is_empty());
        assert_eq!(turns.worked.in_turn, 2);
    }
}

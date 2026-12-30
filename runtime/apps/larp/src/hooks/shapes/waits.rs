//! How long a thing waits for its shape, from the first wish on: kept for
//! one thing in eight, which is enough for a median and costs little.

/// Of so many things one is watched.
pub(super) const SHARE: u32 = 8;
/// The places for those that wait, and how many of them a thing may have.
const PLACES: usize = 2048;
const TRIES: usize = 4;
/// A thing that nobody wished for in so many milliseconds is given up.
const FORGOTTEN: u32 = 1000;
/// Things with their shape that wait for the others of their stand-in: how
/// many are kept, and for how long.
const BEHIND: usize = 256;
const NEVER: u32 = 10_000;
/// The times kept for a line.
const TIMES: usize = 8192;

/// What `thing`'s address comes to, spread over 32 bits.
fn spread(thing: usize) -> usize {
    ((thing as u64 >> 4).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 32) as usize
}

pub(super) fn watched(thing: usize) -> bool {
    spread(thing) as u32 % SHARE == 0
}

/// A thing without its shape. The times are in milliseconds, 0 for none.
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub(super) struct Wish {
    /// Where it lies, 0 for a free place.
    thing: usize,
    /// When it was wished for first, and since when it was missing from the
    /// picture: in view, and in its range.
    pub first: u32,
    pub missing: u32,
    /// When it was last wished for.
    seen: u32,
}

/// What a stand-in does while its things get their shapes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Standin {
    /// In the picture still: another of its things has no shape yet.
    Stays,
    /// All its things have their shapes: it is not drawn any more.
    Goes,
    /// Not there any more.
    Gone,
}

pub(super) struct Waits<S> {
    wishes: Vec<Wish>,
    /// Things that have their shape, with the first wish for it and since
    /// when, behind a stand-in that stays.
    behind: Vec<(S, u32, u32)>,
    /// Since the last line: the things wished for first, from the first wish
    /// to the shape, from missing in the picture to the shape, and from the first
    /// wish until no stand-in was drawn in its place.
    pub asked: u32,
    pub shape: Vec<u32>,
    pub late: Vec<u32>,
    pub shown: Vec<u32>,
}

impl<S> Default for Waits<S> {
    fn default() -> Self {
        Self {
            wishes: vec![Wish::default(); PLACES],
            behind: Vec::new(),
            asked: 0,
            shape: Vec::new(),
            late: Vec::new(),
            shown: Vec::new(),
        }
    }
}

fn keep(times: &mut Vec<u32>, time: u32) {
    if times.len() < TIMES {
        times.push(time);
    }
}

impl<S> Waits<S> {
    /// `thing` is wished for at `now`, `missing` where the picture lacks it.
    pub fn wish(&mut self, thing: usize, missing: bool, now: u32) {
        let mut free = None;
        for place in (0..TRIES).map(|i| (spread(thing) / SHARE as usize + i) % PLACES) {
            let wish = &mut self.wishes[place];
            let forgotten = now.wrapping_sub(wish.seen) > FORGOTTEN;
            if wish.thing == thing && !forgotten {
                wish.seen = now;
                if missing && wish.missing == 0 {
                    wish.missing = now;
                }
                return;
            }
            if free.is_none() && (wish.thing == 0 || wish.thing == thing || forgotten) {
                free = Some(place);
            }
        }
        // (Where all its places are taken it is not watched.)
        if let Some(place) = free {
            self.wishes[place] = Wish { thing, first: now, missing: if missing { now } else { 0 }, seen: now };
            self.asked += 1;
        }
    }

    /// `thing` gets its shape at `now`: its wish, or None where the shape was
    /// there before anybody wished for it.
    pub fn made(&mut self, thing: usize, now: u32) -> Option<Wish> {
        let place = (0..TRIES)
            .map(|i| (spread(thing) / SHARE as usize + i) % PLACES)
            .find(|&place| self.wishes[place].thing == thing)?;
        let wish = std::mem::take(&mut self.wishes[place]);
        if now.wrapping_sub(wish.seen) > FORGOTTEN {
            return None;
        }
        keep(&mut self.shape, now.wrapping_sub(wish.first));
        if wish.missing != 0 {
            keep(&mut self.late, now.wrapping_sub(wish.missing));
        }
        Some(wish)
    }

    /// A thing that has its shape since `now`, wished for at `first`: shown,
    /// or behind `standin`, which goes as a whole.
    pub fn shown(&mut self, standin: Option<S>, first: u32, now: u32) {
        match standin {
            None => keep(&mut self.shown, now.wrapping_sub(first)),
            Some(standin) if self.behind.len() < BEHIND => self.behind.push((standin, first, now)),
            Some(_) => {}
        }
    }

    /// Once a frame: what became of the stand-ins.
    pub fn look(&mut self, now: u32, look: impl Fn(&S) -> Standin) {
        let shown = &mut self.shown;
        self.behind.retain(|(standin, first, since)| match look(standin) {
            Standin::Stays => now.wrapping_sub(*since) < NEVER,
            Standin::Goes => {
                keep(shown, now.wrapping_sub(*first));
                false
            }
            Standin::Gone => false,
        });
    }

    /// How many things have their shape and are not in the picture yet.
    pub fn behind(&self) -> usize {
        self.behind.len()
    }
}

/// The median of `times`, and what nine in ten of them do not exceed.
pub(super) fn middle_and_most(times: &mut [u32]) -> [u32; 2] {
    [5, 9].map(|tenths| {
        if times.is_empty() {
            return 0;
        }
        let at = (times.len() * tenths / 10).min(times.len() - 1);
        *times.select_nth_unstable(at).1
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Things as they lie in the title's pools.
    fn things(count: usize) -> Vec<usize> {
        (0..).map(|i| 0x2_4000_0000 + i * 0x150).filter(|&thing| watched(thing)).take(count).collect()
    }

    #[test]
    fn one_thing_in_eight_is_watched() {
        let watched = (0..80_000).filter(|i| watched(0x2_4000_0000 + i * 0x150)).count();
        assert!((9_000..11_000).contains(&watched), "{watched}");
    }

    #[test]
    fn a_wait_lasts_from_the_first_wish_to_the_shape() {
        let mut waits: Waits<()> = Waits::default();
        let thing = things(1)[0];
        for (now, missing) in [(1000, false), (1055, false), (1110, true), (1165, true)] {
            waits.wish(thing, missing, now);
        }
        let wish = waits.made(thing, 1200).unwrap();
        assert_eq!((wish.first, wish.missing), (1000, 1110));
        assert_eq!((waits.asked, &waits.shape[..], &waits.late[..]), (1, &[200][..], &[90][..]));
        // Its wish is settled, and one whose shape was there never waited.
        assert_eq!(waits.made(thing, 1250), None);
        assert_eq!(waits.shape.len(), 1);
        // One that was never missing was in time.
        waits.wish(thing, false, 1300);
        waits.made(thing, 1400).unwrap();
        assert_eq!((waits.shape.len(), waits.late.len()), (2, 1));
    }

    #[test]
    fn a_thing_nobody_wished_for_any_more_begins_anew() {
        let mut waits: Waits<()> = Waits::default();
        let thing = things(1)[0];
        waits.wish(thing, true, 1000);
        waits.wish(thing, false, 1001 + FORGOTTEN);
        let wish = waits.made(thing, 2100).unwrap();
        assert_eq!((wish.first, wish.missing, waits.asked), (1001 + FORGOTTEN, 0, 2));
        waits.wish(thing, true, 5000);
        assert_eq!(waits.made(thing, 5001 + FORGOTTEN), None);
        assert_eq!((waits.shape.len(), waits.late.len()), (1, 0));
    }

    #[test]
    fn many_things_wait_at_once() {
        let mut waits: Waits<()> = Waits::default();
        let things = things(1200);
        for now in [1000, 1050] {
            for &thing in &things {
                waits.wish(thing, false, now);
            }
        }
        let kept = things.iter().filter(|&&thing| waits.made(thing, 1100).is_some()).count();
        assert_eq!(kept, waits.asked as usize);
        assert!(kept > 1100, "{kept}");
        assert!(waits.shape.iter().all(|&time| time == 100));
        assert!(waits.wishes.iter().all(|wish| *wish == Wish::default()));
    }

    #[test]
    fn a_thing_is_shown_when_its_stand_in_goes() {
        let mut waits: Waits<Standin> = Waits::default();
        waits.shown(None, 1000, 1300);
        assert_eq!((waits.shown.len(), waits.behind()), (1, 0));
        for standin in [Standin::Goes, Standin::Stays, Standin::Gone] {
            waits.shown(Some(standin), 1000, 1300);
        }
        waits.look(1800, |standin| *standin);
        assert_eq!((&waits.shown[..], waits.behind()), (&[300, 800][..], 1));
        waits.look(1300 + NEVER, |standin| *standin);
        assert_eq!((waits.shown.len(), waits.behind()), (2, 0));
    }

    #[test]
    fn the_middle_and_what_nine_in_ten_do_not_exceed() {
        assert_eq!(middle_and_most(&mut []), [0, 0]);
        assert_eq!(middle_and_most(&mut [7]), [7, 7]);
        let mut times: Vec<u32> = (0..100).rev().collect();
        assert_eq!(middle_and_most(&mut times), [50, 90]);
    }
}

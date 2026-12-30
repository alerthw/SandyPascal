//! The mirror rays of the title's water in finer steps (the live switch
//! `water`).
//!
//! What a pixel of water mirrors is looked for in the picture itself: the
//! title walks along the mirrored ray over the depth picture in 24 steps,
//! each a quarter longer than the one before, so that the last ones cover a
//! fifth of the way each. A ray that meets nothing shows the sky (on a card
//! that traces no rays nothing else is asked). Whether so long a step meets a
//! crown, a mast or the gap beside it is chance: it changes with the wave in
//! the pixel and with the camera's offset for the upscaler, and between dark
//! leaves and a bright sky that is seen as flicker, and as holes in what the
//! water mirrors. The title's filter over time takes half of each new ray.
//!
//! With [`FINER`] times the steps the ray meets what stands there nearly each
//! time. How thick a step takes a surface to be is a share of its length, so
//! the share goes up as the steps get shorter. The first step then takes it
//! to be as thick as before, the later ones, which grow more slowly, for more:
//! up to 1.35 times (a hit counts up to 1.45 times as far behind a surface).
//! The mirrored crowns are then whole, and darker by the sky that showed
//! through them: that is what stands there, but it is seen. (One does not come
//! without the other: a share that leaves the crowns as bright as they were
//! leaves the flicker too, and twice the steps, in the place of four times, do
//! about half of both. With a share of 2.75 in the place of 4, which far along
//! the ray reaches as far behind a surface as the title's does, a model has
//! crowns before the sky 40 % darker, not 50, and 68 to 71 % of their flicker
//! left, not 57 to 59.)
//!
//! Both numbers stand in a block of constants that all programs of the
//! title's reflections share, so the water's program gets a copy of it with
//! two words of its own ([`WORDS_AT`]), for its one dispatch
//! (`crate::draw`). The block is written by a copy in the lists: what
//! title memory holds while a list is recorded is the picture before. So the
//! copy is made where the title's own would be read, and only the two words,
//! which never change, are known ahead: from the bytes the title copied there
//! ([`copied`]).

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, PoisonError};

use crate::live::{Live, on};

/// The program: the water's rays that look for hits in the picture.
pub(crate) const PROGRAM: &str = "11276d0c8bbe180a";
/// The bytes of the block the reflections' programs share.
pub(crate) const BLOCK: u64 = 832;
/// The program's view of it: the table's root slot, and the entry in it.
pub(crate) const VIEW: (u8, u32) = (1, 18);
/// Where the two words stand in the block (register 23, y and z): how thick
/// a surface is taken to be, in steps, and the number of steps.
pub(crate) const WORDS_AT: u64 = 23 * 16 + 4;
/// What the title adds to the roughness its water is drawn with (register
/// 38, y): with -1 every ray is a mirror's. Only for the log's line.
const ROUGHNESS_AT: u64 = 38 * 16 + 4;
/// Steps in the place of one of the title's, and how much thicker a surface is
/// in steps (the module's text says what comes of using one number for both).
const FINER: u32 = 4;
/// The word's lower 30 bits are the number of steps; what is above them says
/// how the walk is made and stays the title's.
const STEPS: u32 = (1 << 30) - 1;

/// The two words with finer steps, or `None` where the title's own are not of
/// the kind this was made for: they stay.
fn finer([thickness, steps]: [u32; 2]) -> Option<[u32; 2]> {
    let (thick, n) = (f32::from_bits(thickness), steps & STEPS);
    // (Also not a number.)
    if !(8..=48).contains(&n) || !(thick > 0.0 && thick <= 8.0) {
        return None;
    }
    Some([(thick * FINER as f32).to_bits(), steps & !STEPS | n * FINER])
}

/// The two words the program is to read where the title gave it `own`, with
/// the switches so: `None` where they stay the title's. Without `hits` it is
/// given one step, which is none: it then says of each ray that it met
/// nothing, and the water mirrors the sky alone. That is for a test: what
/// flickers then does not come from what the rays meet.
fn chosen(own: [u32; 2], fine: bool, hits: bool) -> Option<[u32; 2]> {
    let finer = finer(own)?;
    match (fine, hits) {
        (_, false) => Some([own[0], own[1] & !STEPS | 1]),
        (true, true) => Some(finer),
        (false, true) => None,
    }
}

/// The blocks the title's copies wrote last.
struct Blocks {
    /// The address, and the two words it was given.
    seen: [(u64, [u32; 2]); 4],
    next: usize,
}

impl Blocks {
    const NONE: Blocks = Blocks {
        seen: [(0, [0; 2]); 4],
        next: 0,
    };

    fn put(&mut self, address: u64, words: [u32; 2]) {
        let place = self
            .seen
            .iter()
            .position(|b| b.0 == address)
            .unwrap_or_else(|| {
                let oldest = self.next;
                self.next = (oldest + 1) % self.seen.len();
                oldest
            });
        self.seen[place] = (address, words);
    }

    fn at(&self, address: u64) -> Option<[u32; 2]> {
        self.seen
            .iter()
            .find(|b| b.0 == address && address != 0)
            .map(|b| b.1)
    }
}

static BLOCKS: Mutex<Blocks> = Mutex::new(Blocks::NONE);
/// Dispatches with finer steps, those left as the title makes them and those
/// made to meet nothing, since the last line; the steps and the roughness
/// last seen.
static FINE: AtomicU64 = AtomicU64::new(0);
static LEFT: AtomicU64 = AtomicU64::new(0);
static BLIND: AtomicU64 = AtomicU64::new(0);
static STEPS_SEEN: AtomicU32 = AtomicU32::new(0);
static ROUGHNESS_SEEN: AtomicU32 = AtomicU32::new(0);

/// The title copies `len` bytes at `from`, which it has just written, to
/// `to`, in a list being recorded: a block is looked at. (A few copies a
/// picture have its size.)
#[inline]
pub(crate) fn copied(to: u64, from: *const u8, len: u64) {
    if len == BLOCK {
        block_copied(to, from);
    }
}

#[cold]
fn block_copied(to: u64, from: *const u8) {
    let word = |at: u64| {
        let mut bytes = [0u8; 4];
        // SAFETY: inside the block of `BLOCK` bytes the title copies.
        crate::host::read_title(unsafe { from.add(at as usize) }, &mut bytes)
            .then(|| u32::from_le_bytes(bytes))
    };
    let (Some(thickness), Some(steps), Some(roughness)) =
        (word(WORDS_AT), word(WORDS_AT + 4), word(ROUGHNESS_AT))
    else {
        return;
    };
    BLOCKS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .put(to, [thickness, steps]);
    if finer([thickness, steps]).is_some() {
        STEPS_SEEN.store(steps & STEPS, Relaxed);
        ROUGHNESS_SEEN.store(roughness, Relaxed);
    }
}

/// The two words the title gave the block that a view of `size` bytes at
/// `address` shows.
fn own(address: u64, size: u32) -> Option<[u32; 2]> {
    if u64::from(size) < BLOCK {
        return None;
    }
    BLOCKS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .at(address)
}

/// The two words the water's program is to read in its view of `size` bytes
/// at `address`; `None` where they stay the title's.
pub(crate) fn words(address: u64, size: u32) -> Option<[u32; 2]> {
    chosen(own(address, size)?, on(Live::Water), on(Live::WaterHits))
}

/// A dispatch of the program was recorded, with words of ours or the title's.
pub(crate) fn recorded(ours: bool) {
    let count = match (ours, on(Live::WaterHits)) {
        (false, _) => &LEFT,
        (true, true) => &FINE,
        (true, false) => &BLIND,
    };
    count.fetch_add(1, Relaxed);
}

/// The log's line of what was counted since the last, if there was water.
pub(crate) fn line() {
    let [fine, left, blind] = [&FINE, &LEFT, &BLIND].map(|n| n.swap(0, Relaxed));
    if fine + left + blind == 0 {
        return;
    }
    let steps = STEPS_SEEN.load(Relaxed);
    let roughness = f32::from_bits(ROUGHNESS_SEEN.load(Relaxed));
    tracing::info!(
        fine,
        left,
        blind,
        "water since the last line: mirror rays in {} steps, not {steps}, in {fine} dispatches, as the title makes them in {left}, \
         made to meet nothing in {blind}; roughness added {roughness}",
        steps * FINER,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finer_steps_keep_the_depth_a_step_takes_a_surface_for() {
        assert_eq!(finer([1.0f32.to_bits(), 24]), Some([4.0f32.to_bits(), 96]));
        assert_eq!(finer([0.5f32.to_bits(), 16]), Some([2.0f32.to_bits(), 64]));
        // The bits above the number say how the walk is made.
        for above in [1 << 31, 1 << 30, 3 << 30] {
            assert_eq!(
                finer([1.0f32.to_bits(), above | 24]),
                Some([4.0f32.to_bits(), above | 96])
            );
        }
    }

    #[test]
    fn numbers_of_another_kind_stay_the_titles() {
        for thickness in [0.0, -1.0, 8.5, f32::NAN, f32::INFINITY] {
            assert_eq!(finer([thickness.to_bits(), 24]), None, "{thickness}");
        }
        for steps in [0, 7, 49, 96, 1 << 31, STEPS] {
            assert_eq!(finer([1.0f32.to_bits(), steps]), None, "{steps}");
        }
    }

    #[test]
    fn without_hits_the_walk_has_no_steps() {
        let own = [1.0f32.to_bits(), 1 << 31 | 24];
        assert_eq!(chosen(own, true, true), finer(own));
        assert_eq!(chosen(own, false, true), None);
        for fine in [false, true] {
            assert_eq!(
                chosen(own, fine, false),
                Some([1.0f32.to_bits(), 1 << 31 | 1])
            );
            // Numbers of another kind are not touched for a test either.
            assert_eq!(chosen([own[0], 4], fine, false), None);
        }
    }

    #[test]
    fn a_blocks_words_are_those_its_last_copy_gave_it() {
        let mut blocks = Blocks::NONE;
        assert_eq!(blocks.at(0), None);
        blocks.put(0x1000, [1, 2]);
        blocks.put(0x2000, [3, 4]);
        blocks.put(0x1000, [5, 6]);
        assert_eq!(
            (blocks.at(0x1000), blocks.at(0x2000), blocks.at(0x3000)),
            (Some([5, 6]), Some([3, 4]), None)
        );
        // The oldest goes first.
        for i in 3..=5 {
            blocks.put(i * 0x1000, [i as u32; 2]);
        }
        assert_eq!(
            (blocks.at(0x1000), blocks.at(0x2000), blocks.at(0x5000)),
            (None, Some([3, 4]), Some([5; 2]))
        );
    }

    #[test]
    fn a_copy_of_a_blocks_size_is_looked_at() {
        let mut block = [0u8; BLOCK as usize];
        let mut put = |at: u64, word: u32| {
            block[at as usize..at as usize + 4].copy_from_slice(&word.to_le_bytes())
        };
        put(WORDS_AT, 1.0f32.to_bits());
        put(WORDS_AT + 4, 24);
        put(ROUGHNESS_AT, (-1.0f32).to_bits());
        // Addresses no other test's copies go to.
        let to = 0x7_1234_0000;
        copied(to, block.as_ptr(), BLOCK - 4);
        assert_eq!(own(to, BLOCK as u32), None);
        copied(to, block.as_ptr(), BLOCK);
        let titles = Some([1.0f32.to_bits(), 24]);
        assert_eq!((own(to, BLOCK as u32), own(to, 1024)), (titles, titles));
        assert_eq!(
            (own(to, BLOCK as u32 - 1), own(to + 256, BLOCK as u32)),
            (None, None)
        );
        // The next copy says something else.
        block[WORDS_AT as usize + 4] = 0;
        copied(to, block.as_ptr(), BLOCK);
        assert_eq!(own(to, BLOCK as u32), Some([1.0f32.to_bits(), 0]));
    }
}

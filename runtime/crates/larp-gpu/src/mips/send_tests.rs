//! The handles' textures on the card, whoever records their copies: the
//! submission they go with, as ever, or the thread that makes lists ahead
//! (`share`, `Live::TextureSends`).

use std::time::{Duration, Instant};

use super::*;
use crate::live::{Live, set};

/// The first level of the first read. A growth brings the one below.
const FIRST: u32 = 1;
const TEXTURES: usize = 96;
/// The first of them have a slot, which asks for them.
const SLOTS: usize = 64;

struct Texture {
    key: [u32; 14],
    levels: u32,
    handle: u64,
    slot: Option<u64>,
    seed: u64,
}

impl Texture {
    fn new(i: usize, slot: Option<u64>) -> Texture {
        // BC7 and BC1, whose first levels the card detiles, then a BC7 and an
        // RGBA8 for the processor.
        let (side, format) = [(512u32, 98), (1024, 71), (128, 98), (64, 28)][i % 4];
        let levels = side.ilog2() + 1;
        let key = [3, 0, 0, 0, side, 0, side, levels << 16 | 1, format, 1, 0, 0x109, 0, 0];
        static CONTENT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
        let handle = hand_out(&Range {
            kind: Kind::InPlace,
            texinfo: 0,
            class: 0,
            desc: key,
            first: FIRST,
            size: crate::texevents::handle_shape(&key, 0).unwrap().layout().size,
            cpu_read: false,
            shifted: false,
            content: Some(Content { path: CONTENT.fetch_add(1, Relaxed), index: 0 }),
        });
        let texture = Texture { key, levels, handle, slot, seed: i as u64 + 1 };
        texture.view(levels - 1);
        texture
    }

    /// The title's view of the levels from `first` on.
    fn view(&self, first: u32) {
        let Some(slot) = self.slot else { return };
        let mut desc = [0; 16];
        desc[..6].copy_from_slice(&[self.key[8], 4, 5768, 0, first, self.levels - first]);
        (desc[10], desc[11]) = (self.handle as u32, (self.handle >> 32) as u32);
        view_of(&self.key, &desc, slot, false);
    }

    /// The read of the levels from `first` up to `end`, landed.
    fn read(&self, first: u32, end: u32) {
        let shape = crate::texevents::handle_shape(&self.key, 0).unwrap();
        let places: Vec<_> = (first..end).map(|level| place(shape.layout(), level, 0)).collect();
        let from = places.iter().map(|place| place.0).min().unwrap();
        let to = places.iter().map(|place| place.1).max().unwrap();
        let address = read_into(self.handle, from, to - from);
        let hold = destination(address as usize, (to - from) as usize);
        // SAFETY: the read's own memory, all of it.
        let bytes = unsafe { std::slice::from_raw_parts_mut(address.cast::<u64>(), ((to - from) / 8) as usize) };
        for (at, word) in (from / 8..).zip(bytes) {
            *word = (at + (self.seed << 32)).wrapping_mul(0x9e37_79b9_7f4a_7c15).rotate_left(23);
        }
        issued(self.handle);
        landed(hold, true);
    }

    fn hosted(&self) -> Arc<Hosted> {
        with_mips_read(|m| record_ref(m.unwrap(), self.handle).ok()?.shown.as_ref().map(|(_, _, hosted)| hosted.clone()))
            .expect("a texture whose levels have landed")
    }

    fn on_the_card(&self, host: &crate::host::Host) -> Vec<u8> {
        let hosted = self.hosted();
        host.texture_bytes_for_test(hosted.made().unwrap(), hosted.rest())
    }
}

/// The submissions of four frames, by the end of which each texture is on the
/// card and in its slot.
fn all_go(host: &crate::host::Host, textures: &[Texture], coalesced: bool, flips: bool) -> share::Counts {
    let deadline = Instant::now() + Duration::from_secs(10);
    while textures.iter().any(|texture| reads_pending(texture.handle)) {
        assert!(Instant::now() < deadline, "the textures were not made");
        std::thread::sleep(Duration::from_millis(1));
    }
    let now: Vec<_> = textures.iter().map(Texture::hosted).collect();
    let shows = |i: usize| textures[i].slot.is_some_and(|slot| crate::descriptor::slot_shows(slot, now[i].made().unwrap()));
    for submission in 0..16 {
        if submission % 4 == 0 {
            crate::queue::present_for_test(1);
        }
        if flips {
            set(Live::TextureSends, submission % 2 == 0);
        }
        host.texture_send_for_test(coalesced);
        for i in 0..TEXTURES {
            let sent = now[i].ready();
            assert!(sent || !shows(i), "a slot shows texture {i}, which was not sent");
            assert!(sent || now[i].may_wait(), "texture {i} was asked for and not sent");
            assert!(sent || submission < 12, "texture {i} waits for more than two frames");
        }
        std::thread::sleep(Duration::from_millis(3));
    }
    assert!((0..SLOTS).all(shows));
    let counts = share::counts();
    assert_eq!((counts.copied, counts.wait), (TEXTURES, 0), "each once");
    counts
}

#[test]
#[ignore = "run alone on a D3D12 hardware adapter with no concurrent mip operations"]
fn lists_made_ahead_fill_the_textures_as_the_submission_does() {
    let host = crate::host::offline_host().expect("D3D12 adapter");
    // As ever; by lists made ahead; by those in the submission's own call;
    // with the switch flipped at every submission.
    let ways = [(false, false, false), (true, false, false), (true, true, false), (true, false, true)];
    // (Each way has slots of its own, which showed nothing before.)
    let slots: &'static [[u64; 4]] = Box::leak(vec![[0; 4]; ways.len() * SLOTS + 1].into_boxed_slice());
    // (A view's slot lies at a multiple of its size.)
    let slots = &slots[usize::from(slots.as_ptr() as usize % 32 != 0)..][..ways.len() * SLOTS];
    crate::descriptor::test_heap_over(slots);
    // (Of the heap: the layer asks for more slots than the card has first.)
    host.complaints_for_test();
    let mut expected = None;
    for ((ahead, coalesced, flips), slots) in ways.into_iter().zip(slots.chunks(SLOTS)) {
        set(Live::TextureSends, ahead);
        let textures: Vec<_> = (0..TEXTURES).map(|i| Texture::new(i, slots.get(i).map(|slot| slot.as_ptr() as u64))).collect();
        host.texture_send_for_test(coalesced);
        for texture in &textures {
            texture.read(FIRST, texture.levels);
            texture.view(FIRST);
        }
        // (The slots have nothing else to show and ask for them.)
        let first = all_go(host, &textures, coalesced, flips);
        let coarse: Vec<_> = textures.iter().map(|texture| texture.on_the_card(host)).collect();
        for texture in &textures {
            // (The levels it has are copied out of the texture they are in.)
            set_levels(texture.handle, 0);
            texture.read(0, FIRST);
            texture.view(0);
        }
        set(Live::TextureSends, ahead);
        let second = all_go(host, &textures, coalesced, flips);
        let fine: Vec<_> = textures.iter().map(|texture| texture.on_the_card(host)).collect();
        for i in 1..TEXTURES {
            assert!(coarse[i] != coarse[i - 1] && fine[i].len() > coarse[i].len() && fine[i].ends_with(&coarse[i]), "texture {i}");
        }
        let expected = expected.get_or_insert_with(|| (coarse.clone(), fine.clone()));
        assert!(expected.0 == coarse && expected.1 == fine, "other bytes than sent as ever");
        assert_eq!((first.ahead + second.ahead > 0, first.asked_for > 0), (ahead, ahead), "{first:?} {second:?}");
        release_all(&textures.iter().map(|texture| texture.handle).collect::<Vec<_>>());
        for _ in 0..4 {
            crate::queue::present_for_test(1);
            host.texture_send_for_test(coalesced);
        }
    }
    assert_eq!(host.complaints_for_test(), Vec::<String>::new());
}

//! What is kept by the place a view names: a mip handle's value
//! (`crate::mips::HANDLE`), or an address of the title's memory.
//!
//! The title gives memory back by the range, so what is at an address is
//! kept in order. A handle is a name: no range holds one, and each is looked
//! for on its own. With thousands of them in one ordered map, every look
//! went down five levels of it through memory the processor had to wait for
//! at each, almost a quarter of what the title's texture residency updates
//! cost on its drawing thread. By its hash a handle is one or two steps away.

use std::collections::{BTreeMap, btree_map};
use std::ops::RangeBounds;

use crate::host::FastMap;
use crate::mips::is_handle;

/// The handles there is room for from the first on. A hash map that outgrows
/// its room moves everything in it at once, milliseconds with thousands of
/// textures, and it would be the title's drawing thread in the middle of a
/// drive that waits, under the registry's lock. The room is 5 MB for the
/// largest of these maps, 1 MB for the others.
const ROOM: usize = 28_672;

pub(crate) struct ByPlace<V> {
    handles: FastMap<u64, V>,
    addresses: BTreeMap<u64, V>,
}

impl<V> Default for ByPlace<V> {
    fn default() -> Self {
        Self { handles: FastMap::default(), addresses: BTreeMap::new() }
    }
}

impl<V> ByPlace<V> {
    pub(crate) fn get(&self, place: &u64) -> Option<&V> {
        if is_handle(*place) { self.handles.get(place) } else { self.addresses.get(place) }
    }

    pub(crate) fn get_mut(&mut self, place: &u64) -> Option<&mut V> {
        if is_handle(*place) { self.handles.get_mut(place) } else { self.addresses.get_mut(place) }
    }

    pub(crate) fn contains_key(&self, place: &u64) -> bool {
        self.get(place).is_some()
    }

    /// The handles' map, to put one in.
    fn room(&mut self) -> &mut FastMap<u64, V> {
        if self.handles.capacity() == 0 {
            self.handles.reserve(ROOM);
        }
        &mut self.handles
    }

    pub(crate) fn insert(&mut self, place: u64, value: V) -> Option<V> {
        if is_handle(place) { self.room().insert(place, value) } else { self.addresses.insert(place, value) }
    }

    pub(crate) fn remove(&mut self, place: &u64) -> Option<V> {
        if is_handle(*place) { self.handles.remove(place) } else { self.addresses.remove(place) }
    }

    /// What is at `place`, put there empty if nothing is.
    pub(crate) fn or_default(&mut self, place: u64) -> &mut V
    where
        V: Default,
    {
        if is_handle(place) {
            self.room().entry(place).or_default()
        } else {
            self.addresses.entry(place).or_default()
        }
    }

    /// What is at the addresses of `range`, in their order. No handle is in
    /// a range.
    pub(crate) fn range(&self, range: impl RangeBounds<u64>) -> btree_map::Range<'_, u64, V> {
        self.addresses.range(range)
    }

    /// Handles and addresses.
    #[cfg(any(test, feature = "diagnostics"))]
    pub(crate) fn len(&self) -> usize {
        self.handles.len() + self.addresses.len()
    }

    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
impl<V> std::ops::Index<&u64> for ByPlace<V> {
    type Output = V;

    fn index(&self, place: &u64) -> &V {
        self.get(place).expect("something at the place")
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::ByPlace;
    use crate::mips::HANDLE;

    /// One ordered map of both is what this stands in for: the same answers
    /// to the same steps, but for a range, which leaves the handles out.
    #[test]
    fn it_answers_as_one_ordered_map_does() {
        let handle = |index: u64, generation: u64| HANDLE | generation << 24 | index;
        let places: Vec<u64> = (0..40)
            .map(|i| 0x1000 + 0x40 * i)
            .chain((0..40).map(|i| handle(i % 20, 1 + i / 20)))
            .chain([0, 1, HANDLE - 1, HANDLE, handle(0xFF_FFFF, 0xFFFF)])
            .collect();
        let (mut ours, mut ordered) = (ByPlace::<Vec<u64>>::default(), BTreeMap::<u64, Vec<u64>>::new());
        let mut seed = 1u64;
        let mut next = |below: u64| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) % below
        };
        for step in 0..20_000 {
            let place = places[next(places.len() as u64) as usize];
            match next(5) {
                0 => assert_eq!(ours.insert(place, vec![step]), ordered.insert(place, vec![step])),
                1 => assert_eq!(ours.remove(&place), ordered.remove(&place)),
                2 => {
                    ours.or_default(place).push(step);
                    ordered.entry(place).or_default().push(step);
                }
                3 => {
                    let (a, b) = (ours.get_mut(&place), ordered.get_mut(&place));
                    assert_eq!(a, b);
                    if let (Some(a), Some(b)) = (a, b) {
                        a.clear();
                        b.clear();
                    }
                }
                _ => {
                    let end = place.saturating_add(0x40 * next(30));
                    let addresses = |(place, _): &(&u64, &Vec<u64>)| **place < HANDLE;
                    assert!(ours.range(place..end).eq(ordered.range(place..end).filter(addresses)));
                    assert!(ours.range(..place).next_back() == ordered.range(..place).rev().find(addresses));
                }
            }
            assert_eq!(ours.get(&place), ordered.get(&place));
            assert_eq!(ours.contains_key(&place), ordered.contains_key(&place));
            assert_eq!((ours.len(), ours.is_empty()), (ordered.len(), ordered.is_empty()));
        }
        for place in places {
            assert_eq!(ours.remove(&place), ordered.remove(&place));
        }
        assert!(ours.is_empty());
    }

    /// Thousands of handles come and go without a move of all of them, and
    /// addresses alone take no room for handles.
    #[test]
    fn the_handles_have_room_from_the_first_on() {
        let mut ours = ByPlace::<u64>::default();
        ours.insert(0x1000, 0);
        assert_eq!(ours.handles.capacity(), 0);
        *ours.or_default(HANDLE | 1 << 24) = 0;
        let room = ours.handles.capacity();
        assert!(room >= super::ROOM);
        for i in 1..60_000 {
            ours.insert(HANDLE | (1 + i / 20_000) << 24 | i % 20_000, i);
            if i >= 16_000 {
                let old = i - 16_000;
                assert_eq!(ours.remove(&(HANDLE | (1 + old / 20_000) << 24 | old % 20_000)), Some(old));
            }
        }
        assert_eq!(ours.handles.len(), 16_000);
        assert!(ours.handles.capacity() <= room);
    }
}

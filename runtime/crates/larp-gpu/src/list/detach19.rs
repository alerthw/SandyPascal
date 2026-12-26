//! Submission-local indexes. The dense case avoids hashing or allocating.
//! Never use the count alone to infer that all lists ran: the order may
//! contain repetitions, holes, or host parts cut at value waits.

use super::This;
use std::ops::Range;

const INLINE: usize = 8;
const BITS: usize = 256;

pub(super) enum Ran<'a> {
    All,
    Small([u64; BITS / 64]),
    Sparse(&'a [usize]),
    Mask(Vec<u64>),
}

impl<'a> Ran<'a> {
    pub(super) fn new(total: usize, order: &'a [usize]) -> Self {
        if total == order.len() && order.iter().copied().eq(0..total) {
            return Self::All;
        }
        if order.len() <= 4 || total > 65536 {
            return Self::Sparse(order);
        }
        if total <= BITS {
            let mut bits = [0; BITS / 64];
            Self::fill(&mut bits, order, total);
            return Self::Small(bits);
        }
        let mut bits = vec![0; total.div_ceil(64)];
        Self::fill(&mut bits, order, total);
        Self::Mask(bits)
    }

    fn fill(bits: &mut [u64], order: &[usize], total: usize) {
        for &i in order {
            if i < total {
                bits[i / 64] |= 1u64 << (i % 64);
            }
        }
    }

    #[inline]
    pub(super) fn contains(&self, i: usize) -> bool {
        let bits: &[u64] = match self {
            Self::All => return true,
            Self::Sparse(order) => return order.contains(&i),
            Self::Small(mask) => mask,
            Self::Mask(mask) => mask,
        };
        bits[i / 64] & (1u64 << (i % 64)) != 0
    }
}

type Map = crate::host::FastMap<This, Range<usize>>;

thread_local! {
    static PLACES: std::cell::Cell<Map> = std::cell::Cell::new(Map::default());
}

/// Pointer identity is valid only during this call to detach(). Drop
/// clears every mapping before handing the capacity to the next call.
pub(super) enum Places {
    Small {
        used: usize,
        keys: [This; INLINE],
        starts: [usize; INLINE],
        ends: [usize; INLINE],
    },
    Large(Map),
}

impl Places {
    pub(super) fn new(total: usize) -> Self {
        if total <= INLINE {
            Self::Small {
                used: 0,
                keys: [std::ptr::null(); INLINE],
                starts: [0; INLINE],
                ends: [0; INLINE],
            }
        } else {
            let mut map = PLACES.try_with(|cell| cell.take()).unwrap_or_default();
            map.reserve(total.min(1024));
            Self::Large(map)
        }
    }

    #[inline]
    pub(super) fn get(&self, key: This) -> Option<Range<usize>> {
        match self {
            Self::Small {
                used,
                keys,
                starts,
                ends,
            } => keys[..*used]
                .iter()
                .position(|&k| k == key)
                .map(|i| starts[i]..ends[i]),
            Self::Large(map) => map.get(&key).cloned(),
        }
    }

    #[inline]
    pub(super) fn insert(&mut self, key: This, span: Range<usize>) {
        match self {
            Self::Small {
                used,
                keys,
                starts,
                ends,
            } => {
                debug_assert!(*used < INLINE);
                keys[*used] = key;
                starts[*used] = span.start;
                ends[*used] = span.end;
                *used += 1;
            }
            Self::Large(map) => {
                map.insert(key, span);
            }
        }
    }
}

impl Drop for Places {
    fn drop(&mut self) {
        if let Self::Large(map) = self {
            if map.capacity() <= 2048 {
                map.clear();
                let _ = PLACES.try_with(|cell| cell.set(std::mem::take(map)));
            }
        }
    }
}

#[cfg(test)]
#[path = "detach19_tests.rs"]
mod tests;

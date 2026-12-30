//! A submission's copies back by way of the card's own memory
//! (`Live::CardWork`).
//!
//! The card writes a texture into a read-back buffer row by row over PCIe; the
//! bytes of a buffer it sends in one piece, in about three quarters of the
//! time (measured on a GTX 1060 with the title's textures: `tests`). While it
//! does either it does nothing else: the copies stand on the graphics queue
//! behind the lists that wrote the textures, and the title's next lists wait.
//! So a submission's textures go together into one buffer on the card and from
//! there each into its read-back buffer, in the same list: once the submission
//! has run the read-back buffers are filled, as without it.

use std::sync::OnceLock;

use smallvec::{SmallVec, smallvec};
use windows::Win32::Graphics::Direct3D12::*;

use crate::live::{self, Live};
use crate::queues;

/// The buffer's size. What the title has copied back in a whole frame is
/// 3.5 MB; what finds no room goes straight.
const STAGE: u64 = 4 << 20;

/// Textures of less than this together go straight: the two waits more cost
/// what the way saves.
const LEAST: u64 = 128 << 10;

/// One texture's copy: its subresource 0 into `buffer`, from the start, laid
/// out as `footprint` says.
pub(super) struct Part<'a> {
    pub(super) texture: &'a ID3D12Resource,
    pub(super) buffer: &'a ID3D12Resource,
    pub(super) footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    /// The copy's bytes, if every one of them is a texel's. (A copy of a
    /// texture leaves the padding behind a row alone. A copy of the bytes
    /// would bring what an earlier texture left there.)
    pub(super) dense: Option<u64>,
}

/// Where each part goes in the buffer on the card, by its `dense` (`None`:
/// straight), and the bytes that go there.
fn places(parts: impl ExactSizeIterator<Item = Option<u64>>) -> (SmallVec<[Option<u64>; 16]>, u64) {
    let count = parts.len();
    let (mut end, mut bytes) = (0u64, 0);
    let places = parts
        .map(|dense| {
            let len = dense?;
            let at = end.next_multiple_of(u64::from(D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT));
            if at + len > STAGE {
                return None;
            }
            end = at + len;
            bytes += len;
            Some(at)
        })
        .collect();
    if bytes < LEAST { (smallvec![None; count], 0) } else { (places, bytes) }
}

/// Records the copies of `parts` into `list`, by way of `stage` where there is
/// one; the bytes that go that way. The textures are where a copy reads them.
/// `stage` is this module's buffer or one as big, used on one queue only: a
/// later submission's copies into it wait for the earlier one's out of it.
pub(super) fn record(list: &ID3D12GraphicsCommandList, parts: &[Part], stage: Option<&ID3D12Resource>) -> u64 {
    let (places, bytes) = match stage {
        Some(_) => places(parts.iter().map(|p| p.dense)),
        None => (smallvec![None; parts.len()], 0),
    };
    let stage = stage.filter(|_| bytes > 0);
    if let Some(stage) = stage {
        crate::barriers::copies_through(list, stage, false);
    }
    for (part, &at) in parts.iter().zip(&places) {
        let mut footprint = part.footprint;
        let to = match (stage, at) {
            (Some(stage), Some(at)) => {
                footprint.Offset = at;
                stage
            }
            _ => part.buffer,
        };
        // SAFETY: an open list; the texture and both buffers are live until
        // it has run (the caller's), and the footprint lies in either.
        unsafe {
            let dst = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(to),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
            };
            let src = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(part.texture),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
        }
    }
    if let Some(stage) = stage {
        crate::barriers::copies_through(list, stage, true);
        for (part, &at) in parts.iter().zip(&places) {
            if let (Some(at), Some(len)) = (at, part.dense) {
                // SAFETY: as above; the range lies in both buffers.
                unsafe { list.CopyBufferRegion(part.buffer, 0, stage, at, len) };
            }
        }
    }
    bytes
}

/// The buffer on the card, for submissions to host queue `queue`, made at the
/// first call; none with the switch off or without memory for it, and none for
/// any queue but the graphics one: two queues run at the same time, and no
/// barrier orders their copies. (The queue is asked for, not the type of its
/// lists: with `LARP_ASYNC_COMPUTE=0` the compute queues' lists are direct
/// ones too.)
pub(super) fn buffer(queue: usize) -> Option<&'static ID3D12Resource> {
    struct Made(Option<ID3D12Resource>);
    // SAFETY: a D3D12 resource is free-threaded.
    unsafe impl Send for Made {}
    // SAFETY: as above.
    unsafe impl Sync for Made {}
    static MADE: OnceLock<Made> = OnceLock::new();
    if queue != queues::GRAPHICS || !live::on(Live::CardWork) {
        return None;
    }
    MADE.get_or_init(|| {
        let made = crate::host::host().and_then(|host| {
            let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
            let desc = D3D12_RESOURCE_DESC { Flags: D3D12_RESOURCE_FLAG_NONE, ..crate::poolheap::buffer_desc(STAGE) };
            let mut made = None;
            // SAFETY: plain creation of a buffer.
            unsafe {
                host.device
                    .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut made)
                    .inspect_err(|e| tracing::warn!(error = %e, "no buffer on the card for the copies back: they go straight"))
                    .ok()?;
            }
            let made: ID3D12Resource = made?;
            crate::hostmem::committed(crate::hostmem::Pool::ReadBack, &heap, &made);
            Some(made)
        });
        Made(made)
    })
    .0
    .as_ref()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::transition;
    use crate::testcard::Card;
    use windows::Win32::Graphics::Dxgi::Common::*;

    #[test]
    fn parts_find_places_in_turn() {
        const KB: u64 = 1 << 10;
        let of = |parts: &[Option<u64>]| {
            let (places, bytes) = places(parts.iter().copied());
            (places.to_vec(), bytes)
        };
        // One after the other, each where a texture may lie; what has padding
        // goes straight.
        assert_eq!(
            of(&[Some(256 * KB), None, Some(100), Some(64 * KB)]),
            (vec![Some(0), None, Some(256 * KB), Some(256 * KB + 512)], 320 * KB + 100)
        );
        // Too little for the way to pay.
        assert_eq!(of(&[Some(64 * KB), Some(63 * KB)]), (vec![None; 2], 0));
        assert_eq!(of(&[]), (vec![], 0));
        // What finds no room goes straight, the smaller one behind it does not.
        assert_eq!(
            of(&[Some(STAGE - 512), Some(KB), Some(512), Some(1)]),
            (vec![Some(0), None, Some(STAGE - 512), None], STAGE)
        );
    }

    /// Submissions to the compute queue run beside the graphics queue's, on
    /// lists of either type: theirs must not go through the same bytes.
    #[test]
    fn the_buffer_is_the_graphics_queues_alone() {
        assert!(live::on(Live::CardWork));
        assert!(buffer(queues::COMPUTE).is_none());
    }

    /// The textures of one of the title's frames that are copied back, by
    /// size, format, a texel's bytes and how many; the last with padding.
    const TEXTURES: [(u32, u32, DXGI_FORMAT, u32, usize); 8] = [
        (256, 256, DXGI_FORMAT_R32_FLOAT, 4, 4),
        (256, 256, DXGI_FORMAT_R32G32_FLOAT, 8, 1),
        (4096, 64, DXGI_FORMAT_R16_UINT, 2, 1),
        (4096, 64, DXGI_FORMAT_R8_UINT, 1, 2),
        (2048, 128, DXGI_FORMAT_R8_UINT, 1, 1),
        (256, 256, DXGI_FORMAT_R16_UINT, 2, 1),
        (64, 64, DXGI_FORMAT_R32G32_FLOAT, 8, 3),
        (100, 7, DXGI_FORMAT_R8_UINT, 1, 1),
    ];

    /// Copies [`TEXTURES`] back both ways, `times` each, over a buffer full of
    /// other bytes, and compares every byte; the ms a time of each way.
    fn both_ways(card: &Card, times: usize) -> windows::core::Result<[f64; 2]> {
        struct One {
            texture: ID3D12Resource,
            up: ID3D12Resource,
            footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
            size: u64,
            dense: Option<u64>,
            back: [ID3D12Resource; 2],
            want: Vec<u8>,
        }
        let mut all = Vec::new();
        for (kind, &(width, height, format, texel, count)) in TEXTURES.iter().enumerate() {
            for one in 0..count {
                let texture = card.texture(format, [width, height], D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST)?;
                let (mut footprint, mut rows, mut total) = (D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(), 0, 0);
                // SAFETY: outputs for one subresource.
                unsafe {
                    let desc = texture.GetDesc();
                    card.device.GetCopyableFootprints(&desc, 0, 1, 0, Some(&mut footprint), Some(&mut rows), None, Some(&mut total));
                }
                let pitch = footprint.Footprint.RowPitch as usize;
                let size = pitch as u64 * u64::from(rows);
                // (bytes no format takes for a NaN, which a copy might change)
                let mut want = vec![0u8; size as usize];
                for (y, row) in want.chunks_mut(pitch).enumerate() {
                    for (x, byte) in row[..(width * texel) as usize].iter_mut().enumerate() {
                        *byte = ((x * 7 + y * 13 + kind * 31 + one * 5) % 61 + 1) as u8;
                    }
                }
                let up = card.buffer(D3D12_HEAP_TYPE_UPLOAD, size)?;
                card.write(&up, &want)?;
                let back = [card.buffer(D3D12_HEAP_TYPE_READBACK, size)?, card.buffer(D3D12_HEAP_TYPE_READBACK, size)?];
                all.push(One { texture, up, footprint, size, dense: (total == size).then_some(size), back, want });
            }
        }
        let stage = card.buffer(D3D12_HEAP_TYPE_DEFAULT, STAGE)?;
        let other = card.buffer(D3D12_HEAP_TYPE_UPLOAD, STAGE)?;
        card.write(&other, &vec![0xEE; STAGE as usize])?;
        card.run(|list| {
            for one in &all {
                // SAFETY: an open list and live resources, which outlive it.
                unsafe {
                    let dst = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(&one.texture),
                        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                    };
                    let src = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(&one.up),
                        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: one.footprint },
                    };
                    list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
                    list.ResourceBarrier(&[transition(&one.texture, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                }
            }
            // SAFETY: as above.
            unsafe { list.CopyBufferRegion(&stage, 0, &other, 0, STAGE) };
        })?;
        let ms = card.timed(3, |list, mark| {
            for way in 0..2 {
                mark();
                let parts: Vec<Part> = all
                    .iter()
                    .map(|one| Part { texture: &one.texture, buffer: &one.back[way], footprint: one.footprint, dense: one.dense })
                    .collect();
                for _ in 0..times {
                    let through = record(list, &parts, (way == 1).then_some(&stage));
                    let dense: u64 = all.iter().filter_map(|one| one.dense).sum();
                    assert_eq!(through, if way == 1 { dense } else { 0 });
                    // The next time waits for this one, as a submission does.
                    crate::barriers::copies_through(list, &stage, false);
                }
            }
            mark();
        })?;
        for one in &all {
            for (way, back) in one.back.iter().enumerate() {
                let got = card.bytes(back, one.size as usize)?;
                assert!(got == one.want, "{:?}, way {way}: other bytes", one.footprint.Footprint);
            }
        }
        assert_eq!(all.iter().filter(|one| one.dense.is_none()).count(), 1, "the one with padding");
        Ok([ms[0] / times as f64, ms[1] / times as f64])
    }

    #[test]
    fn both_ways_bring_the_same_bytes() -> windows::core::Result<()> {
        both_ways(&Card::new(true)?, 2).map(drop)
    }

    #[test]
    #[ignore = "needs the card to itself"]
    fn the_copies_back_on_the_card() -> windows::core::Result<()> {
        let [straight, through] = both_ways(&Card::new(false)?, 100)?;
        let mb = TEXTURES.iter().map(|t| f64::from(t.0 * t.1 * t.3) * t.4 as f64).sum::<f64>() / f64::from(1 << 20);
        println!("{mb:.2} MB in 14 textures back, the same bytes: {straight:.3} ms straight, {through:.3} ms by way of the card's memory");
        Ok(())
    }
}

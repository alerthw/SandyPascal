//! The queue the window's pictures go through.
//!
//! A swap chain shows a picture once the queue it was made on has come to
//! its present. On the graphics queue that is behind all the title has sent
//! in the meantime. Where the card is the limit it runs a frame behind, so
//! the second of the two pictures frame generation shows of a frame, sent
//! half a frame after the first, waits for most of the next frame's drawing.
//! In a program that does nothing but this, on a GTX 1060 with a frame's
//! work of 60 ms, the two were done 0.1 ms apart, and the screen never
//! showed the generated one in 28 to 50 of 50 frames.
//!
//! On a graphics queue of its own a picture that is made is in the window
//! half a millisecond after it was sent, whatever else the card is at: 0 to
//! 3 of 50 were not seen. The changes of queue made the card's frame half a
//! millisecond longer.
//!
//! Only the swap chain's queue may write its buffers. So what is presented
//! is drawn on the graphics queue into textures of the layer's own
//! ([`Picture`]), and copied from there on this one.
//!
//! `LARP_PRESENT_QUEUE=0` keeps the swap chain on the graphics queue, as do
//! Streamline and Intel's frame generation, which bring their own. Generated
//! frames are then shown as they were before, too (`crate::dlssfg`).

use std::any::Any;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_COMMAND_QUEUE_DESC, D3D12_COMMAND_QUEUE_PRIORITY_HIGH, D3D12_FENCE_FLAG_NONE,
    D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
    D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_PRESENT,
    D3D12_RESOURCE_STATE_RENDER_TARGET, ID3D12CommandAllocator, ID3D12CommandQueue, ID3D12Fence, ID3D12GraphicsCommandList,
    ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::IDXGISwapChain3;
use windows::core::{Interface, Result};

use crate::host::{Host, transition};

/// The size and format of the swap chain's buffers.
pub(crate) type Window = ([u32; 2], DXGI_FORMAT);

/// The most pictures. A frame with a generated one has two until its own is
/// shown (`crate::dlssfg`), and with the card a frame behind two or three
/// frames wait.
const MOST: usize = 10;

/// A picture as the window shows it. It is in the state
/// `D3D12_RESOURCE_STATE_PRESENT` between the lists that use it, as a
/// buffer of the swap chain is.
pub(crate) struct Picture {
    texture: ID3D12Resource,
    made_for: Window,
    /// What [`WindowQueue::finished`] is once the last copy of it has run.
    read: AtomicU64,
}

impl Picture {
    pub(crate) fn texture(&self) -> &ID3D12Resource {
        &self.texture
    }
}

impl Drop for Picture {
    fn drop(&mut self) {
        // It was a render target: no view of it may outlive it in a cache.
        crate::host::invalidate_target_views();
    }
}

struct List {
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    /// Our fence's value behind its last run.
    sent: u64,
}

pub(crate) struct WindowQueue {
    queue: ID3D12CommandQueue,
    /// Signalled behind each list of ours.
    done: ID3D12Fence,
    /// On a queue of its own: what the graphics queue signals and this one
    /// waits for.
    drawn: Option<ID3D12Fence>,
    work: Mutex<Work>,
}

#[derive(Default)]
struct Work {
    /// The last value sent to each of the two fences.
    sent: u64,
    drawn: u64,
    lists: Vec<List>,
    pictures: Vec<Arc<Picture>>,
    /// What the lists name besides, by the value behind them.
    holds: Vec<(u64, Box<dyn Any + Send>)>,
}

/// Made with the swap chain, for the run.
static QUEUE: OnceLock<WindowQueue> = OnceLock::new();

/// `LARP_PRESENT_QUEUE`: on unless it says no.
fn asked(set: Option<&str>) -> bool {
    !matches!(set.map(|v| v.trim().to_ascii_lowercase()).as_deref(), Some("0" | "off" | "false" | "no"))
}

/// The queue to make the swap chain on.
pub(crate) fn make(host: &Host) -> Result<&'static WindowQueue> {
    if let Some(made) = QUEUE.get() {
        return Ok(made);
    }
    let own = asked(std::env::var("LARP_PRESENT_QUEUE").ok().as_deref())
        && !crate::streamline::active()
        && !crate::xefg::on();
    let made = WindowQueue::new(host, own)?;
    Ok(QUEUE.get_or_init(|| made))
}

/// The swap chain's queue, once there is a swap chain.
pub(crate) fn get() -> Option<&'static WindowQueue> {
    QUEUE.get()
}

/// The swap chain's buffer that is presented next.
fn buffer(swap_chain: &IDXGISwapChain3) -> Option<ID3D12Resource> {
    // SAFETY: a live swap chain.
    unsafe { swap_chain.GetBuffer(swap_chain.GetCurrentBackBufferIndex()) }.ok()
}

/// Where a list for the graphics queue draws what is presented next; in the
/// state `D3D12_RESOURCE_STATE_PRESENT` before that list and after it.
pub(crate) enum Target {
    /// The swap chain's buffer itself.
    Buffer(ID3D12Resource),
    /// A picture [`Target::put`] has the window's queue copy there.
    Picture(Arc<Picture>),
}

impl Target {
    pub(crate) fn of(swap_chain: &IDXGISwapChain3, window: Window) -> Option<Target> {
        match get().filter(|queue| queue.own()) {
            Some(queue) => queue.next_picture(window).map(Target::Picture),
            None => buffer(swap_chain).map(Target::Buffer),
        }
    }

    pub(crate) fn texture(&self) -> &ID3D12Resource {
        match self {
            Target::Buffer(texture) => texture,
            Target::Picture(picture) => picture.texture(),
        }
    }

    /// Whether the list that draws it draws the layer's panel too. Else
    /// [`Target::put`] does.
    pub(crate) fn takes_panel(&self) -> bool {
        matches!(self, Target::Buffer(_))
    }

    /// The list that draws it was sent: puts it into the swap chain's
    /// buffer. False if there is nothing to present.
    pub(crate) fn put(self, host: &Host, swap_chain: &IDXGISwapChain3) -> bool {
        match self {
            Target::Buffer(_) => true,
            Target::Picture(picture) => get().is_some_and(|queue| queue.show(host, swap_chain, &picture, true)),
        }
    }
}

impl WindowQueue {
    fn new(host: &Host, own: bool) -> Result<WindowQueue> {
        // SAFETY: plain creation of a queue and fences.
        unsafe {
            let fence = || host.device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE);
            let own = own.then(|| {
                let desc = D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    Priority: D3D12_COMMAND_QUEUE_PRIORITY_HIGH.0,
                    ..Default::default()
                };
                let queue = host.device.CreateCommandQueue::<ID3D12CommandQueue>(&desc)?;
                Ok::<_, windows::core::Error>((queue, fence()?))
            });
            let (queue, drawn) = match own {
                Some(Ok((queue, drawn))) => (queue, Some(drawn)),
                Some(Err(e)) => {
                    tracing::warn!(error = %e, "swap chain: no queue of its own; it is on the graphics queue");
                    (host.graphics_queue().clone(), None)
                }
                None => (host.graphics_queue().clone(), None),
            };
            tracing::info!(own = drawn.is_some(), "swap chain: whether its pictures go through a queue of its own (LARP_PRESENT_QUEUE)");
            Ok(WindowQueue { queue, done: fence()?, drawn, work: Mutex::default() })
        }
    }

    pub(crate) fn queue(&self) -> &ID3D12CommandQueue {
        &self.queue
    }

    /// Whether it is not the graphics queue.
    pub(crate) fn own(&self) -> bool {
        self.drawn.is_some()
    }

    fn work(&self) -> MutexGuard<'_, Work> {
        self.work.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The last of our lists that has run, by its value. (All of them on a
    /// device that was removed, which runs none any more.)
    fn finished(&self) -> u64 {
        // SAFETY: a live fence.
        unsafe { self.done.GetCompletedValue() }
    }

    /// A picture to draw on the graphics queue: one that no one has and no
    /// list of ours still reads, or a new one. `None` with [`MOST`] in use
    /// or if it could not be made.
    pub(crate) fn picture(&self, window: Window) -> Option<Arc<Picture>> {
        let mut work = self.work();
        let finished = self.finished();
        let free = |p: &&Arc<Picture>| p.made_for == window && Arc::strong_count(p) == 1 && p.read.load(Relaxed) <= finished;
        if let Some(picture) = work.pictures.iter().find(free) {
            return Some(picture.clone());
        }
        if work.pictures.len() >= MOST {
            return None;
        }
        let ([width, height], format) = window;
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(width),
            Height: height,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..Default::default()
        };
        let texture = crate::dlssfg::texture(&desc, D3D12_RESOURCE_STATE_PRESENT)?;
        let picture = Arc::new(Picture { texture, made_for: window, read: AtomicU64::new(0) });
        work.pictures.push(picture.clone());
        tracing::debug!(width, height, pictures = work.pictures.len(), "swap chain: another picture for the window");
        Some(picture)
    }

    /// [`WindowQueue::picture`], once those that are only still to be
    /// copied are.
    fn next_picture(&self, window: Window) -> Option<Arc<Picture>> {
        self.picture(window).or_else(|| {
            self.settle();
            self.picture(window)
        })
    }

    /// Copies `picture` into the swap chain's buffer that is presented
    /// next, and draws the layer's panel over it if one shows. `drawing`: the
    /// graphics queue may still be at it, so this waits, on the card, for all
    /// that queue was given. False if nothing was sent.
    pub(crate) fn show(&self, host: &Host, swap_chain: &IDXGISwapChain3, picture: &Arc<Picture>, drawing: bool) -> bool {
        let Some(back) = buffer(swap_chain) else { return false };
        let mut work = self.work();
        let work = &mut *work;
        let finished = self.finished();
        work.holds.retain(|(value, _)| *value > finished);
        let index = match work.lists.iter().position(|l| l.sent <= finished) {
            Some(i) => i,
            None => match new_list(host) {
                Ok(list) => {
                    work.lists.push(list);
                    work.lists.len() - 1
                }
                Err(e) => {
                    tracing::warn!(error = %e, "swap chain: no list to copy a picture there");
                    return false;
                }
            },
        };
        let own = &mut work.lists[index];
        let ([width, height], format) = picture.made_for;
        let mut panel = None;
        // SAFETY: a list of ours whose last run has finished, the swap
        // chain's current buffer, and a picture; both in the states they
        // are in between lists, and left in them.
        let recorded = unsafe {
            (|| -> Result<()> {
                own.allocator.Reset()?;
                own.list.Reset(&own.allocator, None)?;
                own.list.ResourceBarrier(&[
                    transition(&back, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_COPY_DEST),
                    transition(&picture.texture, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_COPY_SOURCE),
                ]);
                own.list.CopyResource(&back, &picture.texture);
                let mut state = D3D12_RESOURCE_STATE_COPY_DEST;
                if crate::overlay::shown() {
                    own.list.ResourceBarrier(&[transition(&back, state, D3D12_RESOURCE_STATE_RENDER_TARGET)]);
                    state = D3D12_RESOURCE_STATE_RENDER_TARGET;
                    panel = crate::overlay::record(host, &own.list, &back, format, width, height);
                }
                own.list.ResourceBarrier(&[
                    transition(&back, state, D3D12_RESOURCE_STATE_PRESENT),
                    transition(&picture.texture, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_PRESENT),
                ]);
                own.list.Close()
            })()
        };
        if let Err(e) = recorded {
            tracing::warn!(error = %e, "swap chain: a list to copy a picture there did not record");
            return false;
        }
        // SAFETY: live queues, fences of ours and a closed list. (Straight to
        // the queue: the list names no texture of the title's, whose memory
        // could be on its way, `crate::residency`.)
        let sent = unsafe {
            (|| -> Result<()> {
                if let Some(drawn) = self.drawn.as_ref().filter(|_| drawing) {
                    work.drawn += 1;
                    host.graphics_queue().Signal(drawn, work.drawn)?;
                    self.queue.Wait(drawn, work.drawn)?;
                }
                self.queue.ExecuteCommandLists(&[Some(own.list.cast()?)]);
                work.sent += 1;
                self.queue.Signal(&self.done, work.sent)
            })()
        };
        if let Err(e) = sent {
            crate::host::fail_hr(e.code(), format_args!("swap chain: a list sent to its queue could not be tracked ({e})"));
        }
        own.sent = work.sent;
        picture.read.store(work.sent, Relaxed);
        if let Some(panel) = panel {
            work.holds.push((work.sent, Box::new(panel.submitted())));
        }
        true
    }

    /// Waits until this queue has run all it was given, presents too. False
    /// if it has not after two seconds.
    pub(crate) fn settle(&self) -> bool {
        let last = {
            let mut work = self.work();
            work.sent += 1;
            // SAFETY: a live queue and a fence of ours.
            if unsafe { self.queue.Signal(&self.done, work.sent) }.is_err() {
                return false;
            }
            work.sent
        };
        let end = Instant::now() + Duration::from_secs(2);
        while self.finished() < last {
            if Instant::now() > end {
                return false;
            }
            std::thread::sleep(Duration::from_micros(200));
        }
        true
    }

    /// The swap chain's buffers change: lets go of the pictures of the old
    /// ones. All queues have settled.
    pub(crate) fn forget(&self) {
        let mut work = self.work();
        work.pictures.clear();
        work.holds.clear();
    }
}

fn new_list(host: &Host) -> Result<List> {
    // SAFETY: plain object creation.
    unsafe {
        let allocator: ID3D12CommandAllocator = host.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
        let list: ID3D12GraphicsCommandList =
            host.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
        list.Close()?;
        Ok(List { allocator, list, sent: 0 })
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn it_is_on_unless_told_otherwise() {
        assert!(super::asked(None));
        assert!(super::asked(Some("1")));
        assert!(super::asked(Some("")));
        assert!(!super::asked(Some(" 0 ")));
        assert!(!super::asked(Some("Off")));
    }
}

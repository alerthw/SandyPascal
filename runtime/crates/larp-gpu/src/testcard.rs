//! For tests that have a card, or Windows' software renderer, do something off
//! screen: a device of their own, one list at a time, and its time.

use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter, IDXGIFactory4};
use windows::core::{Interface, Result};

pub(crate) struct Card {
    pub(crate) device: ID3D12Device,
    queue: ID3D12CommandQueue,
    allocator: ID3D12CommandAllocator,
    fence: ID3D12Fence,
    /// With `LARP_D3D12_DEBUG` set: the debug layer's messages.
    messages: Option<ID3D12InfoQueue>,
}

impl Card {
    /// Windows' software renderer, or the first card.
    pub(crate) fn new(software: bool) -> Result<Card> {
        // SAFETY: plain object creation.
        unsafe {
            let factory = CreateDXGIFactory1::<IDXGIFactory4>()?;
            let adapter: IDXGIAdapter = if software { factory.EnumWarpAdapter()? } else { factory.EnumAdapters(0)? };
            // On a real card alone: such a test has a process to itself, and
            // the layer takes away the devices made before it was switched on.
            let debug = !software && std::env::var_os("LARP_D3D12_DEBUG").is_some();
            if debug {
                let mut layer: Option<ID3D12Debug> = None;
                D3D12GetDebugInterface(&mut layer)?;
                layer.unwrap().EnableDebugLayer();
            }
            let mut device: Option<ID3D12Device> = None;
            D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device)?;
            let device = device.unwrap();
            Ok(Card {
                queue: device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default())?,
                allocator: device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?,
                fence: device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?,
                messages: if debug { Some(device.cast()?) } else { None },
                device,
            })
        }
    }

    fn resource(&self, heap: D3D12_HEAP_TYPE, desc: &D3D12_RESOURCE_DESC, state: D3D12_RESOURCE_STATES) -> Result<ID3D12Resource> {
        let heap = D3D12_HEAP_PROPERTIES { Type: heap, ..Default::default() };
        let mut made = None;
        // SAFETY: live descriptions; the out pointer is ours.
        unsafe { self.device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, desc, state, None, &mut made)? };
        Ok(made.unwrap())
    }

    /// A buffer; one in the card's memory may be written by shaders.
    pub(crate) fn buffer(&self, heap: D3D12_HEAP_TYPE, bytes: u64) -> Result<ID3D12Resource> {
        let on_card = heap == D3D12_HEAP_TYPE_DEFAULT;
        let desc = D3D12_RESOURCE_DESC {
            Flags: if on_card { D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS } else { D3D12_RESOURCE_FLAG_NONE },
            ..crate::poolheap::buffer_desc(bytes)
        };
        let state = match heap {
            D3D12_HEAP_TYPE_UPLOAD => D3D12_RESOURCE_STATE_GENERIC_READ,
            D3D12_HEAP_TYPE_READBACK => D3D12_RESOURCE_STATE_COPY_DEST,
            _ => D3D12_RESOURCE_STATE_COMMON,
        };
        self.resource(heap, &desc, state)
    }

    pub(crate) fn texture(
        &self,
        format: DXGI_FORMAT,
        size: [u32; 2],
        flags: D3D12_RESOURCE_FLAGS,
        state: D3D12_RESOURCE_STATES,
    ) -> Result<ID3D12Resource> {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: size[0].into(),
            Height: size[1],
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            Flags: flags,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        self.resource(D3D12_HEAP_TYPE_DEFAULT, &desc, state)
    }

    /// Writes `bytes` at the start of an upload buffer.
    pub(crate) fn write(&self, buffer: &ID3D12Resource, bytes: &[u8]) -> Result<()> {
        let mut data = std::ptr::null_mut();
        // SAFETY: an upload buffer of `bytes` at least, not in use.
        unsafe {
            buffer.Map(0, None, Some(&mut data))?;
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), data.cast(), bytes.len());
            buffer.Unmap(0, None);
        }
        Ok(())
    }

    /// The first `len` bytes of a read-back buffer.
    pub(crate) fn bytes(&self, buffer: &ID3D12Resource, len: usize) -> Result<Vec<u8>> {
        let mut data = std::ptr::null_mut();
        // SAFETY: a read-back buffer of `len` bytes at least; what fills it has run.
        unsafe {
            buffer.Map(0, None, Some(&mut data))?;
            let bytes = std::slice::from_raw_parts(data.cast::<u8>(), len).to_vec();
            buffer.Unmap(0, None);
            Ok(bytes)
        }
    }

    /// The list `record` fills, run to its end.
    pub(crate) fn run(&self, record: impl FnOnce(&ID3D12GraphicsCommandList)) -> Result<()> {
        // SAFETY: the list has run before anything it names is dropped.
        unsafe {
            self.allocator.Reset()?;
            let list: ID3D12GraphicsCommandList =
                self.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &self.allocator, None)?;
            record(&list);
            list.Close()?;
            self.queue.ExecuteCommandLists(&[Some(list.cast()?)]);
            let next = self.fence.GetCompletedValue() + 1;
            self.queue.Signal(&self.fence, next)?;
            self.fence.SetEventOnCompletion(next, Default::default())?;
            self.debug_layer_is_content()?;
            self.device.GetDeviceRemovedReason()
        }
    }

    fn debug_layer_is_content(&self) -> Result<()> {
        let Some(queue) = &self.messages else { return Ok(()) };
        // SAFETY: each message is read into a buffer of the size asked for.
        unsafe {
            for i in 0..queue.GetNumStoredMessages() {
                let mut size = 0;
                queue.GetMessage(i, None, &mut size)?;
                let mut buffer = vec![0u64; size.div_ceil(8)];
                let message = buffer.as_mut_ptr().cast::<D3D12_MESSAGE>();
                queue.GetMessage(i, Some(message), &mut size)?;
                let text = std::slice::from_raw_parts((*message).pDescription, (*message).DescriptionByteLength);
                let error = (*message).Severity.0 <= D3D12_MESSAGE_SEVERITY_ERROR.0;
                assert!(!error, "the debug layer: {}", String::from_utf8_lossy(text));
            }
            queue.ClearStoredMessages();
        }
        Ok(())
    }

    /// As [`Card::run`], with `marks` time marks taken by the function `record`
    /// is given: the ms between one and the next.
    pub(crate) fn timed(&self, marks: u32, record: impl FnOnce(&ID3D12GraphicsCommandList, &dyn Fn())) -> Result<Vec<f64>> {
        // SAFETY: the queries and their buffer outlive the list, which has run
        // before the buffer is read.
        unsafe {
            let mut queries: Option<ID3D12QueryHeap> = None;
            let desc = D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: marks, NodeMask: 0 };
            self.device.CreateQueryHeap(&desc, &mut queries)?;
            let queries = queries.unwrap();
            let read = self.buffer(D3D12_HEAP_TYPE_READBACK, u64::from(marks) * 8)?;
            self.run(|list| {
                let next = std::cell::Cell::new(0);
                record(list, &|| list.EndQuery(&queries, D3D12_QUERY_TYPE_TIMESTAMP, next.replace(next.get() + 1)));
                assert_eq!(next.get(), marks);
                list.ResolveQueryData(&queries, D3D12_QUERY_TYPE_TIMESTAMP, 0, marks, &read, 0);
            })?;
            let hz = self.queue.GetTimestampFrequency()? as f64;
            let at = self.bytes(&read, marks as usize * 8)?;
            let at: Vec<u64> = at.chunks_exact(8).map(|b| u64::from_ne_bytes(b.try_into().unwrap())).collect();
            Ok(at.windows(2).map(|w| w[1].saturating_sub(w[0]) as f64 * 1e3 / hz).collect())
        }
    }
}

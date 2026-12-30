//! The whole way of the pictures on a card, without the title: into a small
//! window that takes no focus.
//!
//! Frames of a given time on the card are presented one frame ahead of it,
//! as the title's are where the card is the limit; with frame generation as
//! it is now, as it was (`LARP_SMOOTH_PRESENTS=0`), and without. Printed is
//! what the screen showed of them (`crate::screen`).

use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HANDLE, HWND};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{Interface, w};

use super::*;
use crate::live::Live;
use crate::resource::HostTexture;
use crate::screen::Kind;

mod takes;
mod ticks;

const PICTURE: [u32; 2] = [1664, 936];
const RENDER: [u32; 2] = [1331, 749];
const FORMAT: DXGI_FORMAT = DXGI_FORMAT_R8G8B8A8_UNORM;
/// Of a frame on the card, and of what the processor does for it.
const CARD_MS: f64 = 55.0;
const PROCESSOR: Duration = Duration::from_millis(16);
const PARTS: usize = 6;

fn like([width, height]: [u32; 2], format: DXGI_FORMAT, flags: D3D12_RESOURCE_FLAGS) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(width),
        Height: height,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Flags: flags,
        ..Default::default()
    }
}

/// The graphics queue as the title fills it.
struct Title {
    host: &'static Host,
    fence: ID3D12Fence,
    sent: u64,
    lists: Vec<(ID3D12CommandAllocator, ID3D12GraphicsCommandList, u64)>,
}

impl Title {
    fn send(&mut self, record: impl FnOnce(&ID3D12GraphicsCommandList)) -> u64 {
        // SAFETY: lists of ours, used again once they have run.
        unsafe {
            let done = self.fence.GetCompletedValue();
            let i = self.lists.iter().position(|l| l.2 <= done).unwrap_or_else(|| {
                let own = new_list(self.host).unwrap();
                self.lists.push((own.allocator, own.list, 0));
                self.lists.len() - 1
            });
            let (allocator, list, value) = &mut self.lists[i];
            allocator.Reset().unwrap();
            list.Reset(&*allocator, None).unwrap();
            record(list);
            list.Close().unwrap();
            self.host.graphics_queue().ExecuteCommandLists(&[Some(list.cast().unwrap())]);
            self.sent += 1;
            self.host.graphics_queue().Signal(&self.fence, self.sent).unwrap();
            *value = self.sent;
            self.sent
        }
    }

    fn wait(&self, value: u64) {
        // SAFETY: a live fence; without an event the call waits.
        unsafe { self.fence.SetEventOnCompletion(value, HANDLE::default()) }.unwrap();
    }
}

struct Stage {
    title: Title,
    load: [ID3D12Resource; 2],
    /// Copies of the load that take the card a frame's time.
    copies: usize,
    shown: HostTexture,
    copied: Arc<InputCopies>,
    chain: IDXGISwapChain3,
    window: Window,
    ends: Vec<u64>,
    generated: u32,
}

/// `seen`: it is on the screen; else a window all the same, but never shown.
fn small_window([width, height]: [u32; 2], seen: bool) -> HWND {
    unsafe extern "system" fn procedure(
        window: HWND,
        message: u32,
        w: windows::Win32::Foundation::WPARAM,
        l: windows::Win32::Foundation::LPARAM,
    ) -> windows::Win32::Foundation::LRESULT {
        // SAFETY: the default handling.
        unsafe { DefWindowProcW(window, message, w, l) }
    }
    // SAFETY: a class and a window of this test's.
    unsafe {
        let instance = GetModuleHandleW(None).unwrap();
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(procedure),
            hInstance: instance.into(),
            lpszClassName: w!("larp-window-test"),
            ..Default::default()
        };
        RegisterClassExW(&class);
        let (style, more) = (WS_POPUP, WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST);
        let made = CreateWindowExW(
            more, w!("larp-window-test"), w!("frame presentation test"), style, 40, 40, width as i32, height as i32,
            None, None, Some(instance.into()), None,
        );
        let made = made.unwrap();
        if seen {
            let _ = ShowWindow(made, SW_SHOWNOACTIVATE);
        }
        made
    }
}

fn pump() {
    let mut message = MSG::default();
    // SAFETY: this thread's messages.
    unsafe {
        while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
            DispatchMessageW(&message);
        }
    }
}

const RESTS: D3D12_RESOURCE_STATES = PICTURE_REST;

impl Stage {
    fn new(host: &'static Host) -> Stage {
        Stage::with_window(host, true)
    }

    fn with_window(host: &'static Host, seen: bool) -> Stage {
        // SAFETY: plain creation.
        let fence = unsafe { host.device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) }.unwrap();
        let title = Title { host, fence, sent: 0, lists: Vec::new() };
        let big = like([2048, 2048], DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_NONE);
        let load = [
            texture(&big, D3D12_RESOURCE_STATE_COPY_SOURCE).unwrap(),
            texture(&big, D3D12_RESOURCE_STATE_COPY_DEST).unwrap(),
        ];
        let picture = texture(&like(PICTURE, FORMAT, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET), RESTS).unwrap();
        let made_for = [
            like(RENDER, DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_NONE),
            like(RENDER, DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE),
        ];
        let copied = Arc::new(InputCopies {
            depth: texture(&made_for[0], INPUT_REST).unwrap(),
            vectors: texture(&made_for[1], INPUT_REST).unwrap(),
            made_for,
        });
        let window = ([480, 270], FORMAT);
        let hwnd = small_window(window.0, seen);
        // SAFETY: plain creation for our window.
        let chain = unsafe {
            let factory: IDXGIFactory2 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).unwrap();
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: window.0[0],
                Height: window.0[1],
                Format: FORMAT,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: crate::host::swap_chain_buffers(),
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                ..Default::default()
            };
            let queue = crate::windowqueue::make(host).unwrap();
            factory.CreateSwapChainForHwnd(queue.queue(), hwnd, &desc, None, None).unwrap().cast::<IDXGISwapChain3>().unwrap()
        };
        let shown = HostTexture::own(picture, RESTS.0 as u32);
        let mut stage = Stage { title, load, copies: 0, shown, copied, chain, window, ends: Vec::new(), generated: 0 };
        // How long the load takes, once the card is at its full clock.
        let started = Instant::now();
        while started.elapsed() < Duration::from_millis(600) {
            let end = stage.load(100);
            stage.title.wait(end);
        }
        let started = Instant::now();
        let end = stage.load(200);
        stage.title.wait(end);
        stage.copies = (CARD_MS * 200.0 / (started.elapsed().as_secs_f64() * 1000.0)).ceil() as usize;
        stage
    }

    fn load(&mut self, copies: usize) -> u64 {
        let [from, to] = self.load.clone();
        self.title.send(|list| {
            for _ in 0..copies {
                // SAFETY: live textures in the states of a copy.
                unsafe { list.CopyResource(&to, &from) };
            }
        })
    }

    fn inputs(&self) -> Inputs {
        let camera = Camera {
            matrix: [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [5.0, 6.0, 7.0, 1.0]],
            near: 0.1,
            far: 10_000.0,
            fov_degrees: 60.0,
            aspect: 16.0 / 9.0,
        };
        Inputs {
            copies: self.copied.clone(),
            render: RENDER,
            vectors_size: RENDER,
            vectors_scale: [1.0, 1.0],
            jitter: [0.0, 0.0],
            reset: false,
            planes: [0.1, 10_000.0],
            fov: 60f32.to_radians(),
            depth_inverted: true,
            vectors_jittered: false,
            vectors_at_output: false,
            camera: Some(camera),
            consumed: Default::default(),
            serial: 0,
            nr_epoch: 0,
        }
    }

    fn frame(&mut self) {
        let n = self.ends.len();
        if n >= 2 {
            self.title.wait(self.ends[n - 2]);
        }
        for _ in 0..PARTS {
            self.load(self.copies / PARTS);
            std::thread::sleep(PROCESSOR / PARTS as u32);
        }
        let end = self.paint(n);
        self.ends.push(end);
        self.show();
        pump();
    }

    /// The picture of frame `n`, drawn behind all that was sent.
    fn paint(&mut self, n: usize) -> u64 {
        let host = self.title.host;
        let colour = [(n % 7) as f32 / 7.0, (n % 11) as f32 / 11.0, 0.5, 1.0];
        let picture = self.shown.texture.clone();
        self.title.send(|list| {
            // SAFETY: a render target of ours, in and back to its state of rest.
            unsafe {
                list.ResourceBarrier(&[transition(&picture, RESTS, D3D12_RESOURCE_STATE_RENDER_TARGET)]);
                list.ClearRenderTargetView(host.rtv(0, Some(&picture), None), &colour, None);
                list.ResourceBarrier(&[transition(&picture, D3D12_RESOURCE_STATE_RENDER_TARGET, RESTS)]);
            }
        })
    }

    /// Presents the picture that was painted last.
    fn show(&mut self) {
        let host = self.title.host;
        *held(&SUBMITTED) = Some(Some(self.inputs()));
        let (window, format) = self.window;
        if present(host, &self.chain, &self.shown, &[], PICTURE, window, format, false, None) {
            self.generated += 1;
        } else {
            self.plain();
        }
    }

    /// As `Host::present` does with a frame that is not taken.
    fn plain(&mut self) {
        let host = self.title.host;
        let target = Target::of(&self.chain, self.window).unwrap();
        let (picture, window) = (self.shown.texture.clone(), self.window);
        self.title.send(|list| {
            // SAFETY: an open list, a target between lists, a picture at rest.
            unsafe { compose(host, list, target.texture(), (&picture, PICTURE, FORMAT), window, [].into_iter(), None) };
        });
        assert!(target.put(host, &self.chain));
        let frame = crate::reflex::presenting_frame();
        let entered = Instant::now();
        crate::reflex::present_call_begin(frame);
        let hr = {
            let _guard = host.present_lock.lock().unwrap();
            // SAFETY: a live swap chain.
            unsafe { self.chain.Present(0, DXGI_PRESENT(0)) }
        };
        crate::reflex::present_call_end(frame);
        assert!(hr.is_ok(), "{hr:?}");
        let tick = crate::reflex::tick_time(frame);
        crate::screen::handed(&self.chain, crate::screen::Picture { kind: Kind::Plain, entered, ready: None, due: None, tick });
    }

    /// Presents frames for `seconds`, and prints what came of them. The
    /// parts of the generated and of the title's pictures that were seen.
    /// With `resize`, the window's buffers are made anew half way through.
    fn play(&mut self, name: &str, seconds: f64, mut resize: Option<[u32; 2]>) -> [f64; 2] {
        let _ = crate::screen::told();
        let (started, first) = (Instant::now(), self.ends.len());
        while started.elapsed().as_secs_f64() < seconds {
            self.frame();
            if started.elapsed().as_secs_f64() > seconds / 2.0
                && let Some(size) = resize.take()
            {
                self.resize(size);
            }
        }
        let frames = self.ends.len() - first;
        let frame_ms = started.elapsed().as_secs_f64() * 1000.0 / frames as f64;
        self.title.wait(*self.ends.last().unwrap());
        std::thread::sleep(Duration::from_millis(2100));
        pump();
        // (The first are the start of a line, or of the other way.)
        let told: Vec<_> = crate::screen::told().into_iter().filter(|(picture, _)| picture.entered >= started).skip(8).collect();
        if told.is_empty() {
            println!("{name:<34} {frames:>3} frames, {frame_ms:5.1} ms each; the system says nothing of what was seen: is the screen asleep?");
            return [1.0; 2];
        }
        let part = |generated: bool| {
            let of: Vec<_> = told.iter().filter(|(picture, _)| (picture.kind == Kind::Generated) == generated).collect();
            let seen = of.iter().filter(|(_, shown)| shown.is_some()).count();
            (seen, of.len())
        };
        let mut shown: Vec<f64> = told.iter().filter_map(|(_, shown)| Some((*shown)?.duration_since(started).as_secs_f64() * 1000.0)).collect();
        shown.sort_by(f64::total_cmp);
        let mut gaps: Vec<f64> = shown.windows(2).map(|w| w[1] - w[0]).collect();
        gaps.sort_by(f64::total_cmp);
        let at = |p: f64| gaps.get((gaps.len().saturating_sub(1) as f64 * p) as usize).copied().unwrap_or(f64::NAN);
        let (generated, own) = (part(true), part(false));
        println!(
            "{name:<34} {frames:>3} frames, {frame_ms:5.1} ms each; seen: {:>3} of {:>3} generated, {:>3} of {:>3} own; \
             a picture stood for {:.0} / {:.0} / {:.0} / {:.0} ms (half of them, 90 %, 99 %, longest)",
            generated.0, generated.1, own.0, own.1, at(0.5), at(0.9), at(0.99), at(1.0),
        );
        let ratio = |(seen, of): (usize, usize)| if of == 0 { 1.0 } else { seen as f64 / of as f64 };
        [ratio(generated), ratio(own)]
    }

    fn resize(&mut self, size: [u32; 2]) {
        let begun = Instant::now();
        crate::host::invalidate_target_views();
        before_resize();
        let settled = begun.elapsed();
        // SAFETY: nothing holds a buffer any more: that is what is tested.
        unsafe {
            self.chain
                .ResizeBuffers(crate::host::swap_chain_buffers(), size[0], size[1], FORMAT, DXGI_SWAP_CHAIN_FLAG(0))
                .expect("a buffer is still held");
        }
        let all = begun.elapsed();
        println!("resized: {:.1} ms until nothing was held, {:.1} ms in all", settled.as_secs_f64() * 1000.0, all.as_secs_f64() * 1000.0);
        self.window = (size, FORMAT);
    }
}

/// What the debug layer has said since it was last asked, errors first.
fn complaints(messages: &ID3D12InfoQueue) -> Vec<(i32, String)> {
    let mut said = std::collections::BTreeMap::new();
    // SAFETY: each buffer is of the size asked for.
    unsafe {
        for i in 0..messages.GetNumStoredMessages() {
            let mut size = 0;
            messages.GetMessage(i, None, &mut size).unwrap();
            let mut buffer = vec![0u64; size.div_ceil(8)];
            let message = buffer.as_mut_ptr().cast::<D3D12_MESSAGE>();
            messages.GetMessage(i, Some(message), &mut size).unwrap();
            if (*message).Severity.0 <= D3D12_MESSAGE_SEVERITY_WARNING.0 {
                let text = std::slice::from_raw_parts((*message).pDescription, (*message).DescriptionByteLength);
                let text = String::from_utf8_lossy(text).trim_end_matches('\0').to_owned();
                said.entry(((*message).Severity.0, (*message).ID.0)).or_insert(text);
            }
        }
        messages.ClearStoredMessages();
    }
    said.into_iter().map(|((severity, id), text)| (severity, format!("#{id}: {text}"))).collect()
}

/// Prints what the debug layer has said, and wants no errors of it.
fn no_errors(host: &Host) {
    let Some(messages) = &host.messages else { return println!("(no debug layer)") };
    let said = complaints(messages);
    for (severity, text) in &said {
        println!("debug layer, {}: {text}", if *severity < D3D12_MESSAGE_SEVERITY_WARNING.0 { "ERROR" } else { "warning" });
    }
    assert!(said.iter().all(|(severity, _)| *severity >= D3D12_MESSAGE_SEVERITY_WARNING.0), "the debug layer has errors");
    println!("debug layer: {} kinds of warnings, no errors", said.len());
}

#[test]
#[ignore = "opens a small window for half a minute; run alone on a hardware adapter with LARP_LOG_SCREEN=1 (and LARP_D3D12_DEBUG=1)"]
fn pictures_reach_the_screen() {
    let host = crate::host::host().expect("a D3D12 host");
    assert!(crate::screen::on(), "set LARP_LOG_SCREEN=1");
    if let Some(messages) = &host.messages {
        // SAFETY: a live queue.
        unsafe { messages.ClearStoredMessages() };
    }
    let mut stage = Stage::new(host);
    println!("{} copies a frame; the window's queue is its own: {}", stage.copies, std::env::var("LARP_PRESENT_QUEUE").as_deref() != Ok("0"));
    let _ = OFFERED[Generator::Mvfg.index()].set(Ok(1));
    ask_generator(Some(4));
    let mut results = Vec::new();
    for round in 0..2 {
        crate::live::set(Live::Generation, true);
        for (name, smooth) in [("with generation, as it is now", true), ("with generation, as it was", false)] {
            crate::live::set(Live::Presents, smooth);
            assert_eq!(ask(1), 1, "generation is offered");
            let (before, first) = (stage.generated, stage.ends.len());
            results.push((smooth, stage.play(name, 4.0, None)));
            let (taken, frames) = ((stage.generated - before) as usize, stage.ends.len() - first);
            assert!(!smooth || taken * 10 > frames * 9, "{name}: {taken} of {frames} frames were taken");
        }
        crate::live::set(Live::Presents, true);
        if round == 0 {
            // In the middle of a line.
            stage.play("resized in the middle", 3.0, Some([640, 360]));
        }
        crate::live::set(Live::Generation, false);
        let before = stage.generated;
        stage.play("without generation", 3.0, None);
        assert_eq!(stage.generated, before);
    }
    assert!(GAVE_UP[Generator::Mvfg.index()].get().is_none(), "{:?}", GAVE_UP[Generator::Mvfg.index()].get());
    no_errors(host);
    for (smooth, [generated, own]) in results {
        if smooth && std::env::var("LARP_PRESENT_QUEUE").as_deref() != Ok("0") {
            assert!(generated > 0.9 && own > 0.9, "seen: {generated:.2} of the generated, {own:.2} of the title's");
        }
    }
}

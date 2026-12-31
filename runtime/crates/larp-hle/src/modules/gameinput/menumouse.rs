//! The mouse on the title's menus and map, ported from Darner's
//! `gameinput.rs` (v2026.12.04.01): the system cursor shows and points.
//!
//! The UI thread resolves pointer targets. Only a click whose down and
//! up hit the same target may reach the title's native KBM action layer.
//! The map acknowledges the normalized cursor before accepting a click.

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::RECT;
use windows_sys::Win32::UI::WindowsAndMessaging as wm;

use super::{B, DOWN, LEFT_SHOULDER, PadState, RIGHT_SHOULDER, UP, X};

/// What the mouse is for now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UiMode {
    /// The world (or F10, or no hooks): not the menus'.
    #[default]
    None,
    Menu,
    Map,
}

/// Drag past this (squared pixels) before the map pans.
const DRAG_THRESHOLD_SQ: i32 = 16;
// WM_MOUSEMOVE carries the button state at the time of the move.
const MK_LBUTTON: usize = 0x0001;
const MK_MBUTTON: usize = 0x0010;
/// Client-pixel motion squared required on the open map before mouse takes over the map cursor
/// (ignores stationary/synthetic `WM_MOUSEMOVE` messages when a gamepad user opens the map).
const MAP_CURSOR_ACTIVATE_SQ: i32 = 4;
/// How long a click's button is pressed.
const PULSE: Duration = Duration::from_millis(80);
/// A wheel notch on a menu: pressed this long, then let go this long.
const WHEEL_PULSE: Duration = Duration::from_millis(70);
const WHEEL_GAP: Duration = Duration::from_millis(40);

/// One drag step since the map last took one: where the cursor was and is
/// (normalized to the client area), and by how many pixels it moved.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DragStep {
    pub prev_norm: [f32; 2],
    pub cur_norm: [f32; 2],
    pub dx_px: i32,
    pub dy_px: i32,
}

static CURSOR_X: AtomicU32 = AtomicU32::new(0x3f00_0000);
static CURSOR_Y: AtomicU32 = AtomicU32::new(0x3f00_0000);
static MENU_GESTURE: AtomicBool = AtomicBool::new(false);
static HOVER_SEQ: AtomicU64 = AtomicU64::new(0);
static HOVER_TAKEN: AtomicU64 = AtomicU64::new(0);
static MAP_CURSOR_ACTIVE: AtomicBool = AtomicBool::new(false);
static ZOOM_WHEEL: AtomicI32 = AtomicI32::new(0);
static DRAG: Mutex<Option<DragStep>> = Mutex::new(None);

fn lock<T>(m: &'static Mutex<T>) -> MutexGuard<'static, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The cursor, normalized to the client area (0..1 each way).
pub fn cursor_norm() -> [f32; 2] {
    [f32::from_bits(CURSOR_X.load(Ordering::Relaxed)), f32::from_bits(CURSOR_Y.load(Ordering::Relaxed))]
}

#[derive(Clone, Copy, Debug)]
struct Click {
    start: [f32; 2],
    end: [f32; 2],
    at: Instant,
}

#[derive(Clone, Copy)]
pub(crate) struct Pointer {
    pub pos: [f32; 2],
    pub down: Option<[f32; 2]>,
    pub origin: Option<[f32;2]>,
    pub wheel: i32,
    seq: u64,
}

pub(crate) fn pending() -> bool {
    HOVER_SEQ.load(Ordering::Acquire) != HOVER_TAKEN.load(Ordering::Acquire)
}

pub(crate) fn pointer() -> Option<Pointer> {
    if !pending() { return None; }
    let ui = lock(&UI);
    if ui.mode == UiMode::None || !pending() { return None; }
    let seq = HOVER_SEQ.load(Ordering::Acquire);
    Some(Pointer {
        pos: ui.confirm.map_or_else(cursor_norm, |c| c.end),
        origin: ui.confirm.map(|c| c.start).or_else(|| ui.lmb.down.then_some(ui.lmb.origin_norm)),
        wheel: ui.wheel_steps,
        down: ui.confirm.map(|c| c.start),
        seq,
    })
}

#[derive(Clone, Copy, Debug)]
struct TabRequest {
    bar: u64,
    from: u32,
    to: u32,
    at: Instant,
    issued: bool,
    destination: u32,
    follow: bool,
}

// A tab has two owners: the screen script and the animated strip. Let
// the title route its own action and supply the absolute target only
// when the same strip handles that action.
pub(crate) fn tab(pointer: Pointer, bar: u64, from: u32, to: u32, click: bool, main: bool) {
    let mut ui = lock(&UI);
    if ui.mode == UiMode::None || pointer.seq != HOVER_SEQ.load(Ordering::Acquire) { return; }
    ui.panel = ui.mode == UiMode::Map;
    if let Some(c) = ui.confirm.take() {
        ui.tab = (click && from != to).then_some(TabRequest { bar, from, to: next_index(from,to,main), destination:to, at: c.at, issued: false, follow:false });
    }
    HOVER_TAKEN.store(pointer.seq, Ordering::Release);
}

fn next_index(from:u32,to:u32,main:bool)->u32 {
    if main && from < 4 && to < 4 { from + u32::from(to>from) - u32::from(to<from) } else { to }
}

pub(crate) fn tab_target(bar: u64, from: u32, forward: bool) -> Option<u32> {
    let mut ui = lock(&UI);
    let req = ui.tab?;
    if req.issued && req.bar == bar && req.from == from && (req.to > from) == forward
        && req.at.elapsed() < Duration::from_millis(800) {
        ui.tab = (req.to != req.destination).then_some(TabRequest {
            from:req.to, to:next_index(req.to,req.destination,true), at:Instant::now(),
            issued:false, follow:true, ..req
        });
        Some(req.to)
    } else { None }
}

pub(crate) fn control(p:Pointer, action:Option<(bool,bool)>, scroll:bool) -> bool {
    let mut ui=lock(&UI);
    if ui.mode==UiMode::None || p.seq!=HOVER_SEQ.load(Ordering::Acquire) {return false}
    ui.panel=ui.mode==UiMode::Map;
    if scroll {ui.wheel_steps=0;}
    if let Some(c)=ui.confirm.take() && let Some((right,cap))=action {
        if cap {ui.cap=Some(right)} else if right {ui.right=Some(c.at)} else {ui.left=Some(c.at)}
    }
    HOVER_TAKEN.store(p.seq,Ordering::Release);
    true
}

// Keep the release pending until the native option reports the target.
// A disabled or unresponsive option must not generate endless input.
pub(crate) fn adjust(p:Pointer,widget:u64,current:i32,target:i32) {
    let mut ui=lock(&UI);
    if ui.mode!=UiMode::Menu || p.seq!=HOVER_SEQ.load(Ordering::Acquire) {return}
    let now=Instant::now();
    let (_,prev,last,changed)=ui.adjustment.filter(|a|a.0==widget)
        .unwrap_or((widget,current,now-Duration::from_millis(100),now));
    let changed=if prev!=current {now} else {changed};
    if current!=target && changed.elapsed()<Duration::from_millis(350)
        && ui.confirm.is_none_or(|c|c.at.elapsed()<Duration::from_millis(1800)) {
        if last.elapsed()>=Duration::from_millis(65) {
            if current<target {ui.right=Some(now)} else {ui.left=Some(now)}
            ui.adjustment=Some((widget,current,now,changed));
        } else {ui.adjustment=Some((widget,current,last,changed));}
        return
    }
    ui.confirm=None;
    ui.adjustment=None;
    HOVER_TAKEN.store(p.seq,Ordering::Release);
}

pub(crate) fn map_panel() -> bool {
    lock(&UI).panel
}

pub(crate) fn map_background(pointer: Pointer) {
    let mut ui = lock(&UI);
    if ui.mode == UiMode::Map && HOVER_SEQ.load(Ordering::Acquire) == pointer.seq {
        ui.panel = false;
        HOVER_TAKEN.store(pointer.seq, Ordering::Release);
    }
}

pub(crate) fn focused(pointer: Pointer, verified: bool) {
    resolve(pointer, verified, false);
}

pub(crate) fn resolve(pointer: Pointer, verified: bool, open_list: bool) {
    let mut ui = lock(&UI);
    if ui.mode == UiMode::None || HOVER_SEQ.load(Ordering::Acquire) != pointer.seq { return; }
    ui.panel = ui.mode == UiMode::Map;
    if let Some(click) = ui.confirm.take() {
        ui.right = (verified && open_list).then_some(click.at);
        ui.accept = (verified && !open_list).then_some(click.at);
        tracing::info!(verified, "fwui: pointer release");
    }
    if cursor_norm() == pointer.pos {
        HOVER_TAKEN.store(pointer.seq, Ordering::Release);
    }
}

pub(crate) fn map_positioned(norm: [f32; 2]) {
    let mut ui = lock(&UI);
    if !pending() && ui.mode == UiMode::Map && let Some(click) = ui.confirm.take() {
        ui.accept = (click.end == norm).then_some(click.at);
    }
}

pub(crate) fn native_input(mode: UiMode) -> [bool; 7] {
    let mut ui = lock(&UI);
    if mode == UiMode::None || ui.mode != mode {
        ui.accept = None;
        ui.confirm = None;
        ui.right = None;
        ui.left = None;
        if mode == UiMode::None { ui.tab = None; }
        return [false; 7];
    }
    let accept = ui.accept.take().is_some_and(|at| at.elapsed() < Duration::from_millis(250));
    let right = ui.right.take().is_some_and(|at| at.elapsed() < Duration::from_millis(250));
    let direction = ui.cap.take().or_else(|| ui.tab.as_mut().and_then(|t| {
        if t.issued || t.at.elapsed() >= Duration::from_millis(800) { return None; }
        if t.follow && (t.at.elapsed() < Duration::from_millis(160)
            || !crate::mouselook::strip_ready(t.bar,t.from)) { return None; }
        t.issued = true;
        Some(t.to > t.from)
    }));
    // UP/DOWN stay on `menumouse::pad` so native `INPUT_FRONTEND_UP/DOWN` and
    // `map up/down` mappings remain untouched for in-world D-Pad navigation.
    [accept, false, false, right, direction == Some(false), direction == Some(true), ui.left.take().is_some_and(|t| t.elapsed() < Duration::from_millis(250))]
}

/// The map's cursor follows the mouse (it moved, clicked or scrolled on the map).
pub fn map_cursor_active() -> bool {
    MAP_CURSOR_ACTIVE.load(Ordering::Relaxed)
}

pub fn set_map_cursor_active(on: bool) {
    MAP_CURSOR_ACTIVE.store(on, Ordering::Relaxed);
}

/// The wheel's delta on the map since it was last taken (positive: in).
pub fn take_zoom_wheel() -> i32 {
    ZOOM_WHEEL.swap(0, Ordering::AcqRel)
}

/// The drag since it was last taken.
pub fn take_drag() -> Option<DragStep> {
    lock(&DRAG).take()
}

fn clear_map_inputs() {
    ZOOM_WHEEL.store(0, Ordering::Relaxed);
    *lock(&DRAG) = None;
}

/// Discard any gesture interrupted by focus loss or the F10 overlay.
pub(super) fn cancel() {
    lock(&UI).sync(UiMode::None);
}

/// Real host gamepad input arrived: yield the map cursor back to the controller
/// immediately so a resting Windows cursor never blocks gamepad map navigation.
pub(super) fn on_keys(keys: &[super::KeyState], previous: &[super::KeyState], mode: impl FnOnce() -> UiMode) {
    let pressed = keys.iter().any(|key| {
        !matches!(key.virtual_key, 1..=6) && !previous.iter().any(|old| old.virtual_key == key.virtual_key)
    });
    if pressed && mode() != UiMode::None {
        on_pad_activity();
    }
}

pub(crate) fn on_pad_activity() {
    let was_cursor = MAP_CURSOR_ACTIVE.swap(false, Ordering::Relaxed);
    let had_wheel = ZOOM_WHEEL.swap(0, Ordering::Relaxed) != 0;
    if !was_cursor && !had_wheel && !pending() && !MENU_GESTURE.load(Ordering::Acquire) {
        return;
    }
    let mut ui = lock(&UI);
    let mode = ui.mode;
    HOVER_TAKEN.store(HOVER_SEQ.load(Ordering::Acquire), Ordering::Release);
    MENU_GESTURE.store(false, Ordering::Release);
    *ui = Ui { mode, ..Default::default() };
    *lock(&DRAG) = None;
}

#[derive(Clone, Copy, Debug, Default)]
struct Held {
    down: bool,
    origin: (i32, i32),
    last: (i32, i32),
    origin_norm: [f32; 2],
    last_norm: [f32; 2],
    dragged: bool,
}

impl Held {
    fn release(&mut self) -> bool {
        let was = std::mem::take(self);
        was.down && !was.dragged
    }

    fn press(&mut self, at: (i32, i32), norm: [f32; 2]) {
        *self = Held { down: true, origin: at, last: at, origin_norm: norm, last_norm: norm, dragged: false };
    }

    /// The pixels moved and the step's start, `None` short of a drag.
    fn moved(&mut self, at: (i32, i32), norm: [f32; 2]) -> Option<((i32, i32), [f32; 2])> {
        if !self.down {
            return None;
        }
        let from = if self.dragged {
            (self.last, self.last_norm)
        } else {
            let (dx, dy) = (at.0 - self.origin.0, at.1 - self.origin.1);
            if dx * dx + dy * dy < DRAG_THRESHOLD_SQ {
                return None;
            }
            self.dragged = true;
            (self.origin, self.origin_norm)
        };
        self.last = at;
        self.last_norm = norm;
        Some(((at.0 - from.0.0, at.1 - from.0.1), from.1))
    }
}

#[derive(Debug, Default)]
struct Ui {
    mode: UiMode,
    last_xy: Option<(i32, i32)>,
    lmb: Held,
    mmb: Held,
    rmb: bool,
    xb1: bool,
    xb2: bool,
    pulses: Vec<(u32, Instant)>,
    pending: u32,
    confirm: Option<Click>,
    accept: Option<Instant>,
    left: Option<Instant>,
    cap: Option<bool>,
    adjustment: Option<(u64,i32,Instant,Instant)>,
    right: Option<Instant>,
    panel: bool,
    tab: Option<TabRequest>,
    wheel_steps: i32,
    wheel_rest: i32,
    /// The wheel's press: up or down, and since when; then a gap until.
    wheel_now: Option<(bool, Instant)>,
    wheel_free_at: Option<Instant>,
}

static UI: Mutex<Ui> = Mutex::new(Ui {
    mode: UiMode::None,
    last_xy: None,
    lmb: Held { down: false, origin: (0, 0), last: (0, 0), origin_norm: [0.5; 2], last_norm: [0.5; 2], dragged: false },
    mmb: Held { down: false, origin: (0, 0), last: (0, 0), origin_norm: [0.5; 2], last_norm: [0.5; 2], dragged: false },
    rmb: false,
    xb1: false,
    xb2: false,
    pulses: Vec::new(),
    pending: 0,
    confirm: None,
    accept: None,
    left: None, cap: None, adjustment: None,
    right: None,
    panel: false,
    tab: None,
    wheel_steps: 0,
    wheel_rest: 0,
    wheel_now: None,
    wheel_free_at: None,
});

impl Ui {
    fn poll_buttons(&mut self, buttons_held: u32) {
        let held = |vk: u32| buttons_held & (1 << vk) != 0;
        // A map click is emitted on button-up. The physical poll can see
        // a release before the window receives that message (#218,
        // @hodenbaer in #1201). Use the message order for map gestures.
        // WM_LBUTTONUP carries the actual release position. Polling can
        // observe release first. No native action is held while waiting.
        if !held(2) {
            self.rmb = false;
        }
        if !held(5) {
            self.xb1 = false;
        }
        if !held(6) {
            self.xb2 = false;
        }
    }

    fn map_move_buttons(&mut self, wparam: usize) {
        // If a release was lost outside the client area, the next move
        // must not drag the map or finish the old click.
        if wparam & MK_LBUTTON == 0 {
            self.lmb = Held::default();
        }
        if wparam & MK_MBUTTON == 0 {
            self.mmb = Held::default();
        }
    }

    fn note_move_xy(&mut self, x: i32, y: i32) -> bool {
        match self.last_xy {
            None => {
                self.last_xy = Some((x, y));
                false
            }
            Some((lx, ly)) => {
                let (dx, dy) = (x - lx, y - ly);
                if dx * dx + dy * dy >= MAP_CURSOR_ACTIVATE_SQ {
                    self.last_xy = Some((x, y));
                    true
                } else {
                    false
                }
            }
        }
    }

    fn pulse(&mut self, button: u32) {
        self.pulses.retain(|(b, _)| *b != button);
        self.pending |= button;
        self.pulses.push((button, Instant::now()));
    }

    /// Follows the mode: a new mode starts clean (a button held across
    /// the change is never a click in it).
    fn sync(&mut self, mode: UiMode) {
        if self.mode != mode {
            HOVER_TAKEN.store(HOVER_SEQ.load(Ordering::Acquire), Ordering::Release);
            MENU_GESTURE.store(false, Ordering::Release);
            let tab = self.tab.filter(|t| t.follow && mode != UiMode::None && t.at.elapsed() < Duration::from_millis(800));
            *self = Ui { mode, tab, ..Default::default() };
            clear_map_inputs();
            if mode != UiMode::Map {
                set_map_cursor_active(false);
            }
        }
    }
}

fn client(hwnd: *mut std::ffi::c_void) -> Option<(i32, i32)> {
    let mut rect = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    // SAFETY: a plain query on a window of this process.
    (unsafe { wm::GetClientRect(hwnd, &mut rect) } != 0 && rect.right > 0 && rect.bottom > 0)
        .then_some((rect.right, rect.bottom))
}

fn norm_at(x: i32, y: i32, size: (i32, i32)) -> [f32; 2] {
    [(x as f32 / size.0 as f32).clamp(0.0, 1.0), (y as f32 / size.1 as f32).clamp(0.0, 1.0)]
}

/// The messages the menus do not take while the title is held for its
/// pipelines (`larp_gpu::pipeline::holding_input`): a press or a wheel turn
/// then would queue a pulse, or leave a button held, that presses the title's
/// buttons once the hold ends. A button pressed then is not held after it;
/// its release is still taken.
fn ignored_while_held(message: u32) -> bool {
    matches!(
        message,
        wm::WM_LBUTTONDOWN | wm::WM_RBUTTONDOWN | wm::WM_MBUTTONDOWN | wm::WM_XBUTTONDOWN | wm::WM_MOUSEWHEEL
    )
}

/// A window message while the mouse is the menus' (`mode` not `None`):
/// the cursor's position, clicks, drags and the wheel. Returns whether it
/// was taken (the bindings do not see it).
pub(super) fn window_message(mode: UiMode, hwnd: *mut std::ffi::c_void, message: u32, wparam: usize, lparam: isize) -> bool {
    let mut ui = lock(&UI);
    ui.sync(mode);
    if mode == UiMode::None {
        return false;
    }
    if larp_gpu::pipeline::holding_input() && ignored_while_held(message) {
        return true;
    }
    let at = ((lparam & 0xffff) as u16 as i16 as i32, ((lparam >> 16) & 0xffff) as u16 as i16 as i32);
    let size = client(hwnd);
    let norm = size.map_or_else(cursor_norm, |s| norm_at(at.0, at.1, s));
    let place = |norm: [f32; 2]| {
        let moved = cursor_norm() != norm;
        CURSOR_X.store(norm[0].to_bits(), Ordering::Relaxed);
        CURSOR_Y.store(norm[1].to_bits(), Ordering::Relaxed);
        if moved {
            HOVER_SEQ.fetch_add(1, Ordering::AcqRel);
        }
    };
    let map = mode == UiMode::Map;
    match message {
        wm::WM_MOUSEMOVE => {
            if map {
                ui.map_move_buttons(wparam);
                let already_active = map_cursor_active();
                let moved_enough = ui.note_move_xy(at.0, at.1);
                if !already_active && !moved_enough && !ui.lmb.down && !ui.mmb.down {
                    return false;
                }
                if size.is_some() {
                    place(norm);
                }
                set_map_cursor_active(true);
                let step = ui.lmb.moved(at, norm).or_else(|| ui.mmb.moved(at, norm));
                if !ui.panel && let Some(((dx, dy), prev)) = step {
                    let mut drag = lock(&DRAG);
                    match drag.as_mut() {
                        Some(s) => {
                            s.cur_norm = norm;
                            s.dx_px = s.dx_px.saturating_add(dx);
                            s.dy_px = s.dy_px.saturating_add(dy);
                        }
                        None => *drag = Some(DragStep { prev_norm: prev, cur_norm: norm, dx_px: dx, dy_px: dy }),
                    }
                }
            } else if size.is_some() {
                place(norm);
            }
        }
        wm::WM_LBUTTONDOWN => {
            place(norm);
            ui.accept = None;
            ui.confirm = None;
            MENU_GESTURE.store(true, Ordering::Release);
            ui.tab = None;
            ui.adjustment = None;
            ui.lmb.press(at, norm);
            if map {
                HOVER_SEQ.fetch_add(1, Ordering::AcqRel);
                ui.last_xy = Some(at);
                set_map_cursor_active(true);
            } else {
                // Re-hit-test even without movement after scrolling or changing screens.
                HOVER_SEQ.fetch_add(1, Ordering::AcqRel);

            }
        }
        wm::WM_LBUTTONUP => {
            let start = ui.lmb.origin_norm;
            if map { let _ = ui.lmb.moved(at, norm); }
            if ui.lmb.release() && size.is_some_and(|(w,h)| at.0 >= 0 && at.1 >= 0 && at.0 < w && at.1 < h) {
                place(norm);
                ui.confirm = Some(Click { start, end: norm, at: Instant::now() });
                HOVER_SEQ.fetch_add(1, Ordering::AcqRel);
            }
        }
        wm::WM_MBUTTONDOWN if map => {
            place(norm);
            ui.last_xy = Some(at);
            set_map_cursor_active(true);
            ui.mmb.press(at, norm);
        }
        wm::WM_MBUTTONUP if map => {
            if ui.mmb.release() {
                ui.pulse(X);
            }
        }
        wm::WM_MBUTTONDOWN | wm::WM_MBUTTONUP => {}
        wm::WM_RBUTTONDOWN => {
            if map {
                set_map_cursor_active(true);
            }
            ui.rmb = true;
            ui.pulse(B);
        }
        wm::WM_RBUTTONUP => ui.rmb = false,
        wm::WM_XBUTTONDOWN | wm::WM_XBUTTONUP => {
            let down = message == wm::WM_XBUTTONDOWN;
            let (held, button) =
                if (wparam >> 16) & 0xffff == 2 { (&mut ui.xb2, RIGHT_SHOULDER) } else { (&mut ui.xb1, LEFT_SHOULDER) };
            *held = down;
            if down {
                ui.pulse(button);
            }
        }
        wm::WM_MOUSEWHEEL => {
            let delta = i32::from((wparam >> 16) as u16 as i16);
            if map && !ui.panel && crate::mouselook::map_zoom_hooked() {
                // WM_MOUSEWHEEL coordinates are in screen space, unlike WM_MOUSEMOVE.
                let mut point = windows_sys::Win32::Foundation::POINT { x: at.0, y: at.1 };
                if let Some(size) = size {
                    // SAFETY: the window procedure owns hwnd and point is writable.
                    if unsafe { windows_sys::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut point) } != 0 {
                        place(norm_at(point.x, point.y, size));
                    }
                }
                set_map_cursor_active(true);
                ZOOM_WHEEL.fetch_add(delta, Ordering::Relaxed);
            } else {
                MENU_GESTURE.store(true, Ordering::Release);
                let mut point = windows_sys::Win32::Foundation::POINT { x: at.0, y: at.1 };
                if let Some(size) = size {
                    // SAFETY: wheel messages carry screen coordinates.
                    if unsafe { windows_sys::Win32::Graphics::Gdi::ScreenToClient(hwnd,&mut point) } != 0 {
                        place(norm_at(point.x,point.y,size));
                    }
                }
                HOVER_SEQ.fetch_add(1,Ordering::AcqRel);
                ui.wheel_rest += delta;
                let notches = ui.wheel_rest / 120;
                ui.wheel_rest %= 120;
                ui.wheel_steps = (ui.wheel_steps + notches).clamp(-16, 16);
            }
        }
        _ => return false,
    }
    true
}

/// The pad the mouse makes on the menus now; `buttons` the mouse buttons
/// held now (bits by virtual key, as `GetAsyncKeyState` has them), so a
/// release the window missed lets go.
pub(super) fn pad(mode: UiMode, buttons_held: u32) -> PadState {
    let mut ui = lock(&UI);
    ui.sync(mode);
    if mode == UiMode::None {
        return PadState::default();
    }
    ui.poll_buttons(buttons_held);
    let now = Instant::now();
    if ui.confirm.is_some_and(|c| c.at.elapsed() >= Duration::from_millis(250)) {
        ui.confirm = None;
    }
    if !ui.lmb.down && ui.confirm.is_none() && ui.accept.is_none() && ui.wheel_steps == 0 && ui.wheel_now.is_none() {
        MENU_GESTURE.store(false, Ordering::Release);
    }
    let pending = std::mem::take(&mut ui.pending);
    ui.pulses.retain(|(bit, at)| pending & *bit != 0 || now.duration_since(*at) < PULSE);
    let mut buttons = ui.pulses.iter().fold(0, |v, (b, _)| v | b);
    if ui.rmb {
        buttons |= B;
    }
    if ui.xb1 {
        buttons |= LEFT_SHOULDER;
    }
    if ui.xb2 {
        buttons |= RIGHT_SHOULDER;
    }
    // The wheel: one press per notch, a gap between.
    if let Some((_, since)) = ui.wheel_now
        && now.duration_since(since) >= WHEEL_PULSE
    {
        ui.wheel_now = None;
        ui.wheel_free_at = Some(now + WHEEL_GAP);
    }
    if !self::pending() && ui.wheel_now.is_none() && ui.wheel_steps != 0 && ui.wheel_free_at.is_none_or(|t| now >= t) {
        let up = ui.wheel_steps > 0;
        ui.wheel_steps -= if up { 1 } else { -1 };
        ui.wheel_now = Some((up, now));
    }
    let mut pad = PadState { buttons, ..Default::default() };
    if let Some((up, _)) = ui.wheel_now {
        match mode {
            UiMode::Menu => pad.buttons |= if up { UP } else { DOWN },
            UiMode::Map if ui.panel => pad.buttons |= if up { UP } else { DOWN },
            // The map without the zoom hook: the triggers zoom.
            _ => {
                if up {
                    pad.right_trigger = 1.0;
                } else {
                    pad.left_trigger = 1.0;
                }
            }
        }
    }
    pad
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_poll_before_the_map_receives_button_up_must_not_lose_the_click() {
        let mut ui = Ui { mode: UiMode::Map, ..Default::default() };
        ui.lmb.press((100, 100), [0.5; 2]);
        ui.mmb.press((100, 100), [0.5; 2]);
        // The poll sees the physical release before Windows dispatches either up message.
        ui.poll_buttons(0);
        assert!(ui.lmb.release());
        assert!(ui.mmb.release());
        assert!(!ui.lmb.release());
        assert!(!ui.mmb.release());
    }

    #[test]
    fn queued_drag_and_missed_release_do_not_set_waypoints() {
        let mut ui = Ui { mode: UiMode::Map, ..Default::default() };
        ui.lmb.press((100, 100), [0.5; 2]);
        ui.poll_buttons(0);
        ui.map_move_buttons(MK_LBUTTON);
        assert!(ui.lmb.moved((120, 120), [0.6; 2]).is_some());
        assert!(!ui.lmb.release());

        ui.lmb.press((100, 100), [0.5; 2]);
        ui.mmb.press((100, 100), [0.5; 2]);
        ui.map_move_buttons(0);
        assert!(ui.lmb.moved((120, 120), [0.6; 2]).is_none());
        assert!(ui.mmb.moved((120, 120), [0.6; 2]).is_none());
        assert!(!ui.lmb.release());
        assert!(!ui.mmb.release());
    }

    #[test]
    fn map_click_routes_once_and_only_to_the_live_target() {
        cancel();
        let click = || {
            let mut ui = lock(&UI);
            ui.sync(UiMode::Map);
            let pos = cursor_norm();
            ui.confirm = Some(Click { start: pos, end: pos, at: Instant::now() });
            HOVER_SEQ.fetch_add(1, Ordering::AcqRel);
            drop(ui);
            pointer().unwrap()
        };
        let p = click();
        tab(p, 0x10000, 1, 3, true,false);
        assert_eq!(native_input(UiMode::Map), [false,false,false,false,false,true,false]);
        assert_eq!(tab_target(0x20000, 1, true), None);
        assert_eq!(tab_target(0x10000, 1, false), None);
        assert_eq!(tab_target(0x10000, 1, true), Some(3));
        assert_eq!(tab_target(0x10000, 1, true), None);
        resolve(click(), true, true);
        map_positioned(cursor_norm());
        assert_eq!(native_input(UiMode::Map), [false,false,false,true,false,false,false]);
        assert_eq!(native_input(UiMode::Map), [false; 7]);
        resolve(click(), true, false);
        assert_eq!(native_input(UiMode::Map), [true,false,false,false,false,false,false]);
        tab(click(), 0x10000, 2, 0, true,true);
        cancel();
        assert_eq!(native_input(UiMode::Map), [false; 7]);
    }

    #[test]
    fn arrow_slider_and_scroll_do_not_leak_accept() {
        cancel();
        let release = || {
            {
                let mut ui = lock(&UI);
                ui.sync(UiMode::Menu);
                ui.confirm = Some(Click {start:[0.3;2],end:[0.3;2],at:Instant::now()});
                HOVER_SEQ.fetch_add(1,Ordering::AcqRel);
            }
            pointer().unwrap()
        };
        for (right,cap,slot) in [(false,false,6),(true,false,3),(false,true,4),(true,true,5)] {
            assert!(control(release(),Some((right,cap)),false));
            let mut expected=[false;7];
            expected[slot]=true;
            assert_eq!(native_input(UiMode::Menu),expected);
            assert_eq!(native_input(UiMode::Menu),[false;7]);
        }
        let p=release();
        adjust(p,123,7,8);
        assert!(native_input(UiMode::Menu)[3]);
        adjust(p,123,8,8);
        assert!(!pending());
        assert_eq!(native_input(UiMode::Menu),[false;7]);
        let p=release();
        adjust(p,123,8,7);
        assert!(native_input(UiMode::Menu)[6]);
        adjust(p,123,7,7);
        lock(&UI).wheel_steps=2;
        assert!(control(release(),None,true));
        assert_eq!(lock(&UI).wheel_steps,0);
        assert_eq!(native_input(UiMode::Menu),[false;7]);
        cancel();
    }

    #[test]
    fn main_tabs_cannot_skip_an_intermediate_screen() {
        for a in 0u32..4 {
            for b in 0u32..4 {
                let mut at=a;
                for _ in 0..3 {
                    let next=next_index(at,b,true);
                    assert!(at.abs_diff(next)<=1);
                    at=next;
                }
                assert_eq!(at,b);
                assert_eq!(next_index(a,b,false),b);
            }
        }
    }

    #[test]
    fn click_requires_ui_acknowledgment_and_never_sets_pad_accept() {
        cancel();
        {
            let mut ui = lock(&UI);
            ui.sync(UiMode::Menu);
            ui.confirm = Some(Click { start: [0.5; 2], end: [0.5; 2], at: Instant::now() });
            HOVER_SEQ.fetch_add(1, Ordering::AcqRel);
        }
        let p = pointer().unwrap();
        focused(p, false);
        assert_eq!(pad(UiMode::Menu, 0).buttons, 0);
        assert!(!native_input(UiMode::Menu)[0]);
        lock(&UI).confirm = Some(Click { start: [0.5; 2], end: [0.5; 2], at: Instant::now() });
        HOVER_SEQ.fetch_add(1, Ordering::AcqRel);
        focused(p, true);
        assert!(!native_input(UiMode::Menu)[0]);
        focused(pointer().unwrap(), true);
        assert!(native_input(UiMode::Menu)[0]);
        assert!(!native_input(UiMode::Menu)[0]);
        cancel();
    }

    #[test]
    fn presses_and_the_wheel_wait_out_the_pipeline_hold_but_releases_do_not() {
        for down in [wm::WM_LBUTTONDOWN, wm::WM_RBUTTONDOWN, wm::WM_MBUTTONDOWN, wm::WM_XBUTTONDOWN, wm::WM_MOUSEWHEEL] {
            assert!(ignored_while_held(down));
        }
        for other in [wm::WM_LBUTTONUP, wm::WM_RBUTTONUP, wm::WM_MBUTTONUP, wm::WM_XBUTTONUP, wm::WM_MOUSEMOVE] {
            assert!(!ignored_while_held(other));
        }
    }

    #[test]
    fn stationary_mouse_does_not_steal_map_cursor_and_pad_yields_it_back() {
        let mut ui = Ui::default();
        assert!(!ui.note_move_xy(500, 300));
        assert!(!ui.note_move_xy(500, 300));
        assert!(!ui.note_move_xy(501, 300));
        assert!(ui.note_move_xy(503, 300));

        set_map_cursor_active(true);
        ZOOM_WHEEL.store(120, Ordering::Relaxed);
        on_pad_activity();
        assert!(!map_cursor_active());
        assert_eq!(ZOOM_WHEEL.load(Ordering::Relaxed), 0);
    }
}

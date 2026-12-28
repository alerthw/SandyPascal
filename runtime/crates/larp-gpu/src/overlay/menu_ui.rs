//! Sunset F10 settings panel. All coordinates are shared by drawing and hit tests.

use std::sync::Mutex;

use super::{Picture, font};

/// Status badge tone in the right-hand inspector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusTone {
    Live,
    Restart,
    Fixed,
}

/// Interactive control rendered on the right side of a settings row.
#[derive(Debug, Clone, PartialEq)]
pub enum MenuControl {
    Toggle { on: bool, label: String },
    Slider { fraction: f32, text: String },
    Stepper { text: String, editing: bool },
    Action { text: String, listening: bool },
}

/// One visible setting row in the left list pane.
#[derive(Debug, Clone, PartialEq)]
pub struct MenuRow {
    pub label: String,
    pub restart_dot: bool,
    pub env_locked: bool,
    pub control: MenuControl,
}

/// One clickable preset segment in the top preset strip.
#[derive(Debug, Clone, PartialEq)]
pub struct PresetPill {
    pub label: String,
    pub active: bool,
    pub hovered: bool,
    pub dot: bool,
    pub special: bool,
}

/// Content of the right-hand inspector pane.
#[derive(Debug, Clone, PartialEq)]
pub struct MenuInspector {
    pub title: String,
    pub description: String,
    pub status_text: String,
    pub status_tone: StatusTone,
    pub note: Option<String>,
    pub custom_title: String,
    pub custom_subtitle: String,
}

/// Complete declarative view of the F10 settings modal.
#[derive(Debug, Clone, PartialEq)]
pub struct MenuView {
    pub tabs: Vec<String>,
    pub active_tab: usize,
    pub hovered_tab: Option<usize>,
    pub close_hovered: bool,
    pub presets: Vec<PresetPill>,
    pub rows: Vec<MenuRow>,
    pub scroll_top: usize,
    pub total_rows: usize,
    pub selected_row: usize,
    pub hovered_row: Option<usize>,
    pub inspector: MenuInspector,
    pub footer_hints: Vec<(String, String)>,
}

/// Sub-region clicked inside a setting row.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RowZone {
    Whole,
    StepPrev,
    StepNext,
    Slider(f32),
}

/// Pixel-exact hit-test result for a normalized client mouse position.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MenuHit {
    Outside,
    Close,
    Tab(usize),
    Preset(usize),
    Row { idx: usize, zone: RowZone },
    Chrome,
}

#[derive(Debug, Clone, Copy)]
struct RectPx {
    x0: u32,
    y0: u32,
    x1: u32,
    y1: u32,
}

impl RectPx {
    fn contains(self, x: u32, y: u32) -> bool {
        x >= self.x0 && x < self.x1 && y >= self.y0 && y < self.y1
    }
}

#[derive(Debug, Clone)]
struct RowHitRect {
    idx: usize,
    rect: RectPx,
    prev_rect: Option<RectPx>,
    next_rect: Option<RectPx>,
    slider_track: Option<RectPx>,
}

#[derive(Debug, Clone)]
pub(super) struct MenuHitLayout {
    pub(super) out_w: u32,
    pub(super) out_h: u32,
    pub(super) panel_x: u32,
    pub(super) panel_y: u32,
    pub(super) panel_w: u32,
    pub(super) panel_h: u32,
    close_rect: RectPx,
    tab_rects: Vec<(usize, RectPx)>,
    preset_rects: Vec<(usize, RectPx)>,
    row_rects: Vec<RowHitRect>,
}

static MENU_LAYOUT: Mutex<Option<MenuHitLayout>> = Mutex::new(None);

pub(super) fn clear_hit_layout() {
    *MENU_LAYOUT.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

pub(super) fn set_hit_placement(
    mut layout: MenuHitLayout,
    out_w: u32,
    out_h: u32,
    panel_x: u32,
    panel_y: u32,
) {
    layout.out_w = out_w;
    layout.out_h = out_h;
    layout.panel_x = panel_x;
    layout.panel_y = panel_y;
    *MENU_LAYOUT.lock().unwrap_or_else(|e| e.into_inner()) = Some(layout);
}

/// Maps normalized window client coordinates `(nx, ny)` in `0..=1` onto an
/// interactive element of the currently visible Prototype A F10 menu.
pub fn menu_hit(nx: f32, ny: f32) -> Option<MenuHit> {
    let guard = MENU_LAYOUT.lock().unwrap_or_else(|e| e.into_inner());
    let l = guard.as_ref()?;
    let ox = (nx.clamp(0.0, 1.0) * l.out_w as f32).round() as u32;
    let oy = (ny.clamp(0.0, 1.0) * l.out_h as f32).round() as u32;
    if ox < l.panel_x
        || oy < l.panel_y
        || ox >= l.panel_x + l.panel_w
        || oy >= l.panel_y + l.panel_h
    {
        return Some(MenuHit::Outside);
    }
    let lx = ox - l.panel_x;
    let ly = oy - l.panel_y;

    if l.close_rect.contains(lx, ly) {
        return Some(MenuHit::Close);
    }
    for &(i, r) in &l.tab_rects {
        if r.contains(lx, ly) {
            return Some(MenuHit::Tab(i));
        }
    }
    for &(i, r) in &l.preset_rects {
        if r.contains(lx, ly) {
            return Some(MenuHit::Preset(i));
        }
    }
    for rr in &l.row_rects {
        if rr.rect.contains(lx, ly) {
            if let Some(tr) = rr.slider_track {
                if tr.contains(lx, ly) {
                    let span = tr.x1.saturating_sub(tr.x0).max(1) as f32;
                    let frac = ((lx.saturating_sub(tr.x0)) as f32 / span).clamp(0.0, 1.0);
                    return Some(MenuHit::Row { idx: rr.idx, zone: RowZone::Slider(frac) });
                }
            }
            if rr.prev_rect.is_some_and(|r| r.contains(lx, ly)) {
                return Some(MenuHit::Row { idx: rr.idx, zone: RowZone::StepPrev });
            }
            if rr.next_rect.is_some_and(|r| r.contains(lx, ly)) {
                return Some(MenuHit::Row { idx: rr.idx, zone: RowZone::StepNext });
            }
            return Some(MenuHit::Row { idx: rr.idx, zone: RowZone::Whole });
        }
    }
    Some(MenuHit::Chrome)
}

// ---------------------------------------------------------------------------
// Exact Prototype A obsidian architectural palette
// ---------------------------------------------------------------------------

const BG_BASE: [u8; 3] = [0x11, 0x0E, 0x20];
const BG_HEADER: [u8; 3] = [0x1C, 0x15, 0x2E];
const BG_TRAY: [u8; 3] = [0x21, 0x19, 0x31];
const BG_ROW_SEL: [u8; 3] = [0x55, 0x36, 0x6F];
const BG_ROW_HOV: [u8; 3] = [0x2D, 0x22, 0x44];
const BG_CARD: [u8; 3] = [0x28, 0x1E, 0x43];
const BG_KEYCAP: [u8; 3] = [0x32, 0x26, 0x4A];
const BG_PILL_HOV: [u8; 3] = [0x44, 0x32, 0x61];
const BG_PILL_ACTIVE: [u8; 3] = [0xFF, 0x96, 0x78];

const BORDER_OUTER: [u8; 3] = [0x64, 0x52, 0x76];
const BORDER_TOP_SPEC: [u8; 3] = [0xB3, 0x7B, 0xCA];
const BORDER_SUBTLE: [u8; 3] = [0x40, 0x32, 0x4D];
const BORDER_CARD: [u8; 3] = [0x57, 0x40, 0x65];
const BORDER_ROW_SEL: [u8; 3] = [0x9E, 0x69, 0xAD];
const DIVIDER_ROW: [u8; 3] = [0x30, 0x26, 0x3F];

const FG_BRIGHT: [u8; 3] = [0xFF, 0xF9, 0xFF];
const FG_TEXT: [u8; 3] = [0xE9, 0xE4, 0xF5];
const FG_MUTED: [u8; 3] = [0xC2, 0xB8, 0xD8];
const FG_DIM: [u8; 3] = [0xA4, 0x96, 0xBD];
const FG_ON_WHITE: [u8; 3] = [0x25, 0x0C, 0x25];

const TRACK_OFF: [u8; 3] = [0x42, 0x36, 0x53];
const TRACK_ON: [u8; 3] = [0xEF, 0x42, 0x87];
const THUMB_OFF: [u8; 3] = [0xB9, 0xA9, 0xCD];

const LIVE_BG: [u8; 3] = [0x18, 0x31, 0x38];
const LIVE_BORDER: [u8; 3] = [0x28, 0x60, 0x5E];
const LIVE_FG: [u8; 3] = [0x57, 0xEF, 0xC1];

const RESTART_BG: [u8; 3] = [0x41, 0x26, 0x31];
const RESTART_BORDER: [u8; 3] = [0x80, 0x52, 0x48];
const RESTART_FG: [u8; 3] = [0xFF, 0xC7, 0x8C];
const AMBER_DOT: [u8; 3] = [0xFF, 0xB7, 0x74];

const FIXED_BG: [u8; 3] = [0x34, 0x23, 0x4B];
const FIXED_BORDER: [u8; 3] = [0x62, 0x44, 0x7F];
const FIXED_FG: [u8; 3] = [0xE2, 0xBA, 0xFF];

// ---------------------------------------------------------------------------
// Low-level anti-aliased 2D drawing canvas
// ---------------------------------------------------------------------------

// Packed once from the same artwork as the launcher. No disk access, decoding,
// extra textures or additional draw calls in the game's render loop.
const MARK: &[u8;96*96*4]=include_bytes!("../../../../../launcher/assets/mark.bgra");
const HOT:[u8;3]=[255,105,151];

fn mix(a:[u8;3], b:[u8;3], x:u32, span:u32)->[u8;3] {
    let span=span.max(1);
    let t=x.min(span);
    std::array::from_fn(|i|((a[i] as u32*(span-t)+b[i] as u32*t)/span) as u8)
}
impl Canvas {
    fn mark(&mut self,x:u32,y:u32,side:u32){
        for dy in 0..side {
            for dx in 0..side {
                let i=4*((dy*96/side)*96+dx*96/side) as usize;
                self.blend_px(x+dx,y+dy,[MARK[i+2],MARK[i+1],MARK[i]],MARK[i+3] as f32/255.0);
            }
        }
    }

}

struct Canvas {
    w: u32,
    h: u32,
    pixels: Vec<[u8; 3]>,
}

impl Canvas {
    fn new(w: u32, h: u32, bg: [u8; 3]) -> Self {
        Self { w, h, pixels: vec![bg; w as usize * h as usize] }
    }

    #[inline]
    fn blend_px(&mut self, x: u32, y: u32, col: [u8; 3], alpha: f32) {
        if x >= self.w || y >= self.h || alpha <= 0.002 {
            return;
        }
        let i = y as usize * self.w as usize + x as usize;
        if alpha >= 0.998 {
            self.pixels[i] = col;
            return;
        }
        let u = self.pixels[i];
        let inv = 1.0 - alpha;
        self.pixels[i] = [
            (f32::from(u[0]) * inv + f32::from(col[0]) * alpha + 0.5) as u8,
            (f32::from(u[1]) * inv + f32::from(col[1]) * alpha + 0.5) as u8,
            (f32::from(u[2]) * inv + f32::from(col[2]) * alpha + 0.5) as u8,
        ];
    }

    fn fill_rect(&mut self, x0: u32, y0: u32, x1: u32, y1: u32, col: [u8; 3]) {
        let x0 = x0.min(self.w);
        let x1 = x1.min(self.w);
        let y0 = y0.min(self.h);
        let y1 = y1.min(self.h);
        for y in y0..y1 {
            let row = y as usize * self.w as usize;
            self.pixels[row + x0 as usize..row + x1 as usize].fill(col);
        }
    }

    fn hline(&mut self, x0: u32, x1: u32, y: u32, col: [u8; 3]) {
        if y < self.h {
            self.fill_rect(x0, y, x1, y + 1, col);
        }
    }

    fn vline(&mut self, x: u32, y0: u32, y1: u32, col: [u8; 3]) {
        if x < self.w {
            self.fill_rect(x, y0, x + 1, y1, col);
        }
    }

    /// SDF-based anti-aliased rounded rectangle with optional 1px border.
    fn rounded_rect(
        &mut self,
        x0: u32,
        y0: u32,
        x1: u32,
        y1: u32,
        radius: f32,
        fill: Option<[u8; 3]>,
        border: Option<[u8; 3]>,
    ) {
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let fx0 = x0 as f32;
        let fy0 = y0 as f32;
        let fx1 = x1 as f32;
        let fy1 = y1 as f32;
        let cx = 0.5 * (fx0 + fx1);
        let cy = 0.5 * (fy0 + fy1);
        let hx = 0.5 * (fx1 - fx0);
        let hy = 0.5 * (fy1 - fy0);
        let r = radius.min(hx).min(hy).max(0.0);
        let bx = (hx - r).max(0.0);
        let by = (hy - r).max(0.0);

        let rx0 = x0.min(self.w);
        let rx1 = x1.min(self.w);
        let ry0 = y0.min(self.h);
        let ry1 = y1.min(self.h);

        // Precompute a single color for each column of the two accented fills.
        let ramp = match fill {
            Some(BG_PILL_ACTIVE) => Some((BG_PILL_ACTIVE, [255, 84, 151])),
            Some(BG_ROW_SEL) => Some(([100, 63, 128], [51, 32, 87])),
            _ => None,
        };
        let gradient = ramp.map(|(a,b)| (rx0..rx1).map(|x|mix(a,b,x-rx0,rx1-rx0)).collect::<Vec<_>>());
        for y in ry0..ry1 {
            let py = (y as f32 + 0.5 - cy).abs() - by;
            let in_vert_mid = py <= -1.5;
            for x in rx0..rx1 {
                let px = (x as f32 + 0.5 - cx).abs() - bx;
                let fill=gradient.as_ref().map(|g|g[(x-rx0) as usize]).or(fill);
                if in_vert_mid && px <= -1.5 {
                    if let Some(fcol) = fill {
                        self.pixels[y as usize * self.w as usize + x as usize] = fcol;
                    }
                    continue;
                }
                let qx = px.max(0.0);
                let qy = py.max(0.0);
                let dist = (qx * qx + qy * qy).sqrt() + px.max(py).min(0.0) - r;
                let outer_cov = (0.5 - dist).clamp(0.0, 1.0);
                if outer_cov <= 0.0 {
                    continue;
                }
                if let Some(fcol) = fill {
                    self.blend_px(x, y, fcol, outer_cov);
                }
                if let Some(bcol) = border {
                    let inner_cov = (0.5 - (dist + 1.15)).clamp(0.0, 1.0);
                    let ring = (outer_cov - inner_cov).clamp(0.0, 1.0);
                    if ring > 0.0 {
                        self.blend_px(x, y, bcol, ring);
                    }
                }
            }
        }
    }

    fn fill_circle(&mut self, cx: f32, cy: f32, r: f32, col: [u8; 3]) {
        let x0 = ((cx - r - 1.5).floor().max(0.0) as u32).min(self.w);
        let x1 = ((cx + r + 1.5).ceil().max(0.0) as u32).min(self.w);
        let y0 = ((cy - r - 1.5).floor().max(0.0) as u32).min(self.h);
        let y1 = ((cy + r + 1.5).ceil().max(0.0) as u32).min(self.h);
        for y in y0..y1 {
            let dy = y as f32 + 0.5 - cy;
            for x in x0..x1 {
                let dx = x as f32 + 0.5 - cx;
                let dist = (dx * dx + dy * dy).sqrt() - r;
                let cov = (0.5 - dist).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend_px(x, y, col, cov);
                }
            }
        }
    }

    /// Crisp anti-aliased line segment (for chevrons `<` / `>` and close `×`).
    fn line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, thickness: f32, col: [u8; 3]) {
        let half = thickness * 0.5;
        let min_x = (x0.min(x1) - half - 1.5).floor().max(0.0) as u32;
        let max_x = ((x0.max(x1) + half + 1.5).ceil().max(0.0) as u32).min(self.w);
        let min_y = (y0.min(y1) - half - 1.5).floor().max(0.0) as u32;
        let max_y = ((y0.max(y1) + half + 1.5).ceil().max(0.0) as u32).min(self.h);
        let vx = x1 - x0;
        let vy = y1 - y0;
        let len2 = (vx * vx + vy * vy).max(1e-5);
        for y in min_y..max_y {
            let py = y as f32 + 0.5;
            for x in min_x..max_x {
                let px = x as f32 + 0.5;
                let t = (((px - x0) * vx + (py - y0) * vy) / len2).clamp(0.0, 1.0);
                let dx = px - (x0 + vx * t);
                let dy = py - (y0 + vy * t);
                let dist = (dx * dx + dy * dy).sqrt() - half;
                let cov = (0.5 - dist).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend_px(x, y, col, cov);
                }
            }
        }
    }

    fn chevron(&mut self, cx: f32, cy: f32, size: f32, right: bool, thickness: f32, col: [u8; 3]) {
        let dir = if right { 1.0 } else { -1.0 };
        let half_w = size * 0.42;
        let half_h = size * 0.82;
        self.line(cx - dir * half_w, cy - half_h, cx + dir * half_w, cy, thickness, col);
        self.line(cx + dir * half_w, cy, cx - dir * half_w, cy + half_h, thickness, col);
    }

    fn text(&mut self, x: u32, y: u32, max_x: u32, text: &str, px_h: u32, bold: bool, col: [u8; 3]) -> u32 {
        font::draw_smooth_text(
            &mut self.pixels,
            self.w,
            self.h,
            x,
            y,
            max_x,
            text,
            px_h,
            bold,
            col,
        )
        .unwrap_or(0)
    }

    fn text_centered_in(
        &mut self,
        x0: u32,
        x1: u32,
        y_center: u32,
        text: &str,
        px_h: u32,
        bold: bool,
        col: [u8; 3],
    ) {
        let (tw, th) = font::measure_smooth_text(text, px_h, bold);
        let box_w = x1.saturating_sub(x0);
        let tx = if tw < box_w { x0 + (box_w - tw) / 2 } else { x0 + 2 };
        let ty = y_center.saturating_sub(th / 2);
        self.text(tx, ty, x1.saturating_sub(2), text, px_h, bold, col);
    }
}

/// Word-wraps `text` using actual GDI pixel widths so Russian text never clips.
fn wrap_px(text: &str, max_w: u32, px_h: u32, bold: bool) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut cur = String::new();
    for word in text.split_whitespace() {
        let candidate = if cur.is_empty() {
            word.to_owned()
        } else {
            format!("{cur} {word}")
        };
        let (w, _) = font::measure_smooth_text(&candidate, px_h, bold);
        if !cur.is_empty() && w > max_w {
            lines.push(std::mem::take(&mut cur));
            cur.push_str(word);
        } else {
            cur = candidate;
        }
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    lines
}

/// Rasterizes the Prototype A Architectural Split-Pane F10 menu scaled cleanly
/// for the current swapchain `out_w × out_h`.
pub(super) fn raster_menu(view: &MenuView, out_w: u32, out_h: u32) -> (Picture, MenuHitLayout) {
    // Base reference design is 1320 x 760 at 1080p; scale proportionally to fit any screen.
    let base_w = 1320.0f32;
    let base_h = 760.0f32;
    let max_w = (out_w as f32 * 0.80).max(640.0);
    let max_h = (out_h as f32 * 0.80).max(420.0);
    let s = (max_w / base_w).min(max_h / base_h).clamp(0.55, 2.0);
    let px = |v: f32| -> u32 { (v * s).round().max(1.0) as u32 };
    let pf = |v: f32| -> f32 { v * s };

    let w = px(base_w).min(out_w.saturating_sub(16).max(320));
    let h = px(base_h).min(out_h.saturating_sub(16).max(240));
    let mut c = Canvas::new(w, h, BG_BASE);

    // Outer frame border + subtle top specular highlight
    c.rounded_rect(0, 0, w, h, 0.0, None, Some(BORDER_OUTER));
    c.hline(1, w.saturating_sub(1), 0, BORDER_TOP_SPEC);

    // -----------------------------------------------------------------------
    // 1. Header Bar (wordmark + centered underline tabs + [x] and F10 pill)
    // -----------------------------------------------------------------------
    let header_h = px(58.0);
    let pad_x = px(28.0);
    c.fill_rect(1, 1, w - 1, header_h, BG_HEADER);
    c.hline(1, w - 1, header_h, BORDER_SUBTLE);

    let title_fs = px(19.0);
    let mark_side = px(39.0);
    c.mark(pad_x, (header_h-mark_side)/2, mark_side);
    let (_, title_h) = font::measure_smooth_text("SandyPascal", title_fs, true);
    let title_y = header_h.saturating_sub(title_h) / 2;
    c.text(pad_x+mark_side+px(11.0),title_y,w/3,"SandyPascal",title_fs,true,FG_BRIGHT);

    // Centered tabs with the launcher's active pill.
    let tab_fs = px(16.0);
    let tab_gap = px(15.0);
    let tab_widths: Vec<u32> = view
        .tabs
        .iter()
        .map(|t| font::measure_smooth_text(t, tab_fs, true).0 + px(34.0))
        .collect();
    let total_tabs_w: u32 = tab_widths.iter().sum::<u32>()
        + tab_gap * (tab_widths.len().saturating_sub(1) as u32);
    let mut tx = w.saturating_sub(total_tabs_w) / 2;
    let mut tab_rects = Vec::with_capacity(view.tabs.len());
    for (i, name) in view.tabs.iter().enumerate() {
        let tw = tab_widths[i];
        let active = i == view.active_tab;
        let hovered = view.hovered_tab == Some(i);
        let col = if active {
            FG_BRIGHT
        } else if hovered {
            FG_TEXT
        } else {
            FG_MUTED
        };
        if active || hovered {
            c.rounded_rect(tx, px(10.0), tx+tw, header_h-px(10.0),pf(14.0),
                Some(if active {BG_ROW_SEL} else {BG_ROW_HOV}),
                Some(if active {BORDER_ROW_SEL} else {BORDER_CARD}));
        }
        c.text_centered_in(tx, tx + tw, header_h / 2, name, tab_fs, active, col);
        tab_rects.push((i, RectPx { x0: tx, y0: 4, x1: tx + tw, y1: header_h }));
        tx += tw + tab_gap;
    }

    // Top-right [x] close button + F10 badge
    let badge_h = px(26.0);
    let badge_y = header_h.saturating_sub(badge_h) / 2;
    let f10_w = px(40.0);
    let f10_x1 = w.saturating_sub(pad_x);
    let f10_x0 = f10_x1.saturating_sub(f10_w);
    c.rounded_rect(f10_x0, badge_y, f10_x1, badge_y + badge_h, pf(6.0), Some(BG_KEYCAP), Some(BORDER_CARD));
    c.text_centered_in(f10_x0, f10_x1, badge_y + badge_h / 2, "F10", px(12.0), false, FG_MUTED);

    let close_w = px(28.0);
    let close_x1 = f10_x0.saturating_sub(px(10.0));
    let close_x0 = close_x1.saturating_sub(close_w);
    let close_rect = RectPx { x0: close_x0, y0: badge_y, x1: close_x1, y1: badge_y + badge_h };
    c.rounded_rect(
        close_x0,
        badge_y,
        close_x1,
        badge_y + badge_h,
        pf(6.0),
        Some(if view.close_hovered { BG_PILL_HOV } else { BG_KEYCAP }),
        Some(if view.close_hovered { BORDER_ROW_SEL } else { BORDER_CARD }),
    );
    let cx = (close_x0 + close_x1) as f32 * 0.5;
    let cy = (badge_y + badge_h / 2) as f32;
    let xr = pf(4.5);
    let xcol = if view.close_hovered { HOT } else { FG_MUTED };
    c.line(cx - xr, cy - xr, cx + xr, cy + xr, pf(1.5), xcol);
    c.line(cx + xr, cy - xr, cx - xr, cy + xr, pf(1.5), xcol);

    // -----------------------------------------------------------------------
    // 2. Segmented Graphics Preset Strip (only on Graphics tab)
    // -----------------------------------------------------------------------
    let mut body_top = header_h + 1;
    let mut preset_rects = Vec::new();
    if !view.presets.is_empty() {
        let strip_pad_y = px(14.0);
        let tray_h = px(36.0);
        let row_gap = px(8.0);
        let tray_x0 = pad_x;
        let tray_x1 = w.saturating_sub(pad_x);
        let tray_w = tray_x1.saturating_sub(tray_x0);

        let standard: Vec<(usize, &PresetPill)> = view
            .presets
            .iter()
            .enumerate()
            .filter(|(_, p)| !p.special)
            .collect();
        let special: Vec<(usize, &PresetPill)> = view
            .presets
            .iter()
            .enumerate()
            .filter(|(_, p)| p.special)
            .collect();

        let mut cur_y = body_top + strip_pad_y;
        let draw_preset_row = |c: &mut Canvas,
                               items: &[(usize, &PresetPill)],
                               y0: u32,
                               out_rects: &mut Vec<(usize, RectPx)>| {
            if items.is_empty() {
                return;
            }
            let y1 = y0 + tray_h;
            c.rounded_rect(tray_x0, y0, tray_x1, y1, pf(9.0), Some(BG_TRAY), Some(BORDER_CARD));
            let n = items.len() as u32;
            let seg_w = tray_w / n.max(1);
            let inset = px(3.0);
            for (slot, &(orig_idx, pill)) in items.iter().enumerate() {
                let sx0 = tray_x0 + slot as u32 * seg_w;
                let sx1 = if slot + 1 == items.len() { tray_x1 } else { sx0 + seg_w };
                if slot > 0 && !pill.active && !items[slot - 1].1.active {
                    c.vline(sx0, y0 + px(8.0), y1.saturating_sub(px(8.0)), BORDER_SUBTLE);
                }
                if pill.active {
                    c.rounded_rect(
                        sx0 + inset,
                        y0 + inset,
                        sx1.saturating_sub(inset),
                        y1.saturating_sub(inset),
                        pf(6.5),
                        Some(BG_PILL_ACTIVE),
                        None,
                    );
                } else if pill.hovered {
                    c.rounded_rect(
                        sx0 + inset,
                        y0 + inset,
                        sx1.saturating_sub(inset),
                        y1.saturating_sub(inset),
                        pf(6.5),
                        Some(BG_PILL_HOV),
                        None,
                    );
                }
                let text_col = if pill.active {
                    FG_ON_WHITE
                } else if pill.hovered {
                    FG_BRIGHT
                } else {
                    FG_MUTED
                };
                let p_fs = px(13.5);
                let (tw, th) = font::measure_smooth_text(&pill.label, p_fs, pill.active);
                let dot_space = if pill.dot { px(13.0) } else { 0 };
                let total_w = tw + dot_space;
                let box_w = sx1.saturating_sub(sx0);
                let start_x = sx0 + box_w.saturating_sub(total_w) / 2;
                let text_y = (y0 + y1).saturating_sub(th) / 2;
                if pill.dot {
                    let dot_col = if pill.active { [0x6A, 0x72, 0x82] } else { LIVE_FG };
                    c.fill_circle(
                        (start_x + px(3.5)) as f32,
                        (y0 + y1) as f32 * 0.5,
                        pf(3.2),
                        dot_col,
                    );
                }
                c.text(start_x + dot_space, text_y, sx1.saturating_sub(4), &pill.label, p_fs, pill.active, text_col);
                out_rects.push((orig_idx, RectPx { x0: sx0, y0, x1: sx1, y1 }));
            }
        };

        draw_preset_row(&mut c, &standard, cur_y, &mut preset_rects);
        if !standard.is_empty() {
            cur_y += tray_h;
        }
        if !special.is_empty() {
            if !standard.is_empty() {
                cur_y += row_gap;
            }
            draw_preset_row(&mut c, &special, cur_y, &mut preset_rects);
            cur_y += tray_h;
        }
        body_top = cur_y + strip_pad_y;
        c.hline(1, w - 1, body_top, BORDER_SUBTLE);
        body_top += 1;
    }

    // -----------------------------------------------------------------------
    // 3. Footer Bar (bottom keycap legend)
    // -----------------------------------------------------------------------
    let footer_h = px(48.0);
    let body_bottom = h.saturating_sub(footer_h);
    c.hline(1, w - 1, body_bottom, BORDER_SUBTLE);
    c.fill_rect(1, body_bottom + 1, w - 1, h - 1, BG_HEADER);

    let hint_fs = px(12.5);
    let cap_h = px(24.0);
    let cap_pad_x = px(9.0);
    let cap_gap = px(7.0);
    let item_gap = px(24.0);
    let hint_widths: Vec<(u32, u32)> = view
        .footer_hints
        .iter()
        .map(|(k, lbl)| {
            let kw = font::measure_smooth_text(k, hint_fs, false).0 + cap_pad_x * 2;
            let lw = font::measure_smooth_text(lbl, hint_fs, false).0;
            (kw, lw)
        })
        .collect();
    let total_hints_w: u32 = hint_widths
        .iter()
        .map(|(kw, lw)| kw + cap_gap + lw)
        .sum::<u32>()
        + item_gap * (hint_widths.len().saturating_sub(1) as u32);
    let mut hx = w.saturating_sub(total_hints_w) / 2;
    let footer_mid_y = body_bottom + footer_h / 2;
    let cap_y0 = footer_mid_y.saturating_sub(cap_h / 2);
    for (idx, ((key, lbl), &(kw, lw))) in view.footer_hints.iter().zip(&hint_widths).enumerate() {
        if idx > 0 {
            c.fill_circle(
                (hx - item_gap / 2) as f32,
                footer_mid_y as f32,
                pf(1.6),
                FG_DIM,
            );
        }
        c.rounded_rect(hx, cap_y0, hx + kw, cap_y0 + cap_h, pf(5.5), Some(BG_KEYCAP), Some(BORDER_CARD));
        c.text_centered_in(hx, hx + kw, footer_mid_y, key, hint_fs, false, FG_TEXT);
        let (_, lh) = font::measure_smooth_text(lbl, hint_fs, false);
        c.text(hx + kw + cap_gap, footer_mid_y.saturating_sub(lh / 2), w - pad_x, lbl, hint_fs, false, FG_MUTED);
        hx += kw + cap_gap + lw + item_gap;
    }

    // -----------------------------------------------------------------------
    // 4. Split-Pane Body: Left Settings List (64%) | Right Inspector (36%)
    // -----------------------------------------------------------------------
    let split_x = ((w as f32) * 0.64).round() as u32;
    c.fill_rect(split_x+1,body_top,w-1,body_bottom,[27,20,46]);
    c.vline(split_x, body_top, body_bottom, BORDER_SUBTLE);

    let list_pad_y = px(12.0);
    let list_x0 = pad_x;
    let scrollbar_w = px(5.0).max(4);
    let scrollbar_x = split_x.saturating_sub(px(14.0));
    let list_x1 = scrollbar_x.saturating_sub(px(12.0));
    let list_y0 = body_top + list_pad_y;
    let list_y1 = body_bottom.saturating_sub(list_pad_y);
    let list_h = list_y1.saturating_sub(list_y0);

    let visible_slots = view.rows.len().max(1);
    let row_h = (list_h / visible_slots as u32).clamp(px(36.0), px(52.0));
    let mut row_rects = Vec::with_capacity(view.rows.len());

    let label_fs = px(15.0);
    let val_fs = px(14.5);

    for (slot, row) in view.rows.iter().enumerate() {
        let global_idx = view.scroll_top + slot;
        let ry0 = list_y0 + slot as u32 * row_h;
        let ry1 = ry0 + row_h;
        if ry1 > list_y1 + 2 {
            break;
        }
        let selected = global_idx == view.selected_row;
        let hovered = view.hovered_row == Some(global_idx) && !selected;

        if selected {
            c.rounded_rect(list_x0, ry0 + px(2.0), list_x1, ry1.saturating_sub(px(2.0)), pf(7.0), Some(BG_ROW_SEL), Some(BORDER_ROW_SEL));
            // Signature 3px crisp bone-white left indicator bar
            let bar_w = px(3.0).max(3);
            c.rounded_rect(
                list_x0,
                ry0 + px(5.0),
                list_x0 + bar_w,
                ry1.saturating_sub(px(5.0)),
                pf(1.5),
                Some(HOT),
                None,
            );
        } else if hovered {
            c.rounded_rect(list_x0, ry0 + px(2.0), list_x1, ry1.saturating_sub(px(2.0)), pf(7.0), Some(BG_ROW_HOV), None);
        } else if slot + 1 < view.rows.len() && (global_idx + 1) != view.selected_row {
            c.hline(list_x0 + px(8.0), list_x1.saturating_sub(px(8.0)), ry1.saturating_sub(1), DIVIDER_ROW);
        }

        let row_mid_y = (ry0 + ry1) / 2;
        let label_x = list_x0 + px(16.0);
        let ctrl_area_w = px(230.0);
        let ctrl_x0 = list_x1.saturating_sub(ctrl_area_w + px(12.0));
        let ctrl_x1 = list_x1.saturating_sub(px(12.0));

        let label_col = if row.env_locked {
            FG_DIM
        } else if selected {
            FG_BRIGHT
        } else {
            FG_TEXT
        };
        let (_, lh) = font::measure_smooth_text(&row.label, label_fs, selected);
        let drawn_w = c.text(
            label_x,
            row_mid_y.saturating_sub(lh / 2),
            ctrl_x0.saturating_sub(px(18.0)),
            &row.label,
            label_fs,
            selected,
            label_col,
        );

        // Subtle warm amber dot ONLY when restart is needed
        if row.restart_dot {
            c.fill_circle(
                (label_x + drawn_w + px(10.0)) as f32,
                row_mid_y as f32,
                pf(3.4),
                AMBER_DOT,
            );
        }

        let mut prev_rect = None;
        let mut next_rect = None;
        let mut slider_track = None;

        match &row.control {
            MenuControl::Toggle { on, label } => {
                let lbl_fs = px(13.5);
                let (lw, lh) = font::measure_smooth_text(label, lbl_fs, false);
                let lbl_w = lw.max(px(44.0));
                let lbl_x = ctrl_x1.saturating_sub(lbl_w);
                c.text(
                    lbl_x,
                    row_mid_y.saturating_sub(lh / 2),
                    ctrl_x1,
                    label,
                    lbl_fs,
                    false,
                    if *on { FG_BRIGHT } else { FG_MUTED },
                );
                let sw_w = px(44.0);
                let sw_h = px(22.0);
                let sw_x1 = lbl_x.saturating_sub(px(10.0));
                let sw_x0 = sw_x1.saturating_sub(sw_w);
                let sw_y0 = row_mid_y.saturating_sub(sw_h / 2);
                c.rounded_rect(
                    sw_x0,
                    sw_y0,
                    sw_x1,
                    sw_y0 + sw_h,
                    sw_h as f32 * 0.5,
                    Some(if *on { TRACK_ON } else { TRACK_OFF }),
                    Some(if *on { BORDER_TOP_SPEC } else { BORDER_CARD }),
                );
                let thumb_r = pf(7.2);
                let thumb_cx = if *on {
                    sw_x1 as f32 - sw_h as f32 * 0.5
                } else {
                    sw_x0 as f32 + sw_h as f32 * 0.5
                };
                c.fill_circle(
                    thumb_cx,
                    row_mid_y as f32,
                    thumb_r,
                    if *on { FG_BRIGHT } else { THUMB_OFF },
                );
            }
            MenuControl::Slider { fraction, text } => {
                let num_w = px(54.0);
                let num_x = ctrl_x1.saturating_sub(num_w);
                let (_, nh) = font::measure_smooth_text(text, val_fs, selected);
                let (nw, _) = font::measure_smooth_text(text, val_fs, selected);
                c.text(
                    ctrl_x1.saturating_sub(nw),
                    row_mid_y.saturating_sub(nh / 2),
                    ctrl_x1,
                    text,
                    val_fs,
                    selected,
                    if row.env_locked { FG_DIM } else { FG_BRIGHT },
                );
                let tr_x0 = ctrl_x0 + px(14.0);
                let tr_x1 = num_x.saturating_sub(px(12.0));
                let tr_h = px(4.0).max(3);
                let tr_y0 = row_mid_y.saturating_sub(tr_h / 2);
                c.rounded_rect(tr_x0, tr_y0, tr_x1, tr_y0 + tr_h, tr_h as f32 * 0.5, Some(BORDER_CARD), None);
                let frac = fraction.clamp(0.0, 1.0);
                let fill_x = tr_x0 + ((tr_x1.saturating_sub(tr_x0)) as f32 * frac).round() as u32;
                if fill_x > tr_x0 + 1 {
                    c.rounded_rect(
                        tr_x0,
                        tr_y0,
                        fill_x,
                        tr_y0 + tr_h,
                        tr_h as f32 * 0.5,
                        Some(if row.env_locked { FG_DIM } else { HOT }),
                        None,
                    );
                }
                c.fill_circle(fill_x as f32, row_mid_y as f32, pf(7.5), BG_ROW_SEL);
                c.fill_circle(
                    fill_x as f32,
                    row_mid_y as f32,
                    pf(6.0),
                    if row.env_locked { FG_MUTED } else { FG_BRIGHT },
                );
                slider_track = Some(RectPx {
                    x0: tr_x0.saturating_sub(px(6.0)),
                    y0: ry0 + px(4.0),
                    x1: tr_x1 + px(6.0),
                    y1: ry1.saturating_sub(px(4.0)),
                });
            }
            MenuControl::Stepper { text, editing } => {
                let arrow_w = px(28.0);
                let left_x0 = ctrl_x0 + px(12.0);
                let left_x1 = left_x0 + arrow_w;
                let right_x1 = ctrl_x1;
                let right_x0 = right_x1.saturating_sub(arrow_w);
                let arrow_col = if row.env_locked {
                    FG_DIM
                } else if *editing || selected {
                    FG_TEXT
                } else {
                    FG_MUTED
                };
                if !row.env_locked {
                    c.chevron((left_x0 + left_x1) as f32 * 0.5, row_mid_y as f32, pf(6.0), false, pf(1.5), arrow_col);
                    c.chevron((right_x0 + right_x1) as f32 * 0.5, row_mid_y as f32, pf(6.0), true, pf(1.5), arrow_col);
                    prev_rect = Some(RectPx { x0: left_x0, y0: ry0, x1: left_x1 + px(4.0), y1: ry1 });
                    next_rect = Some(RectPx { x0: right_x0.saturating_sub(px(4.0)), y0: ry0, x1: right_x1, y1: ry1 });
                }
                let val_col = if row.env_locked {
                    FG_DIM
                } else if *editing || selected {
                    FG_BRIGHT
                } else {
                    FG_TEXT
                };
                c.text_centered_in(left_x1, right_x0, row_mid_y, text, val_fs, *editing || selected, val_col);
            }
            MenuControl::Action { text, listening } => {
                let btn_w = px(170.0);
                let bx1 = ctrl_x1;
                let bx0 = bx1.saturating_sub(btn_w);
                let bh = px(28.0);
                let by0 = row_mid_y.saturating_sub(bh / 2);
                c.rounded_rect(
                    bx0,
                    by0,
                    bx1,
                    by0 + bh,
                    pf(6.5),
                    Some(if *listening { RESTART_BG } else { BG_KEYCAP }),
                    Some(if *listening { RESTART_BORDER } else { BORDER_CARD }),
                );
                c.text_centered_in(
                    bx0,
                    bx1,
                    row_mid_y,
                    text,
                    px(13.5),
                    *listening,
                    if *listening { RESTART_FG } else { FG_BRIGHT },
                );
            }
        }

        row_rects.push(RowHitRect {
            idx: global_idx,
            rect: RectPx { x0: list_x0, y0: ry0, x1: list_x1, y1: ry1 },
            prev_rect,
            next_rect,
            slider_track,
        });
    }

    // Razor-thin rounded scrollbar on right edge of list pane
    if view.total_rows > view.rows.len() && view.rows.len() > 0 {
        let track_y0 = list_y0 + px(4.0);
        let track_y1 = list_y1.saturating_sub(px(4.0));
        let track_h = track_y1.saturating_sub(track_y0).max(1);
        c.rounded_rect(
            scrollbar_x,
            track_y0,
            scrollbar_x + scrollbar_w,
            track_y1,
            scrollbar_w as f32 * 0.5,
            Some(BG_TRAY),
            None,
        );
        let thumb_h = ((track_h as f32) * (view.rows.len() as f32 / view.total_rows as f32))
            .round()
            .max(px(28.0) as f32) as u32;
        let max_top = view.total_rows.saturating_sub(view.rows.len()).max(1);
        let frac = (view.scroll_top.min(max_top) as f32) / max_top as f32;
        let thumb_y0 = track_y0 + ((track_h.saturating_sub(thumb_h)) as f32 * frac).round() as u32;
        c.rounded_rect(
            scrollbar_x,
            thumb_y0,
            scrollbar_x + scrollbar_w,
            (thumb_y0 + thumb_h).min(track_y1),
            scrollbar_w as f32 * 0.5,
            Some(BORDER_TOP_SPEC),
            None,
        );
    }

    // -----------------------------------------------------------------------
    // 5. Right Inspector Pane (title + description + status pill + custom card)
    // -----------------------------------------------------------------------
    let insp_pad = px(26.0);
    let insp_x0 = split_x + insp_pad;
    let insp_x1 = w.saturating_sub(insp_pad);
    let insp_w = insp_x1.saturating_sub(insp_x0);
    let mut iy = body_top + px(24.0);

    // Selected option / hovered preset title
    let ititle_fs = px(23.0);
    for line in wrap_px(&view.inspector.title, insp_w, ititle_fs, true).into_iter().take(2) {
        let (_, th) = font::measure_smooth_text(&line, ititle_fs, true);
        c.text(insp_x0, iy, insp_x1, &line, ititle_fs, true, FG_BRIGHT);
        iy += th + px(4.0);
    }
    iy += px(8.0);

    // Clean wrapped description
    let idesc_fs = px(15.5);
    for line in wrap_px(&view.inspector.description, insp_w, idesc_fs, false).into_iter().take(6) {
        let (_, lh) = font::measure_smooth_text(&line, idesc_fs, false);
        c.text(insp_x0, iy, insp_x1, &line, idesc_fs, false, FG_MUTED);
        iy += lh + px(5.0);
    }
    iy += px(14.0);

    // Status pill (`● Применяется сразу` / `● Требуется перезапуск` / `● Переменная среды`)
    if !view.inspector.status_text.is_empty() {
        let (p_bg, p_border, p_fg) = match view.inspector.status_tone {
            StatusTone::Live => (LIVE_BG, LIVE_BORDER, LIVE_FG),
            StatusTone::Restart => (RESTART_BG, RESTART_BORDER, RESTART_FG),
            StatusTone::Fixed => (FIXED_BG, FIXED_BORDER, FIXED_FG),
        };
        let pill_fs = px(13.0);
        let (tw, th) = font::measure_smooth_text(&view.inspector.status_text, pill_fs, false);
        let pill_h = px(28.0);
        let pill_w = (tw + px(34.0)).min(insp_w);
        c.rounded_rect(insp_x0, iy, insp_x0 + pill_w, iy + pill_h, pill_h as f32 * 0.5, Some(p_bg), Some(p_border));
        c.fill_circle((insp_x0 + px(13.0)) as f32, (iy + pill_h / 2) as f32, pf(3.3), p_fg);
        c.text(
            insp_x0 + px(23.0),
            iy + pill_h.saturating_sub(th) / 2,
            insp_x0 + pill_w.saturating_sub(px(8.0)),
            &view.inspector.status_text,
            pill_fs,
            false,
            p_fg,
        );
        iy += pill_h + px(16.0);
    }

    // Optional live feedback note
    if let Some(note) = &view.inspector.note {
        let note_fs = px(13.0);
        for line in wrap_px(note, insp_w, note_fs, false).into_iter().take(3) {
            let (_, lh) = font::measure_smooth_text(&line, note_fs, false);
            c.text(insp_x0, iy, insp_x1, &line, note_fs, false, FG_TEXT);
            iy += lh + px(4.0);
        }
    }

    // Anchored bottom custom-profile card
    let card_h = px(72.0);
    let card_y1 = body_bottom.saturating_sub(px(22.0));
    let card_y0 = card_y1.saturating_sub(card_h);
    let show_card = card_y0 > iy + px(8.0) && !view.inspector.custom_title.is_empty();
    if show_card {
        c.rounded_rect(insp_x0, card_y0, insp_x1, card_y1, pf(16.0), Some(BG_CARD), Some(BORDER_CARD));
        let cp = px(14.0);
        let cfs = px(13.0);
        let (_, lh) = font::measure_smooth_text(&view.inspector.custom_title, cfs, false);
        c.text(insp_x0 + cp, card_y0 + px(14.0), insp_x1 - cp, &view.inspector.custom_title, cfs, false, FG_MUTED);
        c.text(
            insp_x0 + cp,
            card_y0 + px(14.0) + lh + px(6.0),
            insp_x1 - cp,
            &view.inspector.custom_subtitle,
            cfs,
            true,
            FG_TEXT,
        );
    }

    let layout = MenuHitLayout {
        out_w,
        out_h,
        panel_x: 0,
        panel_y: 0,
        panel_w: w,
        panel_h: h,
        close_rect,
        tab_rects,
        preset_rects,
        row_rects,
    };

    (Picture { width: w, height: h, pixels: c.pixels }, layout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sunset_renders_and_hit_tests_all_regions() {
        let view = MenuView {
            tabs: vec!["Графика".into(), "Дополнительно".into(), "Управление".into()],
            active_tab: 0,
            hovered_tab: None,
            close_hovered: false,
            presets: vec![
                PresetPill { label: "Макс. FPS".into(), active: false, hovered: false, dot: false, special: false },
                PresetPill { label: "Оч. низкий".into(), active: false, hovered: false, dot: false, special: false },
                PresetPill { label: "Низкий".into(), active: false, hovered: false, dot: false, special: false },
                PresetPill { label: "Средний".into(), active: false, hovered: false, dot: false, special: false },
                PresetPill { label: "Высокий".into(), active: false, hovered: false, dot: false, special: false },
                PresetPill { label: "Ультра".into(), active: false, hovered: false, dot: false, special: false },
                PresetPill { label: "Красивый Low".into(), active: false, hovered: false, dot: false, special: true },
                PresetPill { label: "Xeon + 1070 Ti".into(), active: false, hovered: false, dot: false, special: true },
                PresetPill { label: "Свои настройки".into(), active: true, hovered: false, dot: true, special: true },
            ],
            rows: vec![
                MenuRow {
                    label: "Режим апскейлера".into(),
                    restart_dot: false,
                    env_locked: false,
                    control: MenuControl::Stepper { text: "Баланс".into(), editing: false },
                },
                MenuRow {
                    label: "Резкость апскейлера".into(),
                    restart_dot: false,
                    env_locked: false,
                    control: MenuControl::Slider { fraction: 0.2, text: "0.2".into() },
                },
                MenuRow {
                    label: "Глубина резкости".into(),
                    restart_dot: true,
                    env_locked: false,
                    control: MenuControl::Toggle { on: false, label: "Выкл.".into() },
                },
            ],
            scroll_top: 0,
            total_rows: 20,
            selected_row: 0,
            hovered_row: Some(1),
            inspector: MenuInspector {
                title: "Режим апскейлера".into(),
                description: "Определяет баланс между качеством изображения и частотой кадров.".into(),
                status_text: "Применяется сразу".into(),
                status_tone: StatusTone::Live,
                note: None,
                custom_title: "Профиль «Свои настройки» сохранён".into(),
                custom_subtitle: "отдельно в settings-custom.ini".into(),
            },
            footer_hints: vec![
                ("ЛКМ / ПКМ".into(), "Изменить".into()),
                ("Колесо".into(), "Прокрутка".into()),
                ("Esc / F10".into(), "Закрыть".into()),
            ],
        };

        let (pic, layout) = raster_menu(&view, 1920, 1080);
        assert!(pic.width > 900 && pic.height > 500);
        assert_eq!(layout.tab_rects.len(), 3);
        assert_eq!(layout.preset_rects.len(), 9);
        assert_eq!(layout.row_rects.len(), 3);

        let px = (1920 - pic.width) / 2;
        let py = (1080 - pic.height) / 2;
        let close_r = layout.close_rect;
        let tab1_r = layout.tab_rects[1].1;
        let preset8_r = layout.preset_rects[8].1;
        let slider_r = layout.row_rects[1].slider_track.unwrap();
        let prev_r = layout.row_rects[0].prev_rect.unwrap();
        let next_r = layout.row_rects[0].next_rect.unwrap();
        set_hit_placement(layout, 1920, 1080, px, py);

        let norm = |lx: u32, ly: u32| -> (f32, f32) {
            ((px + lx) as f32 / 1920.0, (py + ly) as f32 / 1080.0)
        };
        assert_eq!(menu_hit(0.01, 0.01), Some(MenuHit::Outside));
        assert_eq!(menu_hit(norm((close_r.x0 + close_r.x1) / 2, (close_r.y0 + close_r.y1) / 2).0, norm((close_r.x0 + close_r.x1) / 2, (close_r.y0 + close_r.y1) / 2).1), Some(MenuHit::Close));
        assert_eq!(menu_hit(norm((tab1_r.x0 + tab1_r.x1) / 2, (tab1_r.y0 + tab1_r.y1) / 2).0, norm((tab1_r.x0 + tab1_r.x1) / 2, (tab1_r.y0 + tab1_r.y1) / 2).1), Some(MenuHit::Tab(1)));
        assert_eq!(menu_hit(norm((preset8_r.x0 + preset8_r.x1) / 2, (preset8_r.y0 + preset8_r.y1) / 2).0, norm((preset8_r.x0 + preset8_r.x1) / 2, (preset8_r.y0 + preset8_r.y1) / 2).1), Some(MenuHit::Preset(8)));
        assert_eq!(menu_hit(norm((prev_r.x0 + prev_r.x1) / 2, (prev_r.y0 + prev_r.y1) / 2).0, norm((prev_r.x0 + prev_r.x1) / 2, (prev_r.y0 + prev_r.y1) / 2).1), Some(MenuHit::Row { idx: 0, zone: RowZone::StepPrev }));
        assert_eq!(menu_hit(norm((next_r.x0 + next_r.x1) / 2, (next_r.y0 + next_r.y1) / 2).0, norm((next_r.x0 + next_r.x1) / 2, (next_r.y0 + next_r.y1) / 2).1), Some(MenuHit::Row { idx: 0, zone: RowZone::StepNext }));
        let sm = norm((slider_r.x0 + slider_r.x1) / 2, (slider_r.y0 + slider_r.y1) / 2);
        match menu_hit(sm.0, sm.1) {
            Some(MenuHit::Row { idx: 1, zone: RowZone::Slider(f) }) => assert!((f - 0.5).abs() < 0.08),
            other => panic!("expected slider hit, got {other:?}"),
        }
        clear_hit_layout();
    }
}

//! Live raster shadow-map policy for the title's known depth atlases.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::D3D12_VIEWPORT;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Mode {
    All = 0,
    Near = 1,
    Off = 2,
    Close = 3,
    /// Hybrid 28: full-distance shadows with staggered temporal cascade/local-atlas caching
    /// (cascade 0 every frame; cascade 1 every 2nd; cascades 2-3 every 4th; 1536x1536 every 2nd;
    /// ClearDepthStencilView matched 1:1 on the exact same `list.frame_id()` so depth never blanks).
    Temporal = 4,
}

static MODE: AtomicU8 = AtomicU8::new(Mode::All as u8);
static LIVE_OVERRIDE: AtomicBool = AtomicBool::new(false);

/// Opt-in env var (`LARP_SHADOW_TEMPORAL=1`): upgrades `Mode::All` to `Mode::Temporal`
/// automatically (still respects explicit F10 `Near` / `Close` / `Off` choices).
pub(crate) fn temporal_env_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("LARP_SHADOW_TEMPORAL")
            .ok()
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true"))
    })
}

/// Minimum warm-up frames a newly created shadow atlas must fully render before
/// temporal caching begins skipping cached cascades/slices.
const TEMPORAL_WARMUP_FRAMES: u64 = 16;

/// Returns true when `tex_ptr` has warmed up past `TEMPORAL_WARMUP_FRAMES` so its
/// depth slices already hold valid geometry from prior frames.
pub(crate) fn temporal_texture_warmed(tex_ptr: usize, frame: u64) -> bool {
    if frame < TEMPORAL_WARMUP_FRAMES || tex_ptr == 0 {
        return false;
    }
    static FIRST_SEEN: OnceLock<Mutex<HashMap<usize, u64>>> = OnceLock::new();
    let map = FIRST_SEEN.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    if guard.len() > 256 {
        guard.retain(|_, &mut first| frame.saturating_sub(first) < 600);
    }
    let first = *guard.entry(tex_ptr).or_insert(frame);
    frame >= first.saturating_add(TEMPORAL_WARMUP_FRAMES)
}

/// Deterministic staggered update schedule for sun shadow cascades (`frame` = list's `frame_id`).
#[inline]
pub(crate) fn temporal_cascade_skips(frame: u64, cascade: u32) -> bool {
    if frame < TEMPORAL_WARMUP_FRAMES {
        return false;
    }
    match cascade {
        0 => false,
        1 => (frame & 1) != 0,
        2 => (frame & 3) != 1,
        _ => (frame & 3) != 3,
    }
}

/// Deterministic 1/2-rate update schedule for the 1536x1536 local-light shadow atlas.
#[inline]
pub(crate) fn temporal_local_1536_skips(frame: u64) -> bool {
    frame >= TEMPORAL_WARMUP_FRAMES && (frame & 1) == 0
}

#[derive(Debug, PartialEq)]
pub(crate) enum ClearAction {
    /// Execute original `ClearDepthStencilView` unchanged.
    Normal,
    /// Skip `ClearDepthStencilView` completely (preserved slice/atlas from prior frame).
    Skip,
    /// Clear only the listed cascade rectangles (preserving cached cascades in a 2D atlas).
    Partial { rects: [RECT; 4], len: usize },
}

/// Matched `ClearDepthStencilView` decision for `Mode::Temporal` (uses the exact same
/// `frame` and texture dimensions as `temporal_skips_draw` so clear and draw never diverge).
pub(crate) fn temporal_clear_action(
    tex_ptr: usize,
    (width, height, array_size, first_slice): (u32, u32, u32, u32),
    rects: Option<&[RECT]>,
    frame: u64,
) -> ClearAction {
    if Mode::effective() != Mode::Temporal || !temporal_texture_warmed(tex_ptr, frame) {
        return ClearAction::Normal;
    }
    // Case 1: 1536x1536 local-light shadow atlas (full clear).
    if width == 1536 && height == 1536 && array_size <= 1 && rects.is_none() {
        return if temporal_local_1536_skips(frame) {
            ClearAction::Skip
        } else {
            ClearAction::Normal
        };
    }
    // Case 2: Array-sliced sun cascade atlas (e.g. 256x256x3, 768x768x3, 512x512x4).
    if (3..=4).contains(&array_size) && width == height && (256..=2048).contains(&width) {
        if first_slice >= 1 && temporal_cascade_skips(frame, first_slice) {
            return ClearAction::Skip;
        }
        return ClearAction::Normal;
    }
    // Case 3: Single-slice 2D vertical 1x4 sun cascade atlas (e.g. 256x1024, 512x2048, 1024x4096).
    if array_size <= 1 && height == width.saturating_mul(4) && (256..=2048).contains(&width) {
        let tile = width;
        if let Some(rs) = rects {
            if rs.len() == 1 {
                let r = rs[0];
                let rw = (r.right - r.left).max(0) as u32;
                let rh = (r.bottom - r.top).max(0) as u32;
                if rw == tile && rh == tile && r.left == 0 && r.top >= 0 && (r.top as u32).is_multiple_of(tile) {
                    let c = (r.top as u32) / tile;
                    if c < 4 && temporal_cascade_skips(frame, c) {
                        return ClearAction::Skip;
                    }
                }
            }
            return ClearAction::Normal;
        }
        // Full-atlas clear: emit explicit pRects for ONLY the cascades updating this frame.
        let mut out = [RECT::default(); 4];
        let mut len = 0usize;
        for c in 0..4u32 {
            if !temporal_cascade_skips(frame, c) {
                let top = (c * tile) as i32;
                out[len] = RECT {
                    left: 0,
                    top,
                    right: tile as i32,
                    bottom: top + tile as i32,
                };
                len += 1;
            }
        }
        return if len == 4 {
            ClearAction::Normal
        } else if len == 0 {
            ClearAction::Skip
        } else {
            ClearAction::Partial { rects: out, len }
        };
    }
    ClearAction::Normal
}

/// Matched draw-skip predicate for `Mode::Temporal` (identical criteria to `temporal_clear_action`).
pub(crate) fn temporal_skips_draw(
    tex_ptr: usize,
    (width, height, array_size, first_slice): (u32, u32, u32, u32),
    tile: u32,
    cascade_idx: u32,
    frame: u64,
) -> bool {
    if !temporal_texture_warmed(tex_ptr, frame) {
        return false;
    }
    if width == 1536 && height == 1536 && array_size <= 1 {
        return temporal_local_1536_skips(frame);
    }
    if (3..=4).contains(&array_size) && width == height && (256..=2048).contains(&width) && tile == width {
        return first_slice >= 1 && temporal_cascade_skips(frame, first_slice);
    }
    if array_size <= 1 && height == width.saturating_mul(4) && (256..=2048).contains(&width) && tile == width {
        return cascade_idx < 4 && temporal_cascade_skips(frame, cascade_idx);
    }
    false
}

pub fn set(mode: Mode) {
    MODE.store(mode as u8, Ordering::Relaxed);
}

/// Called when the user changes `Shadow rendering` live in the F10 menu,
/// overriding any startup `LARP_SKIP_SHADOW_MESH` env var without restarting.
pub fn set_live(mode: Mode) {
    MODE.store(mode as u8, Ordering::Relaxed);
    LIVE_OVERRIDE.store(true, Ordering::Release);
}

pub(crate) fn live_override() -> Option<Mode> {
    LIVE_OVERRIDE.load(Ordering::Acquire).then(Mode::current)
}

fn log_atlas_once(width: u32, height: u32, array_size: u32, slice: u32, tile: u32, mode: Mode, skipped: bool) {
    static SEEN: OnceLock<Mutex<HashSet<(u32, u32, u32, u32, u8, bool)>>> = OnceLock::new();
    let seen = SEEN.get_or_init(|| Mutex::new(HashSet::new()));
    if let Ok(mut guard) = seen.lock()
        && guard.len() < 48
        && guard.insert((width, height, array_size, tile, mode as u8, skipped))
    {
        tracing::info!(
            "shadow_rendering: target {}x{} array={} slice={} tile={} mode={} skipped={}",
            width,
            height,
            array_size,
            slice,
            tile,
            match mode {
                Mode::All => "all",
                Mode::Near => "near",
                Mode::Close => "close",
                Mode::Off => "off",
                Mode::Temporal => "temporal",
            },
            skipped,
        );
    }
}

/// True when `(width, height, array_size)` with square `tile` is a sun cascade
/// shadow atlas (handles both stock Series S/X sizes and `sun_shadow_tile_cap`
/// such as `512` -> `512x512x4`, `256x256x4`, `512x2048`, `1024x1024` 2x2).
pub(crate) fn is_sun_cascade_atlas(width: u32, height: u32, array_size: u32, tile: u32) -> bool {
    if tile == 0 {
        return false;
    }
    // 3- or 4-slice Texture2DArray (excludes 6-slice local-light cube maps).
    let array_4 = (3..=4).contains(&array_size)
        && width == height
        && (256..=2048).contains(&width)
        && tile == width;
    // Vertical 1x4 cascade atlas (256x1024, 512x2048, 768x3072, 1024x4096, 1280x5120...).
    let vertical_1x4 = array_size <= 1
        && height == width.saturating_mul(4)
        && (256..=2048).contains(&width)
        && tile == width;
    // 2x2 square cascade atlas (e.g. 512x512 with 256px tiles, 1024x1024 with 512px tiles).
    let grid_2x2 = array_size <= 1
        && width == height
        && tile.saturating_mul(2) == width
        && (256..=1024).contains(&tile);
    // Legacy explicit Series S/X sizes (keeps compatibility with callers passing array_size=0/1).
    let known = matches!(
        (width, height),
        (256, 256)
            | (512, 512)
            | (768, 768)
            | (256, 1024)
            | (512, 2048)
            | (768, 3072)
            | (1024, 4096)
            | (1280, 5120)
    ) && (array_size <= 4);
    array_4 || vertical_1x4 || grid_2x2 || known
}

impl Mode {
    pub(crate) fn current() -> Self {
        match MODE.load(Ordering::Relaxed) {
            1 => Self::Near,
            2 => Self::Off,
            3 => Self::Close,
            4 => Self::Temporal,
            _ => Self::All,
        }
    }

    /// Effective mode honoring `LARP_SHADOW_TEMPORAL=1` when `current()` is `Mode::All`.
    pub(crate) fn effective() -> Self {
        match Self::current() {
            Self::All if temporal_env_on() => Self::Temporal,
            other => other,
        }
    }

    pub(crate) fn skips_at(
        self,
        tex_ptr: usize,
        dims @ (width, height, array_size, slice): (u32, u32, u32, u32),
        viewports: &[D3D12_VIEWPORT],
        frame: u64,
    ) -> bool {
        if self == Self::Temporal {
            if viewports.is_empty() {
                return false;
            }
            let first_tile = viewports[0].Width;
            let tile_u32 = if first_tile > 0.0 && (first_tile - viewports[0].Height).abs() < 0.5 {
                first_tile.round() as u32
            } else {
                0
            };
            if tile_u32 == 0 {
                return false;
            }
            let vp = viewports[0];
            let cols = ((width as f32 / vp.Width).round() as u32).max(1);
            let col = (vp.TopLeftX / vp.Width).round().max(0.0) as u32;
            let row = (vp.TopLeftY / vp.Height).round().max(0.0) as u32;
            let cascade = if slice > 0 { slice } else { row.saturating_mul(cols).saturating_add(col) };
            let skipped = temporal_skips_draw(tex_ptr, dims, tile_u32, cascade, frame);
            log_atlas_once(width, height, array_size, slice, tile_u32, self, skipped);
            return skipped;
        }
        self.skips(dims, viewports)
    }

    pub(crate) fn skips(
        self,
        (width, height, array_size, slice): (u32, u32, u32, u32),
        viewports: &[D3D12_VIEWPORT],
    ) -> bool {
        if self == Self::All || viewports.is_empty() {
            return false;
        }
        let first_tile = viewports[0].Width;
        let tile_u32 = if first_tile > 0.0 && (first_tile - viewports[0].Height).abs() < 0.5 {
            first_tile.round() as u32
        } else {
            0
        };
        let cascades = is_sun_cascade_atlas(width, height, array_size, tile_u32);
        let skip_1536 = self == Self::Close && (width, height) == (1536, 1536);
        let local_shadow = self == Self::Off
            && tile_u32 > 0
            && ((width, height) == (1536, 1536)
                || (width == height && (256..=2048).contains(&width) && array_size >= 4)
                || (width == height && (512..=4096).contains(&width) && tile_u32 <= width));
        if !(cascades || local_shadow || skip_1536) {
            return false;
        }
        let skipped = viewports.iter().all(|vp| {
            let tile = vp.Width;
            if !(tile > 0.0
                && tile == vp.Height
                && vp.TopLeftX >= 0.0
                && vp.TopLeftY >= 0.0
                && vp.TopLeftX + tile <= width as f32
                && vp.TopLeftY + tile <= height as f32)
            {
                return false;
            }
            if self == Self::Off || skip_1536 {
                return true;
            }
            let columns = ((width as f32 / tile).round() as u32).max(1);
            let column = (vp.TopLeftX / tile).round() as u32;
            let row = (vp.TopLeftY / tile).round() as u32;
            let cascade = if slice > 0 { slice } else { row.saturating_mul(columns).saturating_add(column) };
            let keep = if self == Self::Close { 1 } else { 2 };
            cascade >= keep
        });
        log_atlas_once(width, height, array_size, slice, tile_u32, self, skipped);
        skipped
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shadow_modes_preserve_near_cascades_and_unknown_depth_targets() {
        let top = D3D12_VIEWPORT { Width: 512.0, Height: 512.0, ..Default::default() };
        let far = D3D12_VIEWPORT { TopLeftY: 1024.0, ..top };
        let array = D3D12_VIEWPORT { Width: 768.0, Height: 768.0, ..top };
        let tile512 = D3D12_VIEWPORT { Width: 512.0, Height: 512.0, ..Default::default() };
        let grid_c2 = D3D12_VIEWPORT { TopLeftX: 0.0, TopLeftY: 512.0, ..tile512 };

        assert!(!Mode::Near.skips((512, 2048, 1, 0), &[top]));
        assert!(Mode::Near.skips((512, 2048, 1, 0), &[far]));
        assert!(!Mode::Near.skips((512, 2048, 1, 0), &[top, far]));
        assert!(!Mode::Near.skips((768, 768, 4, 1), &[array]));
        assert!(Mode::Near.skips((768, 768, 4, 2), &[array]));
        // sun_shadow_tile_cap = 512 -> 512x512x4 and 1024x1024 2x2
        assert!(!Mode::Near.skips((512, 512, 4, 0), &[tile512]));
        assert!(!Mode::Near.skips((512, 512, 4, 1), &[tile512]));
        assert!(Mode::Near.skips((512, 512, 4, 2), &[tile512]));
        assert!(Mode::Near.skips((512, 512, 4, 3), &[tile512]));
        assert!(!Mode::Near.skips((1024, 1024, 1, 0), &[tile512]));
        assert!(Mode::Near.skips((1024, 1024, 1, 0), &[grid_c2]));
        // Local 6-face cube maps are untouched by Mode::Near
        assert!(!Mode::Near.skips((512, 512, 6, 2), &[tile512]));
        // Mode::Off disables all shadow atlases including 512x512x4 and 1536x1536
        assert!(Mode::Off.skips((512, 512, 4, 0), &[tile512]));
        assert!(Mode::Off.skips((512, 2048, 1, 0), &[top]));
        assert!(Mode::Off.skips((1536, 1536, 1, 0), &[array]));
        assert!(Mode::Off.skips((512, 512, 6, 2), &[tile512]));
        assert!(!Mode::Off.skips((1920, 1080, 1, 0), &[top]));
        assert!(!Mode::Off.skips((512, 2048, 1, 0), &[]));
        assert!(!Mode::All.skips((512, 2048, 1, 0), &[far]));
        // Mode::Close keeps only cascade 0 and skips 1536x1536 (same as LARP_SKIP_SHADOW_MESH=pascal)
        assert!(!Mode::Close.skips((512, 512, 4, 0), &[tile512]));
        assert!(Mode::Close.skips((512, 512, 4, 1), &[tile512]));
        assert!(Mode::Close.skips((1536, 1536, 1, 0), &[array]));
        assert!(!Mode::Close.skips((512, 512, 6, 2), &[tile512]));
    }

    #[test]
    fn temporal_clear_and_draw_decisions_always_match() {
        let tex = 0x1234_5678usize;
        // First 16 frames after first sight are warmup: never skip.
        for f in 16..32u64 {
            assert!(!temporal_texture_warmed(tex, f));
        }
        // After warmup: cascade 0 NEVER skips; cascade 1 skips on odd frames;
        // cascade 2 updates on frame % 4 == 1; cascade 3 updates on frame % 4 == 3.
        for f in 32..40u64 {
            assert!(!temporal_cascade_skips(f, 0));
            assert_eq!(temporal_cascade_skips(f, 1), (f & 1) != 0);
            assert_eq!(temporal_cascade_skips(f, 2), (f & 3) != 1);
            assert_eq!(temporal_cascade_skips(f, 3), (f & 3) != 3);
            assert_eq!(temporal_local_1536_skips(f), (f & 1) == 0);
            // Array-sliced 768x768x3: clear and draw agree on every slice.
            for slice in 0..3u32 {
                let draw_skip = temporal_skips_draw(tex, (768, 768, 3, slice), 768, slice, f);
                assert_eq!(draw_skip, slice >= 1 && temporal_cascade_skips(f, slice));
            }
        }
        // Vertical 1x4 atlas (512x2048): full clear becomes Partial covering ONLY non-skipped cascades!
        set(Mode::Temporal);
        let action = temporal_clear_action(tex, (512, 2048, 1, 0), None, 32); // f=32: c0 + c1 active, c2 + c3 skipped
        match action {
            ClearAction::Partial { rects, len } => {
                assert_eq!(len, 2);
                assert_eq!((rects[0].top, rects[0].bottom), (0, 512));
                assert_eq!((rects[1].top, rects[1].bottom), (512, 1024));
            }
            other => panic!("expected Partial clear for c0+c1, got {other:?}"),
        }
        set(Mode::All);
    }
}

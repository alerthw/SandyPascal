//! The size of the window's buffers where the title's picture is larger than
//! the window.
//!
//! The buffers have the picture's size, and the desktop scales them to the
//! window. It reads the four texels around each pixel's center. A picture of
//! 1.2 texels a pixel loses with that: some texels count for more than others,
//! which ones changes as the picture moves, and fine detail far away flickers.
//! Rendering above the screen's resolution is asked for to be rid of exactly
//! that. So the buffers take the window's size where the picture is larger, and
//! the layer scales the picture itself (`crate::planes`, `shrunk`), generated
//! frames too. `LARP_FIT_WINDOW=0` leaves it to the desktop.
//!
//! On stills moved by parts of a pixel (1664x936 to 1366x768) the picture
//! changes by a third less from frame to frame than with the desktop's
//! scaling, and is a little sharper.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

/// The presents a window has to keep a size for before the buffers take it:
/// making them again waits for the card, and a window that is dragged has
/// another size with each.
const STEADY: u32 = 30;
/// The most texels a pixel is made of along each axis (`planes::Layer::Scene`).
pub(crate) const MOST: f64 = 2.0;
/// A window smaller than this is not one that is looked at (minimized: 0x0).
const LEAST: u32 = 64;

/// The layer could not draw a scaled picture: the desktop does it.
static FAILED: AtomicBool = AtomicBool::new(false);

pub(crate) fn failed() {
    FAILED.store(true, Ordering::Relaxed);
}

pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| asked(std::env::var("LARP_FIT_WINDOW").ok().as_deref())) && !FAILED.load(Ordering::Relaxed)
}

fn asked(set: Option<&str>) -> bool {
    !set.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false"))
}

/// Whether the layer scales `picture` to a window of `window`: smaller, by no
/// more than [`MOST`], and of its shape but for a few rows or columns.
fn fits(picture: [u32; 2], window: [u32; 2]) -> bool {
    let of = |k: usize| f64::from(picture[k]) / f64::from(window[k].max(1));
    window != picture
        && window.iter().all(|&n| n >= LEAST)
        && window[0] <= picture[0]
        && window[1] <= picture[1]
        && of(0) <= MOST
        && of(1) <= MOST
        && (of(0) / of(1) - 1.0).abs() <= 0.02
}

/// What the buffers' size is decided from, with each present.
#[derive(Default)]
pub(crate) struct Fit {
    /// The window's size at the last present, and for how many it has been so.
    window: [u32; 2],
    presents: u32,
}

impl Fit {
    /// The size the buffers are to have for `picture` in a window of `window`
    /// (its client area; none: not known), which have `now`.
    pub(crate) fn size(&mut self, picture: [u32; 2], window: Option<[u32; 2]>, now: [u32; 2]) -> [u32; 2] {
        let kept = if fits(picture, now) { now } else { picture };
        let Some(window) = window else { return picture };
        // Minimized: nobody sees it, and it comes back.
        if window.iter().any(|&n| n < LEAST) {
            return kept;
        }
        if self.window != window {
            (self.window, self.presents) = (window, 0);
        }
        self.presents = self.presents.saturating_add(1);
        if !fits(picture, window) {
            picture
        } else if self.presents > STEADY {
            window
        } else {
            kept
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PICTURE: [u32; 2] = [1664, 936];
    const WINDOW: [u32; 2] = [1366, 768];

    #[test]
    fn a_larger_picture_is_scaled_and_no_other() {
        assert!(fits(PICTURE, WINDOW));
        // A row short, to stay in the desktop's composition.
        assert!(fits(PICTURE, [1366, 767]));
        assert!(fits([3840, 2160], [1920, 1080]));
        for window in [PICTURE, [1920, 1080], [1366, 1080], [1664, 768], [1366, 600], [800, 450], [0, 0]] {
            assert!(!fits(PICTURE, window), "{window:?}");
        }
    }

    #[test]
    fn the_buffers_take_the_windows_size_once_it_stays() {
        let mut fit = Fit::default();
        let mut now = PICTURE;
        for _ in 0..STEADY {
            now = fit.size(PICTURE, Some(WINDOW), now);
            assert_eq!(now, PICTURE);
        }
        now = fit.size(PICTURE, Some(WINDOW), now);
        assert_eq!(now, WINDOW);
        // Dragged: as they are until it stays; minimized: as they are.
        for step in 1..20 {
            let window = [WINDOW[0] - 16 * step, WINDOW[1] - 9 * step];
            now = fit.size(PICTURE, Some(window), now);
            assert_eq!(now, WINDOW);
        }
        now = fit.size(PICTURE, Some([0, 0]), now);
        assert_eq!(now, WINDOW);
        // Larger than the picture, or not known: the desktop's again, at once.
        assert_eq!(fit.size(PICTURE, Some([1920, 1080]), now), PICTURE);
        assert_eq!(fit.size(PICTURE, None, now), PICTURE);
        // A smaller picture has no use for buffers of the old size.
        assert_eq!(fit.size([1280, 720], Some(WINDOW), WINDOW), [1280, 720]);
    }

    #[test]
    fn it_is_on_unless_told_otherwise() {
        assert!(asked(None) && asked(Some("1")));
        assert!(!asked(Some("0")) && !asked(Some(" OFF ")));
    }
}

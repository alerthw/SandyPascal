//! BudgetVice-pv: a frame-rate target (`LARP_TARGET_FPS`).
//!
//! `LARP_TARGET_FPS=<rendered fps>` (30 is 60 with 2x frame generation)
//! steps the title's settings down a ladder, one rung at a time, while
//! the median time between the title's presents is over the target, and
//! back up while there is room to spare. Each step goes to the title the
//! way a `set.<key>=<choice>` line of `LARP_LIVE_SWITCHES` does, and a
//! step back gives the setting back to the title (`default`).
//!
//! Render scale goes down first, a step at a time to ultra performance, and
//! the quality rungs follow. A paired run on a GTX 1080 Ti at 3440x1440
//! (2026-12-30) has ultra performance upscaling alone at -5.8 ms of 45.9,
//! and the nine quality rungs together at -1.8 ms: quality first gave up
//! detail for next to nothing. The order among the quality rungs is from a
//! sweep that did not hand settings back between its steps: not to be trusted.
//! `LARP_TARGET_LADDER=<key>=<choice>;...` puts another in its place.
//!
//! `LARP_TARGET_SHOWN=<shown fps>` with `LARP_TARGET_FG=auto` (PascalVODKA's
//! launcher, frame generation "Auto") aims at the pictures shown instead:
//! the ladder starts with frame generation's own steps (3x, then 4x, from
//! the 2x it starts at), each of which lowers the rendered rate the target
//! needs, and only then turns detail down. Stepping back off a frame
//! generation step waits until the title renders fast enough for the
//! smaller multiplier with room to spare, so the two do not see-saw.
//!
//! A rung is judged only after it has settled ([`SETTLE`]) and been
//! measured for a whole window ([`WINDOW`]): steps judged sooner read the
//! walk, not the setting. Only frames of the world count ([`WORLD_DRAWS`]
//! draws or more, under [`LONGEST_US`]): menus and loading screens are not
//! what the target is for, and the title takes no settings before its
//! settings are up.

use std::sync::Mutex;
use std::sync::PoisonError;
use std::time::Duration;
use std::time::Instant;

/// The quality rungs, taken after the render-scale rungs ([`RENDER`]).
const LADDER: &[(&str, &str)] = &[
    ("lod_scale", "0.5"),
    ("draw_scale", "60%"),
    ("water_quality", "low"),
    ("world_height_shadow_quality", "0"),
    ("ped_max_texture_quality", "low"),
    ("shadow_alpha_shadow_quality", "low"),
    ("texture_streaming_quality", "low"),
    ("rt_directional_shadows", "low"),
    ("tex_lod_scale_global", "0.5"),
];

/// Render scales the target steps through before [`LADDER`], finest first;
/// only those below the scale the game starts with are taken.
const RENDER: &[(&str, f64)] = &[
    ("quality", 0.667),
    ("balanced", 0.58),
    ("performance", 0.5),
    ("ultra performance", 1.0 / 3.0),
];

/// The render-scale rungs below `scale` (`LARP_UPSCALER_SCALE`); with no
/// scale known, only the last.
fn render_rungs(scale: Option<f64>) -> Vec<(String, String)> {
    let last = RENDER.len() - 1;
    RENDER
        .iter()
        .enumerate()
        .filter(|&(i, &(_, s))| scale.map_or(i == last, |now| s < now - 0.01))
        .map(|(_, &(k, _))| ("upscaler_mode".to_owned(), k.to_owned()))
        .collect()
}

/// After a step, the time before frames count again.
const SETTLE: Duration = Duration::from_secs(10);
/// The time a rung is measured for before it is judged.
const WINDOW: Duration = Duration::from_secs(20);
/// Over the target by this share: one rung down.
const OVER: f64 = 1.03;
/// Under the target by this share: one rung back up.
const UNDER: f64 = 0.80;
/// Draws in a frame of the world; the title's menus draw tens.
const WORLD_DRAWS: u64 = 1000;
/// A longer time between presents is a load, not a frame.
const LONGEST_US: u32 = 500_000;
/// Frames that are not the world for this long are a menu or a load: the
/// window starts again. Shorter runs of them are only left out, because a
/// present can count few draws in the middle of the world.
const LOST: Duration = Duration::from_secs(1);

struct Target {
    /// The target time between presents with frame generation's starting
    /// multiplier, in microseconds.
    want_us: f64,
    /// Frame generation's multiplier at the start (1: off), when the target
    /// is for the pictures shown; `None` for a rendered target.
    shown_from: Option<u32>,
    ladder: Vec<(String, String)>,
    /// Rungs taken, from the top of the ladder.
    taken: usize,
    /// Frames count from here.
    from: Instant,
    times: Vec<u32>,
    /// The draw count at the last present.
    drawn: u64,
    /// Since when frames have not been the world.
    lost: Option<Instant>,
    /// Frames left out of the window being measured.
    skipped: usize,
    /// Whether the frame generation rungs were fitted to what the
    /// generator can show ([`fit_frame_rungs`]).
    fitted: bool,
}

static TARGET: Mutex<Option<Target>> = Mutex::new(None);
static READ: std::sync::Once = std::sync::Once::new();

fn ladder(asked: Option<&str>, scale: Option<f64>) -> Vec<(String, String)> {
    let parsed: Vec<(String, String)> = asked
        .into_iter()
        .flat_map(|s| s.split(';'))
        .filter_map(|r| {
            let (k, v) = r.split_once('=')?;
            let (k, v) = (k.trim(), v.trim());
            (!k.is_empty() && !v.is_empty()).then(|| (k.to_owned(), v.to_owned()))
        })
        .collect();
    if parsed.is_empty() {
        let mut all = render_rungs(scale);
        all.extend(LADDER.iter().map(|&(k, v)| (k.to_owned(), v.to_owned())));
        all
    } else {
        parsed
    }
}

fn fps(asked: Option<&str>) -> Option<f64> {
    let fps: f64 = asked?.trim().parse().ok()?;
    (fps.is_finite() && fps >= 5.0 && fps <= 500.0).then_some(fps)
}

/// Frame generation's multiplier for a `frame_generation` choice or
/// `LARP_FRAME_GENERATION` value: `2x` is 2, `off` is 1.
fn multiplier(choice: &str) -> Option<u32> {
    let c = choice.trim().to_ascii_lowercase();
    if c == "off" || c == "0" {
        return Some(1);
    }
    let n: u32 = c.trim_end_matches('x').parse().ok()?;
    (1..=4).contains(&n).then_some(n)
}

/// Frame generation's steps up from `from` to 4x, for the ladder's top.
fn frame_rungs(from: u32) -> Vec<(String, String)> {
    (from.max(1) + 1..=4).map(|n| ("frame_generation".to_owned(), format!("{n}x"))).collect()
}

/// Drops the frame generation rungs not yet taken that ask for more than
/// `most` (the generator's largest multiplier on this PC): a 3x asked of
/// MVFG is shown at 2x, so the rung would change nothing and the shown
/// target would be reckoned at a multiplier never shown. How many dropped.
fn fit_frame_rungs(ladder: &mut Vec<(String, String)>, taken: usize, most: u32) -> usize {
    let before = ladder.len();
    let mut i = 0;
    ladder.retain(|(k, v)| {
        let keep = i < taken || k != "frame_generation" || multiplier(v).is_none_or(|n| n <= most);
        i += 1;
        keep
    });
    before - ladder.len()
}

/// Frame generation's multiplier once the first `taken` rungs are taken.
fn multiplier_at(ladder: &[(String, String)], taken: usize, from: u32) -> u32 {
    ladder[..taken.min(ladder.len())]
        .iter()
        .rev()
        .find(|(k, _)| k == "frame_generation")
        .and_then(|(_, v)| multiplier(v))
        .unwrap_or(from)
}

impl Target {
    /// The time between the title's presents wanted once `taken` rungs are
    /// taken: with frame generation's multiplier then, for a shown target.
    fn want_at(&self, taken: usize) -> f64 {
        match self.shown_from {
            Some(from) => self.want_us * f64::from(multiplier_at(&self.ladder, taken, from)) / f64::from(from),
            None => self.want_us,
        }
    }
}

fn start(now: Instant) {
    let var = |name| std::env::var(name).ok();
    let auto = var("LARP_TARGET_FG").is_some_and(|v| v.trim().eq_ignore_ascii_case("auto"));
    let shown = fps(var("LARP_TARGET_SHOWN").as_deref());
    let rendered = fps(var("LARP_TARGET_FPS").as_deref());
    let scale = var("LARP_UPSCALER_SCALE").and_then(|s| s.trim().parse::<f64>().ok());
    let mut ladder = ladder(var("LARP_TARGET_LADDER").as_deref(), scale);
    let (want_us, shown_from) = match (shown, rendered) {
        (Some(shown), _) => {
            let from = var("LARP_FRAME_GENERATION").as_deref().and_then(multiplier).unwrap_or(1);
            if auto && from > 1 {
                let mut all = frame_rungs(from);
                all.append(&mut ladder);
                ladder = all;
            }
            tracing::info!(
                "frame-rate target: {shown} shown fps, frame generation {from}x{}, {} rungs",
                if auto && from > 1 { " and up as needed" } else { "" },
                ladder.len()
            );
            (1e6 * f64::from(from) / shown, Some(from))
        }
        (None, Some(fps)) => {
            tracing::info!("frame-rate target: {fps} rendered fps, {} rungs", ladder.len());
            (1e6 / fps, None)
        }
        (None, None) => return,
    };
    *TARGET.lock().unwrap_or_else(PoisonError::into_inner) = Some(Target {
        want_us,
        shown_from,
        ladder,
        taken: 0,
        from: now,
        times: Vec::new(),
        drawn: crate::draw::drawn(),
        lost: None,
        skipped: 0,
        fitted: false,
    });
}

/// What the judge of a window says.
#[derive(Debug, PartialEq, Eq)]
enum Step {
    Down,
    Up,
    Stay,
}

/// `want_us` is the time wanted now, `back_us` the one wanted after a step
/// back: longer than `want_us` only off a frame generation step.
fn judge(median_us: f64, want_us: f64, back_us: f64, taken: usize, rungs: usize) -> Step {
    if median_us > want_us * OVER && taken < rungs {
        Step::Down
    } else if taken > 0 && median_us < back_us * UNDER {
        Step::Up
    } else {
        Step::Stay
    }
}

/// Stepping back off rung `i`: the rung before it of the same setting, or the
/// game's own value if there is none.
fn back(ladder: &[(String, String)], i: usize) -> (String, String) {
    let key = &ladder[i].0;
    let before = ladder[..i].iter().rev().find(|(k, _)| k == key);
    (key.clone(), before.map_or_else(|| "default".to_owned(), |(_, v)| v.clone()))
}

fn lost_too_long(since: Instant, now: Instant) -> bool {
    now.saturating_duration_since(since) >= LOST
}

/// One time between the title's presents, in microseconds.
pub fn presented(dt_us: u32, now: Instant) {
    READ.call_once(|| start(now));
    let mut guard = TARGET.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(t) = guard.as_mut() else { return };
    let drawn = crate::draw::drawn();
    let frame_draws = drawn.saturating_sub(std::mem::replace(&mut t.drawn, drawn));
    if frame_draws < WORLD_DRAWS || dt_us > LONGEST_US {
        let since = *t.lost.get_or_insert(now);
        if lost_too_long(since, now) {
            // A menu or a load: the window starts again after it.
            t.times.clear();
            t.skipped = 0;
            t.from = t.from.max(now + SETTLE);
        } else {
            t.skipped += 1;
        }
        return;
    }
    t.lost = None;
    if now < t.from {
        return;
    }
    t.times.push(dt_us);
    if now < t.from + WINDOW {
        return;
    }
    let mut times = std::mem::take(&mut t.times);
    times.sort_unstable();
    let median = f64::from(times[times.len() / 2]);
    if t.shown_from.is_some() && !t.fitted {
        if let Some(most) = crate::dlssfg::most_multiplier() {
            t.fitted = true;
            let dropped = fit_frame_rungs(&mut t.ladder, t.taken, most);
            if dropped > 0 {
                tracing::info!(
                    "frame-rate target: frame generation here shows at most {most}x; {dropped} frame generation rung(s) left out, {} rungs",
                    t.ladder.len()
                );
            }
        }
    }
    let (want, back_us) = (t.want_at(t.taken), t.want_at(t.taken.saturating_sub(1)));
    let ask = match judge(median, want, back_us, t.taken, t.ladder.len()) {
        Step::Down => {
            let (k, v) = &t.ladder[t.taken];
            t.taken += 1;
            Some((k.clone(), v.clone()))
        }
        Step::Up => {
            t.taken -= 1;
            Some(back(&t.ladder, t.taken))
        }
        Step::Stay => None,
    };
    tracing::info!(
        "frame-rate target: median {:.1} ms over {} frames ({} left out), want {:.1} ms; rung {}/{}{}",
        median / 1e3,
        times.len(),
        std::mem::take(&mut t.skipped),
        t.want_at(t.taken) / 1e3,
        t.taken,
        t.ladder.len(),
        ask.as_ref().map_or(String::new(), |(k, v)| format!("; set.{k}={v}")),
    );
    t.from = now + if ask.is_some() { SETTLE } else { Duration::ZERO };
    if let Some(one) = ask {
        crate::live::ask_settings(vec![one]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps() {
        let want = 1e6 / 30.0;
        assert_eq!(judge(43_500.0, want, want, 0, 10), Step::Down);
        assert_eq!(judge(43_500.0, want, want, 10, 10), Step::Stay);
        assert_eq!(judge(34_000.0, want, want, 3, 10), Step::Stay);
        assert_eq!(judge(25_000.0, want, want, 3, 10), Step::Up);
        assert_eq!(judge(25_000.0, want, want, 0, 10), Step::Stay);
    }

    #[test]
    fn frame_generation_steps_up_first_and_back_only_with_room() {
        assert_eq!(multiplier("2x"), Some(2));
        assert_eq!(multiplier("off"), Some(1));
        assert_eq!(multiplier("5x"), None);
        assert_eq!(frame_rungs(2), [("frame_generation".to_owned(), "3x".to_owned()), ("frame_generation".to_owned(), "4x".to_owned())]);
        assert!(frame_rungs(4).is_empty());
        // 120 shown from 2x: 60 rendered wanted; at 3x, 40; at 4x, 30.
        let mut ladder = frame_rungs(2);
        ladder.extend(super::ladder(None, Some(0.8)));
        let t = Target { want_us: 1e6 * 2.0 / 120.0, shown_from: Some(2), ladder, taken: 0, from: Instant::now(), times: Vec::new(), drawn: 0, lost: None, skipped: 0, fitted: true };
        assert!((t.want_at(0) - 1e6 / 60.0).abs() < 1.0);
        assert!((t.want_at(1) - 1e6 / 40.0).abs() < 1.0);
        assert!((t.want_at(2) - 1e6 / 30.0).abs() < 1.0);
        assert!((t.want_at(5) - 1e6 / 30.0).abs() < 1.0);
        // At 3x rendering 45 fps (22.2 ms): enough for 3x, but stepping back to
        // 2x wants under 16.7 ms * 0.8, so it stays.
        assert_eq!(judge(22_200.0, t.want_at(1), t.want_at(0), 1, t.ladder.len()), Step::Stay);
        // Rendering 80 fps at 3x: room for 2x, back it goes.
        assert_eq!(judge(12_500.0, t.want_at(1), t.want_at(0), 1, t.ladder.len()), Step::Up);
        assert_eq!(back(&t.ladder, 1), ("frame_generation".to_owned(), "3x".to_owned()));
        assert_eq!(back(&t.ladder, 0), ("frame_generation".to_owned(), "default".to_owned()));
    }

    #[test]
    fn short_gaps_are_left_out() {
        let t0 = Instant::now();
        assert!(!lost_too_long(t0, t0 + Duration::from_millis(400)));
        assert!(lost_too_long(t0, t0 + LOST));
    }

    #[test]
    fn reads() {
        assert_eq!(fps(Some("30")), Some(30.0));
        assert_eq!(fps(Some(" 60 ")), Some(60.0));
        assert_eq!(fps(Some("0")), None);
        assert_eq!(fps(Some("x")), None);
        assert_eq!(ladder(None, None).len(), LADDER.len() + 1);
        assert_eq!(ladder(Some("a=1; b=low ;bad"), None), vec![("a".into(), "1".into()), ("b".into(), "low".into())]);
    }

    #[test]
    fn render_rungs_only_go_below_the_starting_scale() {
        let names = |scale| render_rungs(scale).into_iter().map(|(_, v)| v).collect::<Vec<_>>();
        assert_eq!(names(None), ["ultra performance"]);
        assert_eq!(names(Some(0.8)), ["quality", "balanced", "performance", "ultra performance"]);
        assert_eq!(names(Some(0.667)), ["balanced", "performance", "ultra performance"]);
        assert_eq!(names(Some(0.5)), ["ultra performance"]);
        assert_eq!(ladder(None, Some(1.0)).len(), LADDER.len() + 4);
        assert_eq!(ladder(Some("a=b"), Some(1.0)).len(), 1);
    }

    #[test]
    fn frame_generation_rungs_past_what_the_generator_shows_are_left_out() {
        // MVFG on a GTX 10 card: 2x at most. 3x and 4x would change nothing.
        let mut ladder = frame_rungs(2);
        ladder.push(("lod_scale".to_owned(), "0.5".to_owned()));
        assert_eq!(fit_frame_rungs(&mut ladder, 0, 2), 2);
        assert_eq!(ladder, [("lod_scale".to_owned(), "0.5".to_owned())]);
        // DLSS-G with 4x: all kept.
        let mut ladder = frame_rungs(2);
        assert_eq!(fit_frame_rungs(&mut ladder, 0, 4), 0);
        assert_eq!(ladder.len(), 2);
        // 3x offered: 3x kept, 4x left out; a rung already taken stays.
        let mut ladder = frame_rungs(2);
        assert_eq!(fit_frame_rungs(&mut ladder, 1, 3), 1);
        assert_eq!(ladder, [("frame_generation".to_owned(), "3x".to_owned())]);
        // With the rungs left out, 120 shown from 2x wants 60 rendered.
        let mut ladder = frame_rungs(2);
        fit_frame_rungs(&mut ladder, 0, 2);
        assert_eq!(multiplier_at(&ladder, ladder.len(), 2), 2);
    }

    #[test]
    fn stepping_back_returns_to_the_rung_before() {
        let l = ladder(None, Some(0.8));
        let n = RENDER.len();
        assert_eq!(back(&l, 0), ("upscaler_mode".to_owned(), "default".to_owned()));
        assert_eq!(back(&l, 1), ("upscaler_mode".to_owned(), "quality".to_owned()));
        assert_eq!(back(&l, 3), ("upscaler_mode".to_owned(), "performance".to_owned()));
        assert_eq!(back(&l, n), ("lod_scale".to_owned(), "default".to_owned()));
    }

    #[test]
    fn render_scale_goes_down_before_quality() {
        let l = ladder(None, Some(0.667));
        let last_scale = l.iter().rposition(|(k, _)| k == "upscaler_mode");
        let first_quality = l.iter().position(|(k, _)| k != "upscaler_mode");
        assert_eq!((last_scale, first_quality), (Some(2), Some(3)));
        assert_eq!(l.len(), 3 + LADDER.len());
        // Already at the softest scale: quality is all that is left.
        assert_eq!(ladder(None, Some(1.0 / 3.0)).len(), LADDER.len());
    }
}

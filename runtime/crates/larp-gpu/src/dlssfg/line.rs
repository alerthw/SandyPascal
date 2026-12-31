//! When the pictures of frame generation go to the window.
//!
//! The card is done with the title's frames at uneven times: one that was
//! long on the processor comes late, the next one early. Shown as they came,
//! the pictures of the early frame had no room and its generated one was let
//! go, so what the eye got was the title's own uneven pace with holes in it.
//!
//! Here the pictures stand in a line, each half a frame's mean time behind
//! the one before it, and only the line as a whole follows the card. It
//! waits for a frame that is late; while it stands more than a fifth of a
//! frame behind the card, it goes a fifth faster. Replayed on the frames of
//! two sessions on a GTX 1060 (18 frames a second), fast driving loses one
//! generated picture in 200 this way and not one in four, and the longest
//! hundredth of the steps between pictures is a quarter shorter.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// A longer time between two frames is a stop (a load, a menu), no pace.
pub(super) const PAUSE: Duration = Duration::from_millis(250);

/// No frame counts as shorter than this.
const SHORTEST: Duration = Duration::from_millis(4);

/// A picture due this soon is shown now: the clocks that wake a thread are
/// no better, and nothing on the screen is.
const NOW: Duration = Duration::from_micros(300);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Which {
    Generated(usize),
    Own,
}

/// What the thread that shows the pictures does next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Next {
    /// No picture is in the line.
    Nothing,
    /// Waits for the card to pass this value, for this time, or for the
    /// first of both.
    Wait { card: Option<u64>, until: Option<Instant> },
    /// Shows the first frame's picture, due at this time.
    Show(Which, Instant),
}

/// A frame in the line: what is shown of it, the value the card passes when
/// its pictures are made, and when each is shown (none of it known before).
struct Frame<P> {
    of: P,
    made: u64,
    generates: usize,
    ready: Option<Instant>,
    generated: VecDeque<(usize, Instant)>,
    own: Option<Instant>,
}

pub(super) struct Line<P> {
    frames: VecDeque<Frame<P>>,
    /// When the title came with its last frame.
    arrival: Option<Instant>,
    /// When the card was done with the last frame, and the mean time
    /// between two.
    done: Option<Instant>,
    every: Option<Duration>,
    /// The time of the line's last picture, shown or not.
    last: Option<Instant>,
    /// No picture before this: one that was shown late keeps its place.
    soonest: Option<Instant>,
    /// Total pictures (generated + real) in the last frame shown, for `soonest`.
    last_total: usize,
}

impl<P> Default for Line<P> {
    fn default() -> Self {
        Self {
            frames: VecDeque::new(),
            arrival: None,
            done: None,
            every: None,
            last: None,
            soonest: None,
            last_total: 2,
        }
    }
}

impl<P> Line<P> {
    /// The title comes with a frame: the time since its last. None for a
    /// first one, one behind a stop, and all of a window in the background.
    pub(super) fn arrived(&mut self, now: Instant, focused: bool) -> Option<Duration> {
        if !focused {
            self.arrival = None;
            return None;
        }
        let before = self.arrival.replace(now)?;
        Some(now.saturating_duration_since(before)).filter(|step| *step <= PAUSE)
    }

    /// A frame whose pictures are made once the card has passed `made`.
    pub(super) fn push(&mut self, of: P, made: u64, generates: usize) {
        self.frames.push_back(Frame {
            of,
            made,
            generates,
            ready: None,
            generated: VecDeque::new(),
            own: None,
        });
    }

    /// The card has passed `done`: the frames it made since get their times.
    /// How many generated pictures there was no room for.
    pub(super) fn look(&mut self, now: Instant, done: u64) -> u64 {
        let mut left_out = 0;
        while let Some(i) = self.frames.iter().position(|f| f.ready.is_none()) {
            if self.frames[i].made > done {
                break;
            }
            let count = self.frames[i].generates;
            let (generated, own) = self.times(now, count);
            let frame = &mut self.frames[i];
            frame.ready = Some(now);
            let dropped = count.saturating_sub(generated.len());
            frame.generated = generated;
            frame.own = Some(own);
            left_out += dropped as u64;
        }
        left_out
    }

    /// The times of the pictures of a frame the card is done with now; no
    /// times for generated pictures where there is no room for them.
    fn times(&mut self, now: Instant, count: usize) -> (VecDeque<(usize, Instant)>, Instant) {
        let step = self.done.replace(now).map(|before| now.saturating_duration_since(before));
        let Some(step) = step.filter(|step| *step <= PAUSE) else {
            self.every = None;
            let own = self.last.map_or(now, |last| now.max(last));
            self.last = Some(own);
            return (VecDeque::new(), own);
        };
        let step = step.max(SHORTEST);
        let every = self.every.map_or(step, |mean| (mean * 4 + step) / 5);
        self.every = Some(every);
        let total = if count > 0 {
            let t = count + 1;
            self.last_total = t;
            t as u32
        } else {
            self.last_total.max(2) as u32
        };
        let slot = every / total;
        let faster = slot * 4 / 5;
        let slack = every / 5;
        // One slice behind the last picture, or sooner where that is late.
        let behind = |last: Instant| {
            let even = last + slot;
            if even.saturating_duration_since(now) <= slack { even } else { last + faster }
        };
        let at = self.last.map_or(now, |last| now.max(behind(last)));
        let late = at.saturating_duration_since(now);
        if late > every * 3 / 4 {
            self.last = Some(at);
            return (VecDeque::new(), at);
        }
        let gap = if late <= slack { slot } else { faster };
        let mut generated = VecDeque::with_capacity(count);
        for idx in 0..count {
            generated.push_back((idx, at + gap * idx as u32));
        }
        let own = at + gap * (total - 1);
        self.last = Some(own);
        (generated, own)
    }

    pub(super) fn next(&self, now: Instant) -> Next {
        let Some(first) = self.frames.front() else { return Next::Nothing };
        let card = self.frames.iter().find(|f| f.ready.is_none()).map(|f| f.made);
        let (which, due) = match (first.generated.front().copied(), first.own) {
            (Some((idx, due)), _) => (Which::Generated(idx), due),
            (None, Some(due)) => (Which::Own, due),
            (None, None) => return Next::Wait { card, until: None },
        };
        let due = self.soonest.map_or(due, |soonest| due.max(soonest));
        if due <= now + NOW { Next::Show(which, due) } else { Next::Wait { card, until: Some(due) } }
    }

    /// The frame whose picture is next, and when the card was done with it.
    pub(super) fn first(&self) -> Option<(&P, Option<Instant>)> {
        self.frames.front().map(|f| (&f.of, f.ready))
    }

    /// The first frame's picture `which` was shown (or could not be) at
    /// `at`; the frame, once that was its last.
    pub(super) fn shown(&mut self, which: Which, at: Instant) -> Option<P> {
        if let Some(front) = self.frames.front() {
            self.last_total = (front.generates + 1).max(2);
        }
        let denom = (5 * self.last_total) as u32;
        self.soonest = self.every.map(|every| at + every * 3 / denom);
        match which {
            Which::Generated(_) => {
                self.frames.front_mut()?.generated.pop_front();
                None
            }
            Which::Own => self.frames.pop_front().map(|f| f.of),
        }
    }

    /// Nothing waits any more; the frames that did, and how many of their
    /// pictures were not shown. The next frame starts a new line.
    pub(super) fn clear(&mut self) -> Vec<P> {
        let frames = self.frames.drain(..).map(|f| f.of).collect();
        *self = Self { arrival: self.arrival, ..Self::default() };
        frames
    }

    pub(super) fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// Plays frames the card is done with at these times (in ms) and shows
    /// each picture when it is due: what was shown and when.
    fn play(done: &[f64]) -> Vec<(usize, Which, f64)> {
        play_each(done, 1)
    }

    fn play_each(done: &[f64], each: usize) -> Vec<(usize, Which, f64)> {
        let start = Instant::now();
        let at = |t: f64| start + Duration::from_secs_f64(t / 1000.0);
        let mut line = Line::default();
        let mut shown = Vec::new();
        let mut show_until = |line: &mut Line<usize>, end: Option<Instant>| {
            loop {
                let now = match line.next(start) {
                    Next::Show(_, due) => due,
                    Next::Wait { until: Some(due), .. } => due,
                    _ => return,
                };
                if end.is_some_and(|end| now > end) {
                    return;
                }
                let Next::Show(which, _) = line.next(now) else { unreachable!("due") };
                let frame = *line.first().unwrap().0;
                shown.push((frame, which, (now - start).as_secs_f64() * 1000.0));
                line.shown(which, now);
            }
        };
        for (n, &t) in done.iter().enumerate() {
            show_until(&mut line, Some(at(t)));
            line.push(n, n as u64 + 1, each);
            line.look(at(t), n as u64 + 1);
        }
        show_until(&mut line, None);
        shown
    }

    fn steps(shown: &[(usize, Which, f64)]) -> Vec<f64> {
        shown.windows(2).map(|w| w[1].2 - w[0].2).collect()
    }

    #[test]
    fn even_frames_are_shown_at_even_halves() {
        let done: Vec<f64> = (0..12).map(|n| n as f64 * 50.0).collect();
        let shown = play(&done);
        assert_eq!(shown[0], (0, Which::Own, 0.0));
        assert_eq!(shown[1].1, Which::Generated(0));
        // Every frame but the first has both its pictures, 25 ms apart.
        assert_eq!(shown.len(), 1 + 2 * 11);
        for step in &steps(&shown)[1..] {
            assert!((step - 25.0).abs() < 0.01, "{step}");
        }
    }

    #[test]
    fn mvfg_3x_and_4x_are_shown_at_even_thirds_and_quarters() {
        let done: Vec<f64> = (0..10).map(|n| n as f64 * 60.0).collect();
        let shown3 = play_each(&done, 2);
        assert_eq!(shown3.len(), 1 + 3 * 9);
        for step in &steps(&shown3)[1..] {
            assert!((step - 20.0).abs() < 0.05, "3x step {step}");
        }
        let shown4 = play_each(&done, 3);
        assert_eq!(shown4.len(), 1 + 4 * 9);
        for step in &steps(&shown4)[1..] {
            assert!((step - 15.0).abs() < 0.05, "4x step {step}");
        }
    }

    #[test]
    fn an_early_frame_keeps_both_its_pictures() {
        let mut t = 0.0;
        let done: Vec<f64> = [55.0, 55.0, 55.0, 55.0, 90.0, 20.0, 55.0, 55.0, 80.0, 30.0, 55.0, 55.0]
            .iter()
            .map(|step| {
                t += step;
                t
            })
            .collect();
        let shown = play(&done);
        assert_eq!(shown.len(), 1 + 2 * 11, "{shown:?}");
        for w in shown.windows(2) {
            assert!(w[0].2 < w[1].2 && w[0].0 <= w[1].0, "{w:?}");
        }
        for step in &steps(&shown)[1..] {
            assert!((15.0..70.0).contains(step), "{step} in {shown:?}");
        }
    }

    #[test]
    fn a_stop_starts_a_new_line() {
        let shown = play(&[0.0, 50.0, 100.0, 700.0, 750.0]);
        let of = |n| shown.iter().filter(|s| s.0 == n).map(|s| (s.1, s.2.round() as i64)).collect::<Vec<_>>();
        // At once, with nothing generated across the stop.
        assert_eq!(of(3), [(Which::Own, 700)]);
        assert_eq!(of(4), [(Which::Generated(0), 750), (Which::Own, 775)]);
    }

    #[test]
    fn uneven_frames_lose_hardly_a_picture() {
        // As uneven as fast driving on a GTX 1060: a long frame, then a short one.
        let mut seed = 7u64;
        let mut random = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as f64 / (1u64 << 31) as f64
        };
        let (mut t, mut owed) = (0.0, 0.0);
        let done: Vec<f64> = (0..2000)
            .map(|n| {
                let long = if n % 9 == 0 { 45.0 * random() } else { 0.0 };
                t += 45.0 + 20.0 * random() + long - owed;
                owed = long * 0.7;
                t
            })
            .collect();
        let shown = play(&done);
        let generated = shown.iter().filter(|s| matches!(s.1, Which::Generated(_))).count();
        assert!(generated > 1960, "{generated} of 1999");
        assert_eq!(shown.len() - generated, 2000, "every frame's own picture is shown");
        let mut steps = steps(&shown);
        steps.sort_by(f64::total_cmp);
        // The mean is 27.5 ms.
        assert!(steps[steps.len() / 100] > 12.0, "{:?}", &steps[..5]);
        assert!(steps[steps.len() * 95 / 100] < 42.0, "{}", steps[steps.len() * 95 / 100]);
        // No picture is ever further behind the card than a frame and a half.
        for s in &shown {
            let behind = s.2 - done[s.0];
            assert!((-0.4..100.0).contains(&behind), "{s:?}: {behind}");
        }
    }

    #[test]
    fn it_waits_for_the_card_and_for_the_time() {
        let start = Instant::now();
        let mut line = Line::default();
        assert_eq!(line.next(start), Next::Nothing);
        line.push("a", 4, 1);
        line.push("b", 6, 1);
        assert_eq!(line.look(start, 3), 0);
        assert_eq!(line.next(start), Next::Wait { card: Some(4), until: None });
        // (The first of a line has nothing before it to be generated from.)
        assert_eq!(line.look(start, 4), 1);
        assert_eq!(line.next(start), Next::Show(Which::Own, start));
        assert_eq!(line.shown(Which::Own, start), Some("a"));
        assert_eq!(line.next(start), Next::Wait { card: Some(6), until: None });
        assert_eq!(line.look(start + ms(40), 9), 0);
        assert_eq!(line.next(start + ms(40)), Next::Show(Which::Generated(0), start + ms(40)));
        assert_eq!(line.shown(Which::Generated(0), start + ms(40)), None);
        assert_eq!(line.next(start + ms(41)), Next::Wait { card: None, until: Some(start + ms(60)) });
        // A picture shown late does not have the next at its heels.
        line.push("c", 7, 1);
        line.look(start + ms(80), 9);
        assert_eq!(line.shown(Which::Own, start + ms(79)), Some("b"));
        assert_eq!(line.next(start + ms(80)), Next::Wait { card: None, until: Some(start + ms(91)) });
    }

    #[test]
    fn a_frame_without_a_generated_picture_keeps_its_place() {
        let start = Instant::now();
        let mut line = Line::default();
        let mut shown = Vec::new();
        for n in 0..4 {
            let now = start + ms(50) * n;
            line.push(n, u64::from(n), usize::from(n != 2));
            line.look(now, u64::from(n));
            for _ in 0..2 {
                let (Next::Show(_, due) | Next::Wait { until: Some(due), .. }) = line.next(now) else { break };
                let Next::Show(which, _) = line.next(due) else { unreachable!("due") };
                shown.push((n, which, (due - start).as_millis()));
                line.shown(which, due);
            }
        }
        use Which::*;
        assert_eq!(shown, [(0, Own, 0), (1, Generated(0), 50), (1, Own, 75), (2, Own, 125), (3, Generated(0), 150), (3, Own, 175)]);
    }

    #[test]
    fn a_cleared_line_gives_its_frames_back() {
        let start = Instant::now();
        let mut line = Line::default();
        assert_eq!(line.arrived(start, true), None);
        line.push(1, 1, 1);
        line.push(2, 2, 1);
        line.look(start, 1);
        assert_eq!(line.clear(), [1, 2]);
        assert!(line.is_empty());
        assert_eq!(line.next(start), Next::Nothing);
        // (The title's own pace goes on.)
        assert_eq!(line.arrived(start + ms(50), true), Some(ms(50)));
        assert_eq!(line.arrived(start + ms(100), false), None);
        assert_eq!(line.arrived(start + ms(150), true), None);
        assert_eq!(line.arrived(start + ms(450), true), None);
        assert_eq!(line.arrived(start + ms(500), true), Some(ms(50)));
    }
}

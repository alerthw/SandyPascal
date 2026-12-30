//! What the title's own numbers come to where a frame lasts longer than on
//! the console: how many requests may be under way, and how far ahead of the
//! camera the world is asked for.

/// How many requests the title lets be under way in play, and how many while
/// it loads a place: the most that all behind it is made for.
pub(super) const OWN: u32 = 512;
pub(super) const MOST: u32 = 1024;
/// The frames a second the first of them is meant for.
const MEANT: f32 = 30.0;
/// So many shapes in one frame are enough: the next frame lets no more
/// requests in than the title would, and hurries none along.
pub(super) const MANY: u32 = 256;

/// How many requests may be under way while a frame takes `frame` seconds,
/// after one in which `made` things got their shape. Most of a request's way
/// is waiting for a next frame, two for each read, however long that is: for
/// as many to come through in a second as on the console, as many more have to
/// be under way as a frame is longer.
pub(super) fn under_way(frame: f32, made: u32) -> u32 {
    if made > MANY {
        return OWN;
    }
    // (What is no number becomes 0.)
    ((OWN as f32 * frame * MEANT) as u32).clamp(OWN, MOST)
}

/// The title compares how many requests are under way with [`OWN`], which
/// stands in its code: the number it is told so that `limit` of them may be.
/// Never less than none, so that one frame lets in no more than ever.
pub(super) fn told(under_way: u32, limit: u32) -> u32 {
    under_way.saturating_sub(limit.saturating_sub(OWN))
}

/// How far beyond its range the title asks for a thing at its full speed, in
/// metres and metres a second. Less in proportion below that speed.
const TITLE_AHEAD: f32 = 80.0;
const FULL_SPEED: f32 = 48.0;
/// How much earlier than the title the world is asked for, in seconds.
const EARLIER: f32 = 1.0;

/// How far beyond its range a thing is asked for at `speed`: as the title
/// means it, and with the way of [`EARLIER`] on top.
pub(super) fn ahead(speed: f32) -> [f32; 2] {
    let share = (speed / FULL_SPEED).clamp(0.0, 1.0);
    [share * TITLE_AHEAD, share * (TITLE_AHEAD + FULL_SPEED * EARLIER)]
}

/// The way of [`EARLIER`] at `velocity`, no longer than at the full speed.
fn way(velocity: [f32; 3]) -> [f32; 3] {
    let share = (FULL_SPEED / length(velocity)).min(1.0);
    velocity.map(|v| v * share * EARLIER)
}

/// The least and the most of a box, four numbers each, the fourth unused.
pub(super) type Bounds = [[f32; 4]; 2];

/// The title looks for the files of the map in a box of 10 cm around `place`:
/// one that also holds the place where that is going to be, or None where
/// `bounds` are of another search.
pub(super) fn reaching(bounds: Bounds, place: [f32; 3], velocity: [f32; 3]) -> Option<Bounds> {
    let [least, most] = bounds;
    let around = |i: usize| (place[i] - least[i] - 0.1).abs() < 0.02 && (most[i] - place[i] - 0.1).abs() < 0.02;
    if !(0..3).all(around) {
        return None;
    }
    let way = way(velocity);
    let mut longer = bounds;
    for i in 0..3 {
        longer[0][i] += way[i].min(0.0);
        longer[1][i] += way[i].max(0.0);
    }
    Some(longer)
}

fn length(v: [f32; 3]) -> f32 {
    v.iter().map(|x| x * x).sum::<f32>().sqrt()
}

/// How many frames the speed is taken over. The title takes it from one frame
/// to the next, and only where two in a row agree within 1 m/s.
const LOOKS: usize = 9;
/// Nothing in the world moves on faster, in metres a second: the camera
/// jumped.
const JUMP: f32 = 150.0;

/// Where the world was loaded around in the last frames.
#[derive(Default)]
pub(super) struct Track {
    /// When, in seconds, and where. The latest is the last.
    looks: Vec<(f64, [f32; 3])>,
    /// How often that was another place all at once.
    pub jumps: u32,
}

/// What the last frames come to.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(super) struct Going {
    /// How long a frame takes, in seconds: that of the middle, so that one
    /// long frame counts for nothing.
    pub frame: f32,
    /// In metres a second.
    pub velocity: [f32; 3],
}

impl Going {
    pub fn speed(&self) -> f32 {
        length(self.velocity)
    }
}

impl Track {
    pub fn step(&mut self, now: f64, place: [f32; 3]) -> Going {
        if let Some(&(then, there)) = self.looks.last() {
            let moved = length([0, 1, 2].map(|i| place[i] - there[i]));
            let on_its_way = moved <= JUMP * (now - then) as f32 + 1.0;
            if !on_its_way {
                self.looks.clear();
                self.jumps += 1;
            }
        }
        if self.looks.len() == LOOKS {
            self.looks.remove(0);
        }
        self.looks.push((now, place));
        let (first, there) = self.looks[0];
        let passed = (now - first) as f32;
        if passed <= 0.0 {
            return Going::default();
        }
        let mut frames: Vec<f32> = self.looks.windows(2).map(|pair| (pair[1].0 - pair[0].0) as f32).collect();
        frames.sort_by(f32::total_cmp);
        Going { frame: frames[frames.len() / 2], velocity: [0, 1, 2].map(|i| (place[i] - there[i]) / passed) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn as_many_requests_are_under_way_for_a_second_as_on_the_console() {
        assert_eq!(under_way(1.0 / 60.0, 0), OWN);
        assert_eq!(under_way(1.0 / 30.0, 0), OWN);
        assert_eq!(under_way(0.05, 100), 768);
        assert_eq!(under_way(1.0 / 15.0, 0), MOST);
        // Never more than while the title loads, and never fewer than its own.
        assert_eq!(under_way(0.4, 0), MOST);
        assert_eq!([under_way(0.0, 0), under_way(f32::NAN, 0)], [OWN, OWN]);
        // A frame that made many shapes is not answered with more of them.
        assert_eq!([under_way(0.05, MANY), under_way(0.05, MANY + 1)], [768, OWN]);
    }

    #[test]
    fn the_title_lets_in_what_the_limit_leaves_room_for() {
        for limit in [OWN, 768, MOST] {
            for now in [0, 100, 256, 500, 700, 768, 900, 1100] {
                let let_in = OWN.saturating_sub(told(now, limit));
                assert_eq!(let_in, limit.saturating_sub(now).min(OWN), "{now} of {limit}");
            }
        }
    }

    #[test]
    fn the_world_is_asked_for_a_second_of_way_earlier() {
        assert_eq!(ahead(48.0), [80.0, 128.0]);
        assert_eq!(ahead(24.0), [40.0, 64.0]);
        assert_eq!(ahead(300.0), [80.0, 128.0]);
        assert_eq!(ahead(0.0), [0.0, 0.0]);
        // A second at any speed the title makes a difference between.
        for speed in [5.0, 13.0, 28.0, 42.0] {
            let [title, ours] = ahead(speed);
            assert!((ours - title - speed).abs() < 0.001);
        }
    }

    #[test]
    fn the_search_for_files_reaches_where_the_camera_goes_and_no_further() {
        let place = [100.0, -200.0, 30.0];
        let around = [[99.9, -200.1, 29.9, 0.0], [100.1, -199.9, 30.1, 0.2]];
        let [least, most] = reaching(around, place, [30.0, -20.0, 0.0]).unwrap();
        assert_eq!((least, most), ([99.9, -220.1, 29.9, 0.0], [130.1, -199.9, 30.1, 0.2]));
        // No further than a second at the title's full speed.
        let [_, most] = reaching(around, place, [96.0, 0.0, 0.0]).unwrap();
        assert!((most[0] - 148.1).abs() < 0.001);
        assert_eq!(reaching(around, place, [0.0; 3]), Some(around));
        // Another search is none of ours, nor is one that was made longer.
        assert_eq!(reaching([least, [130.1, -199.9, 30.1, 0.2]], place, [30.0, 0.0, 0.0]), None);
        assert_eq!(reaching([[0.0; 4]; 2], place, [30.0, 0.0, 0.0]), None);
    }

    #[test]
    fn the_speed_holds_still_where_the_frames_do_not() {
        let mut track = Track::default();
        let (mut now, mut going) = (5.0, Going::default());
        for frame in [0.05, 0.07, 0.04, 0.3, 0.05, 0.06, 0.05, 0.05, 0.09, 0.05, 0.05, 0.05] {
            now += frame;
            going = track.step(now, [(now * 40.0) as f32, 7.0, 0.0]);
        }
        assert!((going.speed() - 40.0).abs() < 0.1, "{going:?}");
        assert!((going.frame - 0.05).abs() < 0.001, "{going:?}");
    }

    #[test]
    fn a_jump_of_the_camera_is_no_speed() {
        let mut track = Track::default();
        track.step(1.0, [0.0; 3]);
        assert_eq!(track.step(1.05, [2.0, 0.0, 0.0]).velocity[0].round(), 40.0);
        assert_eq!(track.step(1.1, [900.0, 0.0, 0.0]), Going::default());
        assert_eq!(track.step(1.15, [902.0, 0.0, 0.0]).velocity[0].round(), 40.0);
        assert_eq!(track.step(1.2, [f32::NAN, 0.0, 0.0]), Going::default());
        assert_eq!(track.jumps, 2);
        // Twice at the same moment divides nothing by zero.
        let mut track = Track::default();
        track.step(1.0, [0.0; 3]);
        assert_eq!(track.step(1.0, [0.0; 3]), Going::default());
    }
}

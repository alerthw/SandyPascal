//! A camera that a test flies along a road counts as a car (`Live::AsDriven`).
//!
//! The title loads less for a player who drives fast, and in another order. It
//! goes by a motion state that it makes anew once a frame
//! (`larp_game::hooks::Hooks::motion_update`): the player in a vehicle, its
//! speed, and whether the camera looks where it goes. A test route moves the
//! camera and leaves the player where he is, so nothing of that shows there.
//!
//! With the switch on, which only a test's line does, and only for a player who
//! stands on his feet, the state says of a camera faster than [`FAST`] what it
//! would say of a car at its place. It is written right after the title's own,
//! by the one task that writes it, so that all that ask in this frame are told
//! the same. A player who drives, or walks, has his own state, as it is.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Instant;

use larp_gpu::live::{Live, on};

/// Metres a second from which on a camera drives. (The title's own rules begin
/// at 28.)
const FAST: f32 = 10.0;
/// One faster than this was put to another place. (The title calls 5 m in a
/// frame a jump, which a flight makes in any frame of an eighth of a second. A
/// car keeps its speed through such a frame.)
const PUT: f32 = 120.0;
/// A player faster than this is on a way of his own.
const STANDS: f32 = 0.5;
/// The seconds over which the camera's speed is evened out: a frame's step is
/// not as long as the frame.
const EVEN: f32 = 0.25;

/// In the motion state: where the camera is and looks, the player's velocity
/// and speed, whether he is on foot, in a vehicle on the ground, and whether
/// the camera looks aside of the way.
const CAMERA: isize = -0x20;
const LOOKS: isize = -0x10;
const VELOCITY: isize = 0;
const SPEED: isize = 0x10;
const ON_FOOT: isize = 0x18;
const VEHICLE: isize = 0x1D;
const ASIDE: isize = 0x20;

static MOTION_UPDATE: AtomicUsize = AtomicUsize::new(0);
static STATE: OnceLock<usize> = OnceLock::new();
static FLIGHT: Mutex<Flight> = Mutex::new(Flight::NEW);

/// Where the camera was, and how fast it goes.
struct Flight {
    last: Option<([f32; 3], Instant)>,
    velocity: [f32; 3],
}

impl Flight {
    const NEW: Self = Self { last: None, velocity: [0.0; 3] };

    /// The title has made the motion state at `state` anew, at `now`.
    ///
    /// # Safety
    /// The title's motion state, on the thread that just wrote it.
    unsafe fn step(&mut self, state: usize, now: Instant) {
        let at = |offset: isize| state.wrapping_add_signed(offset);
        // SAFETY: fields of the title's state.
        let (position, looks, own_speed, on_foot, vehicle) = unsafe {
            (
                (at(CAMERA) as *const [f32; 3]).read_volatile(),
                (at(LOOKS) as *const [f32; 3]).read_volatile(),
                (at(SPEED) as *const f32).read_volatile(),
                (at(ON_FOOT) as *const u8).read_volatile() == 1,
                (at(VEHICLE) as *const u8).read_volatile() == 1,
            )
        };
        let last = self.last.replace((position, now));
        let left_behind = on_foot && !vehicle && own_speed <= STANDS;
        let took = last.map_or(0.0, |(_, then)| (now - then).as_secs_f32());
        let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        let step = last
            .filter(|_| left_behind && (0.001..0.5).contains(&took))
            .map(|(from, _)| [0, 1, 2].map(|i| (position[i] - from[i]) / took))
            .filter(|&step| dot(step, step) <= PUT * PUT);
        let Some(step) = step else {
            self.velocity = [0.0; 3];
            return;
        };
        let part = (took / EVEN).min(1.0);
        for i in 0..3 {
            self.velocity[i] += (step[i] - self.velocity[i]) * part;
        }
        let speed = dot(self.velocity, self.velocity).sqrt();
        if !speed.is_finite() || speed <= FAST {
            return;
        }
        let ahead = dot(looks, self.velocity) / (speed * dot(looks, looks).sqrt());
        let [x, y, z] = self.velocity;
        // SAFETY: as above. The title's task has written them, and whoever
        // asks this frame comes after it.
        unsafe {
            (at(VELOCITY) as *mut [f32; 4]).write_volatile([x, y, z, 0.0]);
            (at(SPEED) as *mut f32).write_volatile(speed);
            (at(ON_FOOT) as *mut u8).write_volatile(0);
            (at(ASIDE) as *mut u8).write_volatile(u8::from(ahead <= 0.3));
            (at(VEHICLE) as *mut u8).write_volatile(1);
        }
    }
}

/// In place of `tex_stream_motion_update()`.
extern "system" fn motion_updating() {
    // SAFETY: the function as it was.
    let original: extern "system" fn() = unsafe { std::mem::transmute(MOTION_UPDATE.load(Ordering::Acquire)) };
    original();
    let Some(&state) = STATE.get() else { return };
    let mut flight = FLIGHT.lock().unwrap_or_else(PoisonError::into_inner);
    if on(Live::AsDriven) {
        // SAFETY: the state the title's function just wrote, on its thread.
        unsafe { flight.step(state, Instant::now()) };
    } else {
        *flight = Flight::NEW;
    }
}

/// Call before the title runs.
pub(super) fn install(hash: &str, base: usize) {
    let hooks = larp_game::hooks::hooks(hash);
    let Some((f, counts)) = hooks.and_then(|h| h.motion_update.zip(h.mip_counts)) else {
        tracing::warn!("as_driven: the motion state is not known of this build, a camera does not count as a car");
        return;
    };
    let _ = STATE.set(base + counts.motion);
    // SAFETY: the table is for this exact image (its hash), mapped at `base`,
    // its entry compared by the call; no title code runs yet.
    let made = unsafe {
        larp_loader::detour(base + f.rva, f.entry, f.rip_relative, motion_updating as *const () as usize, &MOTION_UPDATE)
    };
    if let Err(e) = made {
        tracing::warn!("as_driven: the motion state stays the title's, a camera does not count as a car: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// The title's state with the camera at `x` along a road, looking `looks`,
    /// and the player as `(on foot, in a vehicle, speed)`.
    fn state(x: f32, looks: [f32; 3], player: (u8, u8, f32)) -> [f32; 28] {
        let mut s = [0.0; 28];
        let at = |offset: isize| ((offset + 0x30) / 4) as usize;
        s[at(CAMERA)..][..3].copy_from_slice(&[x, 5.0, 2.0]);
        s[at(LOOKS)..][..3].copy_from_slice(&looks);
        s[at(SPEED)] = player.2;
        s[at(ON_FOOT)] = f32::from_bits(player.0.into());
        s[at(VEHICLE)] = f32::from_bits(u32::from(player.1) << 8);
        s
    }

    fn address(s: &mut [f32; 28]) -> usize {
        s.as_mut_ptr() as usize + 0x30
    }

    const AHEAD: [f32; 3] = [1.0, 0.0, 0.0];
    const STANDING: (u8, u8, f32) = (1, 0, 0.0);

    /// The state after two seconds of frames of 50 ms at `speed`, and what
    /// the title wrote in the last.
    fn flown(speed: f32, looks: [f32; 3], player: (u8, u8, f32)) -> ([f32; 28], [f32; 28]) {
        let (mut flight, began) = (Flight::NEW, Instant::now());
        let mut last = [[0.0; 28]; 2];
        for i in 0..40u32 {
            let time = Duration::from_millis(50) * i;
            let mut s = state(speed * time.as_secs_f32(), looks, player);
            last[0] = s;
            // SAFETY: the stand-in's state.
            unsafe { flight.step(address(&mut s), began + time) };
            last[1] = s;
        }
        (last[1], last[0])
    }

    #[test]
    fn a_fast_camera_counts_as_a_car_that_goes_its_way() {
        let (s, title) = flown(45.0, AHEAD, STANDING);
        // Velocity and speed, near what it flew; the rest is the title's.
        assert!((s[12] - 45.0).abs() < 0.5 && s[13].abs() < 0.01 && s[15] == 0.0, "{:?}", &s[12..16]);
        assert!((s[16] - 45.0).abs() < 0.5, "{}", s[16]);
        assert_eq!([s[18], s[19], s[20]].map(f32::to_bits), [0, 1 << 8, 0]);
        assert_eq!((&s[..12], s[17], &s[21..]), (&title[..12], title[17], &title[21..]));
        // Sideways, or back.
        for looks in [[0.0, 1.0, 0.0], [-1.0, 0.0, 0.0], [0.28, 0.96, 0.0]] {
            assert_eq!(flown(45.0, looks, STANDING).0[20].to_bits() & 0xFF, 1, "{looks:?}");
        }
        assert_eq!(flown(45.0, [0.4, 0.9, 0.0], STANDING).0[20].to_bits() & 0xFF, 0);
    }

    #[test]
    fn whoever_drives_or_walks_and_a_slow_camera_keep_the_titles_state() {
        for player in [(0, 1, 40.0), (0, 1, 0.0), (0, 0, 30.0), (1, 0, 5.0), (1, 1, 0.0)] {
            let (s, title) = flown(45.0, AHEAD, player);
            assert_eq!(s.map(f32::to_bits), title.map(f32::to_bits), "{player:?}");
        }
        for speed in [0.0, 9.0] {
            let (s, title) = flown(speed, AHEAD, STANDING);
            assert_eq!(s.map(f32::to_bits), title.map(f32::to_bits), "{speed}");
        }
    }

    #[test]
    fn a_jump_or_a_long_pause_is_no_way() {
        let mut flight = Flight::NEW;
        let began = Instant::now();
        let mut step = |x: f32, ms: u64| {
            let mut s = state(x, AHEAD, STANDING);
            // SAFETY: the stand-in's state.
            unsafe { flight.step(address(&mut s), began + Duration::from_millis(ms)) };
            s[19].to_bits() >> 8 & 1
        };
        assert_eq!(step(0.0, 0), 0);
        assert_eq!(step(5000.0, 50), 0, "it was put there");
        assert_eq!(step(5001.0, 100), 0, "one short step after it is not fast yet");
        assert_eq!(step(5100.0, 5000), 0, "nobody knows how it got there");
        // A step like a car's, again and again, is.
        let steps: Vec<u32> = (1..10).map(|i| step(5100.0 + 2.0 * i as f32, 5000 + 50 * i)).collect();
        assert_eq!(steps[8], 1, "{steps:?}");
        // And so is a long one, in a frame that takes as long.
        assert_eq!([step(5126.0, 5650), step(5128.0, 5700)], [1, 1], "a car does not stop for a slow frame");
    }
}

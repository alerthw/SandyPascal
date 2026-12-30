//! How loud the game's streams are: the player's volume, and nothing while another window is in front if it is to be silent then.
//!
//! COROQ sets the volume of the program's session, which Windows keeps for the next run: a game that ended while it was mute stayed so. The volume
//! of a stream ends with the stream, so there is nothing to put back. The engine has two streams on an output; [`crate::proxy`] hands them over here as
//! they are made. A thread of ours follows the changes, for a call to Windows may take a moment and the menu's thread must not wait. There is none as
//! long as the volume is whole and nothing is to be muted.
use std::sync::{Condvar, Mutex};
use std::time::Duration;

use windows::Win32::Media::Audio::{IAudioStreamVolume, ISpatialAudioObjectRenderStream};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

use crate::{choice, endpoint, guard, lock};

/// What a stream's volume can be set through.
struct Stream(IAudioStreamVolume);

// SAFETY: the sound interfaces of Windows may be called from any thread.
unsafe impl Send for Stream {}

struct Level {
    streams: Vec<Stream>,
    /// What they were set to last.
    set: f32,
    /// The game's window was in front when it was looked at last.
    front: bool,
    followed: bool,
    /// The output was handed to the engine by [`crate::proxy`], so its streams come by here.
    ours: bool,
}

static LEVEL: Mutex<Level> = Mutex::new(Level { streams: Vec::new(), set: 1.0, front: true, followed: false, ours: false });
static CHANGED: Condvar = Condvar::new();
/// How often it is looked which window is in front, while that matters.
const LOOKS: Duration = Duration::from_millis(200);

/// How loud the streams are to be.
fn wanted(volume: u8, mutes: bool, front: bool) -> f32 {
    if mutes && !front { 0.0 } else { f32::from(volume) / 100.0 }
}

/// Whether anything is wanted of the streams.
pub fn matters() -> bool {
    choice::volume() != 100 || choice::mutes_in_background()
}

/// Whether a window of this program is in front; none is for a moment while one goes and another comes.
fn front() -> Option<bool> {
    let mut process = 0;
    // SAFETY: plain questions, and room for the answer.
    unsafe {
        let window = GetForegroundWindow();
        if window.is_invalid() {
            return None;
        }
        GetWindowThreadProcessId(window, Some(&mut process));
        Some(process == GetCurrentProcessId())
    }
}

/// How loud the game is now, from 0 to 1: for sounds the program makes beside the game's.
pub fn loudness() -> f32 {
    wanted(choice::volume(), choice::mutes_in_background(), front().unwrap_or(true))
}

fn set(stream: &Stream, to: f32) -> windows::core::Result<()> {
    // SAFETY: Windows' interface, and as many volumes as it says it has channels.
    unsafe {
        let channels = stream.0.GetChannelCount()?;
        stream.0.SetAllVolumes(&vec![to; channels as usize])
    }
}

impl Level {
    fn follow(&mut self) {
        if let Some(front) = front() {
            self.front = front;
        }
        let to = wanted(choice::volume(), choice::mutes_in_background(), self.front);
        if to == self.set {
            return;
        }
        let mut all = true;
        for stream in &self.streams {
            if let Err(e) = set(stream, to) {
                // (The stream may be over already: the output is gone. The next one gets its volume when it is made.)
                once!(info, "sound: a stream did not take its volume: {e}");
                all = false;
            }
        }
        // (Otherwise it is tried again at the next look.)
        if all {
            self.set = to;
        }
    }
}

/// The engine made a stream, which has not begun to play.
pub fn made(stream: &ISpatialAudioObjectRenderStream) {
    // SAFETY: Windows' interface.
    let volume = match unsafe { stream.GetService::<IAudioStreamVolume>() } {
        Ok(volume) => Stream(volume),
        Err(e) => {
            once!(warn, "sound: Windows has no volume for the game's streams, so it stays whole: {e}");
            return;
        }
    };
    let mut level = lock(&LEVEL);
    level.streams.push(volume);
    // Before its first sample is heard.
    level.set = f32::NAN;
    level.follow();
    start(&mut level);
}

/// The engine is about to begin on an output: the streams it had are over. (Whoever still holds one holds the output.) `ours`: the new ones come here.
pub fn over(ours: bool) {
    let mut level = lock(&LEVEL);
    level.streams.clear();
    level.ours = ours;
}

/// The volume or the muting is another now.
pub fn changed() {
    let mut level = lock(&LEVEL);
    start(&mut level);
    let missing = matters() && !level.ours;
    drop(level);
    CHANGED.notify_one();
    if missing {
        // The streams that play were made while nothing was wanted of them.
        endpoint::begin_anew();
    }
}

fn start(level: &mut Level) {
    if !level.followed && matters() {
        level.followed = std::thread::Builder::new().name("sound: volume".into()).spawn(|| guard((), follow)).is_ok();
    }
}

fn follow() {
    let mut level = lock(&LEVEL);
    loop {
        level.follow();
        level = if choice::mutes_in_background() {
            CHANGED.wait_timeout(level, LOOKS).unwrap_or_else(|e| e.into_inner()).0
        } else {
            CHANGED.wait(level).unwrap_or_else(|e| e.into_inner())
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_game_in_the_background_is_silent_only_if_it_is_asked_to_be() {
        assert_eq!([(100, false, true), (100, false, false), (100, true, true), (45, false, false), (45, true, true), (0, false, true)].map(|(v, m, f)| wanted(v, m, f)), [
            1.0, 1.0, 1.0, 0.45, 0.45, 0.0
        ]);
        assert_eq!([100, 45].map(|volume| wanted(volume, true, false)), [0.0; 2]);
        assert!(!matters(), "nothing is wanted by default");
    }
}

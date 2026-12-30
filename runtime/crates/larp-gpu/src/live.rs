//! Switches that a test flips while the title runs, so that both ways of
//! doing something are measured in one session, in turns, on the same road:
//! two runs of one build differ more than most of these changes do.
//!
//! Each starts as its variable says ([`ALL`]). With `LARP_LIVE_SWITCHES=1`
//! the file `live-switches.txt` beside the program is looked at twice a
//! second and read again when it was written (any other value names the
//! file): lines of `name=0` or `name=1`. `all=1` is what the title starts
//! with, so a switch that starts off stays off, and `all=0` is none of them.
//! Neither touches `generation` and `as_driven`, which are no ways of doing
//! something but what a test is run with, and both end what a test asked of
//! `water_hits`. A switch the file does not name stays as it is. Each change
//! is logged, which is how a run's frames are told apart afterwards.
//!
//! A line of `set.<name>=<choice>` asks for one of the title's own settings,
//! named as in the settings file, for this run only ([`settings_asked`]):
//! the settings' code gives it to the title as a change in the menu, and
//! neither the file nor the menu's value changes.
//!
//! A line of `fsr.<name>=<number>` sets one of the upscaler's tuning values
//! (`crate::fsr::tuning`), for as long as it stands there.
//!
//! A line of `take=<name>` asks for a take of the next frames
//! (`crate::takes`).
//!
//! What stands behind a switch must stand a flip at any moment: whatever the
//! one way has queued, the other finishes.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

/// What makes long frames shorter, by the part it changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum Live {
    /// The title's texture residency update, on its own thread.
    MipUpdates,
    /// Texture copies and slot updates ahead of a submission.
    TextureCopies,
    /// Waits of a submission for the translating threads.
    Waits,
    /// Heap and buffer uploads, and what a submission sets up.
    Uploads,
    /// When the frames are presented.
    Presents,
    /// When the title's ticks begin while frames are generated.
    Pacing,
    /// The title's urgent reads are served in the order they were sent.
    ReadOrder,
    /// Nothing takes the processor from the two threads that read first.
    Shield,
    /// One dispatch for a submission's small copies in place of a command
    /// each.
    Scatter,
    /// The buffers of copies of title memory in the PC's memory, made by
    /// the hundred in a burst of copies between small buffers.
    CopyBursts,
    /// The title's texture jobs are spread over frames, and the views it
    /// writes only to take levels away are not made.
    TextureWork,
    /// A block of the title's files is kept decoded only once it is asked for
    /// again, and a new one takes the shortest way to where it goes.
    Readers,
    /// What a draw of the title's lists costs to translate.
    Translation,
    /// The title's thread that builds the next frame has the priority of the job
    /// threads it waits for.
    Handover,
    /// What the layer itself has the card do in a frame.
    CardWork,
    /// The copies of textures that nobody asked for yet are recorded ahead of
    /// the submission they go with, on a thread of the layer's own.
    TextureSends,
    /// A read of the title's that everything behind it waits for does not
    /// stand behind other programs.
    Loading,
    /// How fine the textures of what a fast car passes may get.
    SpeedRule,
    /// How many texture jobs the title's streaming thread makes a round, and
    /// what goes first in them.
    TextureJobs,
    /// The title's streaming thread does not stand behind all the others.
    StreamThread,
    /// With that, it goes ahead of those with the normal priority for a part of
    /// the time. Starts off: the world comes sooner still, but the slowest frames
    /// get slower (the 1 % low a frame a second less in fast drives).
    StreamFirst,
    /// The title's thread that sends the reads for the pieces of the world does
    /// not stand behind all the others.
    Loader,
    /// As many of the title's requests are under way as frames as long as
    /// these need, in place of the number meant for 30 a second, and what
    /// was read for them is looked for before the frame is over.
    StreamPace,
    /// The world is asked for a second of way earlier. Starts off: it brought
    /// nothing in the title, but asked for half as much again.
    LookAhead,
    /// Small sway of leaves is left out of the motion vectors the upscaler and
    /// frame generation are given while the camera stands still
    /// (`crate::foliage`).
    Foliage,
    /// The generated pictures are filled the second way, sharper and
    /// steadier beside the real ones (`crate::mvfg`).
    Between,
    /// The water's mirror rays look for what they meet in finer steps. Starts
    /// off: mirrored crowns get fuller, and so darker, which is to be seen first.
    Water,
    /// The upscaler's tuning values that were asked for
    /// (`crate::fsr::tuning`); AMD's own without it.
    Tuning,
    /// A camera that a test flies along a road counts as a car: not a way of
    /// doing something, and off unless a test asks for it.
    AsDriven,
    /// The water mirrors what is in the picture, not the sky alone: not a
    /// way of doing something, but what a test compares it with.
    WaterHits,
    /// A background thread is no lower than the title's while it has a lock
    /// they need (`crate::lent`).
    Locks,
    /// The water's mirror changes less from picture to picture where hits and
    /// misses of its rays mix, as bright as before (`crate::water_calm`).
    /// Starts off: not yet seen in the title.
    WaterCalm,
    /// Lit signs and lamps that move over dark ground stay in the generated
    /// pictures: the second way's rule for letters on the screen gives way
    /// where the scene's own motion tells what is there (`crate::mvfg`).
    /// Nothing without `Between`.
    Letters,
    /// Frame generation, where it was asked for: not a way of doing
    /// something, but what a test compares it with.
    Generation,
}

/// Each switch, its name in the file, its variable, and how it starts
/// without one.
const ALL: [(Live, &str, &str, bool); 34] = [
    (Live::MipUpdates, "mip_updates", "LARP_SMOOTH_MIP_UPDATES", true),
    (Live::TextureCopies, "texture_copies", "LARP_SMOOTH_TEXTURE_COPIES", true),
    (Live::Waits, "waits", "LARP_SMOOTH_WAITS", true),
    (Live::Uploads, "uploads", "LARP_SMOOTH_UPLOADS", true),
    (Live::Presents, "presents", "LARP_SMOOTH_PRESENTS", true),
    (Live::Pacing, "pacing", "LARP_SMOOTH_PACING", true),
    (Live::ReadOrder, "read_order", "LARP_LIVE_READ_ORDER", true),
    (Live::Shield, "shield", "LARP_LIVE_SHIELD", true),
    (Live::Scatter, "scatter", "LARP_LIVE_SCATTER", true),
    (Live::CopyBursts, "copy_bursts", "LARP_SMOOTH_COPY_BURSTS", true),
    (Live::TextureWork, "texture_work", "LARP_SMOOTH_TEXTURE_WORK", true),
    (Live::Readers, "readers", "LARP_SMOOTH_READERS", true),
    (Live::Translation, "translation", "LARP_SMOOTH_TRANSLATION", true),
    (Live::Handover, "handover", "LARP_SMOOTH_HANDOVER", true),
    (Live::CardWork, "card_work", "LARP_SMOOTH_CARD_WORK", true),
    (Live::TextureSends, "texture_sends", "LARP_SMOOTH_TEXTURE_SENDS", true),
    (Live::Loading, "loading", "LARP_SMOOTH_LOADING", true),
    (Live::SpeedRule, "speed_rule", "LARP_SMOOTH_SPEED_RULE", true),
    (Live::TextureJobs, "texture_jobs", "LARP_SMOOTH_TEXTURE_JOBS", true),
    (Live::StreamThread, "stream_thread", "LARP_SMOOTH_STREAM_THREAD", true),
    (Live::StreamFirst, "stream_first", "LARP_SMOOTH_STREAM_FIRST", false),
    (Live::Loader, "loader", "LARP_SMOOTH_LOADER", true),
    (Live::StreamPace, "stream_pace", "LARP_SMOOTH_STREAM_PACE", true),
    (Live::LookAhead, "look_ahead", "LARP_LIVE_LOOK_AHEAD", false),
    (Live::Foliage, "foliage", "LARP_LIVE_FOLIAGE", true),
    (Live::Between, "between", "LARP_LIVE_BETWEEN", true),
    (Live::Water, "water", "LARP_LIVE_WATER", false),
    (Live::Tuning, "tuning", "LARP_LIVE_TUNING", true),
    (Live::AsDriven, "as_driven", "LARP_LIVE_AS_DRIVEN", false),
    (Live::WaterHits, "water_hits", "LARP_LIVE_WATER_HITS", true),
    (Live::Locks, "locks", "LARP_SMOOTH_LOCKS", true),
    (Live::WaterCalm, "water_calm", "LARP_LIVE_WATER_CALM", false),
    (Live::Letters, "letters", "LARP_LIVE_LETTERS", true),
    (Live::Generation, "generation", "LARP_LIVE_GENERATION", true),
];

static ON: LazyLock<[AtomicBool; ALL.len()]> = LazyLock::new(|| {
    let on = ALL.map(|(_, _, variable, own)| AtomicBool::new(start(variable, own)));
    if let Some(file) = file(std::env::var("LARP_LIVE_SWITCHES").ok().as_deref()) {
        let watcher = std::thread::Builder::new().name("larp-live-switches".into()).spawn(move || watch(&file));
        if let Err(e) = watcher {
            tracing::warn!(error = %e, "no thread to read LARP_LIVE_SWITCHES");
        }
    }
    on
});

/// How a switch starts: as its variable says, or as `own` without one.
fn start(variable: &str, own: bool) -> bool {
    switch(std::env::var(variable).ok().as_deref()).unwrap_or(own)
}

/// Whether `switch` is on now. Two loads: cheap enough for a draw.
#[inline]
pub fn on(switch: Live) -> bool {
    ON[switch as usize].load(Ordering::Relaxed)
}

/// The title's settings the file asked for, by name and choice, until they
/// are taken, and whether there are any.
static SETTINGS: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());
static SETTINGS_ASKED: AtomicBool = AtomicBool::new(false);

/// The title's settings the file asked for since the last call. One load
/// while there are none: it is asked every frame.
#[inline]
pub fn settings_asked() -> Vec<(String, String)> {
    if !SETTINGS_ASKED.load(Ordering::Relaxed) {
        return Vec::new();
    }
    let mut asked = SETTINGS.lock().unwrap_or_else(PoisonError::into_inner);
    SETTINGS_ASKED.store(false, Ordering::Relaxed);
    std::mem::take(&mut *asked)
}

/// Settings asked by the engine itself (the frame-rate target), queued
/// after any the file asked for and not yet taken.
pub fn ask_settings(more: Vec<(String, String)>) {
    if more.is_empty() {
        return;
    }
    let mut asked = SETTINGS.lock().unwrap_or_else(PoisonError::into_inner);
    asked.extend(more);
    SETTINGS_ASKED.store(true, Ordering::Relaxed);
}

/// As if the file said so.
#[cfg(test)]
pub(crate) fn set(switch: Live, value: bool) {
    ON[switch as usize].store(value, Ordering::Relaxed);
}

/// A switch's value: on, off, or neither.
fn switch(value: Option<&str>) -> Option<bool> {
    match value?.trim().to_ascii_lowercase().as_str() {
        "1" | "on" | "true" | "yes" => Some(true),
        "0" | "off" | "false" | "no" => Some(false),
        _ => None,
    }
}

/// The file to look at, if any.
fn file(asked: Option<&str>) -> Option<PathBuf> {
    let asked = asked.map(str::trim).filter(|v| !v.is_empty())?;
    match switch(Some(asked)) {
        Some(false) => None,
        Some(true) => Some(std::env::current_exe().ok()?.with_file_name("live-switches.txt")),
        None => Some(PathBuf::from(asked)),
    }
}

/// What the file's text asks of each switch, the last line that names it.
fn read(text: &str) -> [Option<bool>; ALL.len()] {
    let mut asked = [None; ALL.len()];
    for line in text.lines() {
        let Some((name, value)) = line.split_once('=') else { continue };
        let (name, Some(value)) = (name.trim(), switch(Some(value))) else { continue };
        for (i, &(switch, own, variable, first)) in ALL.iter().enumerate() {
            if name.eq_ignore_ascii_case(own) {
                asked[i] = Some(value);
            } else if name.eq_ignore_ascii_case("all") {
                asked[i] = match switch {
                    Live::Generation | Live::AsDriven => asked[i],
                    Live::WaterHits => Some(start(variable, first)),
                    _ => Some(value && start(variable, first)),
                };
            }
        }
    }
    asked
}

/// The title's settings the text asks for, the last line of each name.
fn settings(text: &str) -> Vec<(String, String)> {
    let mut asked: Vec<(String, String)> = Vec::new();
    for line in text.lines() {
        let Some((name, choice)) = line.split_once('=') else { continue };
        let (Some(name), choice) = (name.trim().strip_prefix("set."), choice.trim()) else { continue };
        if !name.is_empty() && !choice.is_empty() {
            asked.retain(|(earlier, _)| earlier != name);
            asked.push((name.to_owned(), choice.to_owned()));
        }
    }
    asked
}

fn watch(file: &std::path::Path) {
    tracing::info!(file = %file.display(), "live switches: looking at the file twice a second");
    let mut seen: Option<SystemTime> = None;
    loop {
        let written = std::fs::metadata(file).and_then(|m| m.modified()).ok();
        if written.is_some() && written != seen {
            // (A file still being written reads short: the next look finds a
            // later time and reads it again.)
            if let Ok(text) = std::fs::read_to_string(file) {
                seen = written;
                let mut changed = false;
                for (own, asked) in ON.iter().zip(read(&text)) {
                    if let Some(value) = asked {
                        changed |= own.swap(value, Ordering::Relaxed) != value;
                    }
                }
                let settings = settings(&text);
                let now: Vec<String> = ALL
                    .iter()
                    .map(|&(switch, name, ..)| format!("{name}={}", u8::from(on(switch))))
                    .chain(settings.iter().map(|(name, choice)| format!("set.{name}={choice}")))
                    .collect();
                if !settings.is_empty() {
                    let mut asked = SETTINGS.lock().unwrap_or_else(PoisonError::into_inner);
                    *asked = settings;
                    SETTINGS_ASKED.store(true, Ordering::Relaxed);
                }
                tracing::info!(changed, "live switches: {}", now.join(" "));
                crate::fsr::tuning::asked(&text);
                // (After what a take in the same text is to show.)
                crate::takes::asked(&text);
            }
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_switch_stands_at_its_own_place() {
        for (i, (switch, ..)) in ALL.iter().enumerate() {
            assert_eq!(*switch as usize, i);
        }
    }

    #[test]
    fn the_last_line_that_names_a_switch_decides() {
        assert_eq!(read(""), [None; ALL.len()]);
        let none = ALL.map(|(switch, ..)| match switch {
            Live::Generation | Live::AsDriven => None,
            _ => Some(switch == Live::WaterHits),
        });
        assert_eq!(read("all=0"), none);
        let mixed = read("# a remark\nall = 1\r\nwaits=off\nuploads=\nnobody=0\nWaits = 0\npresents = maybe\nscatter=0\ngeneration=0");
        let expected = ALL.map(|(switch, _, _, first)| match switch {
            Live::AsDriven => None,
            Live::Waits | Live::Scatter | Live::Generation => Some(false),
            _ => Some(first),
        });
        assert_eq!(mixed, expected);
    }

    #[test]
    fn all_turns_nothing_on_that_starts_off() {
        let asked = |text: &str, switch: Live| read(text)[switch as usize];
        for (switch, name, ..) in ALL.into_iter().filter(|(switch, _, _, first)| !first && *switch != Live::AsDriven) {
            assert_eq!(asked("all=1", switch), Some(false), "{name}");
            assert_eq!(asked(&format!("all=1\n{name}=1"), switch), Some(true), "{name}");
            assert_eq!(asked(&format!("{name}=1\nall=1"), switch), Some(false), "{name}");
        }
    }

    #[test]
    fn a_camera_counts_as_a_car_only_where_a_test_says_so_by_name() {
        let as_driven = |text| read(text)[Live::AsDriven as usize];
        assert!(!ALL[Live::AsDriven as usize].3);
        assert_eq!(as_driven("all=1"), None);
        assert_eq!(as_driven("as_driven=1\nall=0"), Some(true));
    }

    #[test]
    fn all_ends_what_a_test_asked_of_the_water() {
        let water = |text: &str| {
            let asked = read(text);
            (asked[Live::Water as usize], asked[Live::WaterHits as usize])
        };
        assert_eq!(water("all=1\nwater=1\nwater_hits=0"), (Some(true), Some(false)));
        for text in ["all=1\ngeneration=1", "all=0", "water=1\nwater_hits=0\nall=1"] {
            assert_eq!(water(text), (Some(false), Some(true)), "{text}");
        }
        assert_eq!(water("generation=0"), (None, None));
    }

    #[test]
    fn a_line_asks_for_a_setting_of_the_title() {
        let owned = |list: &[(&str, &str)]| -> Vec<(String, String)> { list.iter().map(|(n, c)| (n.to_string(), c.to_string())).collect() };
        assert_eq!(settings("all=1\ngeneration=0\n# set.a=1\n"), []);
        let text = "all=0\r\n set.lod = 1.5\nset.=3\nset.trees=\nset.lod=default\nset.shadows=on\n";
        assert_eq!(settings(text), owned(&[("lod", "default"), ("shadows", "on")]));
        // Such a line is no switch, and a switch's no setting.
        assert_eq!(read("set.waits=0\nset.all=0"), [None; ALL.len()]);
        assert_eq!(settings_asked(), []);
        *SETTINGS.lock().unwrap() = owned(&[("lod", "1")]);
        SETTINGS_ASKED.store(true, Ordering::Relaxed);
        assert_eq!(settings_asked(), owned(&[("lod", "1")]));
        assert_eq!(settings_asked(), []);
    }

    #[test]
    fn the_variable_names_a_file_or_turns_it_on() {
        assert_eq!(file(None), None);
        assert_eq!(file(Some(" ")), None);
        assert_eq!(file(Some("0")), None);
        assert_eq!(file(Some("1")).unwrap().file_name().unwrap(), "live-switches.txt");
        assert_eq!(file(Some("C:/a/b.txt")), Some(PathBuf::from("C:/a/b.txt")));
    }
}

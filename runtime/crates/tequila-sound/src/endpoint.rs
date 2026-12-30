//! The output the engine plays through, when the one Windows names will not do.
//!
//! The engine plays through Windows' spatial sound and asks the default output for it, no other. Some outputs have none (those that programs of
//! headsets put in the place of the real ones, for example), and the game would stay silent. The engine's own function goes first here, as always;
//! only when it fails are other ways tried, each through that same function: the same output with the engine's switch for plain stereo, then every
//! other output there is, the likeliest first.
//!
//! When it begins the engine asks once. When it has lost an output later (one was unplugged, or Windows names another), a thread of its own asks
//! ten times a second until something works. An output that was just plugged in may need a moment, and must not lose the game's sound to another
//! one for that: so then it is tried alone for a second, and what is wrong is said once and not each time.
//!
//! The engine says that every output is worn on the head, and then a receiver with 5.1 loudspeakers gets two channels made for headphones. So what is
//! passed on, from the first time, is what Windows knows of the output ([`Seen`]), or what `LARP_AUDIO_HEADPHONES` says.
//!
//! Its thread begins to ask when Windows reports a change of outputs or when a stream breaks off, and there is neither if none was ever begun, or if
//! another program had the right output for itself and gives it back. So somebody here tells the engine then ([`watch`]).
//!
//! The player may have chosen an output ([`crate::choice`]). It goes before the one Windows names; while it is not there, or does not work, everything
//! is as above, and as soon as it lets others in the engine is told to begin anew. The same telling makes a change of the choice count at once.
use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering::*};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Media::Audio::{
    AUDCLNT_SHAREMODE_SHARED, DEVICE_STATE_ACTIVE, IAudioClient, IMMDevice, IMMDeviceEnumerator, ISpatialAudioClient, MMDeviceEnumerator, eRender,
};
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PropVariantClear};
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, STGM_READ};
use windows::Win32::System::Variant::{VT_LPWSTR, VT_UI4};
use windows::core::{GUID, HSTRING, Interface};

use crate::choice::{self, Speakers};
use crate::{guard, level, lock, program, proxy};

/// The engine's function: its object, the output, whether that is worn on the head, whether it is another than before, its settings; whether it
/// worked ([`yes`]).
type Begin = unsafe extern "system" fn(*mut c_void, *mut c_void, u32, u32, *const c_void) -> u32;

/// Where it can be called once ours stands in its place.
pub static ENGINES: AtomicUsize = AtomicUsize::new(0);

/// The engine's yes or no is the lowest byte; the others are whatever was in the register.
fn yes(word: u32) -> bool {
    word & 0xFF != 0
}

/// Failures in a row. It begins as if there had been [`PATIENCE`] of them already, for at the start the engine asks only once.
static FAILED: AtomicU32 = AtomicU32::new(PATIENCE);
/// So many failures are the engine's own matter; after them others are tried, at the next one and then at every so many.
const PATIENCE: u32 = 10;
const EVERY: u32 = 20;

/// At a failure with so many `before` it: whether to try other outputs, and whether to say why.
fn others_too(before: u32) -> (bool, bool) {
    let more = before.checked_sub(PATIENCE);
    (more.is_some_and(|more| more.is_multiple_of(EVERY)), more == Some(0))
}

/// # Safety
/// The engine's arguments.
pub unsafe extern "system" fn begin(this: *mut c_void, output: *mut c_void, worn: u32, changed: u32, settings: *const c_void) -> u32 {
    match ENGINES.load(Acquire) {
        0 => 0,
        // SAFETY: the engine's function, whose place this one took, and its own arguments.
        engines => unsafe {
            // (What is chosen from here on asks for another beginning.)
            lock(&WATCH).anew = None;
            let engines = std::mem::transmute::<usize, Begin>(engines);
            let asked = asked(std::env::var("LARP_AUDIO_HEADPHONES").ok().as_deref());
            if let Some(answer) = guard(None, || on_the_chosen(engines, asked, this, output, worn, changed, settings)) {
                if yes(answer) {
                    became(this, Now::Plays);
                }
                return answer;
            }
            let seen = guard(Seen::default(), || IMMDevice::from_raw_borrowed(&output).map(see).unwrap_or_default());
            begin_with(engines, asked, seen, this, output, worn, changed, settings)
        },
    }
}

/// Begins on the output the player chose, if he did, it is there and it works; none: it is the turn of the one Windows names. (A failure that will pass,
/// for some outputs take a moment between two beginnings, is the answer for as long as the engine has patience.)
///
/// # Safety
/// The engine's function and arguments.
unsafe fn on_the_chosen(
    engines: Begin,
    asked: Option<bool>,
    this: *mut c_void,
    named: *mut c_void,
    engine_says: u32,
    changed: u32,
    settings: *const c_void,
) -> Option<u32> {
    let chosen = choice::output()?;
    let output = by_id(&chosen.id).filter(there);
    // SAFETY: the output is the engine's as long as it is in here.
    let of_windows = unsafe { IMMDevice::from_raw_borrowed(&named) }.and_then(id_of);
    if of_windows.is_some_and(|id| id.eq_ignore_ascii_case(&chosen.id)) {
        return None;
    }
    let Some(output) = output else {
        say_once(&chosen, "is not there");
        return None;
    };
    rich_again(Some(&output));
    let seen = see(&output);
    let worn = seen.worn(asked, engine_says);
    say_how(seen, asked, yes(worn));
    // SAFETY: by contract; the output is held until it is done.
    let begin = || unsafe { call(engines, this, output.as_raw(), worn, changed, settings) };
    let mut answer = begin();
    if !yes(answer) {
        // SAFETY: the engine's switch.
        answer = unsafe { in_stereo(program::stereo_switch(), begin) };
        if yes(answer) {
            stereo_for(id_of(&output));
        }
    }
    if !yes(answer) {
        if FAILED.load(Relaxed) < PATIENCE {
            FAILED.fetch_add(1, Relaxed);
            return Some(0);
        }
        say_once(&chosen, "does not play the game's sound now");
        return None;
    }
    *lock(&MISSED) = None;
    tracing::info!("sound: plays on {}, which the player chose (worn on the head: {}, another than before: {})", chosen.name, yes(worn), yes(changed));
    guard((), || say_what(&output));
    FAILED.store(0, Relaxed);
    Some(answer)
}

/// The chosen output that was last said to be missing: the engine may ask ten times a second.
static MISSED: Mutex<Option<String>> = Mutex::new(None);

fn say_once(chosen: &choice::Output, why: &str) {
    if lock(&MISSED).replace(chosen.id.clone()).as_ref() != Some(&chosen.id) {
        tracing::warn!("sound: {}, which the player chose, {why}: the sound goes there as soon as it can", chosen.name);
    }
}

/// How it is once the engine plays on the output Windows names, or on another in its place: as it should be, unless the player chose one that is none of
/// these.
fn now_on(output: Option<&IMMDevice>) -> Now {
    match choice::output() {
        Some(chosen) if output.and_then(id_of).is_none_or(|id| !id.eq_ignore_ascii_case(&chosen.id)) => Now::Elsewhere(chosen.id),
        _ => Now::Plays,
    }
}

// ---- What Windows tells of its outputs ---------------------------------------------------------------------------------------------------------
//
// The engine gave up its output and began anew whenever any device went away, and whenever any became the usual one, microphones too: a controller
// that is unplugged has both. Some receivers and soundbars that get a bitstream (Dolby Atmos) stay silent after that. So it only hears of what
// concerns the output it plays on. `LARP_AUDIO_RESTART_ANY=1`: of everything, as before.

/// Windows' name for the output the engine plays on; none while it has none.
static PLAYING: Mutex<Option<String>> = Mutex::new(None);

/// Whether the engine has to hear that the output `id` is gone.
fn is_lost(playing: Option<&str>, id: Option<&str>) -> bool {
    playing.zip(id).is_none_or(|(playing, id)| playing.eq_ignore_ascii_case(id))
}

/// Whether it has to hear that `id` is the usual device now. `sound`: for playing, not for recording. Not if it plays there already, or where the player
/// wants it.
fn is_another(playing: Option<&str>, chosen: Option<&str>, sound: bool, id: Option<&str>) -> bool {
    let plays_on = |id: Option<&str>| playing.zip(id).is_some_and(|(playing, id)| playing.eq_ignore_ascii_case(id));
    sound && !plays_on(id) && !plays_on(chosen)
}

fn hears_all() -> bool {
    static ALL: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ALL.get_or_init(|| std::env::var("LARP_AUDIO_RESTART_ANY").is_ok_and(|v| v.trim() == "1"))
}

/// # Safety
/// Null, or a text of Windows'.
unsafe fn text(id: *const u16) -> Option<String> {
    // SAFETY: by contract.
    (!id.is_null()).then(|| unsafe { windows::core::PCWSTR(id).to_string() }.ok()).flatten()
}

/// `IMMNotificationClient::OnDeviceStateChanged` of the engine's object.
///
/// # Safety
/// Windows' arguments.
pub unsafe extern "system" fn state_changed(this: *mut c_void, id: *const u16, state: u32) -> i32 {
    // (Disabled, not there, unplugged: the engine looks at no other.)
    if matches!(state, 2 | 4 | 8) {
        let hears = guard(true, || {
            // SAFETY: Windows' text, for as long as this call.
            let id = unsafe { text(id) };
            let hears = hears_all() || is_lost(lock(&PLAYING).as_deref(), id.as_deref());
            if !hears {
                tracing::info!("sound: another device is gone, and the sound goes on as it is");
            }
            hears
        });
        if hears {
            program::heard_a_change(this as usize);
        }
    }
    0
}

/// `IMMNotificationClient::OnDefaultDeviceChanged` of the engine's object.
///
/// # Safety
/// Windows' arguments.
pub unsafe extern "system" fn usual_changed(this: *mut c_void, flow: i32, _role: i32, id: *const u16) -> i32 {
    let hears = guard(true, || {
        // SAFETY: Windows' text, for as long as this call.
        let id = unsafe { text(id) };
        let chosen = choice::output();
        let hears = hears_all() || is_another(lock(&PLAYING).as_deref(), chosen.as_ref().map(|c| c.id.as_str()), flow == eRender.0, id.as_deref());
        if !hears {
            tracing::info!("sound: Windows has another usual device (flow {flow}), and the sound goes on as it is");
        }
        hears
    });
    if hears {
        program::heard_a_change(this as usize);
    }
    0
}

/// The engine's function with an output as the player wants it seen ([`proxy`]), else as it is; and what it plays on from then on.
///
/// # Safety
/// The engine's function and arguments.
unsafe fn call(engines: Begin, this: *mut c_void, output: *mut c_void, worn: u32, changed: u32, settings: *const c_void) -> u32 {
    // SAFETY: by contract; the output is somebody's as long as it is in here.
    let (answer, id) = unsafe {
        let answer = call_seen(engines, this, output, worn, changed, settings);
        (answer, guard(None, || IMMDevice::from_raw_borrowed(&output).and_then(id_of)))
    };
    *lock(&PLAYING) = id.filter(|_| yes(answer));
    answer
}

/// # Safety
/// The engine's function and arguments.
unsafe fn call_seen(engines: Begin, this: *mut c_void, output: *mut c_void, worn: u32, changed: u32, settings: *const c_void) -> u32 {
    // SAFETY: the output is somebody's as long as it is in here.
    let around = guard(None, || unsafe { IMMDevice::from_raw_borrowed(&output) }.and_then(proxy::around));
    level::over(around.is_some());
    if let Some(around) = around {
        // SAFETY: by contract; the engine keeps nothing of the output itself.
        let answer = unsafe { engines(this, around.as_raw(), worn, changed, settings) };
        if yes(answer) {
            return answer;
        }
        level::over(false);
    }
    // SAFETY: by contract.
    unsafe { engines(this, output, worn, changed, settings) }
}

/// What `LARP_AUDIO_HEADPHONES` asks for: `1` headphones, `0` loudspeakers, and nothing (`auto`) that each output is taken for what it is.
fn asked(value: Option<&str>) -> Option<bool> {
    match value.map(str::trim) {
        Some("1") => Some(true),
        Some("0") => Some(false),
        _ => None,
    }
}

/// What tells whether an output is worn on the head.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Seen {
    /// Windows' `EndpointFormFactor`.
    pub form: Option<u32>,
    /// How many channels Windows mixes for it.
    pub channels: Option<u16>,
    /// It is a controller, two of whose four channels shake it.
    pad: bool,
    /// The loudspeakers the player chose.
    speakers: Speakers,
}

impl Seen {
    /// Whether it is worn on the head: not with the loudspeakers of 5.1 or 7.1 chosen, which the engine does not mix for ears; as `asked`, else by its
    /// form, else not if it has more than two channels, else as the engine says (`otherwise`).
    fn worn(self, asked: Option<bool>, otherwise: u32) -> u32 {
        match (asked, self.form) {
            _ if matches!(self.speakers, Speakers::Surround51 | Speakers::Surround71) => 0,
            (Some(asked), _) => u32::from(asked),
            // (For ears the engine gives it two channels, and those are its loudspeaker's.)
            (None, _) if self.pad => 1,
            (None, Some(3 | 5)) => 1,
            (None, Some(1 | 2 | 7..=9)) => 0,
            _ if self.channels.is_some_and(|channels| channels > 2) => 0,
            _ => otherwise,
        }
    }
}

/// What was said last of how an output is taken: the engine may ask ten times a second.
static SAID: Mutex<Option<(Seen, Option<bool>, bool)>> = Mutex::new(None);

fn say_how(seen: Seen, asked: Option<bool>, worn: bool) {
    if lock(&SAID).replace((seen, asked, worn)) != Some((seen, asked, worn)) {
        let form = match seen.form {
            Some(0) => "remote",
            Some(1) => "speakers",
            Some(2) => "line out",
            Some(3) => "headphones",
            Some(5) => "headset",
            Some(6) => "handset",
            Some(7) => "digital passthrough",
            Some(8) => "SPDIF",
            Some(9) => "HDMI or DisplayPort",
            _ => "unknown",
        };
        tracing::info!(
            "sound: the output is {form} (form {:?}, channels {:?}), taken for {} (LARP_AUDIO_HEADPHONES={})",
            seen.form,
            seen.channels,
            if worn { "headphones" } else { "loudspeakers" },
            asked.map_or("auto", |asked| if asked { "1" } else { "0" }),
        );
    }
}

/// # Safety
/// The engine's function and arguments.
#[allow(clippy::too_many_arguments)]
unsafe fn begin_with(
    engines: Begin,
    asked: Option<bool>,
    seen: Seen,
    this: *mut c_void,
    output: *mut c_void,
    engine_says: u32,
    changed: u32,
    settings: *const c_void,
) -> u32 {
    let worn = seen.worn(asked, engine_says);
    guard((), || say_how(seen, asked, yes(worn)));
    // SAFETY: by contract; only the output and how it is worn may be others.
    let begin = move |output, worn| unsafe { call(engines, this, output, worn, changed, settings) };
    // SAFETY: the output is the engine's as long as it is in here.
    let named = unsafe { IMMDevice::from_raw_borrowed(&output) };
    guard((), || rich_again(named));
    let mut answer = begin(output, worn);
    if yes(answer) {
        tracing::info!("sound: plays on the output Windows names (worn on the head: {}, another than before: {})", yes(worn), yes(changed));
        guard((), || named.into_iter().for_each(say_what));
        became(this, guard(Now::Plays, || now_on(named)));
    } else if let (true, say) = others_too(FAILED.fetch_add(1, Relaxed)) {
        answer = guard(0, || {
            let (answer, now) = elsewhere(named, worn, &|seen| seen.worn(asked, engine_says), program::stereo_switch(), &begin, say);
            became(this, now);
            answer
        });
    }
    if yes(answer) {
        FAILED.store(0, Relaxed);
    }
    answer
}

// ---- Who tells the engine that it could begin again --------------------------------------------------------------------------------------

/// What came of the last try.
#[derive(Clone, Debug, PartialEq)]
enum Now {
    Plays,
    /// No output would.
    Silent,
    /// It plays on another one, for somebody has the one Windows names for himself, or the one the player chose is not there: this one.
    Elsewhere(String),
}

struct Watch {
    /// The engine's object of the last try.
    object: usize,
    now: Now,
    /// Something was chosen then for which the engine has to begin anew, and it has not yet.
    anew: Option<Instant>,
    /// There is somebody who watches.
    watched: bool,
}

static WATCH: Mutex<Watch> = Mutex::new(Watch { object: 0, now: Now::Plays, anew: None, watched: false });
static BECAME: Condvar = Condvar::new();
/// The outputs are looked at so often while something is not as it should be.
const LOOKS: Duration = Duration::from_secs(2);

/// How often the engine was told to go back to the right output although it could not begin there: once too often, and it stays where it is. There is a
/// gap in the sound each time.
#[derive(Default)]
struct Back {
    last: Option<Instant>,
    in_vain: u32,
}

impl Back {
    fn may(&mut self, now: Instant) -> bool {
        const TRIES: u32 = 3;
        // (Somebody took the output again much later: that is another matter.)
        if self.last.take().is_some_and(|last| now.duration_since(last) < Duration::from_secs(60)) {
            self.in_vain += 1;
        } else if self.in_vain < TRIES {
            self.in_vain = 0;
        }
        self.in_vain < TRIES
    }
}

fn became(this: *mut c_void, now: Now) {
    let mut watch = lock(&WATCH);
    (watch.object, watch.now) = (this as usize, now);
    let needed = watch.now != Now::Plays;
    somebody_watches(watch, needed);
}

fn somebody_watches(mut watch: std::sync::MutexGuard<Watch>, needed: bool) {
    if needed && !watch.watched {
        watch.watched = std::thread::Builder::new().name("sound: outputs".into()).spawn(|| guard((), self::watch)).is_ok();
    }
    drop(watch);
    BECAME.notify_one();
}

/// The player chose something that counts from the engine's next beginning on: it is told to begin anew. (Nothing if it never began: then it will.)
pub fn begin_anew() {
    let mut watch = lock(&WATCH);
    if watch.object != 0 {
        watch.anew = Some(Instant::now());
        somebody_watches(watch, true);
    }
}

/// The engine takes no word of it while it begins an output, so it is told again this often, and no longer than that.
const TELLS: Duration = Duration::from_millis(250);
const FOR: Duration = Duration::from_secs(10);

/// Tells the engine to begin anew: every so often while it is silent, and as soon as it can have the output Windows names when it plays on another.
fn watch() {
    // SAFETY: this thread has not used COM yet.
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let mut back = Back::default();
    loop {
        let (object, now) = {
            let mut watch = lock(&WATCH);
            while watch.now == Now::Plays && watch.anew.is_none() {
                watch = BECAME.wait(watch).unwrap_or_else(|e| e.into_inner());
            }
            if let Some(since) = watch.anew {
                let object = watch.object;
                watch.anew = Some(since).filter(|since| since.elapsed() < FOR);
                drop(watch);
                program::outputs_changed(object);
                std::thread::sleep(TELLS);
                continue;
            }
            // (A choice does not wait for the look.)
            let (watch, late) = BECAME.wait_timeout_while(watch, LOOKS, |watch| watch.anew.is_none()).unwrap_or_else(|e| e.into_inner());
            if !late.timed_out() {
                continue;
            }
            (watch.object, watch.now.clone())
        };
        let tells = match &now {
            Now::Plays => false,
            Now::Silent => true,
            // (One without spatial sound would refuse again, with a second of silence for the asking.)
            Now::Elsewhere(id) => by_id(id).is_some_and(|output| lets_others(&output) && look_at(&output).0.formats > 0) && back.may(Instant::now()),
        };
        let mut watch = lock(&WATCH);
        if !tells || watch.now != now {
            continue;
        }
        if matches!(now, Now::Elsewhere(_)) {
            back.last = Some(Instant::now());
            // (What the engine begins next says how it is then.)
            watch.now = Now::Plays;
            tracing::info!("sound: the right output is free again, or there");
        }
        drop(watch);
        program::outputs_changed(object);
    }
}

fn by_id(id: &str) -> Option<IMMDevice> {
    // SAFETY: Windows' interface for it, on a thread that has begun COM.
    unsafe {
        let all: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
        all.GetDevice(&HSTRING::from(id)).ok()
    }
}

/// Whether an output is plugged in and on.
fn there(output: &IMMDevice) -> bool {
    // SAFETY: Windows' interface.
    unsafe { output.GetState() }.is_ok_and(|state| state == DEVICE_STATE_ACTIVE)
}

/// Whether an output plays what several programs give it. It does not while one of them has it for itself, nor while it is not quite there yet.
fn lets_others(output: &IMMDevice) -> bool {
    if !there(output) {
        return false;
    }
    // SAFETY: Windows' interfaces; the format is Windows' own and is freed. Nothing is played: the stream goes before it began.
    unsafe {
        let Ok(client) = output.Activate::<IAudioClient>(CLSCTX_ALL, None) else { return false };
        let Ok(format) = client.GetMixFormat() else { return false };
        let begun = client.Initialize(AUDCLNT_SHAREMODE_SHARED, 0, 0, 0, format, None);
        CoTaskMemFree(Some(format.cast()));
        begun.is_ok()
    }
}

/// The output for which the switch for plain stereo is on, if that was done here: another one may have the rich formats.
static STEREO: Mutex<Option<Option<String>>> = Mutex::new(None);

fn rich_again(named: Option<&IMMDevice>) {
    let mut stereo = lock(&STEREO);
    if stereo.as_ref().is_some_and(|only| named.is_none_or(|named| id_of(named) != *only)) {
        *stereo = None;
        // SAFETY: the engine's switch, which was off before it was set here.
        unsafe { program::stereo_switch().write_volatile(0) };
    }
}

fn stereo_for(id: Option<String>) {
    *lock(&STEREO) = Some(id);
}

/// What an output says of itself.
#[derive(Clone, Debug, Default, PartialEq)]
struct Output {
    id: Option<String>,
    name: Option<String>,
    /// Windows' `EndpointFormFactor`.
    form: Option<u32>,
    /// How many formats of spatial sound it has.
    formats: u32,
    /// It is a controller's.
    pad: bool,
}

impl Output {
    fn name(&self) -> &str {
        self.name.as_deref().unwrap_or("an output without a name")
    }

    /// Which are tried first: headphones and headsets, then loudspeakers, then the other real ones, then all of which one cannot tell, and
    /// controllers last.
    fn rank(&self) -> u8 {
        match self.form {
            _ if self.pad => 4,
            Some(3 | 5) => 0,
            Some(1) => 1,
            Some(2 | 6..=9) => 2,
            _ => 3,
        }
    }
}

/// The outputs that may do instead of `failed`, the likeliest first.
fn in_order(outputs: &[Output], failed: Option<&str>) -> Vec<usize> {
    let same = |id: &Option<String>| id.as_deref().zip(failed).is_some_and(|(id, failed)| id.eq_ignore_ascii_case(failed));
    let mut order: Vec<usize> = (0..outputs.len()).filter(|&at| outputs[at].formats > 0 && !same(&outputs[at].id)).collect();
    order.sort_by_key(|&at| (outputs[at].rank(), std::cmp::Reverse(outputs[at].formats)));
    order
}

/// Tries `begin` with the engine's switch for plain stereo on. It stays on if that worked; if it was on already there is nothing new to try.
///
/// # Safety
/// `switch` is null or the engine's.
unsafe fn in_stereo(switch: *mut u8, begin: impl FnOnce() -> u32) -> u32 {
    // SAFETY: by contract.
    unsafe {
        if switch.is_null() || switch.read_volatile() != 0 {
            return 0;
        }
        switch.write_volatile(1);
        let answer = begin();
        if !yes(answer) {
            switch.write_volatile(0);
        }
        answer
    }
}

/// `worn`: whether the output Windows names is worn on the head; `how` says it of another.
fn elsewhere(
    named: Option<&IMMDevice>,
    worn: u32,
    how: &dyn Fn(Seen) -> u32,
    switch: *mut u8,
    begin: &dyn Fn(*mut c_void, u32) -> u32,
    say: bool,
) -> (u32, Now) {
    let mut failed = None;
    if let Some(named) = named {
        let (output, why) = look_at(named);
        if say {
            let why = why.map_or("although it has formats for it".into(), |e| format!("({e})"));
            tracing::warn!("sound: no spatial sound on the output Windows names, {} (form {:?}) {why}", output.name(), output.form);
        }
        if output.formats > 0 {
            // SAFETY: the engine's switch.
            let answer = unsafe { in_stereo(switch, || begin(named.as_raw(), worn)) };
            if yes(answer) {
                tracing::info!("sound: plays on {} in stereo", output.name());
                say_what(named);
                stereo_for(output.id.clone());
                return (answer, now_on(Some(named)));
            }
        }
        failed = output.id;
    }
    let devices = match outputs() {
        Ok(devices) => devices,
        Err(e) => {
            if say {
                tracing::warn!("sound: Windows does not tell which other outputs there are: {e}");
            }
            return (0, Now::Silent);
        }
    };
    let outputs: Vec<Output> = devices.iter().map(|device| look_at(device).0).collect();
    for at in in_order(&outputs, failed.as_deref()) {
        let (output, raw) = (&outputs[at], devices[at].as_raw());
        let worn = how(see(&devices[at]));
        let mut answer = begin(raw, worn);
        if !yes(answer) {
            // SAFETY: the engine's switch.
            answer = unsafe { in_stereo(switch, || begin(raw, worn)) };
            if yes(answer) {
                stereo_for(output.id.clone());
            }
        }
        if yes(answer) {
            tracing::info!("sound: plays on {} instead (form {:?}, worn on the head: {})", output.name(), output.form, yes(worn));
            say_what(&devices[at]);
            // (Only what is in the way of the right one can go.)
            let right = failed.filter(|_| named.is_some_and(|named| !lets_others(named)));
            return (answer, right.map_or_else(|| now_on(Some(&devices[at])), Now::Elsewhere));
        }
    }
    if say {
        tracing::error!("sound: none of {} outputs has spatial sound: the game is silent until one has", outputs.len());
    }
    (0, Now::Silent)
}

/// The outputs that are there.
pub fn outputs() -> windows::core::Result<Vec<IMMDevice>> {
    // SAFETY: Windows' interface for it; the engine has begun COM on this thread, since it came with an output.
    unsafe {
        let all: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let there = all.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
        Ok((0..there.GetCount()?).filter_map(|at| there.Item(at).ok()).collect())
    }
}

fn id_of(output: &IMMDevice) -> Option<String> {
    // SAFETY: Windows' interface; what it allocated is freed.
    unsafe {
        let id = output.GetId().ok()?;
        let text = id.to_string().ok();
        CoTaskMemFree(Some(id.0.cast()));
        text
    }
}

const NAME: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0), pid: 14 };
const FORM: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0x1da5d803_d492_4edd_8c23_e0c0ffee7f0e), pid: 0 };

/// The name and the form of an output.
fn name_and_form(device: &IMMDevice) -> (Option<String>, Option<u32>) {
    let (mut name, mut form) = (None, None);
    // SAFETY: Windows' interfaces; what it allocated is freed, and a value is read as what it says it is.
    unsafe {
        if let Ok(store) = device.OpenPropertyStore(STGM_READ) {
            let read = |key: &PROPERTYKEY, take: &mut dyn FnMut(&PROPVARIANT)| {
                if let Ok(mut value) = store.GetValue(key) {
                    take(&value);
                    let _ = PropVariantClear(&mut value);
                }
            };
            read(&NAME, &mut |value| {
                let value = &value.Anonymous.Anonymous;
                if value.vt == VT_LPWSTR && !value.Anonymous.pwszVal.is_null() {
                    name = value.Anonymous.pwszVal.to_string().ok();
                }
            });
            read(&FORM, &mut |value| {
                let value = &value.Anonymous.Anonymous;
                if value.vt == VT_UI4 {
                    form = Some(value.Anonymous.ulVal);
                }
            });
        }
    }
    (name, form)
}

/// How Windows mixes for an output.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Mix {
    channels: u16,
    /// Which loudspeakers these are, if it says so.
    mask: Option<u32>,
    rate: u32,
    bits: u16,
}

impl std::fmt::Display for Mix {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{} channels", self.channels)?;
        if let Some(mask) = self.mask {
            write!(f, " ({mask:#x})")?;
        }
        write!(f, ", {} Hz, {} bits", self.rate, self.bits)
    }
}

/// How many channels Windows mixes for an output, and which, if it says so.
fn mix_of(device: &IMMDevice) -> Option<(u16, Option<u32>)> {
    // SAFETY: Windows' interface.
    let mix = mix_by(&unsafe { device.Activate::<IAudioClient>(CLSCTX_ALL, None) }.ok()?)?;
    Some((mix.channels, mix.mask))
}

fn mix_by(client: &IAudioClient) -> Option<Mix> {
    // SAFETY: Windows' interfaces; the format is Windows' own and is freed. No stream is begun. The longer kind of format, which says that it is one,
    // has the mask after the twenty bytes of the shorter.
    unsafe {
        let format = client.GetMixFormat().ok()?;
        const LONGER: u16 = 0xFFFE;
        let mix = (!format.is_null()).then(|| {
            let mask = ((*format).wFormatTag == LONGER && (*format).cbSize >= 22).then(|| format.cast::<u8>().add(20).cast::<u32>().read_unaligned());
            Mix { channels: (*format).nChannels, mask, rate: (*format).nSamplesPerSec, bits: (*format).wBitsPerSample }
        });
        CoTaskMemFree(Some(format.cast()));
        mix
    }
}

/// For the log, each time the engine has begun on an output, on the thread it began from: which it is, how Windows mixes for it and how often. The
/// thread that mixes has no part in it. `LARP_AUDIO_DEVICE_LOG=0`: not. (After VK v0.9.2 `spatial_fallback.rs`, GPL-3.0-or-later.)
fn say_what(device: &IMMDevice) {
    static SAYS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*SAYS.get_or_init(|| says(std::env::var("LARP_AUDIO_DEVICE_LOG").ok().as_deref())) {
        return;
    }
    // SAFETY: Windows' interfaces, and room for the answer. No stream is begun.
    let (mix, period) = unsafe {
        device.Activate::<IAudioClient>(CLSCTX_ALL, None).map_or((None, None), |client| {
            let mut period = 0;
            let known = client.GetDevicePeriod(Some(&mut period), None).is_ok();
            (mix_by(&client), known.then_some(period))
        })
    };
    tracing::info!("sound: {}", what(name_and_form(device).0.as_deref(), mix, period));
}

fn says(value: Option<&str>) -> bool {
    value.is_none_or(|v| v.trim() != "0")
}

/// `period`: in steps of 100 ns.
fn what(name: Option<&str>, mix: Option<Mix>, period: Option<i64>) -> String {
    let mix = mix.map_or_else(|| "a format it does not tell".into(), |mix| mix.to_string());
    let period = period.map_or_else(|| "unknown".into(), |period| format!("{:.1} ms", period as f64 / 1e4));
    format!("the playback device is {}: Windows mixes {mix}, period {period}", name.unwrap_or("an output without a name"))
}

/// Which loudspeakers Windows mixes for on an output.
pub fn mask_of(device: &IMMDevice) -> Option<u32> {
    mix_of(device)?.1
}

/// Whether it is the output of a DualSense, by its name and channels: two of the four move its actuators.
fn is_pad(name: Option<&str>, channels: Option<u16>) -> bool {
    channels == Some(4) && name.map(str::to_ascii_lowercase).is_some_and(|name| name.contains("dualsense") || name.contains("wireless controller"))
}

pub fn see(device: &IMMDevice) -> Seen {
    let ((name, form), channels) = (name_and_form(device), mix_of(device).map(|mix| mix.0));
    Seen { form, channels, pad: is_pad(name.as_deref(), channels), speakers: choice::speakers() }
}

/// The outputs there are now, by Windows' name for each and the one people see.
pub fn listed() -> Vec<choice::Output> {
    // SAFETY: a thread of ours that uses COM for this.
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let devices = outputs().unwrap_or_default();
    devices.iter().filter_map(|device| Some(choice::Output { id: id_of(device)?, name: name_and_form(device).0.unwrap_or_default() })).collect()
}

/// What the output says, and why it has no format of spatial sound if it has none.
fn look_at(device: &IMMDevice) -> (Output, Option<windows::core::Error>) {
    let (name, form) = name_and_form(device);
    let pad = is_pad(name.as_deref(), mix_of(device).map(|mix| mix.0));
    let mut output = Output { id: id_of(device), name, form, formats: 0, pad };
    // SAFETY: Windows' interfaces.
    unsafe {
        let formats = device
            .Activate::<ISpatialAudioClient>(CLSCTX_ALL, None)
            .and_then(|client| client.GetSupportedAudioObjectFormatEnumerator())
            .and_then(|formats| formats.GetCount());
        match formats {
            Ok(formats) => output.formats = formats,
            Err(e) => return (output, Some(e)),
        }
    }
    (output, None)
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    #[test]
    fn only_what_concerns_the_output_it_plays_on_is_heard() {
        let (tv, pad) = (Some("{TV}"), Some("{pad}"));
        assert!(!is_lost(tv, pad), "a controller that is unplugged");
        assert!(is_lost(tv, Some("{tv}")) && is_lost(None, pad) && is_lost(tv, None));
        // Another microphone; the same output again; another output, but the player chose this one.
        assert!(!is_another(tv, None, false, pad) && !is_another(None, None, false, pad));
        assert!(!is_another(tv, None, true, Some("{tv}")) && !is_another(tv, Some("{tv}"), true, pad));
        // Another output where nothing was chosen, or where the chosen one is not what plays; none at all.
        assert!(is_another(tv, None, true, pad) && is_another(tv, pad, true, Some("{headset}")));
        assert!(is_another(None, tv, true, tv) && is_another(tv, None, true, None));
    }

    fn output(id: &str, form: Option<u32>, formats: u32) -> Output {
        Output { id: Some(id.into()), name: None, form, formats, pad: id == "pad" }
    }

    #[test]
    fn the_likeliest_output_comes_first_and_the_failed_one_not_again() {
        let outputs = [
            output("virtual", None, 9),
            output("screen", Some(9), 4),
            output("{FAILED}", Some(3), 9),
            output("loud", Some(1), 1),
            output("mute", Some(3), 0),
            output("loud too", Some(1), 5),
            output("ears", Some(5), 1),
            output("ears too", Some(3), 1),
            output("pad", Some(5), 9),
        ];
        assert_eq!(in_order(&outputs, Some("{failed}")), [6, 7, 5, 3, 1, 0, 8]);
        // Without a name to go by, none can be left out.
        assert_eq!(in_order(&outputs, None)[0], 2);
        assert!(in_order(&[], None).is_empty());
    }

    #[test]
    fn an_output_that_only_seems_to_be_free_is_not_gone_back_to_for_ever() {
        let (mut back, began) = (Back::default(), Instant::now());
        let mut may = |after: u64| {
            let may = back.may(began + Duration::from_secs(after));
            if may {
                back.last = Some(began + Duration::from_secs(after));
            }
            may
        };
        // Somebody has it now and then: each time it is given back, the sound goes back too.
        assert!((0..20).all(|n| may(n * 600)));
        // It is free, and yet the engine cannot begin there.
        assert_eq!([20_000, 20_005, 20_010, 20_015, 20_020, 30_000].map(may), [true, true, true, false, false, false]);
    }

    /// (Nothing is heard of it.)
    #[test]
    #[ignore = "asks this PC's outputs"]
    fn an_output_nobody_has_for_himself_lets_others() {
        // SAFETY: this thread has not used COM yet.
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.unwrap();
        for device in outputs().unwrap() {
            let (output, why) = look_at(&device);
            say_what(&device);
            // SAFETY: Windows' interface.
            println!("{:?}", mix_by(&unsafe { device.Activate::<IAudioClient>(CLSCTX_ALL, None) }.unwrap()));
            println!("{}: {:?}, {} formats {why:?}; lets others: {}", output.name(), see(&device), output.formats, lets_others(&device));
            assert_eq!(by_id(output.id.as_deref().unwrap()).and_then(|same| id_of(&same)), output.id);
        }
        assert!(by_id("{no such output}").is_none());
    }

    #[test]
    fn the_log_says_what_plays_and_how() {
        let mix = Mix { channels: 6, mask: Some(0x3f), rate: 96_000, bits: 32 };
        assert_eq!(
            what(Some("Receiver"), Some(mix), Some(100_000)),
            "the playback device is Receiver: Windows mixes 6 channels (0x3f), 96000 Hz, 32 bits, period 10.0 ms"
        );
        assert_eq!(Mix { channels: 2, mask: None, rate: 48_000, bits: 16 }.to_string(), "2 channels, 48000 Hz, 16 bits");
        assert_eq!(what(None, None, None), "the playback device is an output without a name: Windows mixes a format it does not tell, period unknown");
        assert_eq!([None, Some("1"), Some("0"), Some(" 0 ")].map(says), [true, true, false, false]);
    }

    #[test]
    fn what_is_worn_on_the_head_is_told_from_what_is_not() {
        let worn = |form, otherwise| Seen { form, channels: Some(2), ..Default::default() }.worn(None, otherwise);
        assert_eq!([worn(Some(3), 0), worn(Some(5), 0), worn(Some(1), 1), worn(Some(9), 1)], [1, 1, 0, 0]);
        assert_eq!([worn(None, 1), worn(None, 0), worn(Some(10), 1), worn(Some(6), 1)], [1, 0, 1, 1]);
        // A headset for games may have more channels than ears.
        let of_six = |form| Seen { form, channels: Some(6), ..Default::default() }.worn(None, 1);
        assert_eq!([Some(3), Some(5)].map(of_six), [1, 1]);
        assert_eq!([Some(1), Some(2), Some(7), Some(8), Some(9)].map(of_six), [0; 5]);
        // What Windows cannot name is told from its channels, and else from what the engine says, all of its bytes.
        assert_eq!([None, Some(0), Some(6), Some(10)].map(of_six), [0; 4]);
        for channels in [None, Some(1), Some(2)] {
            assert_eq!(Seen { form: Some(10), channels, ..Default::default() }.worn(None, 0x1234_5601), 0x1234_5601);
        }
    }

    #[test]
    fn what_is_asked_for_goes_before_what_windows_says() {
        assert_eq!(["1", " 1 ", "0", "auto", "", "yes"].map(|value| asked(Some(value))), [Some(true), Some(true), Some(false), None, None, None]);
        assert_eq!(asked(None), None);
        for form in [None, Some(1), Some(3), Some(5), Some(9), Some(10)] {
            for channels in [None, Some(2), Some(6)] {
                let seen = Seen { form, channels, ..Default::default() };
                assert_eq!([seen.worn(asked(Some("1")), 0), seen.worn(asked(Some("0")), 1)], [1, 0]);
            }
        }
    }

    #[test]
    fn chosen_loudspeakers_go_before_the_head_and_a_controller_gets_two_channels() {
        let headphones = |speakers| Seen { form: Some(3), channels: Some(2), speakers, ..Default::default() };
        let worn = [Speakers::Auto, Speakers::Stereo, Speakers::Surround51, Speakers::Surround71].map(|s| headphones(s).worn(None, 1));
        assert_eq!(worn, [1, 1, 0, 0]);
        assert_eq!(headphones(Speakers::Surround71).worn(Some(true), 1), 0);
        let pad = |name, channels| Seen { form: Some(1), channels, pad: is_pad(Some(name), channels), ..Default::default() }.worn(None, 0);
        assert_eq!(pad("Speakers (DualSense Wireless Controller)", Some(4)), 1);
        assert_eq!(pad("Speakers (Wireless Controller)", Some(4)), 1);
        assert_eq!([pad("Speakers (DualSense Wireless Controller)", Some(2)), pad("Speakers (Quadro)", Some(4))], [0, 0]);
        assert!(!is_pad(None, Some(4)));
    }

    #[test]
    fn the_stereo_switch_stays_on_only_where_it_helped() {
        let mut switch = 0;
        let place = &raw mut switch;
        // SAFETY: the test's own switch, or none.
        unsafe {
            assert_eq!(in_stereo(place, || u32::from(place.read()) * 0x100), 0x100);
            assert_eq!(place.read(), 0, "an answer whose lowest byte is 0 is a failure");
            assert_eq!(in_stereo(place, || 0x101), 0x101);
            assert_eq!(place.read(), 1);
            assert_eq!(in_stereo(place, || panic!("it was on already")), 0);
            assert_eq!(in_stereo(std::ptr::null_mut(), || panic!("there is none")), 0);
        }
    }

    #[test]
    fn others_are_tried_at_the_start_or_when_the_right_one_had_its_time_and_why_is_said_once() {
        let of = |from: u32, what: fn((bool, bool)) -> bool| (from..60).filter(|&before| what(others_too(before))).collect::<Vec<_>>();
        assert_eq!((of(PATIENCE, |it| it.0), of(PATIENCE, |it| it.1)), (vec![10, 30, 50], vec![10]));
        assert_eq!((of(0, |it| it.0), of(0, |it| it.1)), (vec![10, 30, 50], vec![10]));
    }

    #[test]
    fn an_output_that_works_is_begun_once_and_left_alone_and_one_that_was_lost_is_given_time() {
        thread_local!(static CALLS: Cell<usize> = const { Cell::new(0) });
        unsafe extern "system" fn engines(this: *mut c_void, output: *mut c_void, worn: u32, changed: u32, settings: *const c_void) -> u32 {
            CALLS.set(CALLS.get() + 1);
            if (this as usize, output as usize, worn, changed, settings as usize) == (1, 0, 1, 2, 3) { 0x101 } else { 0 }
        }
        let begin_as = |asked, seen, worn| {
            // SAFETY: the test's function looks at nothing.
            unsafe { begin_with(engines, asked, seen, std::ptr::dangling_mut(), std::ptr::null_mut(), worn, 2, 3 as *const c_void) }
        };
        let begin = |worn| begin_as(None, Seen::default(), worn);
        assert_eq!(FAILED.load(Relaxed), PATIENCE);
        assert_eq!((begin(1), CALLS.get()), (0x101, 1));
        for _ in 0..PATIENCE {
            assert_eq!(begin(0), 0);
        }
        assert_eq!((CALLS.get(), FAILED.load(Relaxed)), (1 + PATIENCE as usize, PATIENCE));
        assert_eq!((begin(1), FAILED.load(Relaxed)), (0x101, 0));
        // The first call already has what the output is and not what the engine says. (The test's function works only for what is worn.)
        let (hdmi, headset) = (Seen { form: Some(9), channels: Some(6), ..Default::default() }, Seen { form: Some(5), channels: Some(2), ..Default::default() });
        assert_eq!((begin_as(None, hdmi, 1), begin_as(None, headset, 0)), (0, 0x101));
        assert_eq!((begin_as(Some(true), hdmi, 0), begin_as(Some(false), headset, 1)), (0x101, 0));
        FAILED.store(0, Relaxed);
    }
}

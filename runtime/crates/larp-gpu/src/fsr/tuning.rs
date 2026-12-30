//! AMD's tuning values of its upscaler, settable while the title runs.
//!
//! FSR 3.1 has five numbers that a title may change (`ffx_upscale.h`,
//! `FfxApiConfigureUpscaleKey`). They weigh how much of a pixel's history
//! counts, and so choose between thin bright things that flicker and moving
//! ones that leave a trail. This title sets none of them.
//!
//! A line of `fsr.<name>=<number>` in the file of the live switches
//! ([`crate::live`]) sets one from the next dispatch on, and
//! `LARP_FSR_TUNING=<name>=<number>,<name>=<number>` sets them for a whole
//! run. The file's line counts more than the variable. Without either, with
//! `default` for the number, or with the switch `tuning` off, the runtime has
//! AMD's own value.
//!
//! * `velocity` (AMD's own: 1; 0 to 1): how much its motion takes from a
//!   pixel's history; 0 can steady bright pixels.
//! * `reactiveness` (1; from 0): what the title's reactive mask is multiplied
//!   by.
//! * `shading_change` (1; from 0): how much a change of light the runtime
//!   finds itself takes from the history.
//! * `accumulation` (1/3; 0 to 1): the history a pixel gains with each frame
//!   after it came into sight; less leaves shorter trails and more flicker.
//! * `min_disocclusion` (-1/3; -1 to 1): the history a pixel begins with when
//!   it comes into sight; more steadies thin things that sway before each
//!   other, and too much leaves trails.

use std::ffi::c_void;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

use super::Upscaler;
use crate::ffx::{self, Header};

/// `ffxConfigureDescUpscaleKeyValue`.
#[repr(C)]
struct KeyValue {
    header: Header,
    key: u64,
    number: u64,
    /// Where the value stands. (AMD's manual says the float is "casted from
    /// void * ptr", but the runtime reads it from the address, as AMD's own
    /// sample gives it: `the_runtime_reads_each_value` below.)
    value: *const c_void,
}

pub(crate) struct Key {
    pub(crate) name: &'static str,
    /// `FfxApiConfigureUpscaleKey`.
    key: u64,
    /// AMD's own value: a context that is given it makes the same picture,
    /// bit for bit, as one that is given none.
    own: f32,
    /// What the runtime keeps it to.
    range: [f32; 2],
}

pub(crate) const KEYS: [Key; 5] = [
    Key { name: "velocity", key: 0, own: 1.0, range: [0.0, 1.0] },
    Key { name: "reactiveness", key: 1, own: 1.0, range: [0.0, f32::MAX] },
    Key { name: "shading_change", key: 2, own: 1.0, range: [0.0, f32::MAX] },
    Key { name: "accumulation", key: 3, own: 1.0 / 3.0, range: [0.0, 1.0] },
    Key { name: "min_disocclusion", key: 4, own: -1.0 / 3.0, range: [-1.0, 1.0] },
];

pub(crate) type Values = [f32; KEYS.len()];

const OWN: Values = [KEYS[0].own, KEYS[1].own, KEYS[2].own, KEYS[3].own, KEYS[4].own];

/// The values a context of the runtime's has.
#[derive(Clone, Copy)]
pub(super) struct Tuned {
    pub(super) has: Values,
    /// The last ones it was given. One it refuses is not offered again.
    offered: Values,
}

impl Tuned {
    pub(super) const NEW: Tuned = Tuned { has: OWN, offered: OWN };
}

/// What a text says of each value: nothing, AMD's own, or a number.
type Asked = [Option<Option<f32>>; KEYS.len()];

/// Reads `<name>=<number>` from `parts`, the last of each name; and those
/// that are none.
fn read<'a>(parts: impl Iterator<Item = &'a str>) -> (Asked, Vec<String>) {
    let (mut asked, mut wrong) = ([None; KEYS.len()], Vec::new());
    for part in parts.map(str::trim).filter(|part| !part.is_empty()) {
        let value = part.split_once('=').and_then(|(name, value)| {
            let (name, value) = (name.trim(), value.trim());
            let i = KEYS.iter().position(|key| key.name.eq_ignore_ascii_case(name))?;
            if value.eq_ignore_ascii_case("default") {
                return Some((i, None));
            }
            let number = value.parse::<f32>().ok().filter(|n| n.is_finite())?;
            Some((i, Some(number.clamp(KEYS[i].range[0], KEYS[i].range[1]))))
        });
        match value {
            Some((i, value)) => asked[i] = Some(value),
            None => wrong.push(part.to_owned()),
        }
    }
    (asked, wrong)
}

fn say_wrong(wrong: &[String]) {
    if !wrong.is_empty() {
        let names = KEYS.map(|key| key.name).join(", ");
        tracing::warn!("FSR: tuning: \"{}\" is no value with a number or \"default\" (there are {names})", wrong.join("\", \""));
    }
}

/// `LARP_FSR_TUNING`.
fn variable() -> &'static Asked {
    static ASKED: LazyLock<Asked> = LazyLock::new(|| {
        let text = std::env::var("LARP_FSR_TUNING").unwrap_or_default();
        let (asked, wrong) = read(text.split([',', ';']).map(|part| part.trim().trim_start_matches("fsr.")));
        say_wrong(&wrong);
        asked
    });
    &ASKED
}

/// What is asked for now, as bits; [`NONE`] where it is AMD's own.
static WANTED: LazyLock<[AtomicU32; KEYS.len()]> = LazyLock::new(|| variable().map(|value| AtomicU32::new(bits(value.flatten()))));

/// (A number that is asked for is finite.)
const NONE: u32 = f32::NAN.to_bits();

fn bits(value: Option<f32>) -> u32 {
    value.map_or(NONE, f32::to_bits)
}

/// The file of the live switches was read again.
pub(crate) fn asked(text: &str) {
    let (file, wrong) = read(text.lines().filter_map(|line| line.trim().strip_prefix("fsr.")));
    say_wrong(&wrong);
    for ((wanted, file), variable) in WANTED.iter().zip(file).zip(variable()) {
        wanted.store(bits(file.or(*variable).flatten()), Relaxed);
    }
}

/// What a context is to have now.
fn wanted() -> Values {
    if !crate::live::on(crate::live::Live::Tuning) {
        return OWN;
    }
    std::array::from_fn(|i| match WANTED[i].load(Relaxed) {
        NONE => OWN[i],
        value => f32::from_bits(value),
    })
}

fn same(a: &Values, b: &Values) -> bool {
    a.map(f32::to_bits) == b.map(f32::to_bits)
}

/// Gives the context what it has not got of what is asked for. The caller
/// holds its lock and is about to record a dispatch, whose constants the
/// runtime makes of these values.
pub(super) fn apply(api: &ffx::Api, upscaler: &mut Upscaler) {
    let wanted = wanted();
    if same(&wanted, &upscaler.tuned.offered) {
        return;
    }
    let mut said = Vec::new();
    for (i, key) in KEYS.iter().enumerate() {
        if wanted[i].to_bits() == upscaler.tuned.offered[i].to_bits() {
            continue;
        }
        let result = configure(api, &mut upscaler.handle, key.key, &wanted[i]);
        upscaler.tuned.offered[i] = wanted[i];
        if result == ffx::OK {
            upscaler.tuned.has[i] = wanted[i];
        }
        let own = if wanted[i].to_bits() == key.own.to_bits() { " (AMD's own)".to_owned() } else { format!(" (AMD's own is {:.3})", key.own) };
        let refused = if result == ffx::OK { String::new() } else { format!(", REFUSED with {result}") };
        said.push(format!("{} {:.3}{own}{refused}", key.name, wanted[i]));
    }
    tracing::info!("FSR: tuning from this dispatch on: {}", said.join(", "));
}

fn configure(api: &ffx::Api, context: &mut ffx::Context, key: u64, value: &f32) -> u32 {
    let desc = KeyValue {
        header: Header::new(ffx::CONFIGURE_UPSCALE_KEY_VALUE),
        key,
        number: 0,
        value: std::ptr::from_ref(value).cast(),
    };
    // SAFETY: a context the runtime made, under its lock, and a description
    // of the type it names; the value is read before the call returns.
    unsafe { (api.configure)(context, &desc.header) }
}

#[cfg(test)]
mod tests;

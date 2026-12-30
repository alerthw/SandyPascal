//! Limit only the rising-band decision. The motion threshold is shared
//! with other streaming policies and must stay untouched. Credit for the
//! speed-limit idea goes to Jarvis-69 and the bogdy fork.
//!
//! In a vehicle at 28 m/s or more the title lets textures get finer in part
//! only: small things (a radius below 7 m) fall to the coarsest band, even
//! below the one they have, and large ones stay at band 1 while the camera
//! looks aside of the way. A console's disk and memory did not keep up. Here
//! both do, and what is short is the processors' time, which a level costs
//! once whenever it comes. So with `speed_rule` on ([`Rule::Ours`]) nothing is
//! taken away for the speed, large things get what they ask for, and small
//! ones all but the finest level. Only when the card is over its target, or
//! the wishes back up behind the jobs that load ([`super::texture_jobs`]),
//! small things stay as they are and large ones stop at band 2. With it off
//! the rule is the title's. `LARP_STREAM_SPEED_RULE` goes before the switch.

use larp_gpu::live::{Live, on};
use larp_hle::modules::dstorage::score;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Rule {
    Title,
    Ours,
    Soft,
    Off,
    #[cfg(feature = "diagnostics")]
    Force,
}

impl Rule {
    /// The rule the variable asks for, None to leave it to the switch.
    fn asked(value: Option<&str>) -> Option<Self> {
        match value?.trim() {
            "" => None,
            "soft" => Some(Self::Soft),
            "off" => Some(Self::Off),
            #[cfg(feature = "diagnostics")]
            "force" => Some(Self::Force),
            _ => Some(Self::Title),
        }
    }

    fn now(asked: Option<Self>, switch: bool) -> Self {
        asked.unwrap_or(if switch { Self::Ours } else { Self::Title })
    }

    fn applies(self, wanted: u8, current: u8, at_speed: impl FnOnce() -> bool) -> bool {
        #[cfg(feature = "diagnostics")]
        let forced = self == Self::Force;
        #[cfg(not(feature = "diagnostics"))]
        let forced = false;
        wanted > current && self != Self::Off && (forced || at_speed())
    }

    fn limit(self, wanted: u8, current: u8, large: bool, side: bool, pressure: u32, age_us: u64) -> u8 {
        if self == Self::Soft && pressure == 0 && age_us <= 25_000 {
            return wanted.min(if large { 3 } else { 2 });
        }
        let title = if !large { 0 } else if side { 1 } else { wanted.min(2) };
        // A transient backlog can postpone an upgrade, but must not undo
        // the preceding soft upgrade and force another load on recovery.
        if self == Self::Soft { title.max(current) } else { title }
    }
}

/// [`Rule::Ours`] for a thing that wants more than it has. Never less than it
/// has: what is there costs nothing to keep, and to load again a second later.
fn ours(wanted: u8, current: u8, large: bool, short: bool) -> u8 {
    let most = match (large, short) {
        (true, false) => 3,
        (false, true) => current,
        _ => 2,
    };
    wanted.min(most.max(current))
}

/// The motion state, and the rule the variable asked for.
static MOTION: OnceLock<(usize, Option<Rule>)> = OnceLock::new();

/// Since the last line: the bands of finer levels the rule kept from things
/// that wanted them at speed, and those the title's would have kept besides.
static CUT: AtomicU32 = AtomicU32::new(0);
static SPARED: AtomicU32 = AtomicU32::new(0);

pub(super) fn take_cut() -> (u32, u32) {
    (CUT.swap(0, Relaxed), SPARED.swap(0, Relaxed))
}

/// The rule now, for the log.
pub(super) fn rule_name() -> &'static str {
    let Some(&(_, asked)) = MOTION.get() else { return "title" };
    match Rule::now(asked, on(Live::SpeedRule)) {
        Rule::Title => "title",
        Rule::Ours => "ours",
        Rule::Soft => "soft (LARP_STREAM_SPEED_RULE)",
        Rule::Off => "off (LARP_STREAM_SPEED_RULE)",
        #[cfg(feature = "diagnostics")]
        Rule::Force => "force (LARP_STREAM_SPEED_RULE)",
    }
}

fn driving(state: usize) -> (bool, bool) {
    // SAFETY: the exact build's mapped motion globals, naturally aligned.
    unsafe {
        let vehicle = ((state + 0x1d) as *const u8).read_volatile() == 1;
        let active = vehicle && ((state + 0x10) as *const f32).read_volatile()
            >= ((state + 0x30) as *const f32).read_volatile();
        (vehicle, active)
    }
}

pub(super) fn frame() {
    let Some(&(motion, _)) = MOTION.get() else { return };
    // Report actual vehicle state even in a forced camera flight.
    let (vehicle, active) = driving(motion);
    let camera = super::camera().map(|c| c.matrix[3]);
    if score::enabled() {
        score::frame(vehicle, active, camera);
    }
    super::texture_jobs::frame(active, camera);
}

extern "system" fn choose(wanted: u8, current: u8, object: usize) -> u32 {
    let Some(&(state, asked)) = MOTION.get() else { return u32::from(wanted) };
    let rule = Rule::now(asked, on(Live::SpeedRule));
    if !rule.applies(wanted, current, || driving(state).1) {
        return u32::from(wanted);
    }
    // SAFETY: callers pass a resolved object or null. The original's
    // unordered comparison takes the large arm for a NaN.
    let large = object != 0 && unsafe {
        let value = ((object + 0xc8) as *const f32).read_unaligned();
        value >= 7.0 || value.is_nan()
    };
    // SAFETY: the mapped motion state's direction flag.
    let side = large && unsafe { ((state + 0x20) as *const u8).read_volatile() != 0 };
    let (pressure, age) = if rule == Rule::Soft {
        (larp_hle::cardmem::pressure_level(), score::oldest_us())
    } else {
        (0, 0)
    };
    let answer = if rule == Rule::Ours {
        let short = larp_hle::cardmem::pressure_level() > 0 || super::texture_jobs::backed_up();
        let answer = ours(wanted, current, large, short);
        let title = Rule::Title.limit(wanted, current, large, side, 0, 0);
        SPARED.fetch_add(answer.saturating_sub(title).into(), Relaxed);
        answer
    } else {
        rule.limit(wanted, current, large, side, pressure, age)
    };
    CUT.fetch_add((wanted - answer).into(), Relaxed);
    score::held(wanted - answer);
    u32::from(answer)
}

pub(super) fn install(hash: &str, base: usize) {
    let score_on = std::env::var("LARP_STREAM_SCORE").as_deref() == Ok("1");
    let asked = Rule::asked(std::env::var("LARP_STREAM_SPEED_RULE").ok().as_deref());
    let Some((f, m)) = larp_game::hooks::hooks(hash).and_then(|h| h.stream_speed.zip(h.mip_counts)) else {
        tracing::warn!("stream speed: unknown motion rule");
        return;
    };
    // SAFETY: build matched, before title startup. replace compares the
    // complete entry before writing. CL and DL are bands, R8 the object.
    // Return the band in EAX since one caller forwards the full register.
    match unsafe { larp_loader::replace(base + f.rva, f.entry, choose as *const () as usize) } {
        Ok(()) => {
            let _ = MOTION.set((base + m.motion, asked));
            if score_on { score::enable(); }
            if asked == Some(Rule::Soft) { score::observe_queue(); }
            tracing::info!(rule = rule_name(), asked = asked.is_some(), score_on, "stream speed: installed");
        }
        Err(e) => tracing::warn!("stream speed: motion rule unchanged: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_variable_goes_before_the_switch() {
        for value in [None, Some(""), Some(" ")] {
            assert_eq!(Rule::asked(value), None);
        }
        assert_eq!((Rule::now(None, true), Rule::now(None, false)), (Rule::Ours, Rule::Title));
        for switch in [true, false] {
            for value in ["title", "1", "unknown"] {
                assert_eq!(Rule::now(Rule::asked(Some(value)), switch), Rule::Title);
            }
            assert_eq!(Rule::now(Rule::asked(Some(" off ")), switch), Rule::Off);
            assert_eq!(Rule::now(Rule::asked(Some("soft")), switch), Rule::Soft);
        }
    }

    #[test]
    fn at_speed_large_things_get_all_and_small_ones_all_but_the_finest() {
        assert_eq!([1, 2, 3].map(|wanted| ours(wanted, 0, true, false)), [1, 2, 3]);
        assert_eq!([1, 2, 3].map(|wanted| ours(wanted, 0, false, false)), [1, 2, 2]);
        // While the card or the jobs are short, a small thing waits as it is.
        assert_eq!([1, 2, 3].map(|wanted| ours(wanted, 0, true, true)), [1, 2, 2]);
        assert_eq!([1, 2, 3].map(|wanted| ours(wanted, 0, false, true)), [0, 0, 0]);
        // Nothing is taken away for the speed, and none gets more than it asks.
        for (wanted, current) in [(1, 0), (2, 0), (2, 1), (3, 0), (3, 1), (3, 2)] {
            for (large, short) in [(false, false), (false, true), (true, false), (true, true)] {
                let answer = ours(wanted, current, large, short);
                assert!((current..=wanted).contains(&answer), "{wanted} {current} {large} {short}");
                assert!(!short || answer <= ours(wanted, current, large, false));
            }
        }
    }

    #[test]
    fn defaults_and_non_rising_bands_preserve_the_title() {
        #[cfg(not(feature = "diagnostics"))]
        assert_eq!(Rule::asked(Some("force")), Some(Rule::Title));
        #[cfg(feature = "diagnostics")]
        assert_eq!(Rule::asked(Some("force")), Some(Rule::Force));
        for rule in [Rule::Title, Rule::Ours, Rule::Soft, Rule::Off] {
            assert!(!rule.applies(2, 3, || unreachable!()));
            assert!(!rule.applies(2, 2, || unreachable!()));
        }
        #[cfg(feature = "diagnostics")]
        {
            assert!(!Rule::Force.applies(2, 3, || unreachable!()));
            assert!(!Rule::Force.applies(2, 2, || unreachable!()));
            assert!(Rule::Force.applies(3, 0, || unreachable!()));
        }
        assert!(!Rule::Off.applies(3, 0, || unreachable!()));
        assert!(!Rule::Soft.applies(3, 0, || false));
        assert!(!Rule::Ours.applies(3, 0, || false));
        assert!(Rule::Title.applies(3, 0, || true));
    }

    #[test]
    fn soft_only_relaxes_a_healthy_queue_and_never_exceeds_demand() {
        for (large, side, title, soft) in [
            (false, false, 0, 2), (true, false, 2, 3), (true, true, 1, 3),
        ] {
            #[cfg(feature = "diagnostics")]
            assert_eq!(Rule::Force.limit(3, 0, large, side, 0, 0), title);
            assert_eq!(Rule::Title.limit(3, 0, large, side, 0, 0), title);
            assert_eq!(Rule::Soft.limit(3, 0, large, side, 0, 25_000), soft);
            assert_eq!(Rule::Soft.limit(3, 0, large, side, 0, 25_001), title);
            assert_eq!(Rule::Soft.limit(3, 0, large, side, 1, 0), title);
            assert_eq!(Rule::Soft.limit(1, 0, large, side, 0, 0), 1);
        }
    }

    #[test]
    fn soft_keeps_band_two_when_a_three_request_meets_backlog_or_pressure() {
        for (large, side) in [(false, false), (true, true), (true, false)] {
            assert_eq!(Rule::Soft.limit(3, 2, large, side, 0, 25_001), 2);
            assert_eq!(Rule::Soft.limit(3, 2, large, side, 1, 0), 2);
        }
        assert_eq!(Rule::Soft.limit(3, 2, true, true, 0, 0), 3);
        assert_eq!(Rule::Title.limit(3, 2, false, false, 0, 0), 0);
        #[cfg(feature = "diagnostics")]
        assert_eq!(Rule::Force.limit(3, 2, true, true, 0, 0), 1);
    }

    #[test]
    fn vehicle_flag_and_inclusive_speed_threshold_are_both_required() {
        let mut state = [0u32; 13];
        let sample = |v: &[u32; 13]| driving(v.as_ptr() as usize);
        state[12] = 28f32.to_bits();
        state[4] = 28f32.to_bits();
        assert_eq!(sample(&state), (false, false));
        state[7] = 1 << 8;
        assert_eq!(sample(&state), (true, true));
        state[4] = 27.9f32.to_bits();
        assert_eq!(sample(&state), (true, false));
        state[4] = f32::NAN.to_bits();
        assert_eq!(sample(&state), (true, false));
    }
}

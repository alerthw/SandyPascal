//! What happened since the last line in the log.
use std::fmt::Write;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// A mixer's step: 256 samples at 48 kHz. A reverb block is asked for one step after it was given.
pub const STEP: Duration = Duration::from_nanos(5_333_333);

#[derive(Default)]
pub struct Counts {
    /// Voices begun, and how many there are now.
    pub voices: AtomicU64,
    pub running: AtomicU64,
    pub waves: AtomicU64,
    pub frames: AtomicU64,
    pub frame_time: AtomicU64,
    /// Frames the engine's own thread decoded because none of ours had come by yet.
    pub in_place: AtomicU64,
    /// Updates that left the engine without a sample although its wave was not over.
    pub dry: AtomicU64,
    pub bad_frames: AtomicU64,
    pub packets: AtomicU64,
    pub packet_time: AtomicU64,
    pub bad_packets: AtomicU64,
    pub blocks: AtomicU64,
    pub block_time: AtomicU64,
    /// Blocks that were done later than a step after they were given or not taken at all, and the longest any took from there to its end.
    pub late: AtomicU64,
    pub longest: AtomicU64,
}

pub fn add(count: &AtomicU64, more: u64) {
    count.fetch_add(more, Relaxed);
}

/// Counts one more and the time since `begun`.
pub fn time(count: &AtomicU64, time: &AtomicU64, begun: Instant) {
    add(count, 1);
    add(time, begun.elapsed().as_nanos() as u64);
}

/// What to say of voices that fell silent before their end; nothing if none did. `ahead`: what `LARP_AUDIO_BUFFER_MS` is, 0 for nothing.
fn dropouts(dry: u64, in_place: u64, ahead: u32) -> Option<String> {
    let more = match ahead {
        0 => "LARP_AUDIO_BUFFER_MS=100 decodes further ahead".into(),
        ahead => format!("LARP_AUDIO_BUFFER_MS={ahead} is not enough here"),
    };
    (dry > 0).then(|| format!("sound: {dry} voices ran dry since the last figures, and the mixer decoded {in_place} frames itself: the processor is late with them. {more}"))
}

impl Counts {
    /// Says it the first time that voices ran dry. For whoever takes [`Self::line`], before it: that begins the counts anew.
    pub fn warn(&self, ahead: u32) {
        if let Some(said) = dropouts(self.dry.load(Relaxed), self.in_place.load(Relaxed), ahead) {
            once!(warn, "{said}");
        }
    }

    pub fn line(&self) -> String {
        let of = |count: &AtomicU64| count.swap(0, Relaxed);
        let ms = |time: &AtomicU64| of(time) as f64 / 1e6;
        let mut line = String::new();
        let _ = write!(
            line,
            "sound: {} voices begun, {} now; {} waves, {} frames in {:.0} ms, {} of them in the mixer, {} rings dry, {} frames bad; ",
            of(&self.voices),
            self.running.load(Relaxed),
            of(&self.waves),
            of(&self.frames),
            ms(&self.frame_time),
            of(&self.in_place),
            of(&self.dry),
            of(&self.bad_frames),
        );
        let _ = write!(
            line,
            "Opus {} packets in {:.0} ms, {} bad; reverb {} blocks in {:.0} ms, {} late, the longest {:.1} ms",
            of(&self.packets),
            ms(&self.packet_time),
            of(&self.bad_packets),
            of(&self.blocks),
            ms(&self.block_time),
            of(&self.late),
            ms(&self.longest),
        );
        line
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dropout_is_said_with_what_helps() {
        assert_eq!(dropouts(0, 9, 0), None, "a frame the mixer decoded was still in time");
        let said = dropouts(3, 9, 0).unwrap();
        assert!(said.contains("3 voices ran dry") && said.contains("9 frames") && said.contains("LARP_AUDIO_BUFFER_MS=100"), "{said}");
        let said = dropouts(1, 0, 250).unwrap();
        assert!(said.contains("LARP_AUDIO_BUFFER_MS=250 is not enough"), "{said}");
        // Saying it leaves the figures as they are.
        let counts = Counts::default();
        add(&counts.dry, 2);
        counts.warn(0);
        assert!(counts.line().contains("2 rings dry"));
    }

    #[test]
    fn a_line_tells_what_happened_since_the_last_one() {
        let counts = Counts::default();
        add(&counts.voices, 3);
        add(&counts.running, 2);
        add(&counts.late, 1);
        let line = counts.line();
        assert!(line.contains("3 voices begun, 2 now") && line.contains("1 late"), "{line}");
        let line = counts.line();
        assert!(line.contains("0 voices begun, 2 now") && line.contains("0 late"), "{line}");
    }
}

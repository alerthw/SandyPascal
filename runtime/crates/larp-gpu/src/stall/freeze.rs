//! One line for each frame that took two seconds or more.
//!
//! The `hitch:` line adds up what the presenting threads waited for, and a
//! stall is said only after 20 seconds. What lies between them, and what the
//! other threads and the disk did meanwhile, went unsaid. The thread that
//! watches for stalls looks at a late frame ten times a second: at every
//! thread's slot, the storage requests and the pipelines waiting. It takes no
//! lock and asks nothing of the graphics driver while the frame hangs, and
//! a frame in time is never looked at.

use std::fmt::Write;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use super::{Doing, SLOT, SLOTS, Slot, TAKEN, name_of, now_ms};

/// How late a frame is when the looking begins, and when it is said.
const LATE_MS: u64 = 500;
const FROZEN_MS: u64 = 2000;
/// Waits named in the line at most, longest first.
const NAMED: usize = 8;

/// When settings were last applied ([`now_ms`] + 1; 0: never).
static SETTING: AtomicU64 = AtomicU64::new(0);

/// The title applied its settings (it may do so with none changed), or one
/// was changed in our menu.
pub fn settings_applied() {
    SETTING.store(now_ms() + 1, Relaxed);
}

/// While what this returns lives, the calling thread reads `bytes` from a
/// file (a storage request's, or a cache's for one).
pub fn disk_read(bytes: usize) -> impl Sized {
    super::doing(Doing::DiskRead, bytes as u64)
}

/// What was seen of the frame under way.
#[derive(Default)]
pub(super) struct Freeze {
    /// The longest of each kind of wait, by thread.
    waits: Vec<(u32, Doing, u64)>,
    /// The most storage requests not begun, and the age of the oldest.
    reads: Option<(u64, u64)>,
    pipelines: u64,
    ram_free: Option<u64>,
    menu: bool,
    building: bool,
    startup: bool,
}

impl Freeze {
    /// Looks at the frame under way, `ms` after it began.
    pub(super) fn look(&mut self, ms: u64) {
        if ms < LATE_MS {
            return;
        }
        self.slots(&SLOT[..(TAKEN.load(Relaxed) as usize).min(SLOTS)], now_ms(), ms);
        if let Some((waiting, age)) = crate::list::storage_waiting() {
            let (most, oldest) = self.reads.get_or_insert_default();
            *most = waiting.max(*most);
            *oldest = age.max(*oldest);
        }
        self.pipelines = self.pipelines.max(crate::pipeline::making());
        let free = crate::host::available_physical_ram();
        self.ram_free = [self.ram_free, free].into_iter().flatten().min();
        self.menu |= crate::overlay::menu_shown();
        self.building |= crate::pipeline::bulk_building();
        self.startup |= crate::pipeline::startup_active();
    }

    /// A wait counts from the frame's beginning at the earliest, `frame` ms ago.
    fn slots(&mut self, slots: &[Slot], now: u64, frame: u64) {
        for s in slots {
            let (thread, noted) = (s.thread.load(Relaxed), s.what.load(Relaxed));
            let ms = now.saturating_sub(s.since.load(Relaxed)).min(frame);
            let what = Doing::from(noted);
            // (Noted anew in between: the time may be another wait's.)
            if matches!(what, Doing::Nothing | Doing::Idle) || s.what.load(Relaxed) != noted {
                continue;
            }
            match self.waits.iter_mut().find(|w| (w.0, w.1) == (thread, what)) {
                Some(w) => w.2 = w.2.max(ms),
                None => self.waits.push((thread, what, ms)),
            }
        }
    }

    /// The frame has ended after `ms`: says it if it was a freeze in play,
    /// and forgets it.
    pub(super) fn ended(&mut self, frame: u64, ms: u64) {
        if ms >= LATE_MS {
            let seen = std::mem::take(self);
            if ms >= FROZEN_MS && !seen.startup {
                let line = seen.line(&format!("frame {frame} took {ms} ms"), crate::host::card_memory_seen());
                super::later(move || tracing::warn!("{line}"));
            }
        }
    }

    /// The frame has not ended after `ms`, and the run may not outlive it.
    pub(super) fn lasts(&self, frame: u64, ms: u64) {
        if !self.startup {
            let what = format!("frame {frame} has not ended after {ms} ms");
            let line = self.line(&what, crate::host::card_memory_seen());
            super::later(move || tracing::warn!("{line}"));
        }
    }

    /// `card`: the budget and the use at the layer's last look, as the driver
    /// may be what is stuck.
    fn line(&self, what: &str, card: Option<[u64; 2]>) -> String {
        let mut waits = self.waits.clone();
        waits.sort_by_key(|w| std::cmp::Reverse(w.2));
        let mut out = format!("freeze: {what}; longest waits:");
        for (thread, what, ms) in waits.iter().take(NAMED) {
            let _ = write!(out, " {what:?} {ms} ms (thread {thread} \"{}\"),", name_of(*thread));
        }
        match waits.len() {
            0 => out.push_str(" none noted"),
            n => _ = write!(out, " {} more", n.saturating_sub(NAMED)),
        }
        match self.reads {
            // (The count is kept no further than 16.)
            Some((most, oldest)) => _ = write!(out, "; storage requests waiting: most {most}{}, oldest {oldest} ms", if most >= 16 { " or more" } else { "" }),
            None => out.push_str("; storage requests waiting: not counted"),
        }
        let _ = write!(out, "; pipelines waiting: most {}", self.pipelines);
        let mb = |bytes: Option<u64>| bytes.map_or("unknown".into(), |b| format!("{} MB", b >> 20));
        let _ = write!(out, "; free RAM at the least {}", mb(self.ram_free));
        match card {
            Some([budget, used]) => _ = write!(out, "; card memory {} used of {}", mb(Some(used)), mb(Some(budget))),
            None => out.push_str("; card memory unknown"),
        }
        let yes = |on| if on { "yes" } else { "no" };
        let _ = write!(out, "; menu open: {}, loading pipelines: {}, settings last applied: ", yes(self.menu), yes(self.building));
        match SETTING.load(Relaxed) {
            0 => out.push_str("none"),
            at => _ = write!(out, "{} ms ago", (now_ms() + 1).saturating_sub(at)),
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_late_frame_keeps_the_longest_of_each_wait_by_thread() {
        let slots = [Slot::free(), Slot::free()];
        let note = |i: usize, what: Doing, since: u64| {
            slots[i].thread.store(i as u32 + 1, Relaxed);
            slots[i].what.store(what as u32, Relaxed);
            slots[i].since.store(since, Relaxed);
        };
        let mut seen = Freeze::default();
        note(0, Doing::DiskRead, 1000);
        note(1, Doing::Idle, 0);
        seen.slots(&slots, 1700, 5000);
        // Another read of the same thread, shorter, and a wait of the other's.
        note(0, Doing::DiskRead, 1600);
        note(1, Doing::PagingWait, 1100);
        seen.slots(&slots, 2000, 5000);
        note(0, Doing::Nothing, 0);
        seen.slots(&slots, 2100, 5000);
        assert_eq!(seen.waits, [(1, Doing::DiskRead, 700), (2, Doing::PagingWait, 1000)]);
        // Begun long before the frame: only the frame's part counts.
        let mut seen = Freeze::default();
        note(1, Doing::GuardsLock, 0);
        seen.slots(&slots, 9000, 600);
        assert_eq!(seen.waits, [(2, Doing::GuardsLock, 600)]);
    }

    #[test]
    fn a_frame_in_time_is_not_looked_at() {
        let mut seen = Freeze::default();
        seen.look(LATE_MS - 1);
        assert!(seen.waits.is_empty() && seen.ram_free.is_none());
    }

    #[test]
    fn every_state_reads_back_as_noted() {
        for what in [Doing::PipelineMake, Doing::PagingWait, Doing::DiskRead, Doing::ListsLeft] {
            assert_eq!(Doing::from(what as u32), what);
        }
    }

    #[test]
    fn the_line_names_the_longest_waits_first_and_says_what_it_does_not_know() {
        let waits = (1..=NAMED as u64 + 2).map(|i| (0, Doing::CardWait, i * 100)).chain([(0, Doing::DiskRead, 2100)]);
        let seen = Freeze {
            waits: waits.collect(),
            reads: Some((16, 1900)),
            pipelines: 3,
            ram_free: Some(300 << 20),
            menu: true,
            ..Default::default()
        };
        let line = seen.line("frame 7 took 2400 ms", Some([8000 << 20, 7900 << 20]));
        assert!(line.starts_with("freeze: frame 7 took 2400 ms; longest waits: DiskRead 2100 ms (thread 0 \""), "{line}");
        assert!(line.contains("CardWait 1000 ms") && !line.contains("CardWait 300 ms") && line.contains(", 3 more;"), "{line}");
        assert!(line.contains("storage requests waiting: most 16 or more, oldest 1900 ms; pipelines waiting: most 3"), "{line}");
        assert!(line.contains("free RAM at the least 300 MB; card memory 7900 MB used of 8000 MB; menu open: yes"), "{line}");
        let line = Freeze::default().line("frame 7 has not ended after 20000 ms", None);
        assert!(line.contains("longest waits: none noted; storage requests waiting: not counted"), "{line}");
        assert!(line.contains("free RAM at the least unknown; card memory unknown; menu open: no"), "{line}");
    }
}

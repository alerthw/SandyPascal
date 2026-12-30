//! The title's thread that sends its reads goes round without a pause while all
//! of its batches are under way. Lifted (`Live::Loader`) it is made to sleep
//! there, which only the end of a round allows: where it looks, it holds a lock
//! that others send with ([`larp_hle::modules::dstorage::loader`]).

use larp_hle::modules::dstorage::loader;
use std::sync::atomic::{AtomicUsize, Ordering::Acquire};

/// `larp_game::hooks::Hooks::loader_looks` as it was.
static LOOKS: AtomicUsize = AtomicUsize::new(0);

/// In its place.
extern "system" fn looking(streamer: usize) {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize) = unsafe { std::mem::transmute(LOOKS.load(Acquire)) };
    original(streamer);
    loader::looked();
}

pub(super) fn install(hash: &str, base: usize) {
    const WITHOUT: &str = "it keeps the priority the title gave it";
    let Some(f) = larp_game::hooks::hooks(hash).and_then(|h| h.loader_looks) else {
        tracing::warn!("loader: the thread that sends the reads is not known of this build, {WITHOUT}");
        return;
    };
    // SAFETY: the table is for this exact image (its hash), mapped at `base`,
    // its entry compared by the call; no title code runs yet.
    let made = unsafe { larp_loader::detour(base + f.rva, f.entry, f.rip_relative, looking as *const () as usize, &LOOKS) };
    if let Err(e) = made {
        tracing::warn!("loader: the thread that sends the reads stays as it is, {WITHOUT}: {e}");
    }
}

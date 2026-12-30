//! "Exit Game" in the game's own pause menu, which ends the game as closing its window does (`LARP_EXIT_GAME=0`: the menu stays the console's).
//! From larp-more-better (LMB) v0.9.1's `native_pause` and `scriptevents.rs` (`8e9044a`, GPL-3.0-or-later).
//!
//! The menu has the row, its texts and its question already. When it opens, it compares the platform (+0x2356CC2, `mov edx, r14d`) and hands the
//! answer to the setter of the row's visibility (+0x23AD380); here the answer is always yes. Once the player has confirmed, the menu raises the script
//! event `EXIT_GAME`, which a console leaves to its system. The function that takes script events is called through a pointer (+0x62F1010): ours
//! stands there, takes that one event and passes every other on.
//!
//! The pointer, the function behind it, the setter and the call are compared before anything is written: the row only shows if choosing it works.
use std::sync::atomic::{AtomicUsize, Ordering::*};

/// BLAKE3 of build 1.0.2.1's image, the only build the places below are of.
const RETAIL_BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

/// The pointer to the function that takes script events, that function, and how it begins.
const EVENT_SLOT: usize = 0x062f_1010;
const ENTER: usize = 0x027d_d320;
const ENTER_CODE: [u8; 11] = [0x56, 0x57, 0x48, 0x83, 0xec, 0x38, 0x48, 0x8d, 0x7c, 0x24, 0x20];
/// Where an event's state has the hash of its name.
const HASH_AT: usize = 0x20;

/// `mov edx, r14d; call` the setter below: whether the row is there.
const ARGUMENT: usize = 0x0235_6cc2;
const ARGUMENT_CODE: [u8; 8] = [0x44, 0x89, 0xf2, 0xe8, 0xb6, 0x66, 0x05, 0x00];
/// `mov dl, 1; nop`, and the same call.
const ALWAYS: [u8; 8] = [0xb2, 0x01, 0x90, 0xe8, 0xb6, 0x66, 0x05, 0x00];
/// `add rcx, 12; mov r8d, "pause_menu"; jmp` to the setter of any such value, which tells the menu.
const SETTER: usize = 0x023a_d380;
const SETTER_CODE: [u8; 15] = [0x48, 0x83, 0xc1, 0x0c, 0x41, 0xb8, 0xd2, 0x6a, 0xc4, 0x01, 0xe9, 0xb1, 0xfe, 0xff, 0xff];

/// The hash of `EXIT_GAME`.
const EXIT_GAME: u32 = 0xf352_993a;

type Enter = unsafe extern "system" fn(*mut u8);
/// The engine's own function for script events.
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);

/// Whether the event was the player's wish to leave, which then ends the game and does not reach the engine.
fn taken(hash: u32, end: impl FnOnce(&'static str)) -> bool {
    let ours = hash == EXIT_GAME;
    if ours {
        end("the player chose Exit Game in the pause menu");
    }
    ours
}

unsafe extern "system" fn entered(state: *mut u8) {
    if state.is_null() {
        return;
    }
    // SAFETY: the engine's state of an event, which its own function reads there too.
    let hash = unsafe { state.add(HASH_AT).cast::<u32>().read_unaligned() };
    // (It returns at once, and a second wish changes nothing.)
    if taken(hash, |why| crate::modules::lifecycle::end_title(why, Box::new(|| {}))) {
        return;
    }
    let original = ORIGINAL.load(Acquire);
    if original != 0 {
        // SAFETY: the function that was in the pointer's place, with what the engine called us with.
        unsafe { std::mem::transmute::<usize, Enter>(original)(state) };
    }
}

/// # Safety
/// `at` can be read as `N` bytes.
unsafe fn is<const N: usize>(at: usize, code: &[u8; N]) -> bool {
    // SAFETY: by contract.
    unsafe { (at as *const [u8; N]).read_unaligned() == *code }
}

/// Both changes, or none.
///
/// # Safety
/// A program as large as this build's is mapped at `base` and nothing of it runs yet.
unsafe fn put(base: usize) -> Result<(), String> {
    let enter = base + ENTER;
    // SAFETY: by contract; all of these are in the program.
    let differs = unsafe {
        [
            ("the pointer for script events", !is(base + EVENT_SLOT, &enter.to_le_bytes())),
            ("the function for script events", !is(enter, &ENTER_CODE)),
            ("the setter of the row", !is(base + SETTER, &SETTER_CODE)),
            ("the menu's question for the platform", !is(base + ARGUMENT, &ARGUMENT_CODE)),
        ]
    };
    if let Some((what, _)) = differs.iter().find(|(_, differs)| *differs) {
        return Err(format!("{what} is not as in this build"));
    }
    ORIGINAL.store(enter, Release);
    let (theirs, ours) = (enter.to_le_bytes(), (entered as *const () as usize).to_le_bytes());
    // SAFETY: the bytes were compared, and nothing runs yet.
    unsafe {
        larp_loader::patch(base + EVENT_SLOT, &theirs, &ours).map_err(|e| format!("the pointer for script events: {e}"))?;
        if let Err(e) = larp_loader::patch(base + ARGUMENT, &ARGUMENT_CODE, &ALWAYS) {
            // (Left there, ours would only pass events on.)
            let _ = larp_loader::patch(base + EVENT_SLOT, &ours, &theirs);
            return Err(format!("the menu's question for the platform: {e}"));
        }
    }
    Ok(())
}

fn wanted(value: Option<&str>) -> bool {
    value.is_none_or(|v| v.trim() != "0")
}

/// Without it the menu stays as it is.
///
/// # Safety
/// The title whose original file has this hash is mapped at `base` and nothing of it runs yet.
pub unsafe fn install(blake3_hex: &str, base: usize) {
    // SAFETY: by contract.
    unsafe { install_if(wanted(std::env::var("LARP_EXIT_GAME").ok().as_deref()), blake3_hex, base) };
}

/// # Safety
/// As [`put`].
unsafe fn install_if(wanted: bool, blake3_hex: &str, base: usize) {
    if !wanted {
        return tracing::info!("pause menu: no Exit Game (LARP_EXIT_GAME=0)");
    }
    if !blake3_hex.eq_ignore_ascii_case(RETAIL_BUILD) {
        return tracing::info!("pause menu: no Exit Game: not for this build of the title");
    }
    // SAFETY: by contract.
    match unsafe { put(base) } {
        Ok(()) => tracing::info!("pause menu: Exit Game ends the game (LARP_EXIT_GAME=0: no such row)"),
        Err(why) => tracing::warn!("pause menu: no Exit Game: {why}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// [`ORIGINAL`] is one for all.
    static ALONE: Mutex<()> = Mutex::new(());

    /// The places of the program; the rest is never touched.
    fn program() -> Vec<u8> {
        let mut image = vec![0u8; EVENT_SLOT + 8];
        let enter = image.as_ptr() as usize + ENTER;
        image[EVENT_SLOT..].copy_from_slice(&enter.to_le_bytes());
        image[ENTER..][..ENTER_CODE.len()].copy_from_slice(&ENTER_CODE);
        image[SETTER..][..SETTER_CODE.len()].copy_from_slice(&SETTER_CODE);
        image[ARGUMENT..][..ARGUMENT_CODE.len()].copy_from_slice(&ARGUMENT_CODE);
        image
    }

    /// The pointer and the call, as they are now.
    fn now(image: &[u8]) -> (usize, [u8; 8]) {
        let base = image.as_ptr() as usize;
        // SAFETY: in the test's own memory.
        unsafe { (((base + EVENT_SLOT) as *const usize).read_unaligned(), ((base + ARGUMENT) as *const [u8; 8]).read_volatile()) }
    }

    fn hash(text: &str) -> u32 {
        let mut h = 0u32;
        for b in text.bytes() {
            h = h.wrapping_add(b.to_ascii_lowercase().into());
            h = h.wrapping_add(h << 10);
            h ^= h >> 6;
        }
        h = h.wrapping_add(h << 3);
        h ^= h >> 11;
        h.wrapping_add(h << 15)
    }

    #[test]
    fn the_numbers_are_those_of_their_names() {
        assert_eq!(hash("EXIT_GAME"), EXIT_GAME);
        assert_eq!(SETTER_CODE[4..6], [0x41, 0xb8]);
        assert_eq!(SETTER_CODE[6..10], hash("pause_menu").to_le_bytes());
    }

    #[test]
    fn only_the_answer_changes_not_the_call() {
        assert_eq!(ALWAYS[..3], [0xb2, 1, 0x90]);
        assert_eq!(ALWAYS[3..], ARGUMENT_CODE[3..]);
        let to = i32::from_le_bytes(ALWAYS[4..].try_into().unwrap());
        assert_eq!((ARGUMENT + 8).wrapping_add_signed(to as isize), SETTER);
    }

    #[test]
    fn it_goes_into_this_build_once() {
        let _alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
        let image = program();
        let base = image.as_ptr() as usize;
        // SAFETY: the test's own memory, of which nothing runs.
        unsafe { install_if(true, RETAIL_BUILD, base) };
        let after = (entered as *const () as usize, ALWAYS);
        assert_eq!(now(&image), after);
        assert_eq!(ORIGINAL.load(Acquire), base + ENTER);
        // SAFETY: as above.
        assert!(unsafe { put(base) }.is_err());
        assert_eq!(now(&image), after);
    }

    #[test]
    fn only_0_switches_it_off() {
        assert!(!wanted(Some("0")) && !wanted(Some(" 0 ")));
        assert!(wanted(None) && wanted(Some("1")) && wanted(Some("")));
    }

    #[test]
    fn switched_off_or_in_another_build_nothing_is_written() {
        let image = program();
        let before = now(&image);
        // SAFETY: the test's own memory, of which nothing runs.
        unsafe {
            install_if(false, RETAIL_BUILD, image.as_ptr() as usize);
            install_if(true, &"0".repeat(64), image.as_ptr() as usize);
        }
        assert_eq!(now(&image), before);
    }

    #[test]
    fn any_other_byte_leaves_the_program_alone() {
        let _alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
        let mut image = program();
        let places = [(EVENT_SLOT, 8), (ENTER, ENTER_CODE.len()), (SETTER, SETTER_CODE.len()), (ARGUMENT, ARGUMENT_CODE.len())];
        for at in places.into_iter().flat_map(|(at, bytes)| at..at + bytes) {
            image[at] ^= 1;
            let before = now(&image);
            // SAFETY: the test's own memory, of which nothing runs.
            assert!(unsafe { put(image.as_ptr() as usize) }.is_err(), "+{at:#x}");
            assert_eq!(now(&image), before, "+{at:#x}");
            image[at] ^= 1;
        }
    }

    #[test]
    fn only_exit_game_ends_the_game() {
        let mut said = Vec::new();
        assert!(taken(EXIT_GAME, |why| said.push(why)));
        assert_eq!(said, ["the player chose Exit Game in the pause menu"]);
        for other in [0, 1, EXIT_GAME - 1, EXIT_GAME + 1, EXIT_GAME ^ 0x8000_0000, hash("pause_menu"), u32::MAX] {
            assert!(!taken(other, |_| panic!("{other:#x} ended the game")));
        }
    }

    #[test]
    fn every_other_event_reaches_the_engine() {
        static SEEN: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "system" fn theirs(state: *mut u8) {
            SEEN.store(state as usize, Release);
        }
        let _alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
        let mut state = [0u8; HASH_AT + 4];
        state[HASH_AT..].copy_from_slice(&(EXIT_GAME ^ 1).to_le_bytes());
        ORIGINAL.store(theirs as *const () as usize, Release);
        // SAFETY: an event's state as far as ours reads it.
        unsafe { entered(state.as_mut_ptr()) };
        ORIGINAL.store(0, Release);
        assert_eq!(SEEN.load(Acquire), state.as_ptr() as usize);
    }
}

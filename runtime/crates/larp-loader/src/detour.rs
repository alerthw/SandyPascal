//! Detours: our code in place of a title function, which stays callable.
//!
//! ```text
//! function:  jmp relay              ; E9 rel32, over its first instructions
//! relay:     jmp [rip+0]; <hook>    ; FF 25 00000000, imm64
//! original:  <the instructions the jump displaced>
//!            jmp [rip+0]; <function + their length>
//! ```
//!
//! The relay and the copy lie in a page of ours within reach of a 32-bit
//! jump of the function (as the TLS thunks do, `crate::tls`); the hook may
//! lie anywhere. Calling `original` runs the function as it was: no
//! register is touched on either way, and from the end of the displaced
//! instructions on the function's frame and unwind data are its own (a
//! stack walk from inside it passes through the hook's frame to the
//! title's caller). The copy itself has no unwind data: a walk of a thread
//! caught in those few instructions reads it as a leaf.
//!
//! shortcut: there is no instruction decoder here. The caller names the
//! displaced bytes (whole instructions, five bytes or more, from the
//! disassembly of the one build the hook is for), and they are compared
//! with the image before anything is written, so another build is refused
//! and not broken. A moved instruction needs one thing changed, a
//! RIP-relative displacement, and the caller says where those lie.
//! Relative branches and calls cannot be displaced, nor can instructions
//! another branch of the function jumps to.

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, VirtualProtect};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

/// `jmp [rip+0]`, followed by the address.
const JUMP: [u8; 6] = [0xFF, 0x25, 0, 0, 0, 0];
const JUMP_LEN: usize = JUMP.len() + 8;
/// The most bytes a detour displaces: a five-byte jump can end inside an
/// instruction of up to fifteen.
const MAX_DISPLACED: usize = 19;
/// One detour's room in a page: the relay, the copy and the jump back.
const SLOT: usize = (JUMP_LEN + MAX_DISPLACED + JUMP_LEN).next_multiple_of(16);
const PAGE: usize = 0x1000;
/// How far from a function a page of an earlier detour may lie to serve it
/// too. A new page lies within 1 GiB (`crate::tls::near`), and a 32-bit
/// displacement reaches 2 GiB: the rest is for what the displaced
/// instructions address, elsewhere in the function's image.
const REACH: usize = 0x6000_0000;

/// Our pages and how much of each is used.
static PAGES: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());

#[derive(Debug, thiserror::Error)]
pub enum DetourError {
    #[error("a detour displaces 5 to {MAX_DISPLACED} bytes and a patch as many as it replaces, not {0}")]
    Length(usize),
    #[error("a displacement at {0} is not inside the displaced bytes")]
    Displacement(usize),
    #[error("the code at {0:#x} is not the code the hook was written for")]
    OtherCode(usize),
    #[error("no free page near {0:#x}")]
    NoRoom(usize),
    #[error("{0:#x} is out of reach of a 32-bit displacement")]
    Reach(usize),
    #[error("the code at {0:#x} cannot be made writable")]
    Protect(usize),
    /// The code is as it was.
    #[error("what was written at {0:#x} could not be made to run")]
    Finish(usize),
    /// The one error that leaves the code changed: nothing that runs it may start.
    #[error("the code at {0:#x} was changed and could not be given back")]
    Stuck(usize),
}

/// What a write to code asks of the system.
trait Memory {
    /// Gives the pages of `len` bytes at `at` the protection `to`; the one they had.
    fn protect(&self, at: usize, len: usize, to: u32) -> Option<u32>;
    /// What was written there is what runs.
    fn flush(&self, at: usize, len: usize) -> bool;
}

struct System;

impl Memory for System {
    fn protect(&self, at: usize, len: usize, to: u32) -> Option<u32> {
        let mut before = 0u32;
        // SAFETY: the system checks the range; what the protection allows is the caller's matter.
        (unsafe { VirtualProtect(at as *const _, len, to, &mut before) } != 0).then_some(before)
    }

    fn flush(&self, at: usize, len: usize) -> bool {
        // SAFETY: as above.
        unsafe { FlushInstructionCache(GetCurrentProcess(), at as *const _, len) != 0 }
    }
}

/// Writes `new` over the code at `at` and leaves its pages with the protection `after`, or the one
/// they had. On an error the code is as it was, but for [`DetourError::Stuck`].
///
/// # Safety
/// `at` is mapped memory of `new.len()` bytes that no thread is executing, and `new` may stand there.
unsafe fn write_code(memory: &impl Memory, at: usize, new: &[u8], after: Option<u32>) -> Result<(), DetourError> {
    let len = new.len();
    let before = memory.protect(at, len, PAGE_EXECUTE_READWRITE).ok_or(DetourError::Protect(at))?;
    // SAFETY: mapped, by contract, and writable now.
    let old = unsafe { std::slice::from_raw_parts(at as *const u8, len) }.to_vec();
    // SAFETY: as above.
    unsafe { std::ptr::copy_nonoverlapping(new.as_ptr(), at as *mut u8, len) };
    if memory.protect(at, len, after.unwrap_or(before)).is_some() && memory.flush(at, len) {
        return Ok(());
    }
    // The first may have worked and the second not: writable again, whichever it was.
    memory.protect(at, len, PAGE_EXECUTE_READWRITE).ok_or(DetourError::Stuck(at))?;
    // SAFETY: as above.
    unsafe { std::ptr::copy_nonoverlapping(old.as_ptr(), at as *mut u8, len) };
    let closed = memory.protect(at, len, before).is_some();
    if memory.flush(at, len) && closed { Err(DetourError::Finish(at)) } else { Err(DetourError::Stuck(at)) }
}

/// Puts `hook` in place of the function at `target`, whose first bytes are
/// `displaced`, and stores in `original` what to call for the function as
/// it was (same signature), before the first call can reach the hook.
/// `rip_relative` holds the offsets in `displaced` of the 32-bit
/// displacements of RIP-relative operands. On an error the function is as
/// it was.
///
/// # Safety
/// `target` is the start of a function in mapped code whose first
/// `displaced.len()` bytes are whole instructions that no branch targets and
/// that hold no relative branch; `hook` has the function's signature and
/// lives as long as the process; no thread is executing those bytes (the
/// write over them is not atomic: detours go in before the title runs).
pub unsafe fn detour(
    target: usize,
    displaced: &[u8],
    rip_relative: &[usize],
    hook: usize,
    original: &AtomicUsize,
) -> Result<(), DetourError> {
    let len = displaced.len();
    if !(5..=MAX_DISPLACED).contains(&len) {
        return Err(DetourError::Length(len));
    }
    if let Some(&at) = rip_relative.iter().find(|&&at| at + 4 > len) {
        return Err(DetourError::Displacement(at));
    }
    // SAFETY: mapped code, by contract.
    if unsafe { std::slice::from_raw_parts(target as *const u8, len) } != displaced {
        return Err(DetourError::OtherCode(target));
    }
    let mut pages = PAGES.lock().unwrap_or_else(|e| e.into_inner());
    let serves = |&(page, used): &(usize, usize)| page.abs_diff(target) <= REACH && used + SLOT <= PAGE;
    let index = match pages.iter().position(serves) {
        Some(index) => index,
        None => {
            let page = crate::tls::near(target, 0).map_err(|_| DetourError::NoRoom(target))?;
            // SAFETY: freshly mapped executable detour page near the title image.
            unsafe { crate::cpu_compat::register_range(page, PAGE as u32) };
            pages.push((page as usize, 0));
            pages.len() - 1
        }
    };
    let (page, used) = pages[index];
    let relay = page + used;
    let copy = relay + JUMP_LEN;

    let mut code = Vec::with_capacity(SLOT);
    code.extend_from_slice(&JUMP);
    code.extend_from_slice(&(hook as u64).to_le_bytes());
    code.extend_from_slice(displaced);
    for &at in rip_relative {
        // The operand is where it was; the instruction is not.
        let field = JUMP_LEN + at;
        let old = i32::from_le_bytes(code[field..field + 4].try_into().expect("four bytes"));
        let aimed = (target + at + 4).wrapping_add_signed(old as isize);
        let new = i32::try_from(aimed as i64 - (copy + at + 4) as i64)
            .map_err(|_| DetourError::Reach(aimed))?;
        code[field..field + 4].copy_from_slice(&new.to_le_bytes());
    }
    code.extend_from_slice(&JUMP);
    code.extend_from_slice(&((target + len) as u64).to_le_bytes());
    let jump = i32::try_from(relay as i64 - (target + 5) as i64)
        .map_err(|_| DetourError::Reach(relay))?;

    // SAFETY: our page, executable whenever a detour in it can run (other
    // slots of it may be running now); then the function's first bytes, by
    // contract, made writable for the jump and given their protection back.
    unsafe {
        let mut old = 0u32;
        if VirtualProtect(page as *const _, PAGE, PAGE_EXECUTE_READWRITE, &mut old) == 0 {
            return Err(DetourError::Protect(page));
        }
        std::ptr::copy_nonoverlapping(code.as_ptr(), relay as *mut u8, code.len());
        VirtualProtect(page as *const _, PAGE, PAGE_EXECUTE_READ, &mut old);
        FlushInstructionCache(GetCurrentProcess(), relay as *const _, code.len());
        pages[index].1 = used + SLOT;
        original.store(copy, Ordering::Release);

        if VirtualProtect(target as *const _, len, PAGE_EXECUTE_READWRITE, &mut old) == 0 {
            return Err(DetourError::Protect(target));
        }
        let entry = std::slice::from_raw_parts_mut(target as *mut u8, len);
        // The jump, and traps over what is left of the last instruction.
        entry[0] = 0xE9;
        entry[1..5].copy_from_slice(&jump.to_le_bytes());
        entry[5..].fill(0xCC);
        VirtualProtect(target as *const _, len, old, &mut old);
        FlushInstructionCache(GetCurrentProcess(), target as *const _, len);
    }
    tracing::trace!(
        target = format_args!("{target:#x}"),
        relay = format_args!("{relay:#x}"),
        hook = format_args!("{hook:#x}"),
        "detour: placed"
    );
    Ok(())
}

/// The 32-bit displacement that takes a five-byte jump or call at `target`
/// to `hook`: to the hook itself where it is in reach, else to a relay
/// (`jmp [rip+0]; <hook>`) in a page of ours near `target`.
fn reach(target: usize, hook: usize) -> Result<i32, DetourError> {
    let aim = |to: usize| i32::try_from(to as i64 - (target + 5) as i64).ok();
    if let Some(jump) = aim(hook) {
        return Ok(jump);
    }
    let mut pages = PAGES.lock().unwrap_or_else(|e| e.into_inner());
    let serves = |&(page, used): &(usize, usize)| page.abs_diff(target) <= REACH && used + SLOT <= PAGE;
    let index = match pages.iter().position(serves) {
        Some(index) => index,
        None => {
            let page = crate::tls::near(target, 0).map_err(|_| DetourError::NoRoom(target))?;
            // SAFETY: freshly mapped executable detour page near the title image.
            unsafe { crate::cpu_compat::register_range(page, PAGE as u32) };
            pages.push((page as usize, 0));
            pages.len() - 1
        }
    };
    let (page, used) = pages[index];
    let relay = page + used;
    let jump = aim(relay).ok_or(DetourError::Reach(relay))?;
    let mut code = Vec::with_capacity(JUMP_LEN);
    code.extend_from_slice(&JUMP);
    code.extend_from_slice(&(hook as u64).to_le_bytes());
    // SAFETY: our page, executable whenever a detour in it can run.
    unsafe {
        let mut old = 0u32;
        if VirtualProtect(page as *const _, PAGE, PAGE_EXECUTE_READWRITE, &mut old) == 0 {
            return Err(DetourError::Protect(page));
        }
        std::ptr::copy_nonoverlapping(code.as_ptr(), relay as *mut u8, code.len());
        VirtualProtect(page as *const _, PAGE, PAGE_EXECUTE_READ, &mut old);
        FlushInstructionCache(GetCurrentProcess(), relay as *const _, code.len());
    }
    pages[index].1 = used + SLOT;
    Ok(jump)
}

/// Puts `hook` in place of the function at `target` for good: the
/// function's entry jumps to the hook (directly, or through a relay in a
/// page of ours when the hook is out of a 32-bit jump's reach) and nothing
/// that can run the function as it was is kept. `entry` names the
/// function's first bytes, compared with the image before anything is
/// written, so another build is refused and not broken. On an error the
/// function is as it was.
///
/// The bytes the jump covers are never run again, so unlike [`detour`]'s
/// they may hold a relative call or branch, or a RIP-relative operand. What
/// is still required: `entry` is whole instructions of five bytes or more
/// (the jump's five, with traps over the rest of the last), no thread is
/// inside them while they are written, and the function is at least as long
/// as the jump.
///
/// # Safety
/// `target` is the start of a function in mapped code, at least five bytes
/// long, whose first bytes are `entry`; `hook` has the function's signature
/// and does all the function did that its callers rely on, and lives as long
/// as the process; no thread is executing those bytes (replacements go in
/// before the title runs).
pub unsafe fn replace(target: usize, entry: &[u8], hook: usize) -> Result<(), DetourError> {
    let len = entry.len();
    if !(5..=MAX_DISPLACED).contains(&len) {
        return Err(DetourError::Length(len));
    }
    // SAFETY: mapped code, by contract.
    if unsafe { std::slice::from_raw_parts(target as *const u8, len) } != entry {
        return Err(DetourError::OtherCode(target));
    }
    let jump = reach(target, hook)?;
    // SAFETY: the function's first bytes, by contract, made writable for the
    // jump and given their protection back.
    unsafe {
        let mut old = 0u32;
        if VirtualProtect(target as *const _, len, PAGE_EXECUTE_READWRITE, &mut old) == 0 {
            return Err(DetourError::Protect(target));
        }
        let bytes = std::slice::from_raw_parts_mut(target as *mut u8, len);
        bytes[0] = 0xE9;
        bytes[1..5].copy_from_slice(&jump.to_le_bytes());
        bytes[5..].fill(0xCC);
        VirtualProtect(target as *const _, len, old, &mut old);
        FlushInstructionCache(GetCurrentProcess(), target as *const _, len);
    }
    tracing::trace!(
        target = format_args!("{target:#x}"),
        hook = format_args!("{hook:#x}"),
        "replacement: placed"
    );
    Ok(())
}

/// Makes the call at `target` (the five bytes `old`: `E8` and a 32-bit
/// displacement) call `hook` in place of the function it named; the
/// arguments and the return are the instruction's own, so `hook` has the
/// signature of the function it stands in for at this one site. On an error
/// the code is as it was.
///
/// # Safety
/// `target` is a direct call in mapped code whose bytes are `old`; `hook`
/// may be called there and lives as long as the process; no thread is
/// executing those bytes (they go in before the title runs).
pub unsafe fn call_site(target: usize, old: &[u8; 5], hook: usize) -> Result<(), DetourError> {
    if old[0] != 0xE8 {
        return Err(DetourError::OtherCode(target));
    }
    // SAFETY: mapped code, by contract.
    if unsafe { std::slice::from_raw_parts(target as *const u8, 5) } != old {
        return Err(DetourError::OtherCode(target));
    }
    let to = reach(target, hook)?;
    let mut new = [0xE8u8; 5];
    new[1..].copy_from_slice(&to.to_le_bytes());
    // SAFETY: as this function's contract.
    unsafe { patch(target, old, &new) }
}

/// `len` zeroed, writable bytes of ours that a 32-bit displacement in code
/// near `target` reaches, for a table of the title's moved out of its
/// image ([`patch`] then aims the instructions that address it). Never
/// freed.
pub fn near_data(target: usize, len: usize) -> Result<usize, DetourError> {
    crate::tls::near_block(target, 0, len).map(|p| p as usize).map_err(|_| DetourError::NoRoom(target))
}

/// Writes `new` over the bytes `old` of title code at `target` (whole
/// instructions of the same length). On an error the code is as it was,
/// but for [`DetourError::Stuck`].
///
/// # Safety
/// `target` is mapped code whose bytes `old` are whole instructions, and
/// `new` is code that may stand there; no thread is executing those bytes
/// (patches go in before the title runs).
pub unsafe fn patch(target: usize, old: &[u8], new: &[u8]) -> Result<(), DetourError> {
    // SAFETY: as this function's contract.
    unsafe { patch_with(&System, target, old, new) }
}

unsafe fn patch_with(memory: &impl Memory, target: usize, old: &[u8], new: &[u8]) -> Result<(), DetourError> {
    let len = old.len();
    if len == 0 || new.len() != len {
        return Err(DetourError::Length(new.len()));
    }
    // SAFETY: mapped code, by contract; made writable for the write and
    // given its protection back.
    unsafe {
        if std::slice::from_raw_parts(target as *const u8, len) != old {
            return Err(DetourError::OtherCode(target));
        }
        write_code(memory, target, new, None)
    }
}

/// Puts `stub` (position-independent code that ends in `ret` and leaves
/// every register the title's code at `target` still needs) in a page of
/// ours near `target` and writes a call to it over the instructions `old`
/// there (whole instructions, five bytes or more; what is left of them
/// becomes no-ops). The stub does what `old` did, and more. On an error the
/// code is as it was, but for [`DetourError::Stuck`].
///
/// # Safety
/// `target` is mapped code whose bytes `old` are whole instructions that no
/// branch enters but at their first; `stub` may run in their place; no
/// thread is executing those bytes (stubs go in before the title runs).
pub unsafe fn call_stub(target: usize, old: &[u8], stub: &[u8]) -> Result<(), DetourError> {
    // SAFETY: as this function's contract.
    unsafe { call_stub_with(&System, target, old, stub) }
}

unsafe fn call_stub_with(memory: &impl Memory, target: usize, old: &[u8], stub: &[u8]) -> Result<(), DetourError> {
    if !(5..=MAX_DISPLACED).contains(&old.len()) {
        return Err(DetourError::Length(old.len()));
    }
    if stub.is_empty() {
        return Err(DetourError::Length(0));
    }
    // As many rooms in a row as it needs.
    let room = stub.len().next_multiple_of(SLOT);
    if room > PAGE {
        return Err(DetourError::Length(stub.len()));
    }
    let at = {
        let mut pages = PAGES.lock().unwrap_or_else(|e| e.into_inner());
        let serves = |&(page, used): &(usize, usize)| page.abs_diff(target) <= REACH && used + room <= PAGE;
        let index = match pages.iter().position(serves) {
            Some(index) => index,
            None => {
                let page = crate::tls::near(target, 0).map_err(|_| DetourError::NoRoom(target))?;
                pages.push((page as usize, 0));
                pages.len() - 1
            }
        };
        let (page, used) = pages[index];
        // SAFETY: room of ours in one page, which nothing runs yet; what else is in the page can go
        // on running meanwhile.
        unsafe { write_code(memory, page + used, stub, Some(PAGE_EXECUTE_READ)) }?;
        pages[index].1 = used + room;
        page + used
    };
    let to = i32::try_from(at as i64 - (target + 5) as i64).map_err(|_| DetourError::Reach(at))?;
    let mut new = vec![0x90u8; old.len()];
    new[0] = 0xE8;
    new[1..5].copy_from_slice(&to.to_le_bytes());
    // SAFETY: as this function's contract.
    unsafe { patch_with(memory, target, old, &new) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, VirtualAlloc};

    #[test]
    fn stubs_of_any_length_get_room_of_their_own() {
        const NOPS: [u8; 5] = [0x90; 5];
        // SAFETY: a fresh page of ours: `nop` five times and `ret`, for each stub.
        unsafe {
            let page = VirtualAlloc(std::ptr::null(), PAGE, MEM_RESERVE | MEM_COMMIT, PAGE_EXECUTE_READWRITE) as usize;
            assert_ne!(page, 0);
            let lengths = [6, SLOT, SLOT + 1, 3 * SLOT, 6];
            for (n, length) in lengths.into_iter().enumerate() {
                let site = page + 16 * n;
                std::ptr::copy_nonoverlapping([0x90u8, 0x90, 0x90, 0x90, 0x90, 0xc3].as_ptr(), site as *mut u8, 6);
                // `nop` as often as needed; mov eax, n; ret
                let mut stub = vec![0x90u8; length - 6];
                stub.extend_from_slice(&[0xb8, n as u8, 0, 0, 0, 0xc3]);
                call_stub(site, &NOPS, &stub).unwrap();
            }
            for n in 0..lengths.len() {
                let run: extern "C" fn() -> u32 = std::mem::transmute(page + 16 * n);
                assert_eq!(run(), n as u32, "none is written over by the next");
            }
            assert!(matches!(call_stub(page, &NOPS, &[0x90; PAGE + 1]), Err(DetourError::Length(_))));
            assert!(matches!(call_stub(page, &NOPS, &[]), Err(DetourError::Length(0))));
        }
    }

    /// The system, but for the calls of these numbers, counted from 0 over both kinds: they fail.
    struct Failing {
        calls: std::cell::Cell<usize>,
        fail: &'static [usize],
    }

    impl Failing {
        fn at(fail: &'static [usize]) -> Self {
            Self { calls: std::cell::Cell::new(0), fail }
        }

        fn fails(&self) -> bool {
            self.fail.contains(&self.calls.replace(self.calls.get() + 1))
        }
    }

    impl Memory for Failing {
        fn protect(&self, at: usize, len: usize, to: u32) -> Option<u32> {
            if self.fails() { None } else { System.protect(at, len, to) }
        }

        fn flush(&self, at: usize, len: usize) -> bool {
            !self.fails() && System.flush(at, len)
        }
    }

    #[test]
    fn a_write_that_cannot_be_finished_is_taken_back() {
        const OLD: [u8; 5] = [0x90; 5];
        const NEW: [u8; 5] = [0xcc; 5];
        // SAFETY: a fresh page of ours that nothing runs.
        let page = unsafe { VirtualAlloc(std::ptr::null(), PAGE, MEM_RESERVE | MEM_COMMIT, PAGE_EXECUTE_READWRITE) } as usize;
        assert_ne!(page, 0);
        let bytes = || unsafe { (page as *const [u8; 5]).read_volatile() };
        let start = || {
            System.protect(page, PAGE, PAGE_EXECUTE_READWRITE).unwrap();
            // SAFETY: as above.
            unsafe { (page as *mut [u8; 5]).write_volatile(OLD) };
            System.protect(page, PAGE, PAGE_EXECUTE_READ).unwrap();
        };
        let left = || System.protect(page, PAGE, PAGE_EXECUTE_READ).unwrap();
        // Open, close, flush; then open, close and flush again to take it back.
        for (fail, stuck, now) in [
            (&[0][..], false, OLD), // not opened
            (&[1], false, OLD),     // written, not closed
            (&[2], false, OLD),     // written and closed, not flushed
            (&[1, 2], true, NEW),   // written, not closed and not opened again
            (&[2, 3], true, NEW),
            (&[1, 3], true, OLD),   // the bytes are back, the page stays open
            (&[], false, NEW),
        ] {
            start();
            // SAFETY: as above.
            let written = unsafe { patch_with(&Failing::at(fail), page, &OLD, &NEW) };
            assert_eq!(matches!(written, Err(DetourError::Stuck(_))), stuck, "{fail:?}: {written:?}");
            assert_eq!(written.is_ok(), fail.is_empty(), "{fail:?}: {written:?}");
            assert_eq!(bytes(), now, "{fail:?}");
            if !stuck {
                assert_eq!(left(), PAGE_EXECUTE_READ, "{fail:?}");
            }
        }
        // The call of a stub: what fails first is the stub's own room, then the site.
        let stub = [0xb8, 1, 0, 0, 0, 0xc3];
        for fail in [&[0][..], &[1], &[2], &[3], &[4], &[5]] {
            start();
            // SAFETY: as above.
            assert!(unsafe { call_stub_with(&Failing::at(fail), page, &OLD, &stub) }.is_err(), "{fail:?}");
            assert_eq!((bytes(), left()), (OLD, PAGE_EXECUTE_READ), "{fail:?}");
        }
        start();
        // SAFETY: as above.
        unsafe { call_stub_with(&Failing::at(&[]), page, &OLD, &stub) }.unwrap();
        assert_eq!(bytes()[0], 0xe8);
    }
}

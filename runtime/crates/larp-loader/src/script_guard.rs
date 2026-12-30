//! Recovery from two null objects of the title: one in a script, one in the entity search (Series 1.0.2.1).
//! On by default, as the alternative is a certain crash. `LARP_SCRIPT_GUARD=0` turns both off.
//!
//! 1. Handle release (title+0x3de5030). A clean-up function of script 0x6c653e50 does, for each of two
//!    handles, `d = this.data; if (!Equals(d.handle, 0)) { d.handle = 0; release(ref d.handle) }`. When it runs
//!    without its data, `d` is null and the first read ends the title. The script goes on where its own
//!    "handle is 0" branch goes. Why the data is missing is not known, and what the script needs later may be
//!    missing too: whether the mission can be finished is not confirmed.
//! 2. Entity search (title+0x4aad563). The model lookup gave nothing and the search reads through it. It
//!    leaves by its own "no match" exit, as its other filters do.
//!
//! Each fault is checked against the title's live code, the registers its instructions leave and the script
//! thread. Anything else, and a place that repeats without the title getting on, goes to the crash report.
//! The handler only counts: [`script_guard_notice`] has a normal thread say it.
//!
//! The entity search answer is from the LinkoArts fork of larp, the interpreter's frame layout from
//! clancy-larp by ka1qux (commits c1b11e4a1 and 14749f486, crates/clancy-loader/src/script_vm.rs and
//! hooks.rs). Both are GPL-3.0-or-later.

use std::cell::Cell;
use std::fmt;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::EXCEPTION_ACCESS_VIOLATION;
use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT, EXCEPTION_RECORD, WriteProcessMemory};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use crate::script_report::{LOAD_RVA, TITLE_HASH, read, script, word};

/// The interpreter's 32-bit load: `mov rcx,[r13]`, `mov rdx,[rcx-8]`, `mov edx,[rdx]` (the fault), `jmp`.
const LOAD_START: usize = LOAD_RVA - 8;
const LOAD: [u8; 15] = [0x49, 0x8b, 0x4d, 0x00, 0x48, 0x8b, 0x51, 0xf8, 0x8b, 0x12, 0xe9, 0xab, 0x2d, 0x00, 0x00];
/// The interpreter's branch: goes on with the instruction at `rsi + rcx`.
const BRANCH_RVA: usize = 0x3de7e32;
const BRANCH: [u8; 22] = [
    0x4c, 0x8d, 0x7c, 0x0e, 0x02, 0x48, 0x8d, 0x04, 0x0e, 0xc4, 0xc1, 0x7b, 0x10, 0x07, 0x48, 0x89, 0xc6, 0xe9,
    0x03, 0xa8, 0xff, 0xff,
];
/// The interpreter's table of handlers, in `r12`.
const TABLE_RVA: usize = 0x6553900;

const RELEASE_PROGRAM: u32 = 0x6c65_3e50;
/// The encoded script block that releases a handle, once per handle, as three players' reports have it. They
/// differ in the local that holds `d` and the handle's field.
const RELEASE_BLOCKS: [[u8; 50]; 2] = [release_block(0x7b, 0xb1), release_block(0xe6, 0x4d)];
/// The address the load reads in each: the field's offset in a null object.
const HANDLE_AT: [usize; 2] = [0x2c, 0x30];
/// Where `rsi` is in the block at the load.
const LOAD_AT: usize = 11;

const fn release_block(local: u8, field: u8) -> [u8; 50] {
    [
        0x03, 0x8b, 0xd5, 0xa0, 0x87, local, 0x7d, 0x93, field, 0x6d, 0x7d, 0x81, 0xf7, 0xd2, 0xdd, 0x0b, 0x81,
        0xf7, 0xd2, 0xe2, 0x48, 0x7c, 0x94, 0xd7, 0x32, 0x58, 0xdc, 0x32, local, 0x7d, 0x93, field, 0xdd, 0x0b,
        0x9e, 0x12, 0xdc, 0x32, local, 0x7d, 0x93, field, 0x1f, 0xcd, 0xa5, 0xd9, 0x5b, 0x22, 0xa4, 0xd0,
    ]
}

/// The entity search's loop: `mov rcx,[r14+8]` (the fault) and the call after it.
const SEARCH_RVA: usize = 0x4aad563;
const SEARCH: [u8; 9] = [0x49, 0x8b, 0x4e, 0x08, 0xe8, 0x14, 0x8d, 0x30, 0x00];
/// Its exit with "no match", up to and with the `ret`.
const NO_MATCH_RVA: usize = 0x4aad5e9;
const NO_MATCH: [u8; 21] = [
    0x31, 0xed, 0x89, 0xe8, 0x48, 0x83, 0xc4, 0x78, 0x5b, 0x5d, 0x5f, 0x5e, 0x41, 0x5c, 0x41, 0x5d, 0x41, 0x5e,
    0x41, 0x5f, 0xc3,
];

/// The mapped image, or 0 if it is not the known one or the guard is off.
static GUARDED_BASE: AtomicUsize = AtomicUsize::new(0);

/// What was answered so far: the first handle, the second, entity searches. Then the repeats given up on.
static COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
const SEARCHES: usize = 2;
const GIVEN_UP: usize = 3;

/// Arms the recovery for the known image. Call before running title code, with the original title hash and
/// mapped base.
pub fn enable_script_guard(hash: &str, base: usize) -> bool {
    let on = hash == TITLE_HASH && base != 0 && load_code(base) && search_code(base);
    GUARDED_BASE.store(if on { base } else { 0 }, Ordering::Relaxed);
    on
}

fn load_code(base: usize) -> bool {
    has(base, LOAD_START, LOAD) && has(base, BRANCH_RVA, BRANCH)
}

fn search_code(base: usize) -> bool {
    has(base, SEARCH_RVA, SEARCH) && has(base, NO_MATCH_RVA, NO_MATCH)
}

/// Whether the image has `code` at `rva` now.
fn has<const N: usize>(base: usize, rva: usize, code: [u8; N]) -> bool {
    base.checked_add(rva).and_then(read) == Some(code)
}

/// What the guard has done so far.
pub(crate) struct Counts([u64; 4]);

/// The counts for a crash report, if the guard is on. No lock and no allocation.
pub(crate) fn counts() -> Option<Counts> {
    (GUARDED_BASE.load(Ordering::Relaxed) != 0).then(now)
}

fn now() -> Counts {
    Counts(std::array::from_fn(|i| COUNTS[i].load(Ordering::Relaxed)))
}

impl fmt::Display for Counts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [first, second, searches, given_up] = self.0;
        write!(
            f,
            "script guard: handles of a missing object skipped {first} and {second} times, entity searches without \
             a model answered {searches} times, repeats given up {given_up}"
        )
    }
}

/// What a normal thread should log, if there is something new: each of the first eight of a kind, then each
/// doubling. For one thread that asks now and then.
pub fn script_guard_notice() -> Option<String> {
    static SAID: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
    let counts = now();
    let new = |(said, &n): (&AtomicU64, &u64)| {
        let said = said.load(Ordering::Relaxed);
        n > said && (said < 8 || n >= 2 * said)
    };
    if !SAID.iter().zip(&counts.0).any(new) {
        return None;
    }
    for (said, &n) in SAID.iter().zip(&counts.0) {
        said.store(n, Ordering::Relaxed);
    }
    Some(counts.to_string())
}

/// For the exception handler: `true` if `ctx` now goes on past the fault. `false` leaves everything as it was.
pub(crate) fn recover(fault: &EXCEPTION_RECORD, ctx: &mut CONTEXT) -> bool {
    let base = GUARDED_BASE.load(Ordering::Relaxed);
    if base == 0 {
        return false;
    }
    let Some(kind) = recover_for(base, fault, ctx, Instant::now) else { return false };
    COUNTS[kind].fetch_add(1, Ordering::Relaxed);
    kind != GIVEN_UP
}

/// Which of [`COUNTS`] the fault counts as. `ctx` is changed only for an answer.
fn recover_for(
    base: usize,
    fault: &EXCEPTION_RECORD,
    ctx: &mut CONTEXT,
    now: impl FnOnce() -> Instant,
) -> Option<usize> {
    if fault.ExceptionCode != EXCEPTION_ACCESS_VIOLATION
        || fault.ExceptionFlags != 0
        || fault.NumberParameters != 2
        || fault.ExceptionInformation[0] != 0
        || fault.ExceptionAddress as usize != ctx.Rip as usize
    {
        return None;
    }
    let address = fault.ExceptionInformation[1];
    let rva = (ctx.Rip as usize).wrapping_sub(base);
    if rva == LOAD_RVA {
        let (handle, top) = release(base, address, ctx)?;
        if !gets_on(ctx.Rsi as usize, now()) {
            return Some(GIVEN_UP);
        }
        // The one change to the title's memory: an aligned word, so all of it or nothing.
        if !write(ctx.R13 as usize, top) {
            return None;
        }
        ctx.Rcx = (RELEASE_BLOCKS[handle].len() - LOAD_AT) as u64;
        ctx.Rip = (base + BRANCH_RVA) as u64;
        Some(handle)
    } else if rva == SEARCH_RVA {
        let entity = search(base, address, ctx)?;
        if !gets_on(entity, now()) {
            return Some(GIVEN_UP);
        }
        ctx.Rip = (base + NO_MATCH_RVA) as u64;
        Some(SEARCHES)
    } else {
        None
    }
}

/// Which handle the script was about to release, and the script's stack top without the load's address, which
/// is the one value the block has there.
fn release(base: usize, address: usize, ctx: &CONTEXT) -> Option<(usize, usize)> {
    let handle = HANDLE_AT.iter().position(|&at| at == address)?;
    let thread = word((ctx.Rsp as usize).checked_add(0x58)?)?;
    let stack = thread.checked_add(0x90)?;
    let top = word(stack)?;
    let slot = top.checked_sub(8)?;
    let rsi = ctx.Rsi as usize;
    let block = rsi.checked_sub(LOAD_AT)?;
    let next = block.checked_add(RELEASE_BLOCKS[handle].len())?;
    let sound = load_code(base)
        // The script thread, running, as the interpreter's frame and registers have it.
        && word((ctx.Rsp as usize).checked_add(0x70)?)? == stack
        && ctx.R13 as usize == stack
        && ctx.Rbp as usize == thread
        && ctx.R12 as usize == base + TABLE_RVA
        && read::<1>(thread.checked_add(0x10)?)? == [1]
        // What the load's two instructions before the fault left.
        && ctx.Rcx as usize == top
        && ctx.Rdx as usize == address
        && word(slot)? == address
        && stack.is_multiple_of(8)
        && top.is_multiple_of(8)
        // The script, the block and the instruction after it with its operands.
        && script(ctx)?.0 == RELEASE_PROGRAM
        && read(block)? == RELEASE_BLOCKS[handle]
        && read::<10>(next).is_some();
    sound.then_some((handle, slot))
}

/// The entity whose search met no model. The loop's first read is the one that fails, so its registers are as
/// they are set before the loop, and nothing is held there.
fn search(base: usize, address: usize, ctx: &CONTEXT) -> Option<usize> {
    let sound = address == 8
        && (ctx.R14, ctx.R15, ctx.Rbx, ctx.Rbp) == (0, 0x40, 0, 0)
        && search_code(base);
    sound.then(|| word((ctx.Rsp as usize).checked_add(0x60)?))?
}

fn write(address: usize, value: usize) -> bool {
    let mut copied = 0;
    // SAFETY: the OS checks the destination range; the source is a live word.
    let ok = unsafe {
        WriteProcessMemory(
            GetCurrentProcess(),
            address as *const _,
            (&raw const value).cast(),
            size_of::<usize>(),
            &mut copied,
        )
    };
    ok != 0 && copied == size_of::<usize>()
}

/// More answers than this on one thread for one place within [`TIGHT`] is a loop that does not get on. A
/// retry in each frame stays far below.
const MOST: u32 = 64;
const TIGHT: Duration = Duration::from_millis(100);

/// A place of a thread (the script's instruction or the entity), since when, and how often.
#[derive(Clone, Copy)]
struct Repeat(usize, Option<Instant>, u32);

thread_local! {
    static REPEATS: Cell<[Repeat; 8]> = const { Cell::new([Repeat(0, None, 0); 8]) };
}

/// Counts an answer for `place` on this thread. `false` if it repeats without the title getting on.
fn gets_on(place: usize, now: Instant) -> bool {
    REPEATS
        .try_with(|repeats| {
            let mut all = repeats.get();
            let on = counted(&mut all, place, now);
            repeats.set(all);
            on
        })
        .unwrap_or(false)
}

fn counted(repeats: &mut [Repeat; 8], place: usize, now: Instant) -> bool {
    let recent = |r: &Repeat| r.1.is_some_and(|since| now.saturating_duration_since(since) < TIGHT);
    if let Some(repeat) = repeats.iter_mut().find(|r| r.0 == place && recent(r)) {
        repeat.2 += 1;
        return repeat.2 <= MOST;
    }
    // The oldest makes room; an unused one is older than any.
    if let Some(oldest) = repeats.iter_mut().min_by_key(|r| r.1) {
        *oldest = Repeat(place, Some(now), 1);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READONLY, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        VirtualProtect,
    };

    fn image() -> Vec<u8> {
        let mut image = vec![0u8; NO_MATCH_RVA + 64];
        image[LOAD_START..][..LOAD.len()].copy_from_slice(&LOAD);
        image[BRANCH_RVA..][..BRANCH.len()].copy_from_slice(&BRANCH);
        image[SEARCH_RVA..][..SEARCH.len()].copy_from_slice(&SEARCH);
        image[NO_MATCH_RVA..][..NO_MATCH.len()].copy_from_slice(&NO_MATCH);
        image
    }

    fn fault(rip: usize, address: usize) -> (EXCEPTION_RECORD, CONTEXT) {
        // SAFETY: the Windows structs contain integral fields, pointers and byte arrays.
        let (mut fault, mut ctx): (EXCEPTION_RECORD, CONTEXT) = unsafe { std::mem::zeroed() };
        fault.ExceptionCode = EXCEPTION_ACCESS_VIOLATION;
        fault.ExceptionAddress = rip as *mut _;
        fault.NumberParameters = 2;
        fault.ExceptionInformation[1] = address;
        ctx.Rip = rip as u64;
        (fault, ctx)
    }

    /// An entity search at its first read, with the registers the code before the loop sets.
    fn searching(base: usize, frame: &[usize; 16]) -> (EXCEPTION_RECORD, CONTEXT) {
        let (record, mut ctx) = fault(base + SEARCH_RVA, 8);
        ctx.R15 = 0x40;
        ctx.Rsp = frame.as_ptr() as u64;
        (record, ctx)
    }

    /// A script thread at the load, with the registers and slots of a player's minidump. The thread is on a
    /// page of its own, so a test can take the write away.
    struct Script {
        base: usize,
        page: *mut usize,
        code: Vec<u8>,
        program: Vec<usize>,
        frame: Vec<usize>,
        values: Vec<usize>,
    }

    impl Script {
        fn new(base: usize) -> Self {
            // SAFETY: a new page, freed in `drop`.
            let page = unsafe {
                VirtualAlloc(std::ptr::null(), 0x1000, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE)
            }
            .cast::<usize>();
            assert!(!page.is_null());
            let mut it = Self {
                base,
                page,
                code: [&RELEASE_BLOCKS.concat()[..], &[0x03, 0x8b, 0, 0, 0, 0, 0, 0, 0, 0]].concat(),
                program: vec![0; 30],
                frame: vec![0; 16],
                values: vec![7; 4],
            };
            it.program[0x10 / 8] = RELEASE_PROGRAM as usize;
            it.program[0xe8 / 8] = it.code.as_ptr() as usize;
            it.frame[0x50 / 8] = it.program.as_ptr() as usize;
            it.frame[0x58 / 8] = page as usize;
            it.frame[0x70 / 8] = page as usize + 0x90;
            it.set(0x10, 1);
            it.set(0x90, it.values.as_ptr() as usize + 3 * 8);
            it
        }

        fn set(&mut self, at: usize, value: usize) {
            // SAFETY: inside the page, which is writable here.
            unsafe { self.page.add(at / 8).write_volatile(value) };
        }

        fn top(&self) -> usize {
            // SAFETY: inside the page, which stays readable.
            unsafe { self.page.add(0x90 / 8).read_volatile() }
        }

        /// The fault at the load of `handle`, with the address on the script's stack.
        fn at(&mut self, handle: usize) -> (EXCEPTION_RECORD, CONTEXT) {
            let address = HANDLE_AT[handle];
            self.values[2] = address;
            let (record, mut ctx) = fault(self.base + LOAD_RVA, address);
            ctx.Rsp = self.frame.as_ptr() as u64;
            ctx.Rbp = self.page as u64;
            ctx.R13 = self.page as u64 + 0x90;
            ctx.R12 = (self.base + TABLE_RVA) as u64;
            ctx.Rcx = self.values.as_ptr() as u64 + 3 * 8;
            ctx.Rdx = address as u64;
            ctx.Rsi = (self.code.as_ptr() as usize + handle * 50 + LOAD_AT) as u64;
            (record, ctx)
        }

        fn protect(&self, how: u32) {
            let mut before = 0;
            // SAFETY: the page is this struct's own.
            assert_ne!(unsafe { VirtualProtect(self.page.cast(), 0x1000, how, &mut before) }, 0);
        }

        /// The fault is refused, and nothing has changed.
        fn refuses(&self, record: &EXCEPTION_RECORD, mut ctx: CONTEXT, what: &str) {
            let (rip, rcx, top) = (ctx.Rip, ctx.Rcx, self.top());
            assert_eq!(recover_for(self.base, record, &mut ctx, Instant::now), None, "{what}");
            assert_eq!((ctx.Rip, ctx.Rcx, self.top()), (rip, rcx, top), "{what}");
        }
    }

    impl Drop for Script {
        fn drop(&mut self) {
            // SAFETY: allocated in `new`, not used after.
            unsafe { VirtualFree(self.page.cast(), 0, MEM_RELEASE) };
        }
    }

    #[test]
    fn both_handles_take_the_scripts_own_branch() {
        let image = image();
        let base = image.as_ptr() as usize;
        for handle in 0..2 {
            let mut script = Script::new(base);
            let (record, mut ctx) = script.at(handle);
            let (rsi, top) = (ctx.Rsi, script.top());
            assert_eq!(recover_for(base, &record, &mut ctx, Instant::now), Some(handle));
            assert_eq!(ctx.Rip as usize, base + BRANCH_RVA);
            // The branch adds rcx to rsi: the end of this block, with the address off the stack.
            assert_eq!((ctx.Rsi + ctx.Rcx) as usize, script.code.as_ptr() as usize + (handle + 1) * 50);
            assert_eq!(ctx.Rsi, rsi);
            assert_eq!(script.top(), top - 8);
        }
    }

    #[test]
    fn a_load_that_does_not_check_is_left_alone() {
        let mut image = image();
        let base = image.as_ptr() as usize;
        let registers: [(&str, fn(&mut CONTEXT)); 8] = [
            ("rcx", |c| c.Rcx += 8),
            ("rdx", |c| c.Rdx = 0),
            ("rbp", |c| c.Rbp += 8),
            ("rsi", |c| c.Rsi += 1),
            ("rsp", |c| c.Rsp += 8),
            ("r12", |c| c.R12 += 8),
            ("r13", |c| c.R13 += 8),
            ("no frame", |c| c.Rsp = 0),
        ];
        let mut script = Script::new(base);
        for (what, spoil) in registers {
            let (record, mut ctx) = script.at(0);
            spoil(&mut ctx);
            script.refuses(&record, ctx, what);
        }
        let (mut record, ctx) = script.at(0);
        record.ExceptionInformation[1] = 0x30;
        script.refuses(&record, ctx, "the other handle's field");
        record.ExceptionInformation[1] = 0x2c;
        record.ExceptionInformation[0] = 1;
        script.refuses(&record, ctx, "a write");

        let (record, ctx) = script.at(0);
        for at in 0..50 {
            script.code[at] ^= 1;
            script.refuses(&record, ctx, "another script block");
            script.code[at] ^= 1;
        }
        // A local and a field of the two blocks, but not a pair that was seen.
        let mixed = release_block(0x7b, 0x4d);
        script.code[..50].copy_from_slice(&mixed);
        script.refuses(&record, ctx, "a mixed block");
        script.code[..50].copy_from_slice(&RELEASE_BLOCKS[0]);
        script.program[0x10 / 8] ^= 1;
        script.refuses(&record, ctx, "another script");
        script.program[0x10 / 8] ^= 1;
        script.set(0x10, 2);
        script.refuses(&record, ctx, "a thread that has returned");
        script.set(0x10, 1);
        script.values[2] = 0x30;
        script.refuses(&record, ctx, "another value on the stack");
        script.values[2] = 0x2c;

        // The title's code, changed after the guard was armed.
        for at in [LOAD_START, LOAD_RVA, BRANCH_RVA, BRANCH_RVA + BRANCH.len() - 1] {
            image[at] ^= 1;
            script.refuses(&record, ctx, "changed code");
            image[at] ^= 1;
        }
        // The write fails.
        script.protect(PAGE_READONLY);
        script.refuses(&record, ctx, "a stack top that cannot be written");
        script.protect(PAGE_READWRITE);
        // Nothing above was left spoiled.
        let mut ctx = ctx;
        assert_eq!(recover_for(base, &record, &mut ctx, Instant::now), Some(0));
    }

    #[test]
    fn a_tight_loop_is_given_up_and_a_retry_each_frame_is_not() {
        let image = image();
        let base = image.as_ptr() as usize;
        let mut script = Script::new(base);
        let full = script.top();
        let start = Instant::now();
        let mut run = |handle: usize, at: Duration| {
            script.set(0x90, full);
            let (record, mut ctx) = script.at(handle);
            recover_for(base, &record, &mut ctx, || start + at) == Some(handle)
        };
        // Both handles in each frame of 4 ms, for four seconds.
        for frame in 0..1000 {
            let at = Duration::from_millis(frame * 4);
            assert!(run(0, at) && run(1, at), "{frame}");
        }
        let later = Duration::from_secs(10);
        assert!((0..MOST).all(|_| run(0, later)));
        assert!(!run(0, later));
        // The other place still has its own count, and so has this one once time has passed.
        assert!(run(1, later));
        assert!(run(0, later + TIGHT));
    }

    #[test]
    fn a_search_without_a_model_leaves_by_the_no_match_exit() {
        let mut image = image();
        let base = image.as_ptr() as usize;
        let mut frame = [0usize; 16];
        frame[0x60 / 8] = 0x1234;
        let run = |spoil: fn(&mut EXCEPTION_RECORD, &mut CONTEXT)| {
            let (mut record, mut ctx) = searching(base, &frame);
            spoil(&mut record, &mut ctx);
            let before = ctx.Rip;
            let answered = recover_for(base, &record, &mut ctx, Instant::now);
            assert_eq!(ctx.Rip != before, answered.is_some());
            answered.map(|kind| (kind, ctx.Rip as usize - base))
        };
        assert_eq!(run(|_, _| ()), Some((SEARCHES, NO_MATCH_RVA)));
        assert_eq!(run(|_, c| c.R14 = 0x10), None);
        assert_eq!(run(|_, c| c.R15 = 0), None);
        assert_eq!(run(|_, c| c.Rbx = 1), None);
        assert_eq!(run(|_, c| c.Rsp = 0), None);
        assert_eq!(run(|r, _| r.ExceptionInformation[1] = 0x10), None);
        assert_eq!(run(|r, _| r.ExceptionInformation[0] = 1), None);
        // Every byte of the exit up to the `ret` counts, also after arming.
        for at in [SEARCH_RVA, NO_MATCH_RVA, NO_MATCH_RVA + NO_MATCH.len() - 1] {
            image[at] ^= 1;
            assert_eq!(run(|_, _| ()), None, "{at:#x}");
            image[at] ^= 1;
        }
    }

    #[test]
    fn arms_only_for_the_known_code_and_counts_for_a_normal_thread() {
        let mut image = image();
        let base = image.as_ptr() as usize;
        let frame = [0usize; 16];
        let (record, ctx) = searching(base, &frame);
        assert!(!enable_script_guard("other image", base));
        assert!(!enable_script_guard(TITLE_HASH, 0));
        image[BRANCH_RVA] ^= 1;
        assert!(!enable_script_guard(TITLE_HASH, base));
        image[BRANCH_RVA] ^= 1;
        assert!(!recover(&record, &mut { ctx }));
        assert!(counts().is_none());

        assert!(enable_script_guard(TITLE_HASH, base));
        assert!(recover(&record, &mut { ctx }));
        assert_eq!(counts().unwrap().0[SEARCHES], 1);
        let said = script_guard_notice().unwrap();
        assert!(said.contains("answered 1 times"), "{said}");
        // Nothing new, and nothing done once it is off.
        COUNTS[SEARCHES].store(8, Ordering::Relaxed);
        assert!(script_guard_notice().is_some());
        COUNTS[SEARCHES].store(15, Ordering::Relaxed);
        assert!(script_guard_notice().is_none());
        COUNTS[SEARCHES].store(16, Ordering::Relaxed);
        assert!(script_guard_notice().is_some());
        assert!(!enable_script_guard("other image", base));
        assert!(!recover(&record, &mut { ctx }));
    }
}

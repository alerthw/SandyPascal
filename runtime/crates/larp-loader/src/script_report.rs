//! Has the crash report explain a script's use of an empty pointer (Series 1.0.2.1).
//!
//! Starting a mission's minigame can end the title on every layer (skuza-oss/vodka #289, #463, #763, #1406,
//! #1640, #1969; larpcity/larp #2898 and others): access violation reading 0x2c at title+0x3de5030.
//! That is the script interpreter's 32-bit load: it takes an address off the script's stack, reads it and puts
//! the value back, and the address there is a null structure's field. In that mission a clean-up function runs
//! without its data (see `script_guard`, which answers it). Why the data is missing is not known.
//! Others of the kind: a field read (title+0x3de6d94), a field write (title+0x3de5f4f) and a method call
//! on an object that is not there (title+0x3de5cea).
//!
//! The report names the script, the place in it, the calls that led there, the script's code before it and the
//! storage reads that were queued at that moment. The queue is the whole title's: it shows whether storage was
//! behind, not that this script waited for one of those reads. Nothing here changes what the title does.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use windows_sys::Win32::Foundation::EXCEPTION_ACCESS_VIOLATION;
use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT, EXCEPTION_RECORD, ReadProcessMemory};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

pub(crate) const TITLE_HASH: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
/// The interpreter's opcode handlers.
const INTERPRETER: std::ops::Range<usize> = 0x3de2000..0x3de9bab;
/// The load of most reports, and its bytes: `mov edx,[rdx]`, `jmp`.
pub(crate) const LOAD_RVA: usize = 0x3de5030;
const LOAD_CODE: [u8; 7] = [0x8b, 0x12, 0xe9, 0xab, 0x2d, 0, 0];
/// Addresses under this are never mapped.
const NULL_PAGES: usize = 0x1_0000;
/// The method call: it loads the object with `rbx` = method type, `rbp` = slot, `r14` = argument count.
const CALL_RVA: usize = 0x3de5cea;
/// The loads and stores through an object at whose fault `rsi` is the place in the script: just behind the
/// operation, or behind its operands for the method call. Elsewhere `rsi` can be something else.
const AT_PLACE: [usize; 5] = [LOAD_RVA, 0x3de460a, 0x3de5f4f, 0x3de6d94, CALL_RVA];
/// How much of the script's code the report shows: up to the place and two bytes on. A program does not say
/// how long its code is, but it runs from its start to the place, and no script ends with a load or a store.
const CODE_BEFORE: usize = 0x9e;
const CODE_BYTES: usize = CODE_BEFORE + 2;

/// The mapped image, or 0 if it is not the known one.
static REPORTED_BASE: AtomicUsize = AtomicUsize::new(0);
static BACKLOG: OnceLock<fn() -> Option<(u64, u64)>> = OnceLock::new();

/// Has the crash report explain a script's use of an empty pointer. `backlog` gives the storage reads
/// still queued and the oldest one's wait in milliseconds, or `None` when nothing publishes them. It runs in the
/// fault handler: no locks, no allocation. Call before running title code.
pub fn report_script_faults(hash: &str, base: usize, backlog: fn() -> Option<(u64, u64)>) -> bool {
    let on = known(hash, base);
    let _ = BACKLOG.set(backlog);
    REPORTED_BASE.store(if on { base } else { 0 }, Ordering::Relaxed);
    on
}

fn known(hash: &str, base: usize) -> bool {
    hash == TITLE_HASH && base.checked_add(LOAD_RVA).and_then(read) == Some(LOAD_CODE)
}

pub(crate) fn read<const N: usize>(address: usize) -> Option<[u8; N]> {
    let mut bytes = [0; N];
    let mut copied = 0;
    // SAFETY: the OS checks the source range; the destination is a live N-byte array.
    let ok = unsafe {
        ReadProcessMemory(GetCurrentProcess(), address as *const _, bytes.as_mut_ptr().cast(), N, &mut copied)
    };
    (ok != 0 && copied == N).then_some(bytes)
}

pub(crate) fn word(address: usize) -> Option<usize> {
    read(address).map(usize::from_le_bytes)
}

/// The script's id and the offset in its code, as the interpreter's frame has them.
pub(crate) fn script(ctx: &CONTEXT) -> Option<(u32, usize)> {
    place(word((ctx.Rsp as usize).checked_add(0x50)?)?, ctx.Rsi as usize)
}

/// A program's id and the offset of `at` in its code.
fn place(program: usize, at: usize) -> Option<(u32, usize)> {
    let id = u32::from_le_bytes(read(program.checked_add(0x10)?)?);
    Some((id, at.checked_sub(word(program.checked_add(0xe8)?)?)?))
}

/// The scripts' calls that led to the place, the nearest first: each frame of 0x38 bytes under the current one
/// has the place it goes on at and its program, down to the frame the title's own call made.
fn callers(ctx: &CONTEXT) -> [Option<(u32, usize)>; 6] {
    let frames = || {
        let thread = word((ctx.Rsp as usize).checked_add(0x58)?)?;
        Some((word(thread.checked_add(0x48)?)?, word(thread.checked_add(0x50)?)?))
    };
    let Some((top, first)) = frames() else { return [None; 6] };
    std::array::from_fn(|n| {
        let frame = top.checked_sub(0x38 * (n + 1)).filter(|&frame| frame >= first)?;
        place(word(frame.checked_add(8)?)?, word(frame)?)
    })
}

/// What the crash report says about a script's use of an empty pointer.
pub(crate) struct EmptyRead {
    /// The script's id and the offset in its code.
    pub(crate) script: Option<(u32, usize)>,
    /// The top of the script's stack, from the address it read through down.
    pub(crate) stack: [Option<u64>; 4],
    /// The scripts that called it, the nearest first.
    pub(crate) callers: [Option<(u32, usize)>; 6],
    /// The method type, slot and argument count, for a call on an object that is not there.
    pub(crate) method: Option<(u64, u64, u64)>,
    /// The script's code from [`CODE_BEFORE`] bytes before the place, if all of it is the program's.
    pub(crate) code: Option<[u8; CODE_BYTES]>,
    /// Storage reads queued in the whole title, and the oldest one's wait in milliseconds. `None` if unknown.
    pub(crate) backlog: Option<(u64, u64)>,
}

pub(crate) fn empty_read(fault: &EXCEPTION_RECORD, ctx: &CONTEXT) -> Option<EmptyRead> {
    let base = REPORTED_BASE.load(Ordering::Relaxed);
    if base == 0 || !null_access(base, fault, ctx) {
        return None;
    }
    let rva = ctx.Rip as usize - base;
    let script = script(ctx);
    Some(EmptyRead {
        script,
        stack: [slot(ctx, 1), slot(ctx, 2), slot(ctx, 3), slot(ctx, 4)],
        callers: callers(ctx),
        method: (rva == CALL_RVA && ctx.R15 == 0 && fault.ExceptionInformation[..2] == [0, 0])
            .then_some((ctx.Rbx, ctx.Rbp, ctx.R14)),
        code: script
            .filter(|&(_, at)| at >= CODE_BEFORE && AT_PLACE.contains(&rva))
            .and_then(|_| read(ctx.Rsi as usize - CODE_BEFORE)),
        backlog: BACKLOG.get().and_then(|backlog| backlog()),
    })
}

/// The `n`th value from the top of the script's stack.
fn slot(ctx: &CONTEXT, n: usize) -> Option<u64> {
    let top = usize::from_le_bytes(read(ctx.R13 as usize)?);
    read(top.checked_sub(8 * n)?).map(u64::from_le_bytes)
}

/// A read or write below [`NULL_PAGES`] by one of the interpreter's own instructions.
fn null_access(base: usize, fault: &EXCEPTION_RECORD, ctx: &CONTEXT) -> bool {
    fault.ExceptionCode == EXCEPTION_ACCESS_VIOLATION
        && fault.NumberParameters == 2
        && fault.ExceptionInformation[0] <= 1
        && fault.ExceptionInformation[1] < NULL_PAGES
        && INTERPRETER.contains(&(ctx.Rip as usize).wrapping_sub(base))
        && fault.ExceptionAddress as usize == ctx.Rip as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_report_names_the_script_its_stack_and_the_storage_backlog() {
        let mut image = vec![0u8; 64];
        image[..LOAD_CODE.len()].copy_from_slice(&LOAD_CODE);
        let base = image.as_ptr() as usize - LOAD_RVA;
        let code: [u8; 0x100] = std::array::from_fn(|n| n as u8);
        let mut program = [0u8; 0xf0];
        program[0x10..0x14].copy_from_slice(&0x6c65_3e50u32.to_le_bytes());
        program[0xe8..].copy_from_slice(&(code.as_ptr() as usize).to_le_bytes());
        // Two calls deep: the caller goes on at 0x40.
        let calls: [usize; 14] = std::array::from_fn(|n| match n {
            0 => code.as_ptr() as usize + 0x40,
            1 => program.as_ptr() as usize,
            _ => 0,
        });
        let mut thread = [0usize; 19];
        thread[0x48 / 8] = calls.as_ptr() as usize + 0x38;
        thread[0x50 / 8] = calls.as_ptr() as usize;
        let mut frame = [0usize; 12];
        frame[0x50 / 8] = program.as_ptr() as usize;
        frame[0x58 / 8] = thread.as_ptr() as usize;
        let stack = [7u64, 6, 5, 0x2c];
        let top = stack.as_ptr_range().end as usize;
        // SAFETY: the Windows structs contain integral fields, pointers and byte arrays.
        let mut ctx: CONTEXT = unsafe { std::mem::zeroed() };
        let mut fault: EXCEPTION_RECORD = unsafe { std::mem::zeroed() };
        ctx.Rip = (base + LOAD_RVA) as u64;
        ctx.Rsp = frame.as_ptr() as u64;
        ctx.Rsi = code.as_ptr() as u64 + 0x21;
        ctx.R13 = &raw const top as u64;
        fault.ExceptionCode = EXCEPTION_ACCESS_VIOLATION;
        fault.ExceptionAddress = ctx.Rip as *mut _;
        fault.NumberParameters = 2;
        fault.ExceptionInformation[1] = 0x2c;
        assert!(empty_read(&fault, &ctx).is_none(), "only for an image it was told about");
        assert!(!report_script_faults("other image", base, || Some((16, 900))));
        assert!(empty_read(&fault, &ctx).is_none());

        assert!(report_script_faults(TITLE_HASH, base, || Some((16, 900))));
        let said = empty_read(&fault, &ctx).unwrap();
        assert_eq!(said.script, Some((0x6c65_3e50, 0x21)));
        assert_eq!(said.stack, [Some(0x2c), Some(5), Some(6), Some(7)]);
        assert_eq!(said.backlog, Some((16, 900)));
        assert_eq!(said.callers, [Some((0x6c65_3e50, 0x40)), None, None, None, None, None]);
        assert_eq!(said.method, None);
        // Too near the start of the code: bytes before it would not be the script's.
        assert_eq!(said.code, None);
        ctx.Rsi = code.as_ptr() as u64 + CODE_BEFORE as u64;
        assert_eq!(empty_read(&fault, &ctx).unwrap().code.unwrap()[..], code[..CODE_BYTES]);
        // A store: explained, with its code. An instruction where `rsi` may be something else: without.
        let mut at = |rva: usize, kind: usize, address: usize, object: u64| {
            ctx.Rip = (base + rva) as u64;
            (ctx.Rbx, ctx.Rbp, ctx.R14, ctx.R15) = (0x7eec, 8, 5, object);
            fault.ExceptionAddress = ctx.Rip as *mut _;
            (fault.ExceptionInformation[0], fault.ExceptionInformation[1]) = (kind, address);
            let said = empty_read(&fault, &ctx).unwrap();
            (said.code.is_some(), said.method)
        };
        assert_eq!(at(0x3de5f4f, 1, 0x10, 0), (true, None));
        assert_eq!(at(0x3de8155, 0, 0xe8, 0), (false, None));
        // A method call names the method only if its object is not there.
        assert_eq!(at(CALL_RVA, 0, 0, 0), (true, Some((0x7eec, 8, 5))));
        assert_eq!(at(CALL_RVA, 0, 8, 8), (true, None));
        assert_eq!(at(LOAD_RVA, 0, 0x2c, 0), (true, None));
        ctx.Rsi = code.as_ptr() as u64 + 0x21;
        // A frame that cannot be read still gives the rest.
        ctx.Rsp = 0;
        ctx.R13 = 0;
        let said = empty_read(&fault, &ctx).unwrap();
        assert_eq!((said.script, said.stack, said.backlog), (None, [None; 4], Some((16, 900))));
        // Another field, and an address that could be mapped.
        fault.ExceptionInformation[1] = 0x10;
        assert!(empty_read(&fault, &ctx).is_some());
        fault.ExceptionInformation[1] = NULL_PAGES;
        assert!(empty_read(&fault, &ctx).is_none());
        REPORTED_BASE.store(0, Ordering::Relaxed);
    }
}

//! Room for more jobs than the engine's pool has.
//!
//! What the engine hands to its workers it takes from a pool of a fixed count, and a job goes back once a worker has done it. Where the pool is empty
//! the thread that wants one waits, up to 10,000 looks, and then the engine stops itself. Workers want jobs too: with the pool empty all of them come to
//! wait there, nobody is left to do a job, and none ever goes back. The picture stands, then the game ends.
//!
//! With the pool empty a job is now one of [`COUNT`] of ours, and comes back to us when it is done. The pool itself is the engine's own affair, as
//! before. A caller that wants the job's number in the pool as well waits as before, and so do all once ours are taken too.
//!
//! From Mandy (1f0ebf53, `spare_jobs.rs`), who had it from an earlier port; GPL-3.0-or-later. Off unless `LARP_SPARE_JOBS=1`.
//!
//! Taken over from RUM (github.com/rumlauncher/Rum, 70978ad, GPL-3.0-or-later).
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Mutex, MutexGuard, PoisonError};

const COUNT: usize = 16_384;
/// The bytes of a job, and of its place: on a line of its own, as the pool's are.
const JOB: usize = 0x130;
const PLACE: usize = JOB.next_multiple_of(64);
/// In the pool: the bytes of a job.
const STRIDE: usize = 8;
/// In a request's flags (at 8): its number in the pool is wanted, too.
const NUMBERED: u8 = 0x10;

/// Where the wait for a job begins, `mov [rsp + 0x28], r14`: the pool in `r12`, the request in `rsi`.
const EMPTY: usize = 0x5_4982;
const EMPTY_HAS: [u8; 5] = [0x4C, 0x89, 0x74, 0x24, 0x28];
/// Where the engine goes on with its job in `rbx`.
const TAKEN: usize = 0x5_4A45;
const TAKEN_HAS: [u8; 9] = [0x48, 0x89, 0xD9, 0x48, 0x89, 0xF2, 0x41, 0x89, 0xE8];
/// Where the job in `rsi` goes back: `mov rcx, [POOL]`.
const GIVE: usize = 0x256_FD63;
const GIVE_HAS: [u8; 7] = [0x48, 0x8B, 0x0D, 0x86, 0xAB, 0x0D, 0x05];
/// Where the engine goes on once it is back.
const GIVEN: usize = 0x256_FDF5;
const GIVEN_HAS: [u8; 8] = [0x48, 0x8B, 0x4C, 0x24, 0x28, 0x48, 0x85, 0xC9];
/// Where the engine has the pool's address.
const POOL: usize = 0x764_A8F0;

/// The call [`larp_loader::call_stub`] writes has five bytes, whatever it stands in for: from behind it to where the engine goes on.
const PAST_WAIT: usize = TAKEN - (EMPTY + 5);
const PAST_GIVE: usize = GIVEN - (GIVE + 5);

static POOL_AT: AtomicUsize = AtomicUsize::new(0);
/// The first place, once a job was wanted.
static FIRST: AtomicUsize = AtomicUsize::new(0);
static LENT: AtomicU64 = AtomicU64::new(0);

/// Those that came back, and how many were ever taken from the end.
struct Places {
    back: Vec<u32>,
    used: usize,
}
static PLACES: Mutex<Places> = Mutex::new(Places { back: Vec::new(), used: 0 });

fn places() -> MutexGuard<'static, Places> {
    PLACES.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A job of ours; nought with none left, or where the pool's have other bytes.
unsafe extern "system" fn lend(pool: *const u8) -> usize {
    // SAFETY: the engine's pool.
    if unsafe { pool.add(STRIDE).cast::<u32>().read() } as usize > PLACE {
        return 0;
    }
    let mut places = places();
    let mut first = FIRST.load(Acquire);
    if first == 0 {
        // (Memory the system has not touched yet: only places in use are ever there.)
        let room = std::alloc::Layout::from_size_align(COUNT * PLACE, 64).expect("a plain layout");
        // SAFETY: not of no size.
        first = unsafe { std::alloc::alloc_zeroed(room) } as usize;
        if first == 0 {
            return 0;
        }
        FIRST.store(first, Release);
    }
    let place = match places.back.pop() {
        Some(place) => place as usize,
        None if places.used < COUNT => {
            places.used += 1;
            places.used - 1
        }
        None => return 0,
    };
    LENT.fetch_add(1, Relaxed);
    first + place * PLACE
}

/// A job is done: whether it was one of ours, which is free again then.
extern "system" fn take_back(job: usize) -> bool {
    let first = FIRST.load(Acquire);
    if first == 0 || !(first..first + COUNT * PLACE).contains(&job) {
        return false;
    }
    places().back.push(((job - first) / PLACE) as u32);
    true
}

/// In place of [`EMPTY_HAS`]. (The stack is on 16 bytes there, and nothing is in the registers a call may change.)
#[unsafe(naked)]
unsafe extern "system" fn wanted() {
    core::arch::naked_asm!(
        "test byte ptr [rsi + 8], {numbered}",
        "jnz 2f",
        "sub rsp, 0x28",
        "mov rcx, r12",
        "call {lend}",
        "add rsp, 0x28",
        "test rax, rax",
        "jz 2f",
        "mov rbx, rax",
        "add qword ptr [rsp], {past}",
        "ret",
        "2:",
        "mov qword ptr [rsp + 0x30], r14", // (Its own place, behind this call's way back.)
        "ret",
        numbered = const NUMBERED,
        lend = sym lend,
        past = const PAST_WAIT,
    )
}

/// In place of [`GIVE_HAS`]: one of ours never was in the pool, and the engine goes on behind that. Every register a call may change is as it was but
/// `rcx`, which the instruction itself writes.
#[unsafe(naked)]
unsafe extern "system" fn done() {
    core::arch::naked_asm!(
        "sub rsp, 0xb8",
        "mov qword ptr [rsp + 0x20], rax",
        "mov qword ptr [rsp + 0x28], rdx",
        "mov qword ptr [rsp + 0x30], r8",
        "mov qword ptr [rsp + 0x38], r9",
        "mov qword ptr [rsp + 0x40], r10",
        "mov qword ptr [rsp + 0x48], r11",
        "movups xmmword ptr [rsp + 0x50], xmm0",
        "movups xmmword ptr [rsp + 0x60], xmm1",
        "movups xmmword ptr [rsp + 0x70], xmm2",
        "movups xmmword ptr [rsp + 0x80], xmm3",
        "movups xmmword ptr [rsp + 0x90], xmm4",
        "movups xmmword ptr [rsp + 0xa0], xmm5",
        "mov rcx, rsi",
        "call {take_back}",
        "mov ecx, eax",
        "mov rax, qword ptr [rsp + 0x20]",
        "mov rdx, qword ptr [rsp + 0x28]",
        "mov r8, qword ptr [rsp + 0x30]",
        "mov r9, qword ptr [rsp + 0x38]",
        "mov r10, qword ptr [rsp + 0x40]",
        "mov r11, qword ptr [rsp + 0x48]",
        "movups xmm0, xmmword ptr [rsp + 0x50]",
        "movups xmm1, xmmword ptr [rsp + 0x60]",
        "movups xmm2, xmmword ptr [rsp + 0x70]",
        "movups xmm3, xmmword ptr [rsp + 0x80]",
        "movups xmm4, xmmword ptr [rsp + 0x90]",
        "movups xmm5, xmmword ptr [rsp + 0xa0]",
        "add rsp, 0xb8",
        "test cl, cl",
        "jnz 2f",
        "mov rcx, qword ptr [rip + {pool}]",
        "mov rcx, qword ptr [rcx]",
        "ret",
        "2:",
        "add qword ptr [rsp], {past}",
        "ret",
        take_back = sym take_back,
        pool = sym POOL_AT,
        past = const PAST_GIVE,
    )
}

/// `jmp` to `code`, by the address behind it.
fn jump_to(code: usize) -> [u8; 14] {
    let mut stub = [0xFF, 0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    stub[6..].copy_from_slice(&code.to_le_bytes());
    stub
}

/// For the log, once one was needed.
pub(super) fn line() -> Option<String> {
    let lent = LENT.load(Relaxed);
    (lent != 0).then(|| format!("the engine's pool of jobs was empty: {lent} of ours stood in so far, {} at most at once", places().used))
}

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    for (at, has) in [(EMPTY, &EMPTY_HAS[..]), (TAKEN, &TAKEN_HAS), (GIVE, &GIVE_HAS), (GIVEN, &GIVEN_HAS)] {
        // SAFETY: by contract these bytes are mapped.
        if unsafe { std::slice::from_raw_parts((base + at) as *const u8, has.len()) } != has {
            return Err(format!("the engine: +{at:#x} is not where it takes and gives back jobs"));
        }
    }
    POOL_AT.store(base + POOL, Relaxed);
    // (The way back first: without it none of ours may go out.)
    for (at, has, ours) in [(GIVE, &GIVE_HAS[..], done as *const () as usize), (EMPTY, &EMPTY_HAS, wanted as *const () as usize)] {
        // SAFETY: a whole instruction each, entered at its start alone; ours does what it did, or goes on where the engine does with a job.
        unsafe { larp_loader::call_stub(base + at, has, &jump_to(ours)) }.map_err(|e| format!("the engine: room for more jobs at +{at:#x}: {e}"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn VirtualAlloc(at: *const u8, bytes: usize, how: u32, protect: u32) -> *mut u8;
    }

    #[repr(C)]
    struct Pool {
        jobs: usize,
        stride: u32,
    }

    /// Code with `has` at its start, `ours` put in its place as in the engine, and the place the engine goes on at `far` bytes from the start. It
    /// answers in `r8`: 0 right behind `has`, 1 there.
    fn placed(has: &[u8], far: usize, ours: usize) -> usize {
        let mut code = has.to_vec();
        code.extend([0x41, 0xB8, 0, 0, 0, 0, 0xC3]); // mov r8d, 0; ret
        code.resize(far, 0xCC);
        code.extend([0x41, 0xB8, 1, 0, 0, 0, 0xC3]); // mov r8d, 1; ret
        // SAFETY: a page of the test's own, kept.
        unsafe {
            let at = VirtualAlloc(std::ptr::null(), code.len(), 0x3000, 0x40); // committed; read, written and run
            assert!(!at.is_null());
            std::ptr::copy_nonoverlapping(code.as_ptr(), at, code.len());
            larp_loader::call_stub(at as usize, has, &jump_to(ours)).expect("placed");
            at as usize
        }
    }

    /// `rbx`, `rcx`, where it went on, and what is in the engine's place on the stack.
    fn run(code: usize, rsi: usize, r12: usize) -> (usize, usize, u32, u64) {
        let (rbx, rcx, way, kept): (usize, usize, u64, u64);
        // SAFETY: the code above, with the stack as the engine has it there and room for its store.
        unsafe {
            std::arch::asm!(
                "push rbx", "push rsi", "push rbp",
                "mov rbp, rsp", "and rsp, -16", "sub rsp, 0x48",
                "xor ebx, ebx", "mov rsi, r9", "mov r14, r10",
                "mov qword ptr [rsp + 0x20], 0",
                "call r11",
                "mov r9, rbx", "mov r10, qword ptr [rsp + 0x20]",
                "mov rsp, rbp", "pop rbp", "pop rsi", "pop rbx",
                inout("r9") rsi => rbx, inout("r10") 0x5678_u64 => kept, inout("r11") code => _, in("r12") r12,
                out("rax") _, out("r14") _, out("rcx") rcx, out("r8") way, out("rdx") _,
                out("xmm0") _, out("xmm1") _, out("xmm2") _, out("xmm3") _, out("xmm4") _, out("xmm5") _,
            );
        }
        (rbx, rcx, way as u32, kept)
    }

    /// (One test: all share the places.)
    #[test]
    fn an_empty_pool_gets_ours_and_each_comes_back_once() {
        let pool = Pool { jobs: 0x1000, stride: JOB as u32 };
        let pool_at = &raw const pool as usize;
        POOL_AT.store(&raw const pool_at as usize, Relaxed);
        let (take, back) = (placed(&EMPTY_HAS, TAKEN - EMPTY, wanted as *const () as usize), placed(&GIVE_HAS, GIVEN - GIVE, done as *const () as usize));
        let (plain, numbered) = ([0u64, 0], [0u64, u64::from(NUMBERED)]);
        let want = |request: &[u64; 2]| run(take, request.as_ptr() as usize, pool_at);
        let give = |job: usize| run(back, job, pool_at);

        // One of the pool's own goes back by the engine's code, whose first load is done.
        let (_, rcx, way, _) = give(0x1130);
        assert_eq!((rcx, way), (pool_at, 0));
        // One that wants its number waits, and the engine's store is done.
        let (rbx, _, way, kept) = want(&numbered);
        assert_eq!((rbx, way, kept, line()), (0, 0, 0x5678, None));

        let (a, _, way, _) = want(&plain);
        assert!(way == 1 && a != 0 && a.is_multiple_of(64));
        let b = want(&plain).0;
        assert!(a.abs_diff(b) >= JOB);
        assert_eq!(give(a).2, 1, "behind the engine's own giving back");
        assert_eq!(want(&plain).0, a, "and is free again");

        // All of them, each once, and then the engine's own wait.
        // SAFETY: the test's own pool.
        let mut all: Vec<usize> = (2..COUNT).map(|_| unsafe { lend(pool_at as *const u8) }).chain([a, b]).collect();
        all.sort_unstable();
        assert!(all[0] != 0 && all.windows(2).all(|w| w[1] - w[0] >= JOB));
        assert_eq!(want(&plain).2, 0);
        assert!(all.iter().all(|&job| take_back(job)) && !take_back(all[COUNT - 1] + PLACE));

        // Workers can exhaust the title's pool together. Each holds its loans
        // until all have borrowed, so a slot cannot appear in two live jobs.
        let gate = std::sync::Barrier::new(4);
        let mut borrowed = std::thread::scope(|scope| {
            let workers: Vec<_> = (0..4).map(|_| scope.spawn(|| {
                // SAFETY: this test's pool outlives all scoped workers.
                let jobs: Vec<_> = (0..256).map(|_| unsafe { lend(pool_at as *const u8) }).collect();
                gate.wait();
                assert!(jobs.iter().all(|&job| job != 0 && job.is_multiple_of(64)));
                assert!(jobs.iter().all(|&job| take_back(job)));
                jobs
            })).collect();
            workers.into_iter().flat_map(|worker| worker.join().unwrap()).collect::<Vec<_>>()
        });
        borrowed.sort_unstable();
        assert!(borrowed.windows(2).all(|pair| pair[0] != pair[1]));
        assert_eq!(places().back.len(), COUNT, "every loan returned exactly once");

        let other = Pool { jobs: 0, stride: 0x1000 };
        // SAFETY: as above.
        assert_eq!(unsafe { lend((&raw const other).cast()) }, 0, "longer jobs than ours");
        let _ = pool.jobs + other.jobs;
    }

    #[test]
    fn the_load_is_of_the_pool() {
        let away = i32::from_le_bytes(GIVE_HAS[3..].try_into().unwrap());
        assert_eq!((GIVE + GIVE_HAS.len()).wrapping_add_signed(away as isize), POOL);
    }
}

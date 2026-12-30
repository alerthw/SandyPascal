//! The memory the engine keeps its waves in.
//!
//! On the console it came out of a part of the memory its sound hardware could read, which had to be set aside first. Here it is memory like any
//! other. The engine asks for all of it once, in one large block, when it reads its list of waves.
use std::ffi::c_void;
use std::sync::{Mutex, MutexGuard, PoisonError};

use windows::Win32::Foundation::{E_OUTOFMEMORY, S_OK};
use windows::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree, VirtualLock, VirtualUnlock};
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessWorkingSetSize, SetProcessWorkingSetSize};
use windows::core::HRESULT;

/// The block the waves are in, whether they are to stay in the PC's memory, and whether they are held there.
#[derive(Default)]
struct Waves {
    stay: bool,
    at: usize,
    bytes: usize,
    held: bool,
}

/// No more than this is held.
const MOST: usize = 1 << 30;
static WAVES: Mutex<Waves> = Mutex::new(Waves { stay: false, at: 0, bytes: 0, held: false });

fn waves() -> MutexGuard<'static, Waves> {
    WAVES.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether the waves stay in the PC's memory when it is short. If Windows puts them away, a sound that begins then waits for the disk. Counts at once.
pub fn stays(on: bool) {
    let mut waves = waves();
    waves.stay = on;
    waves.settle();
}

impl Waves {
    fn settle(&mut self) {
        if self.at == 0 || self.held == self.stay {
            return;
        }
        if self.stay && self.bytes > MOST {
            tracing::warn!("sound: {} MB of waves are too many to be held in memory", self.bytes >> 20);
            return;
        }
        let at = self.at as *const c_void;
        // SAFETY: a block of ours that is there until `take_back`.
        let done = unsafe { if self.stay { room(self.bytes).and_then(|()| VirtualLock(at, self.bytes)) } else { VirtualUnlock(at, self.bytes) } };
        match done {
            Ok(()) => {
                self.held = self.stay;
                tracing::info!("sound: {} MB of waves {}", self.bytes >> 20, if self.held { "stay in memory" } else { "are like any other memory" });
            }
            Err(e) => tracing::warn!("sound: the waves are not held in memory: {e}"),
        }
    }
}

/// Windows lets a process hold as much as it is sure to have, less a little: so much more, then.
fn room(bytes: usize) -> windows::core::Result<()> {
    const LITTLE: usize = 64 << 20;
    let (mut least, mut most) = (0, 0);
    // SAFETY: this process, with room for both answers.
    unsafe {
        GetProcessWorkingSetSize(GetCurrentProcess(), &mut least, &mut most)?;
        let least = least + bytes + LITTLE;
        SetProcessWorkingSetSize(GetCurrentProcess(), least, most.max(least + LITTLE))
    }
}

/// `bytes` of zeroed memory at a multiple of 64 KiB (the engine's waves must begin at multiples of 2 KiB), or null.
pub fn zeroed(bytes: usize) -> *mut u8 {
    // SAFETY: a new block at a place of the system's choice.
    unsafe { VirtualAlloc(None, bytes, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) }.cast()
}

/// Nothing has to be set aside.
pub extern "system" fn heap(_bytes: u32, _kind: u32) -> HRESULT {
    S_OK
}

/// # Safety
/// `out` takes a pointer.
pub unsafe extern "system" fn give(out: *mut *mut u8, bytes: u32, _kind: u32) -> HRESULT {
    let memory = zeroed(bytes as usize);
    // SAFETY: by contract.
    unsafe { out.write(memory) };
    if memory.is_null() {
        tracing::error!("sound: no memory for the engine's waves ({bytes} bytes)");
        return E_OUTOFMEMORY;
    }
    tracing::info!("sound: {} MB of memory for the engine's waves", bytes >> 20);
    let mut waves = waves();
    *waves = Waves { stay: waves.stay, at: memory as usize, bytes: bytes as usize, held: false };
    waves.settle();
    S_OK
}

/// # Safety
/// `memory` is null or came from [`give`] and is used no more.
pub unsafe extern "system" fn take_back(memory: *mut c_void) {
    let mut waves = waves();
    if waves.at == memory as usize {
        *waves = Waves { stay: waves.stay, ..Waves::default() };
    }
    drop(waves);
    // SAFETY: by contract; a block is freed as a whole.
    if !memory.is_null()
        && let Err(e) = unsafe { VirtualFree(memory, 0, MEM_RELEASE) }
    {
        tracing::warn!("sound: the engine gave back memory that is not ours: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_for_waves_is_zeroed_and_begins_where_a_wave_may() {
        let mut memory = std::ptr::null_mut();
        // SAFETY: room for the pointer, and the block is given back once.
        unsafe {
            assert_eq!(give(&mut memory, 0x12345, 1), S_OK);
            assert_eq!(memory as usize % 0x800, 0);
            assert!(std::slice::from_raw_parts(memory, 0x12345).iter().all(|&b| b == 0));
            // (Another test may ask for waves meanwhile.)
            let mut own = Waves { stay: true, at: memory as usize, bytes: 0x12345, held: false };
            own.settle();
            assert!(own.held);
            own.stay = false;
            own.settle();
            assert!(!own.held);
            take_back(memory.cast());
            take_back(std::ptr::null_mut());
        }
        assert_eq!(heap(8 << 20, 0x226E00), S_OK);
    }
}

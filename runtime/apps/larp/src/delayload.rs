//! The MSVC delay-load notify hook (`__pfnDliNotifyHook2`) for the layer's
//! delay-loaded `d3d12.dll` imports (`/DELAYLOAD:d3d12.dll`, `build.rs`).
//!
//! Windows' loader resolves a DLL loaded by name to the first-loaded module
//! with that base name. Preloading the proxy beside the exe is not enough
//! when a mod loads System32's `d3d12.dll` too: which module a later
//! `LoadLibrary("d3d12.dll")` returns is not predictable once both are
//! loaded (#79, the reporter's `ViceHook`/`Kerosene` mods). The hook answers
//! `dliNotePreLoadLibrary` for `d3d12.dll` with the proxy's module handle
//! (loaded by full path), so every delay-loaded D3D12 import resolves
//! through the proxy no matter what else loaded first.

use core::ffi::{c_char, c_void};

/// MSVC `DelayLoadInfo` (delayimp.h), up to its `szDll` field. The remaining
/// fields (`dlp`, `hmodCur`, `pfnCur`, `dwLastError`) are not read here.
#[repr(C)]
struct DelayLoadInfo {
    cb: u32,
    _pad: u32,
    pidd: *const c_void,
    ppfn: *const c_void,
    sz_dll: *const c_char,
    _rest: [u8; 40],
}

type PfnDliHook = unsafe extern "system" fn(u32, *mut DelayLoadInfo) -> *mut c_void;

/// `dliNotePreLoadLibrary`: the resolver is about to load `szDll`.
const DLI_NOTE_PRE_LOAD_LIBRARY: u32 = 1;

/// The delay-load helper's hook table entry (`delayimp.lib`). Returning a
/// module handle from `notify` replaces its own `LoadLibrary(szDll)`.
/// `#[used]` keeps the symbol through fat LTO: `delayimp.lib` is a native
/// library whose reference is not in the Rust IR.
#[used]
#[unsafe(no_mangle)]
pub static __pfnDliNotifyHook2: Option<PfnDliHook> = Some(notify);

unsafe extern "system" fn notify(reason: u32, info: *mut DelayLoadInfo) -> *mut c_void {
    if reason != DLI_NOTE_PRE_LOAD_LIBRARY || info.is_null() {
        return core::ptr::null_mut();
    }
    // SAFETY: the delay-load helper passes its DelayLoadInfo for this call.
    let info = unsafe { &*info };
    if info.sz_dll.is_null() {
        return core::ptr::null_mut();
    }
    // SAFETY: szDll is the NUL-terminated DLL name of the delay-load entry.
    let name = unsafe { core::ffi::CStr::from_ptr(info.sz_dll) };
    if !name.to_bytes().eq_ignore_ascii_case(b"d3d12.dll") {
        return core::ptr::null_mut();
    }
    larp_gpu::mesh_proxy_module() as *mut c_void
}

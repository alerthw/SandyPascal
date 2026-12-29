// Adapted from larp-more-better v0.6.3 + v0.7.0 (862f596) (crates/larp-recomp/src/tupdate.rs), GPL-3.0-or-later.
//! The pre-render bucket still claims one index at a time. Prefetch a later
//! record once an in-range index is known, without adding a branch or a call.
//!
//! Two more opt-in title patches share the frame path: anim post-job priority
//! promotion and a test before the streaming residency `lock or`.

const BODY: usize = 0x04ee_a9a0;
const BODY_LEN: usize = 205;
const BODY_HASH: &str = "45f47cb8dab55d69db4cbedb32a0707c35425df3fa9306bf026103bbe8940e01";
const RECORD: usize = 0x04ee_aa03 - BODY;
const ABSENT: usize = 0x04ee_aa69 - BODY;
const BLOCK_LEN: usize = 0x4eeaa1b - 0x4eeaa03;

const OLD: [u8; BLOCK_LEN] = [
    0x89, 0xc0, // mov eax,eax
    0x48, 0xc1, 0xe0, 0x05, // shl rax,5
    0xf6, 0x44, 0x03, 0x0c, 1, // test byte [rbx+rax+0xc],1
    0x74, 0x59, // je absent
    0x48, 0x8b, 0x14, 0x03, // mov rdx,[rbx+rax]
    0x48, 0x8b, 0x4a, 0x28, // mov rcx,[rdx+0x28]
    0x48, 0x01, 0xd8, // add rax,rbx
];

const NEW: [u8; BLOCK_LEN] = [
    0x48, 0xc1, 0xe0, 0x05, // shl rax,5
    0x48, 0x01, 0xd8, // add rax,rbx
    0x0f, 0x18, 0x48, 0x40, // prefetcht0 [rax+0x40]
    0xf6, 0x40, 0x0c, 1, // test byte [rax+0xc],1
    0x74, 0x55, // je absent
    0x48, 0x8b, 0x10, // mov rdx,[rax]
    0x48, 0x8b, 0x4a, 0x28, // mov rcx,[rdx+0x28]
];

const OLD_ABSENT: [u8; 4] = [0x31, 0xd2, 0xeb, 0xa7]; // xor edx,edx; jmp 0x4eeaa14
const NEW_ABSENT: [u8; 4] = [0x31, 0xd2, 0xeb, 0xaa]; // xor edx,edx; jmp 0x4eeaa17

const LPT_BUILDER: usize = 0x0007_4780;
const LPT_BUILDER_LEN: usize = 1520;
const LPT_BUILDER_HASH: &str = "dea95f17a4b7029b159afcbfa73116a56407a9018d055d640e159ceecbefe6d4";
const LPT_SITE: usize = 0x0007_487b;
const LPT_SITE_LEN: usize = 7;
const LPT_SITE_ORIGINAL: [u8; LPT_SITE_LEN] = [0x45, 0x88, 0xbe, 0x9c, 0x00, 0x00, 0x00];
const LPT_SITE_HASH: &str = "7dbc61e3386fbbf8fe0b0efb5510981f4ab33f685f6a7efb791c21a68c5d808c";
const LPT_STUB_LEN: usize = 32;
const LPT_STUB_BODY: [u8; LPT_STUB_LEN - 5] = [
    0x41, 0x8d, 0x47, 0x01, 0x41, 0x83, 0xff, 0x05, 0x41, 0x0f, 0x47, 0xc7, 0x80, 0x7f, 0x08, 0x02,
    0x41, 0x0f, 0x44, 0xc7, 0x41, 0x88, 0x86, 0x9c, 0x00, 0x00, 0x00,
];
const STUB_PAGE: usize = 4096;

const STREAM_BIT_RVA: usize = 0x04d9_edf0;
const STREAM_BIT_LEN: usize = 96;
const STREAM_BIT_HASH: &str = "c3c8c94dc718b100c53d7b577a05f3e390fde2e24e20468b07f0943c6ea1158c";
#[cfg(test)]
const STREAM_BIT_TESTED_HASH: &str =
    "2ea18b165e1d1921a34b7fd931c0680dc414112391c9bd02697800708082ed39";

const ORIG96: [u8; STREAM_BIT_LEN] = [
    0x81, 0xe2, 0xff, 0xff, 0xff, 0x0f, 0x81, 0xfa, 0xff, 0xff, 0xff, 0x0f, 0x74, 0x3c, 0x89, 0xd0,
    0x48, 0x69, 0xc0, 0xcd, 0x49, 0x49, 0x10, 0x49, 0x89, 0xc0, 0x48, 0xc1, 0xe8, 0x2a, 0x49, 0xc1,
    0xe8, 0x25, 0x45, 0x69, 0xc8, 0xf7, 0x01, 0x00, 0x00, 0x44, 0x29, 0xca, 0x41, 0xb9, 0x01, 0x00,
    0x00, 0x00, 0x48, 0x8d, 0x14, 0x92, 0xc4, 0x42, 0x39, 0xf7, 0xc1, 0x48, 0xc1, 0xe2, 0x05, 0x48,
    0x8b, 0x4c, 0x11, 0x58, 0xf0, 0x44, 0x09, 0x04, 0x81, 0xc3, 0x48, 0x8b, 0x81, 0x78, 0x76, 0x00,
    0x00, 0xf0, 0x81, 0x88, 0x48, 0x49, 0x10, 0x00, 0x00, 0x40, 0x00, 0x00, 0xc3, 0xcc, 0xcc, 0xcc,
];

const PATCH96: [u8; STREAM_BIT_LEN] = [
    0x81, 0xe2, 0xff, 0xff, 0xff, 0x0f, 0x81, 0xfa, 0xff, 0xff, 0xff, 0x0f, 0x74, 0x3e, 0x89, 0xd0,
    0x48, 0x69, 0xc0, 0xcd, 0x49, 0x49, 0x10, 0x49, 0x89, 0xc0, 0x48, 0xc1, 0xe8, 0x2a, 0x49, 0xc1,
    0xe8, 0x25, 0x45, 0x69, 0xc8, 0xf7, 0x01, 0x00, 0x00, 0x44, 0x29, 0xca, 0x45, 0x31, 0xc9, 0x45,
    0x0f, 0xab, 0xc1, 0x48, 0x8d, 0x14, 0x92, 0x48, 0xc1, 0xe2, 0x05, 0x48, 0x8b, 0x4c, 0x11, 0x58,
    0x44, 0x85, 0x0c, 0x81, 0x75, 0x05, 0xf0, 0x44, 0x09, 0x0c, 0x81, 0xc3, 0x48, 0x8b, 0x81, 0x78,
    0x76, 0x00, 0x00, 0xf0, 0x81, 0x88, 0x48, 0x49, 0x10, 0x00, 0x00, 0x40, 0x00, 0x00, 0xc3, 0xcc,
];

/// Title code each patch in this module may rewrite, as
/// `(name, start_rva, end_rva_exclusive)`.
pub const PATCH_RANGES: &[(&str, usize, usize)] = &[
    ("tupdate_prefetch", BODY, BODY + BODY_LEN),
    ("anim_lpt_prio", LPT_SITE, LPT_SITE + LPT_SITE_LEN),
    (
        "stream_bit_test_or",
        STREAM_BIT_RVA,
        STREAM_BIT_RVA + STREAM_BIT_LEN,
    ),
];

fn requested(raw: Option<&std::ffi::OsStr>) -> bool {
    raw == Some(std::ffi::OsStr::new("1"))
}

fn flag(name: &str) -> bool {
    requested(std::env::var_os(name).as_deref())
}

/// Installs the opt-in frame-path patches independently of the `LARP_RECOMP`
/// modules: `LARP_RECOMP_TUPDATE_OPT`, `LARP_ANIM_LPT_PRIO` and
/// `LARP_STREAM_BIT_TEST_OR`, each enabled only by the exact value `1`.
///
/// `patch(at, old, new)` publishes each edit: it must compare `old` against
/// the live bytes at `at` and write `new` only on a match. Upstream calls
/// `larp_loader::patch` here; in Tequila the loader passes it in, since the
/// loader depends on this crate.
///
/// # Safety
/// The entire image at `base` and of length `size` must be readable, and no
/// guest code may run until this function returns. `patch` must be safe to
/// call on that image under the same conditions.
pub unsafe fn install<E: std::fmt::Display>(
    base: usize,
    size: usize,
    patch: impl Fn(usize, &[u8], &[u8]) -> Result<(), E>,
) {
    // SAFETY: delegated to caller.
    unsafe {
        install_with(
            base,
            size,
            flag("LARP_RECOMP_TUPDATE_OPT"),
            flag("LARP_ANIM_LPT_PRIO"),
            flag("LARP_STREAM_BIT_TEST_OR"),
            patch,
        );
    }
}

/// Same as [`install`] with explicit per-patch toggles so callers can default
/// verified frame-path patches ON without mutating process environment variables.
///
/// # Safety
/// Same requirements as [`install`].
pub unsafe fn install_with<E: std::fmt::Display>(
    base: usize,
    size: usize,
    tupdate_prefetch: bool,
    anim_lpt_prio: bool,
    stream_bit_test_or: bool,
    patch: impl Fn(usize, &[u8], &[u8]) -> Result<(), E>,
) {
    if tupdate_prefetch {
        // SAFETY: delegated to caller.
        unsafe { install_prefetch(base, size, &patch) };
    }
    if anim_lpt_prio {
        // SAFETY: delegated to caller.
        match unsafe { install_anim_lpt_prio(base, size, LPT_BUILDER_HASH, &patch) } {
            Ok(stub) => tracing::info!(
                stub = format_args!("{stub:#x}"),
                "T_update: anim post-job priority promotion active at 0x7487b"
            ),
            Err(error) => tracing::warn!(?error, "T_update anim priority promotion unavailable"),
        }
    }
    if stream_bit_test_or {
        // SAFETY: delegated to caller.
        match unsafe { install_stream_bit_test_or(base, size, &patch) } {
            StreamBit::Installed => {
                tracing::info!("T_update: streaming bit test-before-or active at 0x4d9edf0")
            }
            StreamBit::SyncOwned => tracing::info!(
                "T_update streaming bit test-before-or skipped: 0x4d9edf0 is already owned by \
                 the sync recomp"
            ),
            StreamBit::Short => {
                tracing::warn!("T_update streaming bit test-before-or: title image is too short")
            }
            StreamBit::Differs => tracing::warn!(
                "T_update streaming bit test-before-or: title body differs at 0x4d9edf0"
            ),
            StreamBit::Failed(error) => {
                tracing::warn!(%error, "T_update streaming bit test-before-or unavailable")
            }
        }
    }
}

unsafe fn install_prefetch<E: std::fmt::Display>(base: usize, size: usize, patch: &impl Fn(usize, &[u8], &[u8]) -> Result<(), E>) {
    if size < BODY + BODY_LEN {
        tracing::warn!("T_update pre-render hint: title image is too short");
        return;
    }
    let body = unsafe { std::slice::from_raw_parts((base + BODY) as *const u8, BODY_LEN) };
    if blake3::hash(body).to_hex().as_str() != BODY_HASH
        || body[RECORD..RECORD + BLOCK_LEN] != OLD
        || body[ABSENT..ABSENT + OLD_ABSENT.len()] != OLD_ABSENT
    {
        tracing::warn!("T_update pre-render hint: title body differs at 0x4eea9a0");
        return;
    }

    // RCX initially holds the bucket. The only in-range entries to RECORD
    // are the initial jump at 0x4eea9e4 and the loop fallthrough from
    // 0x4eeaa01. Both edges follow a 32-bit LOCK XADD and unsigned bound
    // check. XADD zero-extends EAX, so the redundant mov can be removed.
    //
    // The only interior branch target is the absent-path jump to
    // 0x4eeaa14, updated along with the block. The next flag consumers are
    // after the SHR and vtable pointer CMP, which overwrite the flags
    // changed by moving ADD. The hint performs no architectural read of
    // the later cache line, even at the end.
    let mut original = [0u8; BODY_LEN];
    original.copy_from_slice(body);
    let mut patched = original;
    patched[RECORD..RECORD + BLOCK_LEN].copy_from_slice(&NEW);
    patched[ABSENT..ABSENT + NEW_ABSENT.len()].copy_from_slice(&NEW_ABSENT);

    // Verify and publish both sides of the branch together, after other
    // installers ran and before any title threads start.
    match patch(base + BODY, &original, &patched) {
        Ok(()) => tracing::info!("T_update: pre-render record prefetch active at 0x4eeaa03"),
        Err(error) => tracing::warn!(%error, "T_update pre-render hint unavailable"),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum LptError {
    Short,
    Builder,
    Site,
    NoNearPage,
    Reach,
    Protect,
    Patch { stub: usize, error: String },
}

unsafe fn install_anim_lpt_prio<E: std::fmt::Display>(
    base: usize,
    size: usize,
    builder_hash: &str,
    patch: &impl Fn(usize, &[u8], &[u8]) -> Result<(), E>,
) -> Result<usize, LptError> {
    if size < LPT_BUILDER + LPT_BUILDER_LEN {
        return Err(LptError::Short);
    }
    // SAFETY: the caller guarantees the whole image is readable.
    let builder =
        unsafe { std::slice::from_raw_parts((base + LPT_BUILDER) as *const u8, LPT_BUILDER_LEN) };
    if blake3::hash(builder).to_hex().as_str() != builder_hash {
        return Err(LptError::Builder);
    }
    let site = &builder[LPT_SITE - LPT_BUILDER..][..LPT_SITE_LEN];
    if site != LPT_SITE_ORIGINAL || blake3::hash(site).to_hex().as_str() != LPT_SITE_HASH {
        return Err(LptError::Site);
    }
    // SAFETY: the verified site is mapped title code and no guest code runs.
    unsafe { hook_lpt_site(base + LPT_SITE, patch) }
}

fn rel32(next: usize, to: usize) -> Option<i32> {
    i32::try_from(to as i128 - next as i128).ok()
}

unsafe fn hook_lpt_site<E: std::fmt::Display>(site: usize, patch: &impl Fn(usize, &[u8], &[u8]) -> Result<(), E>) -> Result<usize, LptError> {
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READ, VirtualProtect};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    let page = StubPage::near(site).ok_or(LptError::NoNearPage)?;
    let stub = page.0;
    let to_stub = rel32(site + 5, stub).ok_or(LptError::Reach)?;
    let back = rel32(stub + LPT_STUB_LEN, site + LPT_SITE_LEN).ok_or(LptError::Reach)?;
    let mut code = [0u8; LPT_STUB_LEN];
    code[..LPT_STUB_BODY.len()].copy_from_slice(&LPT_STUB_BODY);
    code[LPT_STUB_BODY.len()] = 0xe9;
    code[LPT_STUB_BODY.len() + 1..].copy_from_slice(&back.to_le_bytes());
    let mut old = 0;
    // SAFETY: the guard owns the writable page and nothing jumps into it yet.
    unsafe {
        std::ptr::copy_nonoverlapping(code.as_ptr(), stub as *mut u8, LPT_STUB_LEN);
        if VirtualProtect(stub as *const _, STUB_PAGE, PAGE_EXECUTE_READ, &mut old) == 0 {
            return Err(LptError::Protect);
        }
        FlushInstructionCache(GetCurrentProcess(), stub as *const _, LPT_STUB_LEN);
    }
    let mut jump = [0xe9, 0, 0, 0, 0, 0x66, 0x90];
    jump[1..5].copy_from_slice(&to_stub.to_le_bytes());
    // The caller's mapped site; `patch` verifies the original bytes (its
    // safety contract is the caller's, see `install`).
    match patch(site, &LPT_SITE_ORIGINAL, &jump) {
        Ok(()) => Ok(page.keep()),
        Err(error) => Err(LptError::Patch {
            stub,
            error: error.to_string(),
        }),
    }
}

struct StubPage(usize);

impl StubPage {
    fn near(target: usize) -> Option<Self> {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc,
        };
        const STEP: usize = 64 * 1024;
        const MAX_DIST: usize = 0x7000_0000;
        let origin = target & !(STEP - 1);
        (STEP..=MAX_DIST)
            .step_by(STEP)
            .flat_map(|d| [origin.checked_sub(d), origin.checked_add(d)])
            .flatten()
            .filter(|&candidate| candidate >= 0x1_0000)
            .find_map(|candidate| {
                // SAFETY: requests a fresh private page and touches no existing mapping.
                let page = unsafe {
                    VirtualAlloc(
                        candidate as *const _,
                        STUB_PAGE,
                        MEM_RESERVE | MEM_COMMIT,
                        PAGE_EXECUTE_READWRITE,
                    )
                };
                (!page.is_null()).then_some(StubPage(page as usize))
            })
    }

    fn keep(self) -> usize {
        let at = self.0;
        std::mem::forget(self);
        at
    }
}

impl Drop for StubPage {
    fn drop(&mut self) {
        use windows_sys::Win32::System::Memory::{MEM_RELEASE, VirtualFree};
        // SAFETY: the guard owns the whole allocation and no title jump reaches it.
        unsafe { VirtualFree(self.0 as *mut _, 0, MEM_RELEASE) };
    }
}

#[derive(Debug, PartialEq, Eq)]
enum StreamBit {
    Installed,
    SyncOwned,
    Short,
    Differs,
    Failed(String),
}

unsafe fn install_stream_bit_test_or<E: std::fmt::Display>(base: usize, size: usize, patch: &impl Fn(usize, &[u8], &[u8]) -> Result<(), E>) -> StreamBit {
    if size < STREAM_BIT_RVA + STREAM_BIT_LEN {
        return StreamBit::Short;
    }
    let at = base + STREAM_BIT_RVA;
    // SAFETY: inside the readable image checked above.
    let live = unsafe { std::slice::from_raw_parts(at as *const u8, STREAM_BIT_LEN) };
    if live[0] == 0xe9 {
        return StreamBit::SyncOwned;
    }
    if live != ORIG96 || blake3::hash(live).to_hex().as_str() != STREAM_BIT_HASH {
        return StreamBit::Differs;
    }
    // The verified leaf slot is mapped title code and no guest code runs.
    match patch(at, &ORIG96, &PATCH96) {
        Ok(()) => StreamBit::Installed,
        Err(error) => StreamBit::Failed(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_FREE, MEM_RELEASE, MEM_RESERVE, MEMORY_BASIC_INFORMATION,
        PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, PAGE_NOACCESS, PAGE_READONLY, PAGE_READWRITE,
        VirtualAlloc, VirtualFree, VirtualProtect, VirtualQuery,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    /// Stand-in for the loader's `patch` (Tequila injects it): writes `new`
    /// at `at` only where the live bytes equal `old`.
    fn test_patch(at: usize, old: &[u8], new: &[u8]) -> Result<(), String> {
        if old.len() != new.len() {
            return Err("lengths differ".into());
        }
        // SAFETY: tests pass mapped code they own.
        let live = unsafe { std::slice::from_raw_parts(at as *const u8, old.len()) };
        if live != old {
            return Err("original bytes differ".into());
        }
        let mut was = 0;
        // SAFETY: as above; protection restored and the cache flushed after.
        unsafe {
            if VirtualProtect(at as *const _, new.len(), PAGE_EXECUTE_READWRITE, &mut was) == 0 {
                return Err("protect failed".into());
            }
            std::ptr::copy_nonoverlapping(new.as_ptr(), at as *mut u8, new.len());
            VirtualProtect(at as *const _, new.len(), was, &mut was);
            FlushInstructionCache(GetCurrentProcess(), at as *const _, new.len());
        }
        Ok(())
    }

    #[test]
    fn opt_in_is_independent_and_strict() {
        assert!(!requested(None));
        for v in ["0", "", " 1", "2"] {
            assert!(!requested(Some(OsStr::new(v))));
        }
        assert!(requested(Some(OsStr::new("1"))));
    }

    #[test]
    fn prefetch_preserves_claimed_address_handler_and_record_bytes() {
        type Probe = unsafe extern "win64" fn(
            *const u8,
            *mut [u32; 2],
            *const usize,
            *mut [usize; 4],
        ) -> usize;
        const PAGE: usize = 4096;
        // Poison the high half of RAX before the real 32-bit LOCK XADD.
        // That instruction must clear it. Use the unsigned guest bound and
        // test terminal claims, including wrap. The absent label gets a
        // synthetic fallback entity in R8 so its handler can be checked.
        const HEAD: &[u8] = &[
            0x53, 0x48, 0x89, 0xcb, // push rbx; mov rbx,rcx
            0x48, 0xb8, 1, 0, 0, 0, 0xff, 0xff, 0xff, 0xff, // mov rax,0xffffffff00000001
            0xf0, 0x0f, 0xc1, 0x02, // lock xadd dword [rdx],eax
            0x3b, 0x42, 0x04, // cmp eax,[rdx+4]
            0x73, 0x00, // jae terminal (displacement filled below)
        ];
        const TAIL: &[u8] = &[
            0x49, 0x89, 0x01, // mov [r9],rax
            0x49, 0x89, 0x49, 0x08, // mov [r9+8],rcx
            0x49, 0x89, 0x51, 0x10, // mov [r9+16],rdx
            0x9c, 0x41, 0x5a, // pushfq; pop r10
            0x4d, 0x89, 0x51, 0x18, // mov [r9+24],r10
            0xb8, 1, 0, 0, 0, // mov eax,1
            0x5b, 0xc3, // pop rbx; ret
        ];
        const ABSENT_AT: usize = HEAD.len() + ABSENT - RECORD;
        let code = |block: &[u8], resume: u8| {
            let mut code = [HEAD, block, TAIL].concat();
            code.resize(ABSENT_AT, 0xcc);
            code.extend([0x4c, 0x89, 0xc2, 0xeb, resume]); // mov rdx,r8; jmp handler load
            code[HEAD.len() - 1] = (code.len() - HEAD.len()) as u8;
            code.extend([0x31, 0xc0, 0x5b, 0xc3]); // terminal: xor eax,eax; pop rbx; ret
            code
        };
        let reference = code(&OLD, OLD_ABSENT[3].wrapping_sub(1));
        let optimized = code(&NEW, NEW_ABSENT[3].wrapping_sub(1));

        unsafe {
            let page = VirtualAlloc(
                std::ptr::null(),
                3 * PAGE,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_EXECUTE_READWRITE,
            )
            .cast::<u8>();
            assert!(!page.is_null());
            let mut old = 0;
            assert_ne!(
                VirtualProtect(page.add(2 * PAGE).cast(), PAGE, PAGE_NOACCESS, &mut old),
                0
            );
            let patched = page.add(PAGE / 2);
            for (addr, bytes) in [(page, &reference), (patched, &optimized)] {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), addr, bytes.len());
            }
            FlushInstructionCache(GetCurrentProcess(), page.cast(), PAGE);
            let reference: Probe = std::mem::transmute(page);
            let optimized: Probe = std::mem::transmute(patched);
            let data = page.add(PAGE);
            let mut expected = [0u8; PAGE];
            let fallback = [0, 0, 0, 0, 0, 17];
            let entities: Vec<_> = (0..PAGE / 32).map(|n| [0, 0, 0, 0, 0, 256 + n]).collect();
            for (index, entity) in entities.iter().enumerate() {
                expected[index * 32..index * 32 + 8]
                    .copy_from_slice(&(entity.as_ptr() as usize).to_le_bytes());
            }
            for flag in u8::MIN..=u8::MAX {
                for index in 0..PAGE / 32 {
                    expected[index * 32 + 12] = flag.wrapping_add(index as u8);
                }
                std::ptr::copy_nonoverlapping(expected.as_ptr(), data, PAGE);
                for index in 0..PAGE / 32 {
                    let mut before = [index as u32, (PAGE / 32) as u32];
                    let mut after = before;
                    let (mut old_regs, mut new_regs) = ([0; 4], [0; 4]);
                    assert_eq!(
                        reference(data, &mut before, fallback.as_ptr(), &mut old_regs),
                        1
                    );
                    assert_eq!(
                        optimized(data, &mut after, fallback.as_ptr(), &mut new_regs),
                        1
                    );
                    let present = expected[index * 32 + 12] & 1 != 0;
                    let (handler, entity) = if present {
                        (256 + index, entities[index].as_ptr() as usize)
                    } else {
                        (17, fallback.as_ptr() as usize)
                    };
                    let element = data as usize + 32 * index;
                    assert_eq!(old_regs[..3], [element, handler, entity]);
                    assert_eq!(new_regs[..3], old_regs[..3]);
                    // The guest immediately overwrites the old ADD flags.
                    // Exclude AF, undefined by TEST/XOR on the new path.
                    const ARITH: usize = 0x8c5;
                    let parity = if (element as u8).count_ones().is_multiple_of(2) {
                        4
                    } else {
                        0
                    };
                    assert_eq!(old_regs[3] & ARITH, parity);
                    assert_eq!(new_regs[3] & ARITH, if present { 0 } else { 0x44 });
                    assert_eq!(before, [index as u32 + 1, (PAGE / 32) as u32]);
                    assert_eq!(after, before);
                }
                for index in [(PAGE / 32) as u32, u32::MAX - 1, u32::MAX] {
                    let mut before = [index, (PAGE / 32) as u32];
                    let mut after = before;
                    let mut untouched = [usize::MAX; 4];
                    assert_eq!(
                        reference(data, &mut before, fallback.as_ptr(), &mut untouched),
                        0
                    );
                    assert_eq!(
                        optimized(data, &mut after, fallback.as_ptr(), &mut untouched),
                        0
                    );
                    assert_eq!(untouched, [usize::MAX; 4]);
                    assert_eq!(before, [index.wrapping_add(1), (PAGE / 32) as u32]);
                    assert_eq!(after, before);
                }
                // The last two hints address the inaccessible next page.
                assert_eq!(std::slice::from_raw_parts(data, PAGE), &expected);
            }
            assert_ne!(VirtualFree(page.cast(), 0, MEM_RELEASE), 0);
        }
    }

    fn hash(bytes: &[u8]) -> String {
        blake3::hash(bytes).to_hex().to_string()
    }

    unsafe fn alloc(len: usize, protect: u32) -> *mut u8 {
        let at = unsafe { VirtualAlloc(std::ptr::null(), len, MEM_COMMIT | MEM_RESERVE, protect) };
        assert!(!at.is_null());
        at.cast()
    }

    unsafe fn free(at: *mut u8) {
        assert_ne!(unsafe { VirtualFree(at.cast(), 0, MEM_RELEASE) }, 0);
    }

    unsafe fn query(at: usize) -> MEMORY_BASIC_INFORMATION {
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        let len = std::mem::size_of::<MEMORY_BASIC_INFORMATION>();
        assert_eq!(unsafe { VirtualQuery(at as *const _, &mut info, len) }, len);
        info
    }

    unsafe fn executable(chunks: &[(usize, &[u8])]) -> *mut u8 {
        let page = unsafe { alloc(4096, PAGE_EXECUTE_READWRITE) };
        for (offset, bytes) in chunks {
            unsafe {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), page.add(*offset), bytes.len())
            };
        }
        let mut old = 0;
        unsafe {
            assert_ne!(
                VirtualProtect(page.cast(), 4096, PAGE_EXECUTE_READ, &mut old),
                0
            );
            FlushInstructionCache(GetCurrentProcess(), page.cast(), 4096);
        }
        page
    }

    #[test]
    fn patch_ranges_only_overlap_the_sync_streaming_bit_detour() {
        assert_eq!(
            PATCH_RANGES,
            &[
                ("tupdate_prefetch", 0x4eea9a0, 0x4eea9a0 + 205),
                ("anim_lpt_prio", 0x7487b, 0x74882),
                ("stream_bit_test_or", 0x4d9edf0, 0x4d9edf0 + 96),
            ]
        );
        // Tequila's sync.rs has no TARGET_RANGES table: its public detour
        // RVAs, each a 5-byte `jmp rel32`.
        use crate::sync::{
            CRIT_SECTION_LOCK_FAST_RVA, CRIT_SECTION_LOCK_RVA, CRIT_SECTION_UNLOCK_RVA,
            MARK_STREAMING_BIT_RVA, MARK_STREAMING_RAW_RVA, MPMC_DRAIN_QUEUE_RVA,
            MPMC_PRIORITY_POP_RVA, MPMC_PRIORITY_PUSH_RVA, NODE_SPIN_LOCK_RVA,
            NODE_SPIN_TRY_LOCK_RVA, RWLOCK_ACQ_READ_RVA, RWLOCK_ACQ_WRITE_RVA,
            RWLOCK_REL_READ_RVA, RWLOCK_REL_SHARED_DIRECT_RVA, RWLOCK_REL_WRITE_RVA,
            WAIT_GFX_FLUSH_RVA,
        };
        let sync_ranges: Vec<(&str, usize, usize)> = [
            ("vic_CriticalSectionLock", CRIT_SECTION_LOCK_RVA),
            ("CriticalSectionLockFast", CRIT_SECTION_LOCK_FAST_RVA),
            ("NodeSpinLock", NODE_SPIN_LOCK_RVA),
            ("NodeSpinTryLock", NODE_SPIN_TRY_LOCK_RVA),
            ("vic_CriticalSectionUnlock", CRIT_SECTION_UNLOCK_RVA),
            ("MpmcPriorityPop", MPMC_PRIORITY_POP_RVA),
            ("MpmcPriorityPush", MPMC_PRIORITY_PUSH_RVA),
            ("MpmcDrainQueue", MPMC_DRAIN_QUEUE_RVA),
            ("vic_MarkStreamingBit", MARK_STREAMING_BIT_RVA),
            ("vic_MarkStreamingBitRaw", MARK_STREAMING_RAW_RVA),
            ("RwLockAcquireRead", RWLOCK_ACQ_READ_RVA),
            ("RwLockAcquireWrite", RWLOCK_ACQ_WRITE_RVA),
            ("RwLockReleaseRead", RWLOCK_REL_READ_RVA),
            ("RwLockReleaseWrite", RWLOCK_REL_WRITE_RVA),
            ("RwLockReleaseSharedDirect", RWLOCK_REL_SHARED_DIRECT_RVA),
            ("WaitGfxFlush", WAIT_GFX_FLUSH_RVA),
        ]
        .into_iter()
        .map(|(name, rva)| (name, rva, rva + 5))
        .collect();
        let mut overlaps = Vec::new();
        for &(ours, start, end) in PATCH_RANGES {
            for &(theirs, other_start, other_end) in &sync_ranges {
                if start < other_end && other_start < end {
                    overlaps.push((ours, theirs));
                }
            }
        }
        assert_eq!(
            overlaps,
            [("stream_bit_test_or", "vic_MarkStreamingBitRaw")]
        );
    }

    #[test]
    fn stream_bit_bytes_match_their_digests_and_the_described_rewrite() {
        assert_eq!(hash(&ORIG96), STREAM_BIT_HASH);
        assert_eq!(hash(&PATCH96), STREAM_BIT_TESTED_HASH);
        assert_eq!(
            hash(&ORIG96[..93]),
            "6f2079516f4cdbce24defac0ef3a1e0c3eb8c98bc6509cc78f8ef6ef486a09a2"
        );
        assert_eq!(
            &ORIG96[..crate::sync::MARK_STREAMING_RAW_PROLOGUE.len()],
            crate::sync::MARK_STREAMING_RAW_PROLOGUE
        );

        let mut rebuilt = ORIG96[..0x2c].to_vec();
        assert_eq!(rebuilt[0x0c..0x0e], [0x74, 0x3c]);
        rebuilt[0x0d] = 0x3e;
        assert_eq!(
            ORIG96[0x2c..0x49],
            [
                0x41, 0xb9, 1, 0, 0, 0, 0x48, 0x8d, 0x14, 0x92, 0xc4, 0x42, 0x39, 0xf7, 0xc1, 0x48,
                0xc1, 0xe2, 0x05, 0x48, 0x8b, 0x4c, 0x11, 0x58, 0xf0, 0x44, 0x09, 0x04, 0x81
            ]
        );
        rebuilt.extend([0x45, 0x31, 0xc9, 0x45, 0x0f, 0xab, 0xc1]);
        rebuilt.extend([0x48, 0x8d, 0x14, 0x92, 0x48, 0xc1, 0xe2, 0x05]);
        rebuilt.extend([0x48, 0x8b, 0x4c, 0x11, 0x58]);
        rebuilt.extend([0x44, 0x85, 0x0c, 0x81, 0x75, 0x05]);
        rebuilt.extend([0xf0, 0x44, 0x09, 0x0c, 0x81]);
        assert_eq!(rebuilt.len(), 0x4b);
        rebuilt.extend(&ORIG96[0x49..0x5d]);
        rebuilt.push(0xcc);
        assert_eq!(rebuilt, PATCH96);
        assert_eq!(
            ORIG96[0x0e + ORIG96[0x0d] as usize..][..19],
            ORIG96[0x4a..0x5d]
        );
        assert_eq!(
            PATCH96[0x0e + PATCH96[0x0d] as usize..][..19],
            ORIG96[0x4a..0x5d]
        );
    }

    const BUCKETS: usize = 503;
    const MAX_QUOTIENT: usize = 0x0fff_fffe / BUCKETS;
    const WORDS: usize = (MAX_QUOTIENT >> 5) + 1;
    const SENTINEL_BUCKET: usize = 189;
    const SENTINEL_WORD: usize = 0x10_4948 / 4;
    const SLOT: usize = 160;

    type Mark = unsafe extern "win64" fn(*const u8, u32);

    struct World {
        mgr: Vec<u64>,
        tables: Vec<Vec<u32>>,
    }

    impl World {
        fn new(seed: u64) -> Self {
            let mut state = seed;
            let mut tables: Vec<Vec<u32>> = (0..BUCKETS)
                .map(|bucket| {
                    let len = if bucket == SENTINEL_BUCKET {
                        SENTINEL_WORD + 1
                    } else {
                        WORDS
                    };
                    (0..len)
                        .map(|_| {
                            state ^= state << 13;
                            state ^= state >> 7;
                            state ^= state << 17;
                            state as u32
                        })
                        .collect()
                })
                .collect();
            tables[SENTINEL_BUCKET][SENTINEL_WORD] &= !0x4000;
            let mut mgr = vec![0u64; (BUCKETS * SLOT + 0x58) / 8 + 1];
            for (bucket, table) in tables.iter_mut().enumerate() {
                mgr[(bucket * SLOT + 0x58) / 8] = table.as_mut_ptr() as u64;
            }
            Self { mgr, tables }
        }

        fn call(&self, mark: Mark, id: u32) {
            unsafe { mark(self.mgr.as_ptr().cast(), id) };
        }

        fn model(&mut self, id: u32) {
            let index = id & 0x0fff_ffff;
            if index == 0x0fff_ffff {
                self.tables[SENTINEL_BUCKET][SENTINEL_WORD] |= 0x4000;
                return;
            }
            let (bucket, quotient) = ((index % 503) as usize, index / 503);
            self.tables[bucket][(quotient >> 5) as usize] |= 1 << (quotient & 31);
        }

        fn clear(&mut self, id: u32) {
            let index = id & 0x0fff_ffff;
            if index == 0x0fff_ffff {
                self.tables[SENTINEL_BUCKET][SENTINEL_WORD] &= !0x4000;
                return;
            }
            let (bucket, quotient) = ((index % 503) as usize, index / 503);
            self.tables[bucket][(quotient >> 5) as usize] &= !(1 << (quotient & 31));
        }
    }

    fn stream_ids() -> Vec<u32> {
        let mut ids: Vec<u32> = (0..=2000).collect();
        for quotient in 0..64 {
            ids.extend((0..BUCKETS as u32).map(|bucket| quotient * 503 + bucket));
        }
        let mut state = 0x9e37_79b9_u32;
        for _ in 0..20_000 {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            ids.push(state & 0x0fff_ffff);
        }
        ids.extend([
            0x0fff_fffe,
            0x0fff_fffd,
            (MAX_QUOTIENT * 503) as u32,
            0x0fff_ffff,
        ]);
        ids
    }

    unsafe fn stream_pair() -> (*mut u8, Mark, Mark) {
        let page = unsafe { executable(&[(0, &ORIG96[..]), (2048, &PATCH96[..])]) };
        let original: Mark = unsafe { std::mem::transmute(page) };
        let tested: Mark = unsafe { std::mem::transmute(page.add(2048)) };
        (page, original, tested)
    }

    #[test]
    fn stream_bit_test_or_matches_the_original_leaf_bit_for_bit() {
        assert_eq!(SENTINEL_BUCKET * SLOT + 0x58, 0x7678);
        assert_eq!(MAX_QUOTIENT, 533_668);
        let (page, original, tested) = unsafe { stream_pair() };
        let has_bmi2 = std::arch::is_x86_feature_detected!("bmi2");
        let seed = 0x5eed_1234_abcd_0042;
        let mut reference = World::new(seed);
        let mut candidate = World::new(seed);
        let mut model = World::new(seed);
        let ids = stream_ids();
        for flags in [0, 0x1000_0000, 0x8000_0000, 0xf000_0000] {
            for &id in &ids {
                if has_bmi2 {
                    reference.call(original, id | flags);
                }
                candidate.call(tested, id | flags);
                model.model(id | flags);
            }
            if has_bmi2 {
                assert!(
                    reference.tables == model.tables,
                    "original leaf vs model, flags {flags:#x}"
                );
            }
            assert!(
                candidate.tables == model.tables,
                "tested leaf vs model, flags {flags:#x}"
            );
        }
        assert_ne!(model.tables[SENTINEL_BUCKET][SENTINEL_WORD] & 0x4000, 0);
        for &id in ids.iter().step_by(3) {
            if has_bmi2 {
                reference.clear(id);
            }
            candidate.clear(id);
            model.clear(id);
        }
        let cleared = model.tables.clone();
        assert!((!has_bmi2 || reference.tables == cleared) && candidate.tables == cleared);
        for &id in ids.iter().step_by(3) {
            if has_bmi2 {
                reference.call(original, id);
            }
            candidate.call(tested, id);
            model.model(id);
        }
        assert!(model.tables != cleared);
        if has_bmi2 {
            assert!(reference.tables == model.tables);
        }
        assert!(candidate.tables == model.tables);
        for sentinel in [0x0fff_ffff, 0x1fff_ffff, 0xffff_ffff] {
            if has_bmi2 {
                reference.clear(sentinel);
            }
            candidate.clear(sentinel);
            model.clear(sentinel);
            for _ in 0..2 {
                if has_bmi2 {
                    reference.call(original, sentinel);
                }
                candidate.call(tested, sentinel);
                model.model(sentinel);
            }
            assert!((!has_bmi2 || reference.tables == model.tables) && candidate.tables == model.tables);
        }
        unsafe { free(page) };
    }

    #[test]
    fn stream_bit_test_or_never_writes_a_bit_that_is_already_set() {
        let (page, _, tested) = unsafe { stream_pair() };
        let table = unsafe { alloc(4096, PAGE_READWRITE) };
        unsafe { std::ptr::write_bytes(table, 0xff, 4096) };
        let mut old = 0;
        assert_ne!(
            unsafe { VirtualProtect(table.cast(), 4096, PAGE_READONLY, &mut old) },
            0
        );
        let mut mgr = vec![0u64; (BUCKETS * SLOT + 0x58) / 8 + 1];
        for bucket in 0..BUCKETS {
            mgr[(bucket * SLOT + 0x58) / 8] = table as u64;
        }
        for quotient in 0..1024u32 {
            for bucket in 0..BUCKETS as u32 {
                unsafe { tested(mgr.as_ptr().cast(), (quotient * 503 + bucket) | 0x3000_0000) };
            }
        }
        assert!(
            unsafe { std::slice::from_raw_parts(table, 4096) }
                .iter()
                .all(|&b| b == 0xff)
        );
        unsafe {
            free(table);
            free(page);
        }
    }

    #[test]
    fn stream_bit_test_or_keeps_concurrent_sets_and_clears_atomic() {
        use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
        const THREADS: u32 = 8;
        const ROUNDS: u32 = 20_000;
        const BUCKET: u32 = 7;
        const SHARED: u32 = 0xff00_0000;
        const CANARY: [u32; 2] = [0x1234_5678, 0x9abc_def0];
        let (page, _, tested) = unsafe { stream_pair() };
        let words: Vec<AtomicU32> = [0, 0, CANARY[0], CANARY[1]]
            .into_iter()
            .map(AtomicU32::new)
            .collect();
        let mut mgr = vec![0u64; (BUCKETS * SLOT + 0x58) / 8 + 1];
        mgr[(BUCKET as usize * SLOT + 0x58) / 8] = words.as_ptr() as u64;
        let mgr_addr = mgr.as_ptr() as usize;
        let mark =
            move |quotient: u32| unsafe { tested(mgr_addr as *const u8, quotient * 503 + BUCKET) };
        let stop = AtomicBool::new(false);
        std::thread::scope(|scope| {
            let clearer = scope.spawn(|| {
                while !stop.load(SeqCst) {
                    words[1].fetch_and(!SHARED, SeqCst);
                }
            });
            let setters: Vec<_> = (0..THREADS)
                .map(|thread| {
                    let words = &words;
                    scope.spawn(move || {
                        for round in 0..ROUNDS {
                            for quotient in (thread..56).step_by(THREADS as usize) {
                                let (word, bit) =
                                    ((quotient >> 5) as usize, 1u32 << (quotient & 31));
                                if round % 2 == 1 {
                                    words[word].fetch_and(!bit, SeqCst);
                                }
                                mark(quotient);
                                assert_ne!(
                                    words[word].load(SeqCst) & bit,
                                    0,
                                    "lost bit {quotient}"
                                );
                            }
                            mark(56 + (round + thread) % 8);
                        }
                    })
                })
                .collect();
            let joined: Vec<_> = setters.into_iter().map(|setter| setter.join()).collect();
            stop.store(true, SeqCst);
            clearer.join().unwrap();
            assert!(
                joined.iter().all(Result::is_ok),
                "a setter lost its own bit"
            );
        });
        for quotient in 56..64 {
            mark(quotient);
        }
        let state: Vec<u32> = words.iter().map(|w| w.load(SeqCst)).collect();
        assert_eq!(state, [u32::MAX, u32::MAX, CANARY[0], CANARY[1]]);
        unsafe { free(page) };
    }

    unsafe fn put(at: *mut u8, bytes: &[u8]) {
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), at, bytes.len()) };
    }

    unsafe fn get(at: *const u8, len: usize) -> Vec<u8> {
        unsafe { std::slice::from_raw_parts(at, len) }.to_vec()
    }

    #[test]
    fn stream_bit_install_verifies_and_yields_to_the_sync_detour() {
        let size = STREAM_BIT_RVA + STREAM_BIT_LEN;
        let image = unsafe { alloc(size, PAGE_READWRITE) };
        let base = image as usize;
        let slot = unsafe { image.add(STREAM_BIT_RVA) };
        let install = |size| unsafe { install_stream_bit_test_or(base, size, &test_patch) };
        assert_eq!(install(size - 1), StreamBit::Short);
        assert_eq!(install(size), StreamBit::Differs);

        let mut hooked = ORIG96;
        hooked[..5].copy_from_slice(&[0xe9, 0x10, 0x20, 0x30, 0x40]);
        unsafe { put(slot, &hooked) };
        assert_eq!(install(size), StreamBit::SyncOwned);
        assert_eq!(unsafe { get(slot, STREAM_BIT_LEN) }, hooked);

        let mut padded = ORIG96;
        padded[95] = 0x90;
        unsafe { put(slot, &padded) };
        assert_eq!(install(size), StreamBit::Differs);
        assert_eq!(unsafe { get(slot, STREAM_BIT_LEN) }, padded);

        unsafe { put(slot, &ORIG96) };
        assert_eq!(install(size), StreamBit::Installed);
        assert_eq!(unsafe { get(slot, STREAM_BIT_LEN) }, PATCH96);
        assert_eq!(install(size), StreamBit::Differs);
        assert_eq!(unsafe { get(slot, STREAM_BIT_LEN) }, PATCH96);
        unsafe { free(image) };
    }

    const LPT_IMAGE: usize = LPT_BUILDER + LPT_BUILDER_LEN;
    const LANDING: [u8; 36] = [
        0x48, 0x89, 0x3b, 0x4c, 0x89, 0x73, 0x08, 0x4c, 0x89, 0x7b, 0x10, 0x48, 0x89, 0x73, 0x18,
        0x48, 0x89, 0x6b, 0x20, 0x4c, 0x89, 0x63, 0x28, 0x4c, 0x89, 0x6b, 0x30, 0x41, 0x0f, 0xb6,
        0x86, 0x9c, 0x00, 0x00, 0x00, 0xc3,
    ];
    const PRESERVED: [u64; 4] = [
        0x5151_5151_0000_0001,
        0xb0b0_b0b0_0000_0002,
        0x1212_1212_0000_0003,
        0x1313_1313_0000_0004,
    ];

    type Enter = unsafe extern "win64" fn(*mut u8, *const u8, u64, *mut [u64; 7]) -> u32;

    unsafe fn lpt_image() -> *mut u8 {
        let image = unsafe { alloc(LPT_IMAGE, PAGE_EXECUTE_READWRITE) };
        unsafe {
            std::ptr::write_bytes(image.add(LPT_BUILDER), 0xcc, LPT_BUILDER_LEN);
            std::ptr::copy_nonoverlapping(LPT_SITE_ORIGINAL.as_ptr(), image.add(LPT_SITE), 7);
            let landing = image.add(LPT_SITE + LPT_SITE_LEN);
            std::ptr::copy_nonoverlapping(LANDING.as_ptr(), landing, LANDING.len());
            FlushInstructionCache(GetCurrentProcess(), image.cast(), LPT_IMAGE);
        }
        image
    }

    unsafe fn lpt_entry(site: usize) -> (*mut u8, Enter) {
        let mut code = vec![
            0x53, 0x55, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57, 0x49, 0x89,
            0xce, 0x48, 0x89, 0xd7, 0x4d, 0x89, 0xc7, 0x4c, 0x89, 0xcb,
        ];
        for (opcode, value) in [[0x48, 0xbe], [0x48, 0xbd], [0x49, 0xbc], [0x49, 0xbd]]
            .into_iter()
            .zip(PRESERVED)
        {
            code.extend(opcode);
            code.extend(value.to_le_bytes());
        }
        code.extend([0x48, 0xb8]);
        code.extend(site.to_le_bytes());
        code.extend([0xff, 0xd0]);
        code.extend([
            0x41, 0x5f, 0x41, 0x5e, 0x41, 0x5d, 0x41, 0x5c, 0x5f, 0x5e, 0x5d, 0x5b, 0xc3,
        ]);
        let page = unsafe { executable(&[(0, &code[..])]) };
        (page, unsafe { std::mem::transmute::<*mut u8, Enter>(page) })
    }

    fn builder_hash(image: *mut u8) -> String {
        hash(unsafe { std::slice::from_raw_parts(image.add(LPT_BUILDER), LPT_BUILDER_LEN) })
    }

    const PRIOS: [i64; 11] = [-2, -1, 0, 1, 2, 3, 4, 5, 6, 7, 255];

    fn run_lpt(enter: Enter, promoted: bool) {
        for prio in PRIOS {
            for pool in 0..4u8 {
                let mut job = [0x5au8; 0x100];
                let mut args = [0x77u8; 16];
                args[8] = pool;
                let r15 = 0xdead_beef_0000_0000 | u64::from(prio as u32);
                let mut seen = [0u64; 7];
                let stored = unsafe { enter(job.as_mut_ptr(), args.as_ptr(), r15, &mut seen) };
                let low = prio as u32;
                let expected = (if promoted && low <= 5 && pool != 2 {
                    low + 1
                } else {
                    low
                }) as u8;
                assert_eq!(stored, u32::from(expected), "prio {prio}, pool {pool}");
                assert_eq!(seen[..3], [args.as_ptr() as u64, job.as_ptr() as u64, r15]);
                assert_eq!(seen[3..], PRESERVED);
                let mut rest = job;
                rest[0x9c] = 0x5a;
                assert_eq!(rest, [0x5a; 0x100]);
                assert_eq!(args[8], pool);
            }
        }
    }

    #[test]
    fn anim_priority_stub_promotes_only_in_range_rings_through_the_live_site() {
        assert_eq!(hash(&LPT_SITE_ORIGINAL), LPT_SITE_HASH);
        let image = unsafe { lpt_image() };
        let base = image as usize;
        let site = base + LPT_SITE;
        let (entry_page, enter) = unsafe { lpt_entry(site) };
        run_lpt(enter, false);

        let hash = builder_hash(image);
        let stub = unsafe { install_anim_lpt_prio(base, LPT_IMAGE, &hash, &test_patch) }.unwrap();
        let live = unsafe { get(site as *const u8, LPT_SITE_LEN) };
        assert_eq!(live[0], 0xe9);
        assert_eq!(live[5..], [0x66, 0x90]);
        let to_stub = i32::from_le_bytes(live[1..5].try_into().unwrap());
        assert_eq!((site as i64 + 5 + i64::from(to_stub)) as usize, stub);
        let code = unsafe { get(stub as *const u8, LPT_STUB_LEN) };
        assert_eq!(code[..LPT_STUB_BODY.len()], LPT_STUB_BODY);
        assert_eq!(code[LPT_STUB_BODY.len()], 0xe9);
        let back = i32::from_le_bytes(code[LPT_STUB_LEN - 4..].try_into().unwrap());
        assert_eq!(
            (stub as i64 + LPT_STUB_LEN as i64 + i64::from(back)) as usize,
            site + 7
        );
        let info = unsafe { query(stub) };
        assert_eq!(info.AllocationBase as usize, stub);
        assert_eq!((info.State, info.Protect), (MEM_COMMIT, PAGE_EXECUTE_READ));

        run_lpt(enter, true);
        assert_eq!(
            unsafe { install_anim_lpt_prio(base, LPT_IMAGE, &hash, &test_patch) },
            Err(LptError::Builder)
        );
        unsafe {
            free(stub as *mut u8);
            free(entry_page);
            free(image);
        }
    }

    #[test]
    fn anim_priority_install_refuses_mismatches_without_leaking_the_stub() {
        let image = unsafe { lpt_image() };
        let base = image as usize;
        let site = unsafe { image.add(LPT_SITE) };
        let hash = builder_hash(image);
        let install = |size, hash: &str| unsafe { install_anim_lpt_prio(base, size, hash, &test_patch) };
        assert_eq!(install(LPT_IMAGE - 1, &hash), Err(LptError::Short));
        assert_eq!(install(LPT_IMAGE, LPT_BUILDER_HASH), Err(LptError::Builder));
        assert_eq!(unsafe { get(site, LPT_SITE_LEN) }, LPT_SITE_ORIGINAL);

        unsafe { put(site.add(3), &[0x9d]) };
        assert_eq!(
            install(LPT_IMAGE, &builder_hash(image)),
            Err(LptError::Site)
        );
        let Err(LptError::Patch { stub, .. }) = (unsafe { hook_lpt_site(site as usize, &test_patch) }) else {
            panic!("a mismatched site must refuse the patch");
        };
        assert_eq!(unsafe { query(stub) }.State, MEM_FREE);
        assert_eq!(
            unsafe { get(site, LPT_SITE_LEN) },
            [0x45, 0x88, 0xbe, 0x9d, 0, 0, 0]
        );
        unsafe { free(image) };
    }

    #[test]
    fn stub_page_guard_releases_its_allocation() {
        let image = unsafe { lpt_image() };
        let page = StubPage::near(image as usize + LPT_SITE).unwrap();
        let at = page.0;
        assert!(rel32(image as usize + LPT_SITE + 5, at).is_some());
        assert_eq!(unsafe { query(at) }.State, MEM_COMMIT);
        drop(page);
        assert_eq!(unsafe { query(at) }.State, MEM_FREE);
        unsafe { free(image) };
    }
}

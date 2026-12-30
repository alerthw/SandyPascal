//! The addresses of the console's three sound libraries.
//!
//! The program still names nineteen functions of theirs, and its loader wants an address for each. Every function of the engine's that called them
//! is ours now, so nobody should come here; who does is told that it failed.
macro_rules! unused {
    ($($dll:literal $name:ident $answer:expr;)+) => {
        /// Library, name and address of each.
        pub fn imports() -> Vec<(&'static str, &'static str, usize)> {
            let mut rows = vec![$({
                #[allow(non_snake_case)]
                extern "system" fn $name() -> usize {
                    once!(error, "sound: the game asked {} for {}, which nothing in it should do any more", $dll, stringify!($name));
                    $answer
                }
                ($dll, stringify!($name), $name as *const () as usize)
            },)+];
            rows.push(("xapu.dll", "XApuEnqueueCommand", enqueue_address()));
            rows
        }
    };
}

/// `E_NOTIMPL`; and nothing, for those that give a count, a yes or no, or an address.
const FAILED: usize = 0x8000_4001;
const NOTHING: usize = 0;

unused! {
    "AcpHal.dll" AcpHalAllocateShapeContexts FAILED;
    "AcpHal.dll" AcpHalCreate FAILED;
    "AcpHal.dll" AcpHalReleaseShapeContexts FAILED;
    "AcpHal.dll" ApuAlloc FAILED;
    "AcpHal.dll" ApuCreateHeap FAILED;
    "AcpHal.dll" ApuFree NOTHING;
    "AcpHal.dll" ApuIsVirtualAddressValid NOTHING;
    "AcpHal.dll" ApuMapApuAddress FAILED;
    "AcpHal.dll" ApuMapVirtualAddress FAILED;
    "chad.dll" XDspActivate FAILED;
    "chad.dll" XDspConnectWithMaximumStreamLimit FAILED;
    "chad.dll" XDspDeactivate FAILED;
    "chad.dll" XDspDisconnect FAILED;
    "chad.dll" XDspSubmitCommand FAILED;
    "xapu.dll" XApuConnect FAILED;
    "xapu.dll" XApuDequeueResult FAILED;
    "xapu.dll" XApuDisconnect FAILED;
    "xapu.dll" XApuGetResultCount NOTHING;
}

// Tequila decodes Opus locally. A subtitle listener may chain notifications
// to this import with the console signature. No second decode or error log.
extern "system" fn enqueue(_connection: usize, _packet: *const u8, _count: *mut u32) -> i32 {
    FAILED as i32
}

pub fn enqueue_address() -> usize {
    enqueue as *const () as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_name_has_a_function_of_its_own_that_fails() {
        let all = imports();
        assert_eq!(all.len(), 19);
        for (dll, name, address) in &all {
            assert_eq!(all.iter().filter(|other| other.1 == *name || other.2 == *address).count(), 1, "{dll} {name}");
            if *name == "XApuEnqueueCommand" {
                assert_eq!(*address, enqueue_address());
                assert_eq!(enqueue(0, std::ptr::null(), std::ptr::null_mut()) as u32, FAILED as u32);
                continue;
            }
            // SAFETY: a function of ours without parameters.
            let function: extern "system" fn() -> usize = unsafe { std::mem::transmute(*address) };
            assert!([FAILED, NOTHING].contains(&function()));
        }
    }
}

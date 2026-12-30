//! Beer RR on the title's side (larp-more-better v0.8.1, GPL-3.0-or-later): what makes the title
//! trace its reflections at full size and hand them on unfiltered, for DLSS Ray Reconstruction to
//! clean (`larp_gpu::rrraw`). The setting `raw_reflections` (`LARP_RR_RAW`), taken at the start.
//!
//! Three of the seven places are data, changed once before the title runs. The other four are code,
//! and there the title calls a stub of ours that does what its own instruction did or what raw
//! reflections need, by one byte ([`STOCK`]). No code of the title's is written while it runs.
//!
//! Where a pass of ours fails for good, the title filters its reflections itself again: at its next
//! frame reset, ahead of the callbacks that apply its settings, the byte is turned ([`turn_stock`]).
//! One of those callbacks then stores the samples of its spatial filter ([`SAMPLES`]), which no
//! frame of raw reflections has: by them its own settings are known to be in force ([`is_stock`]).
//! That its filter also ran is for the renderer to see (`larp_gpu::rrraw::state`). The reflections
//! stay traced at full size until the next start.

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicUsize, Ordering::{Acquire, Relaxed, Release, SeqCst}};

use larp_gpu::rrraw::{ArmReport, TitleMode, TitleSwitch};

struct Site {
    name: &'static str,
    rva: usize,
    stock: &'static [u8],
    change: Change,
}

enum Change {
    /// Other bytes, for the whole run.
    Data(&'static [u8]),
    /// A call of the stub this gives for the title at the base given: whole instructions, which no
    /// branch enters but at the first. The stub leaves every register as it was, but for the one
    /// the title's instruction sets.
    Stub(fn(usize) -> Vec<u8>),
}

const HALF_GRID: &[u8] = &[1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0];
const FULL_GRID: &[u8] = &[0; 12];

const SITES: [Site; 7] = [
    // `seta [UPSCALE]`: the reflections are traced at the render size, not at half of it.
    Site {
        name: "upscale_store",
        rva: 0x015E_B674,
        stock: &[0x0f, 0x97, 0x05, 0xdd, 0x28, 0x56, 0x05],
        change: Change::Stub(upscale_stub),
    },
    // `mov ecx, [rbp+0x138]`: no spatial filter passes.
    Site {
        name: "spatial_store",
        rva: 0x01EE_D726,
        stock: &[0x8b, 0x8d, 0x38, 0x01, 0x00, 0x00],
        change: Change::Stub(spatial_stub),
    },
    // `cmp byte [HISTORY], 0`, ahead of the branch that keeps it: no history of the title's own.
    Site {
        name: "cut_each_frame",
        rva: 0x0022_AF02,
        stock: &[0x80, 0x3d, 0x2f, 0x31, 0x92, 0x06, 0x00],
        change: Change::Stub(cut_stub),
    },
    Site { name: "grid_low", rva: 0x06B4_D780, stock: HALF_GRID, change: Change::Data(FULL_GRID) },
    Site { name: "grid_medium", rva: 0x06B4_D880, stock: HALF_GRID, change: Change::Data(FULL_GRID) },
    Site { name: "grid_high", rva: 0x06B4_D980, stock: HALF_GRID, change: Change::Data(FULL_GRID) },
    // `vucomiss xmm0, [SCREEN_SPACE]`, ahead of `setae al`: every reflection is traced, none taken
    // from the screen.
    Site {
        name: "no_screen_space",
        rva: 0x0359_2871,
        stock: &[0xc5, 0xf8, 0x2e, 0x05, 0x5f, 0x46, 0xa3, 0x02],
        change: Change::Stub(screen_space_stub),
    },
];

/// What `upscale_store` writes: whether half-size reflections are brought up to the full size.
const UPSCALE: usize = 0x06B4_DF58;
/// What the title compares at `cut_each_frame` and `no_screen_space`.
const HISTORY: usize = 0x06B4_E038;
const SCREEN_SPACE: usize = 0x05FC_6ED8;

/// How many samples the title's spatial filter takes: what it stores of `spatial_store`'s `ecx`, at
/// [`SAMPLES_STORE`]. Each of its quality levels has some, and raw reflections none.
const SAMPLES: usize = 0x06B4_E030;
/// `mov [SAMPLES], ecx`, which the title's own instructions stay.
const SAMPLES_STORE: (usize, &[u8]) = (0x01EE_D73E, &[0x89, 0x0d, 0xec, 0x08, 0xc6, 0x04]);

/// Whether the four stubs do what the title's own instructions did.
static STOCK: AtomicU8 = AtomicU8::new(0);
/// What the title's own instruction would have left in [`UPSCALE`].
static UPSCALE_OWN: AtomicU8 = AtomicU8::new(1);

static ARMED: AtomicBool = AtomicBool::new(false);
static BASE: AtomicUsize = AtomicUsize::new(0);

/// Machine code for a stub. It uses no register but `rcx`, which it keeps for the title unless the
/// title's own instruction sets it, and the flags only where it says so (`push`, `pop`, `mov` and
/// `jrcxz` leave them alone).
#[derive(Default)]
struct Code(Vec<u8>);

impl Code {
    /// `mov rcx, at`
    fn at(mut self, at: usize) -> Self {
        self.0.extend_from_slice(&[0x48, 0xb9]);
        self.0.extend_from_slice(&(at as u64).to_le_bytes());
        self
    }

    fn at_byte(self, byte: &'static AtomicU8) -> Self {
        self.at(byte.as_ptr() as usize)
    }

    fn then(mut self, bytes: &[u8]) -> Self {
        self.0.extend_from_slice(bytes);
        self
    }

    /// `movzx ecx, byte [STOCK]` and `jrcxz` to `raw`, else `stock`: a branch the flags survive.
    /// Each ends the stub.
    fn by_mode(self, stock: Code, raw: Code) -> Vec<u8> {
        let over = i8::try_from(stock.0.len()).expect("a stub's branch is short") as u8;
        self.at_byte(&STOCK).then(&[0x0f, 0xb6, 0x09, 0xe3, over]).then(&stock.0).then(&raw.0).0
    }
}

const PUSH_RCX: u8 = 0x51;
const POP_RCX: u8 = 0x59;
const RET: u8 = 0xc3;

fn upscale_stub(base: usize) -> Vec<u8> {
    let store = |set: &[u8]| Code::default().at(base + UPSCALE).then(set).then(&[POP_RCX, RET]);
    // seta [UPSCALE_OWN]; then seta [UPSCALE], or mov byte [UPSCALE], 0
    Code::default().then(&[PUSH_RCX]).at_byte(&UPSCALE_OWN).then(&[0x0f, 0x97, 0x01])
        .by_mode(store(&[0x0f, 0x97, 0x01]), store(&[0xc6, 0x01, 0x00]))
}

fn spatial_stub(_: usize) -> Vec<u8> {
    // mov ecx, [rbp+0x138]. Raw: rcx is the zero that was branched on.
    let own = Code::default().then(&[0x8b, 0x8d, 0x38, 0x01, 0x00, 0x00, RET]);
    Code::default().by_mode(own, Code::default().then(&[RET]))
}

fn cut_stub(base: usize) -> Vec<u8> {
    // cmp byte [HISTORY], 0. Raw: cmp rsp, 0, which is never equal.
    Code::default().then(&[PUSH_RCX]).by_mode(
        Code::default().at(base + HISTORY).then(&[0x80, 0x39, 0x00, POP_RCX, RET]),
        Code::default().then(&[0x48, 0x83, 0xfc, 0x00, POP_RCX, RET]),
    )
}

fn screen_space_stub(base: usize) -> Vec<u8> {
    // vucomiss xmm0, [SCREEN_SPACE]. Raw: stc, which is "below".
    Code::default().then(&[PUSH_RCX]).by_mode(
        Code::default().at(base + SCREEN_SPACE).then(&[0xc5, 0xf8, 0x2e, 0x01, POP_RCX, RET]),
        Code::default().then(&[0xf9, POP_RCX, RET]),
    )
}

/// Whether the title traces its reflections for this run's raw reflections: at full size, at the
/// level that has them all. It stays so after they ended.
pub fn armed() -> bool {
    ARMED.load(Relaxed)
}

fn upscale(base: usize) -> &'static AtomicU8 {
    // SAFETY: a byte of the mapped title, which stays mapped, that its own code writes and reads as one.
    unsafe { &*((base + UPSCALE) as *const AtomicU8) }
}

fn samples(base: usize) -> &'static AtomicU32 {
    // SAFETY: an aligned word of the mapped title, which its own code writes as one.
    unsafe { &*((base + SAMPLES) as *const AtomicU32) }
}

/// The title filters its reflections itself from here on. Called inside its frame reset, ahead of
/// the callbacks that apply its settings.
fn turn_stock() {
    STOCK.store(1, SeqCst);
    let base = BASE.load(Acquire);
    if base != 0 {
        upscale(base).store(UPSCALE_OWN.load(SeqCst), SeqCst);
    }
}

/// Whether the title's own filter settings are in force: it applied them since [`turn_stock`], with
/// samples to filter with, and scales its reflections as it would by itself. Only looks: what is not
/// as it should be stays so, and is told.
fn is_stock() -> bool {
    let base = BASE.load(Acquire);
    base != 0
        && STOCK.load(SeqCst) == 1
        && samples(base).load(SeqCst) > 0
        && upscale(base).load(SeqCst) == UPSCALE_OWN.load(SeqCst)
}

/// Writes every site, `old` to `new` of the bytes there. On an error those before it are given
/// their bytes back; an error of the result: one of them, or the failed one, could not be.
///
/// # Safety
/// `base` must be the mapped retail title, with nothing of it running.
unsafe fn place(
    base: usize,
    sites: &[Site],
    write: impl Fn(usize, &Site) -> Result<(), larp_loader::DetourError>,
) -> Result<Result<(), (&'static str, String)>, String> {
    for (at, site) in sites.iter().enumerate() {
        if let Err(error) = write(base + site.rva, site) {
            if matches!(error, larp_loader::DetourError::Stuck(_)) {
                return Err(format!("raw reflections: {} is neither the game's nor ours: {error}", site.name));
            }
            for done in &sites[..at] {
                let target = base + done.rva;
                // SAFETY: the caller's mapped image, which holds the site.
                let there = unsafe { std::slice::from_raw_parts(target as *const u8, done.stock.len()) }.to_vec();
                // SAFETY: as above; nothing of the title runs.
                unsafe { larp_loader::patch(target, &there, done.stock) }
                    .map_err(|error| format!("raw reflections: {} could not be taken back: {error}", done.name))?;
            }
            return Ok(Err((site.name, error.to_string())));
        }
    }
    Ok(Ok(()))
}

/// Before the title's threads start. An error: a change that failed could not be taken back.
///
/// # Safety
/// `base` must be the mapped retail title, with nothing of it running.
pub unsafe fn arm_at_boot(base: usize, reconstruction: bool) -> Result<(), String> {
    if !larp_gpu::rrraw::configured() {
        larp_gpu::rrraw::decline();
        return Ok(());
    }
    let refuse = |reason: &'static str| {
        larp_gpu::rrraw::arm(ArmReport { sites: 0, hooks: 0, title: TitleMode::Beer, reason });
    };
    if !reconstruction || !larp_gpu::rrraw::requested() {
        println!("raw reflections off: they need DLSS with Ray Reconstruction on at the start");
        refuse("no_ray_reconstruction");
        return Ok(());
    }
    if !larp_gpu::dlss::live() {
        println!("raw reflections off: the game's frame reset is not hooked, so they could not be ended while it runs");
        refuse("no_frame_reset");
        return Ok(());
    }
    // SAFETY: the caller's mapped image, which holds every site.
    let found = |site: &Site| unsafe { std::slice::from_raw_parts((base + site.rva) as *const u8, site.stock.len()) };
    if let Some(site) = SITES.iter().find(|site| found(site) != site.stock) {
        println!("raw reflections off: {} at title+{:#x} is not the retail game's ({:02x?})", site.name, site.rva, found(site));
        refuse("site_mismatch");
        return Ok(());
    }
    let (store, stock) = SAMPLES_STORE;
    // SAFETY: as above.
    if unsafe { std::slice::from_raw_parts((base + store) as *const u8, stock.len()) } != stock {
        println!("raw reflections off: the filter samples at title+{store:#x} are not stored as the retail game does");
        refuse("site_mismatch");
        return Ok(());
    }
    UPSCALE_OWN.store(upscale(base).load(Relaxed), Relaxed);
    BASE.store(base, Release);
    // SAFETY: the caller's; the bytes there were just checked, and each stub is made for its site.
    let placed = unsafe {
        place(base, &SITES, |target, site| match site.change {
            Change::Data(raw) => larp_loader::patch(target, site.stock, raw),
            Change::Stub(stub) => larp_loader::call_stub(target, site.stock, &stub(base)),
        })
    }?;
    if let Err((name, error)) = placed {
        println!("raw reflections off: {name} not placed: {error}");
        BASE.store(0, Release);
        refuse("patch_failed");
        return Ok(());
    }
    ARMED.store(true, Relaxed);
    larp_gpu::rrraw::on_stand_down(TitleSwitch { turn: turn_stock, turned: is_stock });
    let report = ArmReport { sites: ArmReport::ALL_SITES, hooks: 0, title: TitleMode::Beer, reason: "ok" };
    if larp_gpu::rrraw::arm(report) {
        println!("raw reflections on: traced at the render size, cleaned by Ray Reconstruction");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced_x86::{Code as Op, Decoder, DecoderOptions, FlowControl, Instruction, Register, RflagsBits};

    fn stubs() -> impl Iterator<Item = (&'static Site, Vec<u8>)> {
        SITES.iter().filter_map(|site| match site.change {
            Change::Stub(stub) => Some((site, stub(0x1_4000_0000))),
            Change::Data(_) => None,
        })
    }

    fn decoded(bytes: &[u8]) -> Vec<Instruction> {
        let all: Vec<_> = Decoder::with_ip(64, bytes, 0x1000, DecoderOptions::NONE).iter().collect();
        assert!(all.iter().all(|i| !i.is_invalid()), "{bytes:02x?}");
        assert_eq!(all.iter().map(|i| i.len()).sum::<usize>(), bytes.len());
        all
    }

    /// The instructions of a stub on one side of its branch, up to its return.
    fn path(bytes: &[u8], raw: bool) -> Vec<Instruction> {
        let all = decoded(bytes);
        let branch = all.iter().position(|i| i.flow_control() == FlowControl::ConditionalBranch).unwrap();
        assert_eq!(all[branch].code(), Op::Jrcxz_rel8_64);
        let aim = all.iter().position(|i| i.ip() == all[branch].near_branch_target()).expect("a whole instruction");
        let from = if raw { aim } else { branch + 1 };
        let mut path = all[..=branch].to_vec();
        for i in &all[from..] {
            path.push(*i);
            if i.flow_control() == FlowControl::Return {
                return path;
            }
        }
        panic!("the path does not return: {bytes:02x?}");
    }

    #[test]
    fn a_stub_uses_no_register_but_rcx_and_gives_that_one_back() {
        for (site, bytes) in stubs() {
            for raw in [false, true] {
                // One push at the start and one pop ahead of the return, or neither.
                let path = path(&bytes, raw);
                let stack: Vec<_> = path.iter().filter(|i| i.is_stack_instruction()).map(|i| i.code()).collect();
                if site.name == "spatial_store" {
                    assert_eq!(stack, [Op::Retnq], "it sets ecx, as the title's instruction does");
                } else {
                    assert_eq!(stack, [Op::Push_r64, Op::Pop_r64, Op::Retnq], "{}", site.name);
                    assert_eq!(path[0].code(), Op::Push_r64);
                    assert_eq!(path[path.len() - 2].code(), Op::Pop_r64);
                }
            }
            assert!((5..=19).contains(&site.stock.len()), "{}", site.name);
            let mut info = iced_x86::InstructionInfoFactory::new();
            for i in decoded(&bytes) {
                let ret = i.is_stack_instruction();
                for used in info.info(&i).used_registers() {
                    let register = used.register().full_register();
                    let write = !matches!(used.access(), iced_x86::OpAccess::Read | iced_x86::OpAccess::CondRead);
                    assert!(!write || register == Register::RCX || (ret && register == Register::RSP), "{}: {i:?}", site.name);
                }
            }
        }
    }

    #[test]
    fn every_stub_is_placed_over_its_site() {
        let title = Title::new();
        for (n, (site, bytes)) in stubs().enumerate() {
            let at = title.code + 32 * n;
            // SAFETY: a page of ours that nothing runs.
            unsafe {
                std::ptr::copy_nonoverlapping(site.stock.as_ptr(), at as *mut u8, site.stock.len());
                larp_loader::call_stub(at, site.stock, &bytes).unwrap_or_else(|e| panic!("{}: {e}", site.name));
                assert_eq!(*(at as *const u8), 0xe8, "{}", site.name);
            }
        }
    }

    #[test]
    fn the_flags_are_the_ones_the_title_reads_behind_each_site() {
        for (site, bytes) in stubs() {
            for raw in [false, true] {
                let path = path(&bytes, raw);
                let changed = path.iter().fold(0, |all, i| all | i.rflags_modified());
                match site.name {
                    // The code behind goes by flags set ahead of these.
                    "upscale_store" | "spatial_store" => assert_eq!(changed, 0, "{}", site.name),
                    // These set them, as the last thing they do.
                    _ => {
                        let [.., set, _pop, _ret] = &path[..] else { panic!("{}", site.name) };
                        let needed = if site.name == "cut_each_frame" { RflagsBits::ZF } else { RflagsBits::CF };
                        assert_ne!(set.rflags_modified() & needed, 0, "{}: {set:?}", site.name);
                        assert_eq!(changed, set.rflags_modified(), "{}", site.name);
                    }
                }
            }
        }
    }

    #[test]
    fn the_title_addresses_are_those_of_its_own_instructions() {
        for (site, at) in [("upscale_store", UPSCALE), ("cut_each_frame", HISTORY), ("no_screen_space", SCREEN_SPACE)] {
            let site = SITES.iter().find(|s| s.name == site).unwrap();
            let own = Decoder::with_ip(64, site.stock, site.rva as u64, DecoderOptions::NONE).decode();
            assert_eq!((own.len(), own.is_ip_rel_memory_operand()), (site.stock.len(), true), "{}", site.name);
            assert_eq!(own.ip_rel_memory_address(), at as u64, "{}", site.name);
        }
        let (rva, bytes) = SAMPLES_STORE;
        let store = Decoder::with_ip(64, bytes, rva as u64, DecoderOptions::NONE).decode();
        assert_eq!((store.code(), store.len(), store.op1_register()), (Op::Mov_rm32_r32, bytes.len(), Register::ECX));
        assert_eq!(store.ip_rel_memory_address(), SAMPLES as u64);
        assert!(SITES.iter().all(|s| s.rva + s.stock.len() <= rva || rva + bytes.len() <= s.rva), "left as it is");
    }

    /// What a caller has in `rcx`.
    const RCX: u64 = 0x5ee_d0ff_1234_5678;

    /// Memory of ours laid out as the title's, as far as the stubs reach, and code to run them from.
    struct Title {
        base: usize,
        code: usize,
    }

    impl Title {
        fn new() -> Self {
            use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, PAGE_READWRITE, VirtualAlloc};
            // SAFETY: fresh memory of ours, kept for the test process: the pages the stubs address.
            unsafe {
                let base = VirtualAlloc(std::ptr::null(), 0x0700_0000, MEM_RESERVE, PAGE_READWRITE) as usize;
                assert_ne!(base, 0);
                for at in [UPSCALE, SCREEN_SPACE] {
                    assert!(!VirtualAlloc((base + (at & !0xfff)) as *const _, 0x2000, MEM_COMMIT, PAGE_READWRITE).is_null());
                }
                let code = VirtualAlloc(std::ptr::null(), 0x1000, MEM_RESERVE | MEM_COMMIT, PAGE_EXECUTE_READWRITE) as usize;
                assert_ne!(code, 0);
                Self { base, code }
            }
        }

        /// Runs the stub of `name` as its site does, with the flags of comparing `a` with `b`,
        /// `held` in `xmm0` and `samples` at `[rbp+0x138]`. Gives `rcx`, which was [`RCX`], and what
        /// `seta`, `sete` and `setae` say behind it.
        fn run(&self, name: &str, (a, b): (u32, u32), held: f32, samples: u32) -> (u64, [bool; 3]) {
            let site = SITES.iter().find(|s| s.name == name).unwrap();
            let Change::Stub(stub) = site.change else { panic!() };
            let stub = stub(self.base);
            let mut frame = [0u8; 0x140];
            frame[0x138..0x13c].copy_from_slice(&samples.to_le_bytes());
            let (mut rcx, mut above, mut equal, mut not_below) = (RCX, 0u8, 0u8, 0u8);
            // SAFETY: the stub in an executable page of ours; it writes rcx and what it says, and returns.
            unsafe {
                std::ptr::copy_nonoverlapping(stub.as_ptr(), self.code as *mut u8, stub.len());
                std::arch::asm!(
                    "push rbp",
                    "mov rbp, {frame}",
                    "cmp {a:e}, {b:e}",
                    "call {code}",
                    "seta {above}",
                    "sete {equal}",
                    "setae {not_below}",
                    "pop rbp",
                    frame = in(reg) frame.as_ptr(),
                    a = in(reg) a,
                    b = in(reg) b,
                    code = in(reg) self.code,
                    above = out(reg_byte) above,
                    equal = out(reg_byte) equal,
                    not_below = out(reg_byte) not_below,
                    inout("rcx") rcx,
                    in("xmm0") held,
                );
            }
            (rcx, [above, equal, not_below].map(|b| b != 0))
        }

        /// The title applies its settings, with a quality level of `samples`: through the stub, then
        /// by its own store.
        fn apply(&self, samples: u32) {
            let (rcx, _) = self.run("spatial_store", (1, 1), 0.0, samples);
            self.put(SAMPLES, rcx as u32);
        }

        fn put<T>(&self, at: usize, value: T) {
            // SAFETY: committed memory of ours.
            unsafe { ((self.base + at) as *mut T).write(value) }
        }
    }

    /// One test for all that turns the byte: it is one for the process.
    #[test]
    fn the_stubs_run_raw_until_the_byte_is_turned_and_as_the_title_from_there() {
        let title = Title::new();
        let flags = |(a, b): (u32, u32)| [a > b, a == b, a >= b];
        let pairs = [(2, 1), (1, 1), (1, 2)];
        assert!(!is_stock(), "no title yet");
        BASE.store(title.base, Release);

        title.put(HISTORY, 0u8);
        title.put(SCREEN_SPACE, 0.5f32);
        for pair in pairs {
            title.put(UPSCALE, 7u8);
            assert_eq!(title.run("upscale_store", pair, 0.0, 0), (RCX, flags(pair)));
            assert_eq!(upscale(title.base).load(Relaxed), 0, "traced at the full size whatever the title finds");
            assert_eq!(UPSCALE_OWN.load(Relaxed), u8::from(pair.0 > pair.1), "and what it found is kept");
            assert_eq!(title.run("spatial_store", pair, 0.0, 9), (0, flags(pair)));
        }
        title.apply(9);
        assert_eq!(samples(title.base).load(Relaxed), 0, "no spatial filter");
        let (rcx, set) = title.run("cut_each_frame", (1, 1), 0.0, 0);
        assert!(rcx == RCX && !set[1], "the history is cut");
        let (rcx, set) = title.run("no_screen_space", (1, 1), 0.9, 0);
        assert!(rcx == RCX && !set[2], "nothing comes from the screen");
        assert!(!is_stock());

        // A quality change took "2 above 1" last while it was raw.
        title.run("upscale_store", (2, 1), 0.0, 0);
        turn_stock();
        assert_eq!(upscale(title.base).load(Relaxed), 1, "as the title's own instruction left it");
        assert!(!is_stock(), "its settings are not applied yet");
        title.apply(0);
        assert!(!is_stock(), "a level without samples filters nothing, whatever ran");
        for pair in pairs {
            assert_eq!(title.run("upscale_store", pair, 0.0, 0), (RCX, flags(pair)));
            assert_eq!(upscale(title.base).load(Relaxed), u8::from(pair.0 > pair.1));
            assert_eq!(title.run("spatial_store", pair, 0.0, 9), (9, flags(pair)));
        }
        assert!(!is_stock(), "the stub ran, but the title has not stored what it gave");
        title.apply(4);
        assert!(is_stock());
        // The raw value written behind the turn: seen as often as it is looked at, and not touched.
        upscale(title.base).store(9, Relaxed);
        for _ in 0..3 {
            assert!(!is_stock());
        }
        assert_eq!(upscale(title.base).load(Relaxed), 9);
        title.run("upscale_store", (2, 1), 0.0, 0);
        assert!(is_stock(), "the title put it right");
        for (value, equal) in [(0u8, true), (1, false)] {
            title.put(HISTORY, value);
            let (rcx, set) = title.run("cut_each_frame", (2, 1), 0.0, 0);
            assert_eq!((rcx, set[1]), (RCX, equal));
        }
        for (held, taken) in [(0.4f32, false), (0.5, true), (0.6, true)] {
            let (rcx, set) = title.run("no_screen_space", (1, 2), held, 0);
            assert_eq!((rcx, set[2]), (RCX, taken));
        }
        BASE.store(0, Release);
        STOCK.store(0, Relaxed);
        UPSCALE_OWN.store(1, Relaxed);
    }

    #[test]
    fn a_site_that_fails_at_the_start_gives_every_one_before_it_back() {
        let size = SITES.iter().map(|s| s.rva % 0x1000 + s.stock.len()).max().unwrap();
        let sites: Vec<Site> = SITES.iter().enumerate()
            .map(|(i, s)| Site { name: s.name, rva: i * 0x20, stock: s.stock, change: Change::Data(&[]) })
            .collect();
        for fails in 0..=sites.len() {
            let bytes = Box::leak(vec![0u8; size.max(0x100)].into_boxed_slice());
            for site in &sites {
                bytes[site.rva..site.rva + site.stock.len()].copy_from_slice(site.stock);
            }
            let start = bytes.to_vec();
            let base = bytes.as_ptr() as usize;
            let count = std::cell::Cell::new(0);
            // SAFETY: our own bytes, which nothing runs.
            let placed = unsafe {
                place(base, &sites, |target, site| {
                    let at = count.replace(count.get() + 1);
                    if at == fails {
                        return Err(larp_loader::DetourError::Protect(target));
                    }
                    larp_loader::patch(target, site.stock, &vec![0x90; site.stock.len()])
                })
            }.unwrap();
            let now: Vec<u8> = (0..start.len()).map(|i| unsafe { ((base + i) as *const u8).read_volatile() }).collect();
            match sites.get(fails) {
                Some(site) => {
                    assert_eq!(placed.unwrap_err().0, site.name);
                    assert_eq!(now, start);
                }
                None => assert!(placed.is_ok() && now != start),
            }
        }
    }

    #[test]
    fn every_change_keeps_the_length_and_no_two_overlap() {
        for site in &SITES {
            if let Change::Data(raw) = site.change {
                assert_eq!(site.stock.len(), raw.len(), "{}", site.name);
                assert_ne!(site.stock, raw, "{}", site.name);
            }
        }
        for (i, a) in SITES.iter().enumerate() {
            for b in &SITES[i + 1..] {
                assert!(a.rva + a.stock.len() <= b.rva || b.rva + b.stock.len() <= a.rva, "{} and {}", a.name, b.name);
            }
        }
    }
}

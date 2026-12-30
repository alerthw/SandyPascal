// Ported from larp-more-better v0.8.1 (GPL-3.0-or-later); the raw reflections are Beer by Foxhound's.
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard, OnceLock};

pub const DWELL_PRESENTS: u64 = 120;
pub const SETTLE_TOKENS: u32 = 8;
pub const CONFIRM_FRAMES: u32 = 3;
pub const MIXED_LIMIT: u32 = 32;
pub const SHORT_FALLS: u32 = 3;
pub const DEFAULT_KEEP: u16 = 0x444;
pub const KEEP_BITS: u16 = 0xfff;
const RING: usize = 4;

pub const OPAQUE: u64 = 0xfd83_93c7_f4e0_e3da;
pub const WATER: u64 = 0x0494_59e0_c78e_0d50;
pub const WATER_SSR: u64 = 0x1127_6d0c_8bbe_180a;
pub const CULL: u64 = 0x03e3_e267_83a5_799b;
pub const MATERIAL: u64 = 0xf0c9_1b4d_2578_f5bf;
pub const PROGRAMS: [u64; 5] = [OPAQUE, WATER, WATER_SSR, CULL, MATERIAL];
const EVERY_FRAME: [u64; 2] = [OPAQUE, MATERIAL];

/// The bit of one of the five programs in the row masks: its place in `PROGRAMS`, zero for any other program.
pub const fn program_bit(program: u64) -> u8 {
    let mut index = 0;
    while index < PROGRAMS.len() {
        if PROGRAMS[index] == program {
            return 1 << index;
        }
        index += 1;
    }
    0
}

pub const RESOLVE: u64 = 0x4031_c6c0_5fa7_ec48;
pub const WATER_RESOLVE: u64 = 0x441c_0b39_40dd_fa2d;
pub const ALPHA_RESOLVE: u64 = 0x1069_ceb5_74bc_92ca;
pub const SSR_VARIANT: u64 = 0x7168_dd78_1ca7_efb9;
pub const COMPUTE_TRACE: u64 = 0x6338_1c32_50b2_87fa;
pub const SPATIAL_FILTER: u64 = 0xff6f_df23_ce0b_9048;
pub const STOCK_ONLY: [u64; 6] = [
    0x7188_3e40_620a_567a,
    0x6547_aeee_f562_cc81,
    0xac0a_990d_1e41_00f9,
    0x3499_2f2b_65a7_89a5,
    0x6fad_2980_c277_4c90,
    0xdce0_85c0_7b94_14b6,
];

/// What a compute program means to the raw chain when it dispatches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Prepass,
    Cull,
    Resolve,
    Water,
    Alpha,
    StockOnly,
    SsrVariant,
    ComputeTrace,
    ComputeForm,
    Sibling,
}

pub fn role_in(program: u64, stock_only: &[u64]) -> Option<Role> {
    if stock_only.contains(&program) {
        return Some(Role::StockOnly);
    }
    match program {
        OPAQUE => Some(Role::Prepass),
        CULL => Some(Role::Cull),
        RESOLVE => Some(Role::Resolve),
        WATER_RESOLVE => Some(Role::Water),
        ALPHA_RESOLVE => Some(Role::Alpha),
        SSR_VARIANT => Some(Role::SsrVariant),
        COMPUTE_TRACE => Some(Role::ComputeTrace),
        SPATIAL_FILTER => Some(Role::ComputeForm),
        other if PROGRAMS.contains(&other) => Some(Role::Sibling),
        _ => None,
    }
}

/// How the title drives the raw state on this boot: `Hooks` asks `issue_token` once per frame and obeys it, `Full` asks and
/// stays stock whatever the answer, `Beer` is raw on every frame and never asks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TitleMode {
    Hooks,
    Full,
    Beer,
}

impl TitleMode {
    const ALL: [Self; 3] = [Self::Hooks, Self::Full, Self::Beer];

    /// The hook bits a complete report of this mode carries: both where the title asks per frame, none where it never asks.
    pub const fn hooks(self) -> u8 {
        match self {
            Self::Hooks | Self::Full => ArmReport::ALL_HOOKS,
            Self::Beer => 0,
        }
    }
}

impl fmt::Display for TitleMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Hooks => "hooks",
            Self::Full => "full",
            Self::Beer => "beer",
        })
    }
}

/// What the title-state owner checked and placed for a raw boot: one bit per matched site
/// (bit 0 is site 1), one bit per placed hook (bit 0 the frame hook, bit 1 the tracing stub) and the title mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArmReport {
    pub sites: u8,
    pub hooks: u8,
    pub title: TitleMode,
    pub reason: &'static str,
}

impl ArmReport {
    pub const ALL_SITES: u8 = 0x7f;
    pub const ALL_HOOKS: u8 = 0b11;

    /// Whether every site matched and the placed hooks are exactly those of the title mode.
    pub fn complete(&self) -> bool {
        self.sites == Self::ALL_SITES && self.hooks == self.title.hooks()
    }

    fn bits(self) -> u32 {
        u32::from(self.sites) | u32::from(self.hooks) << 8 | (self.title as u32) << 16
    }

    fn from_bits(bits: u32) -> Self {
        let title = TitleMode::ALL.into_iter().find(|title| *title as u32 == bits >> 16).unwrap_or(TitleMode::Hooks);
        Self { sites: bits as u8, hooks: (bits >> 8) as u8, title, reason: "ok" }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Off,
    Wanted,
}

pub fn parse_mode(value: Option<&str>) -> Mode {
    match value.map(str::trim) {
        Some("1") => Mode::Wanted,
        _ => Mode::Off,
    }
}

/// Why a keep mask cannot be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeepError {
    NotHex12,
    AllZero,
}

impl fmt::Display for KeepError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NotHex12 => "not_12_bit_hex",
            Self::AllZero => "all_zero",
        })
    }
}

pub fn parse_keep(text: &str) -> Result<u16, KeepError> {
    let text = text.trim();
    let digits = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")).unwrap_or(text);
    if digits.is_empty() || digits.len() > 3 || !digits.bytes().all(|digit| digit.is_ascii_hexdigit()) {
        return Err(KeepError::NotHex12);
    }
    match u16::from_str_radix(digits, 16) {
        Ok(0) => Err(KeepError::AllZero),
        Ok(mask) => Ok(mask & KEEP_BITS),
        Err(_) => Err(KeepError::NotHex12),
    }
}

/// A deliberate failure for a negative control.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    Energy,
    Tint,
    Stamp,
    Sibling { prefix: u64, digits: u32 },
}

pub fn parse_fault(text: &str) -> Option<Fault> {
    match text.trim() {
        "energy" => Some(Fault::Energy),
        "tint" => Some(Fault::Tint),
        "stamp" => Some(Fault::Stamp),
        other => {
            let hex = other.strip_prefix("sibling:")?;
            let digits = u32::try_from(hex.len()).ok().filter(|digits| (1..=16).contains(digits))?;
            let prefix = u64::from_str_radix(hex, 16).ok().filter(|_| hex.bytes().all(|b| b.is_ascii_hexdigit()))?;
            Some(Fault::Sibling { prefix, digits })
        }
    }
}

fn faulted(fault: Option<Fault>, hash: u64, result: SiblingResult) -> SiblingResult {
    match fault {
        Some(Fault::Sibling { prefix, digits }) if hash >> (64 - 4 * digits) == prefix => Err(Refusal::Fault),
        _ => result,
    }
}

pub fn parse_switch(text: &str) -> Option<bool> {
    match text.trim() {
        "1" => Some(true),
        "0" => Some(false),
        _ => None,
    }
}

/// The per-frame settings every raw consumer reads from the token, so one frame never mixes two.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Knobs {
    pub keep: u16,
    pub guides: bool,
    pub specmv: bool,
}

impl Knobs {
    pub const BOOT: Self = Self { keep: DEFAULT_KEEP, guides: true, specmv: false };

    /// The settings a diagnostics build starts with.
    #[cfg(any(test, feature = "diagnostics"))]
    fn asked(keep: Option<&str>, specmv: Option<&str>) -> (Self, Option<KeepError>) {
        let asked = keep.map(parse_keep);
        let knobs = Self {
            keep: asked.and_then(Result::ok).unwrap_or(Self::BOOT.keep),
            specmv: specmv.and_then(parse_switch).unwrap_or(Self::BOOT.specmv),
            ..Self::BOOT
        };
        (knobs, asked.and_then(Result::err))
    }

    /// Without diagnostics, a live request may only repeat the boot settings.
    fn selectable(self, diagnostics: bool, request: Request) -> bool {
        diagnostics
            || (request.keep.is_none_or(|keep| keep == self.keep)
                && request.guides.is_none_or(|guides| guides == self.guides)
                && request.specmv.is_none_or(|specmv| specmv == self.specmv))
    }
}

/// One hot-swap request for the raw chain, staged whole; `None` leaves a setting as it is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Request {
    pub wanted: Option<bool>,
    pub keep: Option<u16>,
    pub guides: Option<bool>,
    pub specmv: Option<bool>,
}

impl Request {
    fn over(self, earlier: Self) -> Self {
        Self {
            wanted: self.wanted.or(earlier.wanted),
            keep: self.keep.or(earlier.keep),
            guides: self.guides.or(earlier.guides),
            specmv: self.specmv.or(earlier.specmv),
        }
    }
}

/// Why a hot-swap request for the raw chain was refused whole.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StageRefusal {
    NotArmed,
    Diagnostics,
    TitleFull,
    TitleBeer,
}

impl fmt::Display for StageRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NotArmed => "not_armed",
            Self::Diagnostics => "diagnostics",
            Self::TitleFull => "title_full",
            Self::TitleBeer => "title_beer",
        })
    }
}

/// The stock-or-raw decision for one title frame, keyed by the title's reflection frame counter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Token {
    pub title_frame: u32,
    pub serial: u16,
    pub raw: bool,
    pub issued: bool,
    pub knobs: Knobs,
}

impl Token {
    pub const STOCK: Self = Self { title_frame: 0, serial: 0, raw: false, issued: false, knobs: Knobs { keep: 0, guides: false, specmv: false } };

    pub fn pack(self) -> u64 {
        u64::from(self.title_frame)
            | u64::from(self.serial) << 32
            | u64::from(self.knobs.keep & KEEP_BITS) << 48
            | u64::from(self.knobs.guides) << 60
            | u64::from(self.knobs.specmv) << 61
            | u64::from(self.raw) << 62
            | u64::from(self.issued) << 63
    }

    pub fn unpack(word: u64) -> Self {
        Self {
            title_frame: word as u32,
            serial: (word >> 32) as u16,
            raw: word >> 62 & 1 == 1,
            issued: word >> 63 == 1,
            knobs: Knobs { keep: (word >> 48) as u16 & KEEP_BITS, guides: word >> 60 & 1 == 1, specmv: word >> 61 & 1 == 1 },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostPass {
    Energy,
    Water,
    Alpha,
    Distance,
}

impl HostPass {
    pub const ALL: [Self; 4] = [Self::Energy, Self::Water, Self::Alpha, Self::Distance];

    pub fn name(self) -> &'static str {
        match self {
            Self::Energy => "energy",
            Self::Water => "water",
            Self::Alpha => "alpha",
            Self::Distance => "distance",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    CachedOnly,
    Abi(&'static str),
    NoDxil,
    PsoRefused,
    BoundOther,
    SameAsStock,
    NoSlot,
    Fault,
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CachedOnly => f.write_str("cached_only"),
            Self::Abi(field) => write!(f, "abi:{field}"),
            Self::NoDxil => f.write_str("no_dxil"),
            Self::PsoRefused => f.write_str("pso_refused"),
            Self::BoundOther => f.write_str("bound_other"),
            Self::SameAsStock => f.write_str("same_as_stock"),
            Self::NoSlot => f.write_str("no_slot"),
            Self::Fault => f.write_str("fault"),
        }
    }
}

pub type SiblingResult = Result<(), Refusal>;

struct Shown(SiblingResult);

impl fmt::Display for Shown {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Ok(()) => f.write_str("ok"),
            Err(refusal) => refusal.fmt(f),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Taint {
    TokenMismatch,
    TitleDisobeyed,
    Stamp,
    SsrVariant,
    Binding,
    Unverified,
    Unevaluated,
    Split,
    Refused(&'static str),
}

impl fmt::Display for Taint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TokenMismatch => f.write_str("token_mismatch"),
            Self::TitleDisobeyed => f.write_str("title_disobeyed"),
            Self::Stamp => f.write_str("stamp"),
            Self::SsrVariant => f.write_str("ssr_variant"),
            Self::Binding => f.write_str("binding"),
            Self::Unverified => f.write_str("unverified"),
            Self::Unevaluated => f.write_str("unevaluated"),
            Self::Split => f.write_str("split"),
            Self::Refused(why) => why
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
                .try_for_each(|c| fmt::Write::write_char(f, c)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Piece {
    HostPso(HostPass),
    Sibling(u64, Refusal),
    Keep(u16, Refusal),
    OwnCompactionOff,
    Unconfirmed,
    Refusing(Taint),
}

impl fmt::Display for Piece {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::HostPso(pass) => write!(f, "host_pso:{}", pass.name()),
            Self::Sibling(hash, refusal) => write!(f, "sibling:{hash:016x}:{refusal}"),
            Self::Keep(mask, refusal) => write!(f, "keep:{mask:03x}:{refusal}"),
            Self::OwnCompactionOff => f.write_str("own_compaction_off"),
            Self::Unconfirmed => f.write_str("unconfirmed"),
            Self::Refusing(taint) => write!(f, "refusing:{taint}"),
        }
    }
}

/// Why a token is stock; `None` on a raw token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    None,
    NotArmed,
    NotWanted,
    SiblingPending,
    NotReady(Piece),
    RrBroken,
    RrNotDenoising,
    RrRefused,
    StampPending,
    Tainted(Taint),
    Dwell,
    Confirming,
}

impl Reason {
    fn automatic(self) -> bool {
        matches!(self, Self::NotReady(_) | Self::RrBroken | Self::RrNotDenoising | Self::RrRefused | Self::Tainted(_))
    }
}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::None => f.write_str("none"),
            Self::NotArmed => f.write_str("not_armed"),
            Self::NotWanted => f.write_str("not_wanted"),
            Self::SiblingPending => f.write_str("sibling_pending"),
            Self::NotReady(piece) => write!(f, "not_ready:{piece}"),
            Self::RrBroken => f.write_str("rr_broken"),
            Self::RrNotDenoising => f.write_str("rr_not_denoising"),
            Self::RrRefused => f.write_str("rr_refused"),
            Self::StampPending => f.write_str("stamp_pending"),
            Self::Tainted(taint) => write!(f, "tainted:{taint}"),
            Self::Dwell => f.write_str("dwell"),
            Self::Confirming => f.write_str("confirming"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Ledger {
    host: [Option<bool>; 4],
    siblings: [Option<SiblingResult>; 5],
    keeps: Vec<(u16, SiblingResult)>,
    refused: Option<Piece>,
}

impl Ledger {
    const fn new() -> Self {
        Self { host: [None; 4], siblings: [None; 5], keeps: Vec::new(), refused: None }
    }

    fn host(&mut self, pass: HostPass, made: bool) {
        self.host[pass as usize] = Some(made);
        if !made {
            self.refused.get_or_insert(Piece::HostPso(pass));
        }
    }

    fn unavailable(&mut self, piece: Piece) {
        self.refused = Some(piece);
    }

    fn retry(&mut self) -> bool {
        let retried = matches!(self.refused, Some(Piece::Unconfirmed | Piece::Refusing(_)));
        if retried {
            self.refused = None;
        }
        retried
    }

    fn sibling(&mut self, hash: u64, keep: u16, boot_keep: u16, result: SiblingResult) {
        if hash == CULL {
            match self.keeps.iter_mut().find(|(mask, _)| *mask == keep) {
                Some((_, kept)) => *kept = kept.and(result),
                None => self.keeps.push((keep, result)),
            }
            if let (true, Err(refusal)) = (keep == boot_keep, result) {
                self.refused.get_or_insert(Piece::Sibling(hash, refusal));
            }
            return;
        }
        let Some(index) = PROGRAMS.iter().position(|program| *program == hash) else {
            return;
        };
        let kept = &mut self.siblings[index];
        *kept = Some(kept.unwrap_or(Ok(())).and(result));
        if let Err(refusal) = result {
            self.refused.get_or_insert(Piece::Sibling(hash, refusal));
        }
    }

    fn keep(&self, keep: u16) -> Option<SiblingResult> {
        self.keeps.iter().find(|(mask, _)| *mask == keep).map(|(_, result)| *result)
    }

    fn readiness(&self, keep: u16) -> Reason {
        if let Some(piece) = self.refused {
            return Reason::NotReady(piece);
        }
        if let Some(pass) = HostPass::ALL.into_iter().find(|pass| self.host[*pass as usize] != Some(true)) {
            return Reason::NotReady(Piece::HostPso(pass));
        }
        match self.keep(keep) {
            Some(Ok(())) => {}
            Some(Err(refusal)) => return Reason::NotReady(Piece::Keep(keep, refusal)),
            None => return Reason::SiblingPending,
        }
        let made = |hash: u64| PROGRAMS.iter().position(|program| *program == hash).and_then(|index| self.siblings[index]) == Some(Ok(()));
        if EVERY_FRAME.into_iter().all(made) { Reason::None } else { Reason::SiblingPending }
    }

    fn siblings_made(&self, keep: u16) -> u32 {
        let others = self.siblings.iter().filter(|kept| **kept == Some(Ok(()))).count() as u32;
        others + u32::from(self.keep(keep) == Some(Ok(())))
    }

    fn host_made(&self) -> u32 {
        self.host.iter().filter(|made| **made == Some(true)).count() as u32
    }
}

/// What the title thread samples once per token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Inputs {
    pub presents: u64,
    pub rr_denoising: bool,
    pub rr_broken: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenCheck {
    Match,
    Lagged,
    Mismatch,
}

/// What one upscaler evaluate needs from the chain and owes it back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Eval {
    pub raw: bool,
    pub reset: bool,
}

impl Eval {
    pub const STOCK: Self = Self { raw: false, reset: false };
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    pub raw_tokens: u64,
    pub stock_tokens: u64,
    pub transitions: u64,
    pub falls: u64,
    pub tainted_frames: u64,
    pub token_mismatches: u64,
    pub token_lags: u64,
    pub raw_frames_without_rr: u64,
    pub own_resets: u64,
    pub mixed_frames: u64,
    pub compute_form_frames: u64,
    pub dither_splits: u64,
    pub dither_transition_splits: u64,
    pub dither_value_misses: u64,
    pub dither_keyed: u64,
    pub dither_guessed: u64,
    /// Where the newest token stood at dither time against the token of the prepass that followed: one behind, same, one ahead, two ahead, anything else.
    pub dither_lead: [u64; 5],
    pub unreadable_binds: u64,
    /// Frames a boot whose title holds the raw state bound stock, each one a shown mix.
    pub held_title_stock_frames: u64,
}

impl Counters {
    pub const ZERO: Self = Self {
        raw_tokens: 0,
        stock_tokens: 0,
        transitions: 0,
        falls: 0,
        tainted_frames: 0,
        token_mismatches: 0,
        token_lags: 0,
        raw_frames_without_rr: 0,
        own_resets: 0,
        mixed_frames: 0,
        compute_form_frames: 0,
        dither_splits: 0,
        dither_transition_splits: 0,
        dither_value_misses: 0,
        dither_keyed: 0,
        dither_guessed: 0,
        dither_lead: [0; 5],
        unreadable_binds: 0,
        held_title_stock_frames: 0,
    };
}

/// What the render path saw of one title frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sight {
    Prepass,
    Resolve,
    StockOnly,
    SsrVariant,
    PartialTrace,
    ComputeForm,
    Blocked,
    Sibling,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Seen {
    prepass: bool,
    resolve: bool,
    stock_only: bool,
    partial: bool,
    compute_form: bool,
    blocked: bool,
    evaluated: bool,
    judged: bool,
    programs: u8,
    siblings: u8,
    epoch: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Dither {
    token: Token,
    newest: u16,
    transition: bool,
    by_value: bool,
    sibling: bool,
}

impl Seen {
    const fn new(epoch: u64) -> Self {
        Self { prepass: false, resolve: false, stock_only: false, partial: false, compute_form: false, blocked: false, evaluated: false, judged: false, programs: 0, siblings: 0, epoch }
    }

    fn any(self) -> bool {
        self.prepass || self.resolve || self.stock_only || self.partial || self.compute_form || self.blocked
    }

    fn clean(self) -> bool {
        self.prepass && self.resolve && !self.stock_only && !self.partial && !self.blocked
    }
}

/// The app-frame sequence is independent of title counters and generated presents.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BootFrame {
    pub generation: u64,
    pub sequence: u64,
    pub id: u64,
    pub token: Token,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct BeerPasses {
    programs: u8,
    siblings: u8,
    rays: bool,
    energy: u32,
    layers: u32,
    layer_attempts: u32,
}

impl BeerPasses {
    fn ready(self) -> bool {
        self.energy == 1 && EVERY_FRAME.into_iter().all(|program| self.siblings & program_bit(program) != 0)
    }

    fn note(&mut self, note: BootNote) -> Option<Taint> {
        match note {
            BootNote::Dispatch { program, sibling } => {
                let bit = program_bit(program);
                self.programs |= bit;
                if !sibling {
                    return Some(Taint::Refused(crate::rrraw::SIBLING_ABSENT));
                }
                self.siblings |= bit;
            }
            BootNote::Producer(Producer::Rays) => self.rays = true,
            BootNote::Producer(Producer::Energy) if self.rays => self.energy += 1,
            BootNote::Producer(Producer::Energy) => {
                return Some(Taint::Refused("opaque ray words did not submit before the energy resolve"));
            }
            BootNote::Producer(Producer::Layer { recorded }) => {
                self.layer_attempts += 1;
                self.layers += u32::from(recorded);
            }
            BootNote::Refused(why) => return Some(Taint::Refused(why)),
        }
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BeerWork {
    frame: BootFrame,
    recorded: BeerPasses,
    completed: BeerPasses,
    stamp_logged: Option<(bool, bool, u32, u32)>,
    pending_reports: usize,
    /// What the frame shows.
    picture: Picture,
    /// Of a pass all its pictures share.
    failure: Option<Taint>,
}

/// One upscale of a frame, with all that is true of it alone: what another one of the same frame
/// was made from says nothing about it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Picture {
    /// Its evaluate ([`evaluate_id`]); 0 for one Ray Reconstruction did not make.
    id: u64,
    outcome: Outcome,
    /// Why its own distances could not be recorded.
    failure: Option<&'static str>,
    texels: u64,
    /// Whether the trace its distances came from was the frame's own, once the card said so.
    stamp: Option<bool>,
}

impl Picture {
    /// What evaluate `id` of Ray Reconstruction made, with this frame's distances or without.
    pub(crate) fn cleaned(id: u64, distances: bool, failure: Option<&'static str>) -> Self {
        Self { id, outcome: Outcome::reconstructed(distances), failure, ..Self::default() }
    }
}

/// A number for one evaluate of Ray Reconstruction, by which the card reports on its distances.
pub(crate) fn evaluate_id() -> u64 {
    static LAST: AtomicU64 = AtomicU64::new(0);
    LAST.fetch_add(1, Relaxed) + 1
}

/// What became of the title's unfiltered reflections in the picture one submitted frame shows: the
/// largest it upscaled, and of several of that size the last, which is over the others.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// Nothing was upscaled.
    #[default]
    None,
    /// The last clean picture was shown once more.
    Held,
    /// A menu or a map over the world, which hides its reflections.
    Menu,
    /// Shown without Ray Reconstruction.
    Unfiltered,
    /// Cleaned without this frame's distances.
    Flawed,
    Served,
}

/// One frame for [`Beer::judge`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Judged {
    /// Its reports are not all in yet.
    Later,
    /// It says nothing: no traced reflections (an interior), a menu, or no picture of its own.
    Gap,
    /// Cleaned, with a program that is still being made: making it says how it went.
    Unready,
    /// All a raw frame has to have was there ([`BeerWork::raw`]).
    Clean,
    Flawed,
    Unfiltered,
}

impl BeerWork {
    /// `late`: nothing more is waited for.
    fn judged(&self, late: bool) -> Judged {
        let outcome = self.picture.outcome;
        let unstamped = outcome == Outcome::Served && self.failure().is_none() && self.picture.stamp.is_none();
        if self.pending_reports > 0 || unstamped {
            return if late { Judged::Gap } else { Judged::Later };
        }
        if self.completed.programs & program_bit(OPAQUE) == 0 {
            return Judged::Gap;
        }
        match (outcome, self.failure()) {
            (Outcome::None | Outcome::Held | Outcome::Menu, _) => Judged::Gap,
            (Outcome::Unfiltered, _) => Judged::Unfiltered,
            (Outcome::Served, None) if self.raw() => Judged::Clean,
            (Outcome::Served, Some(Taint::Refused(crate::rrraw::SIBLING_ABSENT))) => Judged::Unready,
            (Outcome::Served | Outcome::Flawed, _) => Judged::Flawed,
        }
    }

    /// What is wrong with the picture the frame shows.
    fn failure(&self) -> Option<Taint> {
        self.failure
            .or(self.picture.failure.map(Taint::Refused))
            .or((self.picture.stamp == Some(false)).then_some(Taint::Stamp))
    }

    fn hit(&self) -> bool {
        self.picture.outcome == Outcome::Served
    }

    fn reconstructed(&self) -> bool {
        matches!(self.picture.outcome, Outcome::Served | Outcome::Flawed)
    }

    fn evaluated(self) -> bool {
        self.hit() && self.failure().is_none()
    }

    fn raw(self) -> bool {
        self.evaluated() && self.completed.ready() && self.picture.stamp == Some(true) && self.pending_reports == 0
    }

    fn present_row(self) -> Row {
        let engaged = self.raw();
        let ready = if self.pending_reports == 0 { self.completed.ready() } else { self.recorded.ready() };
        let reason = if let Some(failure) = self.failure() {
            Reason::Tainted(failure)
        } else if engaged {
            Reason::None
        } else if self.evaluated() && ready {
            Reason::StampPending
        } else {
            Reason::RrRefused
        };
        Row {
            token: self.frame.token.raw,
            reason,
            programs_seen: self.recorded.programs,
            siblings_mask: self.recorded.siblings,
            siblings_bound: self.recorded.siblings.count_ones(),
            energy_dispatches: self.recorded.energy,
            layer_dispatches: self.recorded.layers,
            hit_bound: self.hit(),
            stamp_mismatch: u32::from(self.picture.stamp == Some(false)),
            frames_without_rr: u32::from(!self.reconstructed()),
            engaged,
            tainted: u32::from(self.failure().is_some()),
            taint: self.failure(),
            ..Row::UNARMED
        }
    }

    fn layer_counts(&self) -> (u32, u32) {
        (self.completed.layers, self.completed.layer_attempts)
    }

    fn log_stamp_verdict(&mut self) {
        if let Some(matched) = self.picture.stamp && self.pending_reports == 0 {
            let raw = self.raw();
            let (layers_ok, layers_attempted) = self.layer_counts();
            let verdict = (matched, raw, layers_ok, layers_attempted);
            if self.stamp_logged.replace(verdict) == Some(verdict) {
                return;
            }
            tracing::info!(
                frame = self.frame.sequence, generation = self.frame.generation,
                serial = self.frame.id, matched, raw, energy = self.completed.energy,
                layers_ok, layers_attempted,
                evaluate = self.picture.id,
                hit = self.hit(), reconstructed = self.reconstructed(), siblings = self.completed.siblings,
                "LARP_RR_RAW_STAMP_VERDICT"
            );
        }
    }
}

/// How many frames in a row may go wrong while the title hands its reflections on unfiltered
/// before the run goes back to its own: five to ten seconds.
const FAILING_LIMIT: u32 = 300;
/// Traced frames in a row that nothing cleaned, once Ray Reconstruction had cleaned one of this
/// render size: a loading screen or a menu misses none. The last clean picture is shown for the
/// first ones (`LARP_RR_HOLD_FRAMES`).
const UNCLEANED_LIMIT: u32 = 10;
/// How far back the frame is whose reports are in as a rule.
const REPORTED_BACK: u64 = 3;
/// And the one whose missing reports are waited for no longer.
const REPORTS_LATE: u64 = 32;
/// Frames kept.
const KEPT: u64 = 64;
/// Reports kept for evaluates nothing is known of yet: more than are ever under way.
const EARLY: usize = 32;

struct Beer {
    /// Traced frames in a row whose reflections were not cleaned with their own distances.
    failing: u32,
    /// Traced frames in a row that Ray Reconstruction did not clean at all.
    uncleaned: u32,
    /// It cleaned one of this generation without a fault: its passes are made.
    cleaned: bool,
    /// The last frame [`Beer::judge`] is done with.
    judged_to: u64,
    generation: u64,
    next_id: u64,
    frames: std::collections::VecDeque<BeerWork>,
    reports: std::collections::VecDeque<BootReport>,
    /// What the card said of evaluates before their list's own report of them.
    early: std::collections::VecDeque<(u64, bool)>,
}

struct BootReport {
    frame: BootFrame,
    note: BootNote,
    count: Option<(crate::host::QueueFence, ReadCount)>,
}

/// Reads whether a count on the card was above zero, behind its fence.
type ReadCount = Box<dyn Fn() -> Option<bool> + Send>;

#[derive(Clone, Copy)]
pub(crate) enum BootNote {
    Dispatch { program: u64, sibling: bool },
    Producer(Producer),
    /// A pass that could not be recorded.
    Refused(&'static str),
}

impl Beer {
    const fn new() -> Self {
        Self {
            failing: 0, uncleaned: 0, cleaned: false, judged_to: 0, generation: 1, next_id: 0,
            frames: std::collections::VecDeque::new(), reports: std::collections::VecDeque::new(),
            early: std::collections::VecDeque::new(),
        }
    }

    fn frame(&mut self, sequence: u64, knobs: Knobs) -> BootFrame {
        self.frame_in(self.generation, sequence, knobs)
    }

    fn frame_in(&mut self, generation: u64, sequence: u64, knobs: Knobs) -> BootFrame {
        if let Some(work) = self.frames.iter().rev()
            .find(|work| work.frame.sequence == sequence && work.frame.generation == generation)
        {
            return work.frame;
        }
        self.next_id += 1;
        let token = Token {
            title_frame: sequence as u32,
            serial: self.next_id as u16,
            raw: true,
            issued: true,
            knobs,
        };
        let frame = BootFrame { generation, sequence, id: self.next_id, token };
        self.frames.retain(|work| work.frame.sequence.saturating_add(KEPT) >= sequence);
        self.frames.push_back(BeerWork {
            frame, recorded: BeerPasses::default(), completed: BeerPasses::default(),
            stamp_logged: None, pending_reports: 0, picture: Picture::default(), failure: None,
        });
        frame
    }

    fn poll_reports(&mut self) {
        self.poll_reports_with(crate::host::capture_completed);
    }

    fn poll_reports_with(&mut self, completed: impl Fn(usize) -> u64) {
        while let Some(next) = self.reports.front() {
            let ran = match &next.count {
                // The device is gone: its buffers say nothing, and the report counts for nothing.
                Some((fence, _)) if completed(fence.queue) == u64::MAX => Some(false),
                Some((fence, _)) if !fence.reached(&completed) => break,
                Some((_, read)) => read(),
                None => Some(true),
            };
            let report = self.reports.pop_front().unwrap();
            let Some(work) = self.work(report.frame) else { continue };
            work.pending_reports -= 1;
            if ran.is_none() {
                work.failure.get_or_insert(Taint::Refused("the raw indirect count readback failed"));
            }
            if ran == Some(true) && let Some(failure) = work.completed.note(report.note) {
                work.failure.get_or_insert(failure);
            }
            work.log_stamp_verdict();
        }
    }

    /// The card is done with the distances of evaluate `id`. The frame that shows its picture; none
    /// where a larger one, or a later one of its size, lies over it, or its list was thrown away.
    fn completed_stamp(&mut self, id: u64, matched: bool) -> Option<&mut BeerWork> {
        let Some(at) = self.frames.iter().position(|work| work.picture.id == id) else {
            // (Its list may just be being sent.)
            self.early.truncate(EARLY - 1);
            self.early.push_front((id, matched));
            return None;
        };
        let work = &mut self.frames[at];
        work.picture.stamp = Some(work.picture.stamp.unwrap_or(true) && matched);
        Some(work)
    }

    /// `picture`, of `size`, was sent in `frame`: it is the one the frame shows if none larger was.
    fn show(&mut self, frame: BootFrame, size: [u32; 2], picture: Picture) {
        let early = self.early.iter().find(|(id, _)| *id == picture.id).map(|&(_, matched)| matched);
        if let Some(work) = self.work(frame) {
            work.show(size, Picture { stamp: early, ..picture });
            if early.is_some() {
                work.log_stamp_verdict();
            }
        }
    }

    /// Judges every frame up to [`REPORTED_BACK`] behind the last present, each once and in the
    /// order they were submitted. Why raw reflections are to end, once too many in a row went wrong.
    fn judge(&mut self, presented: u64) -> Option<&'static str> {
        let newest = presented.saturating_sub(REPORTED_BACK);
        if newest.saturating_sub(self.judged_to) > KEPT {
            (self.failing, self.uncleaned) = (0, 0);
            self.judged_to = newest - KEPT;
        }
        while self.judged_to < newest {
            let sequence = self.judged_to + 1;
            let judged = self.frames.iter()
                .find(|work| work.frame.generation == self.generation && work.frame.sequence == sequence)
                .map_or(Judged::Gap, |work| work.judged(sequence + REPORTS_LATE <= presented));
            (self.failing, self.uncleaned) = match judged {
                Judged::Later => return None,
                Judged::Gap | Judged::Unready | Judged::Clean => (0, 0),
                Judged::Flawed => (self.failing + 1, 0),
                Judged::Unfiltered => (self.failing + 1, self.uncleaned + 1),
            };
            self.cleaned |= judged == Judged::Clean;
            self.judged_to = sequence;
            if self.cleaned && self.uncleaned >= UNCLEANED_LIMIT {
                return Some("Ray Reconstruction did not run for too many frames in a row");
            }
            if self.failing >= FAILING_LIMIT {
                return Some("the reflections of too many frames in a row could not be used");
            }
        }
        None
    }

    /// Another render size, or the end: what earlier frames still report counts for nothing.
    fn next_generation(&mut self) {
        self.generation += 1;
        (self.failing, self.uncleaned, self.cleaned) = (0, 0, false);
        HISTORY.store(self.generation, Relaxed);
    }

    /// Forgets every frame; what submitted lists still report finds nothing.
    fn leave(&mut self) {
        self.next_generation();
        self.frames.clear();
        self.reports.clear();
        self.early.clear();
    }

    fn work(&mut self, frame: BootFrame) -> Option<&mut BeerWork> {
        self.frames.iter_mut().find(|work| work.frame == frame)
    }
}

static BEER: Mutex<Beer> = Mutex::new(Beer::new());

/// Which pictures Ray Reconstruction's history may hold: those of one generation of raw
/// reflections, or none of them once they ended. 0 in a run without any.
static HISTORY: AtomicU64 = AtomicU64::new(0);

pub(crate) fn history_epoch() -> u64 {
    HISTORY.load(Relaxed)
}

/// How raw reflections stand in this run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum Phase {
    /// The run has none (or the shared state machine of the hooked title, which is not in use).
    None,
    /// The title hands its reflections on unfiltered.
    Raw,
    /// Still so, until the title's next frame reset, which is asked for.
    Asked,
    /// Its own filters were turned on at a frame reset; not yet seen to run.
    Turned,
    /// Its own filters were seen to run.
    Stopped,
}

static PHASE: AtomicU8 = AtomicU8::new(Phase::None as u8);

fn phase() -> Phase {
    [Phase::None, Phase::Raw, Phase::Asked, Phase::Turned, Phase::Stopped][usize::from(PHASE.load(Relaxed))]
}

fn enter(phase: Phase) {
    PHASE.store(phase as u8, Relaxed);
}

fn beer() -> MutexGuard<'static, Beer> {
    BEER.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Whether every frame is a raw one: until the frame reset that ends them.
pub(crate) fn boot_mode() -> bool {
    matches!(phase(), Phase::Raw | Phase::Asked)
}

pub(crate) fn boot_surfaces() -> bool {
    boot_mode() && boot_knobs().guides
}

pub(crate) fn boot_frame() -> Option<BootFrame> {
    boot_mode().then(|| beer().frame(crate::queue::presented() + 1, boot_knobs()))
}

pub(crate) fn boot_generation() -> u64 {
    beer().generation
}

pub(crate) fn reset_boot_generation() {
    if boot_mode() {
        beer().next_generation();
        super::guides::surfaces::clear();
    }
}

fn submitted_boot_frame(beer: &mut Beer, frame: BootFrame) -> BootFrame {
    beer.frame_in(frame.generation, crate::queue::presented() + 1, frame.token.knobs)
}

#[derive(Clone, Copy)]
pub(crate) enum Producer {
    Rays,
    Energy,
    Layer { recorded: bool },
}

/// Credit native work in submission order. A GPU-driven count contributes only
/// after its fence completes and the exact count proves work was dispatched.
pub(crate) fn boot_note(list: &crate::host::HostList, frame: BootFrame, note: BootNote) {
    let count = super::indirect::condition();
    list.after_signal(move |fence| {
        if fence.queue != crate::queues::GRAPHICS || fence.value == u64::MAX {
            return;
        }
        let mut beer = beer();
        if !boot_mode() || frame.generation != beer.generation {
            return;
        }
        let frame = submitted_boot_frame(&mut beer, frame);
        if let Some(work) = beer.work(frame) {
            let _ = work.recorded.note(note);
            work.pending_reports += 1;
            let count = count.map(|count| (fence, Box::new(move || count.nonempty()) as ReadCount));
            beer.reports.push_back(BootReport { frame, note, count });
            beer.poll_reports();
        }
    });
}

pub(crate) fn boot_producer(list: &crate::host::HostList, frame: BootFrame, producer: Producer) {
    boot_note(list, frame, BootNote::Producer(producer));
}

pub(crate) fn poll_boot_reports() {
    if boot_mode() {
        beer().poll_reports();
    }
}

/// A pass of `frame` could not be recorded on `list`; it counts for the frame the list is sent in.
pub(crate) fn boot_refused(list: &crate::host::HostList, frame: BootFrame, why: &'static str) {
    log_refused(why);
    boot_note(list, frame, BootNote::Refused(why));
}

/// Something of a raw frame could not be recorded.
pub(crate) fn log_refused(why: &'static str) {
    static REFUSED: AtomicU64 = AtomicU64::new(0);
    let n = REFUSED.fetch_add(1, Relaxed) + 1;
    if n <= 8 || n.is_power_of_two() {
        tracing::warn!(n, why, "LARP_RR_RAW_REFUSED");
    }
}

impl Outcome {
    /// Of an evaluate of Ray Reconstruction that worked. `hit`: it had the frame's own distances.
    pub(crate) fn reconstructed(hit: bool) -> Self {
        if hit { Self::Served } else { Self::Flawed }
    }
}

impl BeerWork {
    /// `picture`, of `size`, was sent.
    fn show(&mut self, size: [u32; 2], picture: Picture) {
        let texels = u64::from(size[0]) * u64::from(size[1]);
        if texels >= self.picture.texels {
            self.picture = Picture { texels, ..picture };
        }
    }
}

/// The upscale of `frame` to `size` that was just sent left `picture`.
pub(crate) fn boot_evaluated(frame: BootFrame, size: [u32; 2], picture: Picture) {
    let mut beer = beer();
    if !boot_mode() || frame.generation != beer.generation {
        return;
    }
    let frame = submitted_boot_frame(&mut beer, frame);
    beer.show(frame, size, picture);
}

/// `list` has a picture of `size` that Ray Reconstruction did not make, for the frame it is sent in.
pub(crate) fn boot_shown(list: &crate::host::HostList, size: [u32; 2], outcome: Outcome) {
    let Some(frame) = boot_frame() else { return };
    list.after_signal(move |fence| {
        if fence.queue == crate::queues::GRAPHICS && fence.value != u64::MAX {
            boot_evaluated(frame, size, Picture { outcome, ..Picture::default() });
        }
    });
}

/// Every present: ends raw reflections once too many frames in a row went wrong.
pub(super) fn judge() {
    if phase() == Phase::Raw {
        let why = beer().judge(crate::queue::presented());
        if let Some(why) = why {
            stand_down(why);
        }
    }
}

/// What gives the title its own reflection filters back.
#[derive(Clone, Copy)]
pub struct TitleSwitch {
    /// Turns them on, in the title's frame reset: none of its frames is under way there.
    pub turn: fn(),
    /// Whether the title has applied its own filter settings since. It only looks.
    pub turned: fn() -> bool,
}

static SWITCH: OnceLock<TitleSwitch> = OnceLock::new();
static ENDING: Mutex<Ending> = Mutex::new(Ending::new());
static STOOD_DOWN: OnceLock<&'static str> = OnceLock::new();
/// The end took longer than [`OVERDUE_AFTER`]. For good: whatever comes back later, this run stays
/// one that has to be restarted, and its menus say so.
static OVERDUE: AtomicBool = AtomicBool::new(false);
/// Presents after which the title's filters should have been seen again: any until its frame reset
/// is over, and from there on those that show traced reflections. A menu, a map or a loading screen
/// has none, and so nothing to filter.
const OVERDUE_AFTER: u32 = 300;
/// The title's own dispatches are listened to ([`filter_ran`]): from the end of the frame reset to
/// the first of its spatial filter the card ran.
static WATCHING: AtomicBool = AtomicBool::new(false);
/// The title's spatial filter, in its two forms. Raw reflections run neither.
const FILTERS: [u64; 2] = [SPATIAL_FILTER, COMPUTE_TRACE];
/// What traces its reflections once they are its own again.
const TRACES: [u64; 2] = [OPAQUE, SSR_VARIANT];

struct Ending {
    why: &'static str,
    waited: u32,
    /// The frame reset was asked for at the beginning of a frame since the end was: the next one
    /// is taken at that frame's end, where the title has nothing else under way.
    raised: bool,
    /// The last present there was when a frame began behind that reset, which is over by then.
    reset: Option<u64>,
    /// The title's own settings are in force, seen so at every present since this one.
    valid: Option<Valid>,
    /// How often they came into force: the number of the last [`Valid`].
    eras: u64,
    /// The title's filter ran on the card in the [`Self::valid`] of now.
    filtered: bool,
    /// Dispatches of [`FILTERS`] and [`TRACES`] that were sent, in order.
    sent: std::collections::VecDeque<Dispatched>,
}

#[derive(Clone, Copy)]
struct Valid {
    era: u64,
    since: u64,
}

struct Dispatched {
    program: u64,
    /// The [`Valid`] it was recorded in, for one of [`FILTERS`].
    era: Option<u64>,
    fence: crate::host::QueueFence,
    /// For one whose size is the card's: whether it had any.
    count: Option<ReadCount>,
}

impl Ending {
    const fn new() -> Self {
        Self {
            why: "", waited: 0, raised: false, reset: None, valid: None, eras: 0, filtered: false,
            sent: std::collections::VecDeque::new(),
        }
    }

    /// Whether the title's own settings are in force at this present. Where they are not, no
    /// filter that ran before counts any more, nor one that was recorded before they are again.
    fn settle(&mut self, turned: bool, presented: u64) {
        if !turned || self.reset.is_none() {
            (self.valid, self.filtered) = (None, false);
        } else if self.valid.is_none() {
            self.eras += 1;
            self.valid = Some(Valid { era: self.eras, since: presented });
        }
    }

    /// What a filter recorded now can prove. Nothing so soon after the settings came into force:
    /// the title may have written down that frame before.
    fn era(&self, presented: u64) -> Option<u64> {
        self.valid.filter(|valid| presented >= valid.since + REPORTED_BACK).map(|valid| valid.era)
    }

    /// Takes what the card is done with. True if it traced reflections since the last time.
    fn poll(&mut self, completed: impl Fn(usize) -> u64) -> bool {
        let mut traced = false;
        while let Some(next) = self.sent.front() {
            let done = completed(next.fence.queue);
            // The device is gone: nothing more is known, and its buffers are not read.
            if done == u64::MAX || !next.fence.reached(|_| done) {
                break;
            }
            let next = self.sent.pop_front().unwrap();
            if next.count.is_none_or(|read| read() == Some(true)) {
                self.filtered |= next.era.is_some() && next.era == self.valid.map(|valid| valid.era);
                traced |= TRACES.contains(&next.program);
            }
        }
        traced
    }
}

fn ending() -> MutexGuard<'static, Ending> {
    ENDING.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Asks for the end of raw reflections in this run, where a pass they cannot do without failed.
/// Once, for good: the title's frame reset is asked for, and there it gets its own filters back
/// ([`frame_reset`]). Until they are seen to run ([`finish`]) the run counts as one with raw
/// reflections, and the menus hold DLSS and Ray Reconstruction.
pub(crate) fn stand_down(why: &'static str) {
    let mut ending = ending();
    if phase() == Phase::Raw {
        *ending = Ending { why, ..Ending::new() };
        enter(Phase::Asked);
        tracing::warn!(why, "raw reflections: ending, the game's own filters come back at its next frame reset");
    }
}

/// The title's render thread begins a frame. True where its frame reset is to be asked for, to end
/// raw reflections: at the end of this frame, on this thread, with the update thread waiting for it.
/// `can_ask`: that the asking reaches the title.
///
/// This thread also runs the reset. So a frame that begins behind one says that it is over, with
/// all the settings the title applies in it.
pub(crate) fn frame_begins(can_ask: bool) -> bool {
    match phase() {
        Phase::Asked => {
            ending().raised |= can_ask;
            true
        }
        Phase::Turned => {
            let mut ending = ending();
            if ending.reset.is_none() {
                ending.reset = Some(crate::queue::presented());
                WATCHING.store(!OVERDUE.load(Relaxed), Relaxed);
            }
            false
        }
        _ => false,
    }
}

/// Whether the title's frame reset is needed to end them.
#[cfg(test)]
pub(crate) fn reset_wanted() -> bool {
    phase() == Phase::Asked
}

/// The title begins its frame reset. True where raw reflections end with it: every program and
/// pass of the title's is its own from here on. Not with one that was under way, or asked for by
/// something else, when their end was asked for: the title may be updating the next frame meanwhile
/// ([`frame_begins`]). Then the next frame asks again.
///
/// One that comes behind that applies the title's settings once more: whatever was seen of them and
/// of its filter before says nothing about what it leaves, and all of it is to be seen again.
pub(crate) fn frame_reset() -> bool {
    if !matches!(phase(), Phase::Asked | Phase::Turned) {
        return false;
    }
    let mut ending = ending();
    // (Looked at once more: the present may just have ended them.)
    match phase() {
        Phase::Asked if ending.raised => {}
        Phase::Turned => {
            WATCHING.store(false, Relaxed);
            ending.reset = None;
            ending.settle(false, 0);
            ending.sent.clear();
            return false;
        }
        _ => return false,
    }
    if let Some(switch) = SWITCH.get() {
        (switch.turn)();
    }
    let mut beer = beer();
    enter(Phase::Turned);
    ARMED.store(false, Relaxed);
    beer.leave();
    true
}

/// Whether the title's own dispatches are to be told to [`filter_ran`].
#[inline]
pub(crate) fn watching() -> bool {
    WATCHING.load(Relaxed)
}

/// Whether it matters that `program` ran.
pub(crate) fn watched(program: u64) -> bool {
    watching() && (FILTERS.contains(&program) || TRACES.contains(&program))
}

/// The title dispatched `program`, one that is [`watched`], on `list`: it counts once the card has
/// run it with anything to do. (`super::indirect::condition`: the count of an indirect one.)
pub(crate) fn filter_ran(list: &crate::host::HostList, program: u64) {
    let count = super::indirect::condition().map(|count| Box::new(move || count.nonempty()) as ReadCount);
    let era = filter_era(program);
    list.after_signal(move |fence| filter_sent(program, era, fence, count));
}

/// Of a dispatch that is being recorded ([`Ending::era`]).
fn filter_era(program: u64) -> Option<u64> {
    FILTERS.contains(&program).then(|| ending().era(crate::queue::presented())).flatten()
}

fn filter_sent(program: u64, era: Option<u64>, fence: crate::host::QueueFence, count: Option<ReadCount>) {
    if fence.value == u64::MAX || !watching() {
        return;
    }
    let mut ending = ending();
    // One sent this soon may have been written down ahead of the reset.
    if ending.reset.is_some_and(|reset| crate::queue::presented() >= reset + REPORTED_BACK) {
        ending.sent.push_back(Dispatched { program, era, fence, count });
    }
}

/// Every present: true once, when the title filters its reflections itself again. That takes its
/// frame reset to be over, its own settings to be in force, and its filter to have run on the card
/// in a frame recorded with them. Where that takes too long the run stays as it is, for good ([`OVERDUE`]).
pub(super) fn finish() -> bool {
    finish_with(crate::host::capture_completed)
}

fn finish_with(completed: impl Fn(usize) -> u64) -> bool {
    if !matches!(phase(), Phase::Asked | Phase::Turned) || OVERDUE.load(Relaxed) {
        return false;
    }
    let mut ending = ending();
    ending.settle(SWITCH.get().is_none_or(|switch| (switch.turned)()), crate::queue::presented());
    let traced = ending.poll(completed);
    if ending.filtered {
        WATCHING.store(false, Relaxed);
        ending.sent.clear();
        let _ = STOOD_DOWN.set(ending.why);
        // Frames sent before this may still have been unfiltered ones.
        beer().next_generation();
        enter(Phase::Stopped);
        tracing::warn!(why = ending.why, "raw reflections: off for the rest of this run, the game's own filters are back");
        return true;
    }
    ending.waited += u32::from(ending.reset.is_none() || traced);
    if ending.waited >= OVERDUE_AFTER {
        OVERDUE.store(true, Relaxed);
        WATCHING.store(false, Relaxed);
        ending.sent.clear();
        tracing::error!(
            why = ending.why, reset = ending.reset.is_some(), filtered = ending.filtered,
            "raw reflections: the game's own filters did not come back, restart the game"
        );
    }
    false
}

/// Whether raw reflections failed and could not be ended: only a restart helps, whatever is chosen
/// or happens meanwhile.
pub fn overdue() -> bool {
    OVERDUE.load(Relaxed)
}

/// For the tests of the menu, which cannot wait for it: the end was asked for and never came.
#[doc(hidden)]
pub fn overdue_from_now(why: &'static str) {
    stand_down(why);
    OVERDUE.store(true, Relaxed);
}

/// Tells how the title gets its own filters back. Set before the boot is armed.
pub fn on_stand_down(switch: TitleSwitch) {
    let _ = SWITCH.set(switch);
}

/// Why raw reflections ended in this run, if they did and the title filters its own again.
pub fn stood_down() -> Option<&'static str> {
    STOOD_DOWN.get().copied()
}

/// Whether the title's reflections may still come unfiltered: DLSS and Ray Reconstruction stay on
/// for them, whatever is chosen meanwhile.
pub fn running() -> bool {
    matches!(phase(), Phase::Raw | Phase::Asked | Phase::Turned)
}

/// For the settings menu: how raw reflections stand in this run; empty where they are not asked for.
pub fn status() -> String {
    match phase() {
        Phase::Raw => "Active. DLSS and Ray Reconstruction stay on while they run.",
        Phase::Asked | Phase::Turned if overdue() => {
            "A part of them failed and they could not be switched off. Restart the game."
        }
        Phase::Asked | Phase::Turned => "A part of them failed. Switching to the game's own filters.",
        Phase::Stopped => "Stopped for this run, the game's own filters are back. The next start tries again.",
        Phase::None if configured() => "Not active. Needs DLSS with Ray Reconstruction at the start.",
        Phase::None => "",
    }
    .to_owned()
}

/// The textures raw passes read are no longer theirs alone.
static READS_REFUSED: AtomicBool = AtomicBool::new(false);

/// Whether textures of the title's that raw passes read must have memory of their own: as long as
/// any pass may read them, so also while the end of raw reflections waits for the frame reset.
pub(crate) fn isolating() -> bool {
    requested() && reads()
}

/// Whether raw passes may read them.
///
/// A pass looks once before it starts and once more behind every texture it took
/// ([`super::own_memory`]). Textures that share memory are only made once this is false, and what
/// hands one out is behind what published it. So a pass that still finds it true has a texture of
/// before, with memory of its own, which it holds until the card is done with it.
pub(crate) fn reads() -> bool {
    !matches!(phase(), Phase::Turned | Phase::Stopped) && !READS_REFUSED.load(std::sync::atomic::Ordering::SeqCst)
}

/// No raw pass takes another of the title's textures from here on, and raw reflections end. Called
/// before those textures share memory.
pub(crate) fn refuse_reads(why: &'static str) {
    READS_REFUSED.store(true, std::sync::atomic::Ordering::SeqCst);
    stand_down(why);
}

/// Whether this run had raw reflections at its start: what its lists report behind their fence
/// is then listened to for as long as it lasts.
#[inline]
pub(crate) fn ever_armed() -> bool {
    WAS_ARMED.load(Relaxed)
}

/// The card compared the trace an evaluate's distances came from. `serial`: the evaluate's
/// [`evaluate_id`], or the token's serial where the title is hooked.
pub(crate) fn stamped(serial: u64, matched: bool) {
    if boot_mode() {
        let mut beer = beer();
        if let Some(work) = beer.completed_stamp(serial, matched) {
            // The original present may already have logged while its fence was pending.
            work.log_stamp_verdict();
        }
        return;
    }
    if matched {
        return;
    }
    let serial = serial as u16;
    let mut chain = chain();
    let slot = usize::from(serial) % RING;
    if !chain.ring[slot].raw || chain.ring[slot].serial != serial {
        return;
    }
    chain.seen[slot].blocked = true;
    if chain.shown_token == Some(chain.ring[slot]) {
        chain.shown = Some((false, Reason::Tainted(Taint::Stamp)));
    }
    let tainted = chain.current.serial == serial && chain.taint(Taint::Stamp);
    drop(chain);
    count_taint(Taint::Stamp, tainted);
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Chain {
    armed: bool,
    title: TitleMode,
    diagnostics: bool,
    staged: Option<Request>,
    wanted: bool,
    knobs: Knobs,
    boot_keep: u16,
    keep_asked: Option<u16>,
    keep_refused: Option<(u16, Refusal)>,
    ledger: Ledger,
    broken: bool,
    dwell_until: Option<u64>,
    fall_pending: Option<Reason>,
    ring: [Token; RING],
    seen: [Seen; RING],
    judged: Option<Taint>,
    asked: bool,
    epoch: u64,
    clean_run: u32,
    mixed_run: u32,
    raw_run: u32,
    short_falls: u32,
    confirm: u32,
    serial: u16,
    frame: u64,
    current: Token,
    reason: Reason,
    last_reason: Reason,
    streak: u32,
    reset_pending: bool,
    reset_in_eval: bool,
    evaluating: Option<u16>,
    shown: Option<(bool, Reason)>,
    shown_token: Option<Token>,
    dither: Option<Dither>,
    dither_by_guess: bool,
    consumed: Option<Token>,
    prepass_frame: u64,
    resolved_frame: u64,
    frame_tainted: bool,
    falls: Vec<(Reason, u64)>,
    counters: Counters,
}

impl Chain {
    const fn new() -> Self {
        Self {
            armed: false,
            title: TitleMode::Hooks,
            diagnostics: cfg!(feature = "diagnostics"),
            staged: None,
            wanted: false,
            knobs: Knobs::BOOT,
            boot_keep: DEFAULT_KEEP,
            keep_asked: None,
            keep_refused: None,
            ledger: Ledger::new(),
            broken: false,
            dwell_until: None,
            fall_pending: None,
            ring: [Token::STOCK; RING],
            seen: [Seen::new(0); RING],
            judged: None,
            asked: false,
            epoch: 0,
            clean_run: 0,
            mixed_run: 0,
            raw_run: 0,
            short_falls: 0,
            confirm: CONFIRM_FRAMES,
            serial: 0,
            frame: 0,
            current: Token::STOCK,
            reason: Reason::NotArmed,
            last_reason: Reason::NotArmed,
            streak: 0,
            reset_pending: false,
            reset_in_eval: false,
            evaluating: None,
            shown: None,
            shown_token: None,
            dither: None,
            dither_by_guess: false,
            consumed: None,
            prepass_frame: 0,
            resolved_frame: 0,
            frame_tainted: false,
            falls: Vec::new(),
            counters: Counters::ZERO,
        }
    }

    fn arm(&mut self, armed: bool, wanted: bool, knobs: Knobs) {
        self.armed = armed;
        self.wanted = armed && wanted;
        self.knobs = knobs;
        self.boot_keep = knobs.keep;
        self.reason = if armed { Reason::NotWanted } else { Reason::NotArmed };
        self.last_reason = self.reason;
    }

    fn stage(&mut self, request: Request) -> Result<(), StageRefusal> {
        if let Some(refusal) = self.probe().refusal(request) {
            return Err(refusal);
        }
        if let Some(keep) = request.keep {
            self.keep_refused = None;
            self.keep_asked = (self.knobs.keep != keep).then_some(keep);
        }
        self.staged = Some(self.staged.map_or(request, |earlier| request.over(earlier)));
        Ok(())
    }

    fn publish(&mut self) {
        let Some(request) = self.staged else {
            return;
        };
        if let Some(keep) = request.keep.filter(|keep| *keep != self.knobs.keep) {
            match self.ledger.keep(keep) {
                None => return,
                Some(Err(refusal)) => {
                    self.keep_refused = Some((keep, refusal));
                    self.keep_asked = None;
                    self.staged = None;
                    return;
                }
                Some(Ok(())) => self.knobs.keep = keep,
            }
        }
        self.keep_asked = None;
        self.staged = None;
        self.knobs.guides = request.guides.unwrap_or(self.knobs.guides);
        self.knobs.specmv = request.specmv.unwrap_or(self.knobs.specmv);
        if let Some(wanted) = request.wanted {
            self.set_wanted(wanted).ok();
        }
    }

    fn standing(&mut self, inputs: Inputs) -> Reason {
        if !self.armed {
            return Reason::NotArmed;
        }
        if !self.wanted {
            return Reason::NotWanted;
        }
        let readiness = self.ledger.readiness(self.knobs.keep);
        if readiness != Reason::None {
            return readiness;
        }
        if self.broken {
            return Reason::RrBroken;
        }
        if !inputs.rr_denoising {
            return Reason::RrNotDenoising;
        }
        self.fall_pending.take().unwrap_or(Reason::None)
    }

    fn decide(&mut self, inputs: Inputs) -> Reason {
        self.broken |= inputs.rr_broken;
        let standing = self.standing(inputs);
        if standing == Reason::NotWanted || standing == Reason::NotArmed {
            self.dwell_until = None;
            self.fall_pending = None;
            return standing;
        }
        if standing.automatic() && (self.asked || self.dwell_until.is_some()) {
            self.dwell_until = Some(inputs.presents + DWELL_PRESENTS);
        }
        if standing != Reason::None {
            return standing;
        }
        match self.dwell_until {
            Some(until) if inputs.presents < until => Reason::Dwell,
            _ => {
                self.dwell_until = None;
                Reason::None
            }
        }
    }

    fn count_fall(&mut self, cause: Reason) {
        self.counters.falls += 1;
        if let Reason::Tainted(taint) = cause {
            self.short_falls = if self.raw_run < SETTLE_TOKENS { self.short_falls + 1 } else { 1 };
            if self.short_falls >= SHORT_FALLS {
                self.ledger.unavailable(Piece::Refusing(taint));
            }
        }
        match self.falls.iter_mut().find(|(reason, _)| *reason == cause) {
            Some((_, count)) => *count += 1,
            None => self.falls.push((cause, 1)),
        }
    }

    fn judge(&mut self, slot: usize) {
        let (token, seen) = (self.ring[slot], self.seen[slot]);
        if !token.issued || seen.judged {
            return;
        }
        self.seen[slot].judged = true;
        if !seen.any() {
            return;
        }
        if !seen.clean() {
            self.counters.mixed_frames += 1;
        }
        if seen.clean() && seen.compute_form {
            self.counters.compute_form_frames += 1;
        }
        if token.raw {
            let taint = match seen {
                _ if seen.clean() && seen.evaluated => return,
                _ if seen.clean() => Taint::Unevaluated,
                Seen { resolve: true, prepass: false, stock_only: false, partial: false, .. } => Taint::Unverified,
                _ => Taint::TitleDisobeyed,
            };
            if self.taint(taint) {
                self.judged = Some(taint);
            }
        } else if self.asked && seen.epoch == self.epoch {
            self.clean_run = if seen.clean() { self.clean_run.saturating_add(1) } else { 0 };
            self.mixed_run = if seen.clean() { 0 } else { self.mixed_run + 1 };
            if self.mixed_run >= MIXED_LIMIT {
                self.ledger.unavailable(Piece::Unconfirmed);
            }
        }
    }

    fn slot_of(&self, observed: u32) -> Option<usize> {
        (0..RING)
            .filter(|slot| self.ring[*slot].issued && self.ring[*slot].title_frame == observed)
            .min_by_key(|slot| self.serial.wrapping_sub(self.ring[*slot].serial))
    }

    fn token_of(&self, observed: Option<u32>) -> Token {
        observed.and_then(|observed| self.slot_of(observed)).map_or(self.current, |slot| self.ring[slot])
    }

    fn sight(&mut self, observed: Option<u32>, sight: Sight) -> Token {
        if !self.current.issued {
            return Token::STOCK;
        }
        let slot = match observed {
            Some(observed) => self.slot_of(observed),
            None => Some(usize::from(self.current.serial) % RING),
        };
        let Some(slot) = slot else {
            self.counters.token_mismatches += 1;
            self.taint(Taint::TokenMismatch);
            return Token::STOCK;
        };
        let seen = &mut self.seen[slot];
        match sight {
            Sight::Prepass => seen.prepass = true,
            Sight::Resolve => seen.resolve = true,
            Sight::StockOnly | Sight::SsrVariant => seen.stock_only = true,
            Sight::PartialTrace => seen.partial = true,
            Sight::ComputeForm => seen.compute_form = true,
            Sight::Blocked => seen.blocked = true,
            Sight::Sibling => {}
        }
        self.ring[slot]
    }

    fn frame_of(&self, token: Token) -> u64 {
        self.frame.wrapping_sub(u64::from(self.serial.wrapping_sub(token.serial)))
    }

    fn ring_values(&self) -> [Option<u32>; RING] {
        std::array::from_fn(|back| {
            let token = self.ring[usize::from(self.serial.wrapping_sub((RING - 1 - back) as u16)) % RING];
            token.issued.then_some(token.title_frame)
        })
    }

    fn issue(&mut self, title_frame: u32, inputs: Inputs) -> Token {
        let was = self.current;
        let same_entry = was.issued && was.title_frame == title_frame;
        if !same_entry {
            self.judge(usize::from(self.serial.wrapping_add(1)) % RING);
            self.publish();
        }
        let reason = self.decide(inputs);
        let asked = reason == Reason::None;
        if asked != self.asked {
            self.asked = asked;
            self.epoch = self.epoch.wrapping_add(1);
            self.clean_run = 0;
            self.mixed_run = 0;
        }
        let reason = if asked && self.clean_run < self.confirm { Reason::Confirming } else { reason };
        let raw = reason == Reason::None;
        if same_entry && was.raw == raw && was.knobs == self.knobs {
            self.reason = reason;
            if !raw {
                self.last_reason = reason;
            }
            return was;
        }
        if was.raw && !raw && reason != Reason::NotWanted {
            self.count_fall(reason);
        }
        if same_entry {
            self.judge(usize::from(self.serial.wrapping_add(1)) % RING);
            self.ring[usize::from(was.serial) % RING] = Token::STOCK;
            self.seen[usize::from(was.serial) % RING] = Seen::new(self.epoch);
        }
        self.serial = self.serial.wrapping_add(1);
        self.frame += 1;
        self.raw_run = if raw { self.raw_run.saturating_add(1) } else { 0 };
        let token = Token { title_frame, serial: self.serial, raw, issued: true, knobs: self.knobs };
        let changed = was.issued && (was.raw != raw || (raw && was.knobs != token.knobs));
        if changed {
            self.counters.transitions += 1;
            self.reset_pending = true;
            self.streak = 1;
        } else {
            self.streak = self.streak.saturating_add(1);
        }
        if raw {
            self.counters.raw_tokens += 1;
        } else {
            self.counters.stock_tokens += 1;
            self.counters.held_title_stock_frames += u64::from(self.title == TitleMode::Beer && !same_entry);
            self.last_reason = reason;
        }
        self.ring[usize::from(self.serial) % RING] = token;
        self.seen[usize::from(self.serial) % RING] = Seen::new(self.epoch);
        self.current = token;
        self.reason = reason;
        self.frame_tainted = false;
        token
    }

    #[cfg(test)]
    fn self_issue(&mut self, observed: u32, inputs: Inputs, dither: bool) -> Option<Token> {
        let unexplained = self.title == TitleMode::Beer && !(dither && self.dither_by_guess) && self.slot_of(observed).is_none();
        unexplained.then(|| self.issue(observed, inputs))
    }

    fn taint(&mut self, taint: Taint) -> bool {
        if !self.current.raw {
            return false;
        }
        self.fall_pending.get_or_insert(Reason::Tainted(taint));
        self.reset_pending = true;
        self.streak = 0;
        if !self.frame_tainted {
            self.frame_tainted = true;
            self.counters.tainted_frames += 1;
        }
        true
    }

    fn holds(&self, token: Token) -> bool {
        token.issued && self.ring[usize::from(token.serial) % RING] == token
    }

    fn bind(&mut self, program: u64, observed: u32) -> Token {
        let bit = program_bit(program);
        if bit == 0 || !self.current.issued {
            return Token::STOCK;
        }
        let token = if program == OPAQUE {
            match self.check_prepass(observed) {
                TokenCheck::Mismatch => Token::STOCK,
                TokenCheck::Match | TokenCheck::Lagged => self.slot_of(observed).map_or(Token::STOCK, |slot| self.ring[slot]),
            }
        } else {
            self.sight(Some(observed), Sight::Sibling)
        };
        if !token.issued {
            return token;
        }
        let slot = usize::from(token.serial) % RING;
        self.seen[slot].programs |= bit;
        if program == OPAQUE {
            self.prepass_frame = self.prepass_frame.max(self.frame_of(token));
            self.settle_dither(slot);
        }
        token
    }

    fn previous(&self) -> Token {
        let serial = self.serial.wrapping_sub(1);
        let token = self.ring[usize::from(serial) % RING];
        if token.issued && token.serial == serial { token } else { Token::STOCK }
    }

    fn bind_unreadable(&mut self, program: u64) -> bool {
        if program_bit(program) == 0 || !self.current.issued {
            return false;
        }
        self.seen[usize::from(self.current.serial) % RING].blocked = true;
        self.counters.unreadable_binds += 1;
        self.taint(Taint::Binding)
    }

    fn bind_dither(&mut self, observed: Option<u32>) -> Token {
        if !self.current.issued {
            return Token::STOCK;
        }
        let previous = self.previous();
        let valued =
            observed.filter(|_| !self.dither_by_guess).and_then(|observed| self.slot_of(observed)).map(|slot| self.ring[slot]);
        let token = match valued {
            Some(token) => token,
            None if self.current.raw && !previous.raw => previous,
            None => self.current,
        };
        match valued {
            Some(_) => self.counters.dither_keyed += 1,
            None => self.counters.dither_guessed += 1,
        }
        self.dither = Some(Dither {
            token,
            newest: self.serial,
            transition: valued.is_none() && self.current.raw != previous.raw,
            by_value: valued.is_some(),
            sibling: false,
        });
        token
    }

    fn settle_dither(&mut self, slot: usize) {
        let Some(dither) = self.dither.take() else {
            return;
        };
        let frame = self.ring[slot];
        let bit = program_bit(MATERIAL);
        self.seen[slot].programs |= bit;
        if dither.sibling {
            self.seen[slot].siblings |= bit;
        }
        let lead = match dither.newest.wrapping_sub(frame.serial) {
            u16::MAX => 0,
            ahead @ 0..=2 => usize::from(ahead) + 1,
            _ => 4,
        };
        self.counters.dither_lead[lead] += 1;
        if dither.by_value && dither.token != frame {
            self.counters.dither_value_misses += 1;
            self.dither_by_guess = true;
        }
        if dither.token.raw == frame.raw {
            return;
        }
        if dither.transition && frame.raw {
            self.counters.dither_transition_splits += 1;
            return;
        }
        self.seen[slot].partial = true;
        self.counters.dither_splits += 1;
        self.taint(Taint::Split);
    }

    fn bound(&mut self, program: u64, token: Token) {
        if program == MATERIAL {
            if let Some(dither) = self.dither.as_mut().filter(|dither| dither.token == token) {
                dither.sibling = true;
            }
        } else if self.holds(token) {
            self.seen[usize::from(token.serial) % RING].siblings |= program_bit(program);
        }
    }

    fn resolved(&mut self, observed: u32, readable: bool) -> Token {
        let token = self.sight(Some(observed), if readable { Sight::Resolve } else { Sight::Blocked });
        self.consumed = token.issued.then_some(token);
        if token.issued {
            self.resolved_frame = self.frame_of(token);
        }
        token
    }

    fn clock(&self) -> Option<u64> {
        next_clock(self.prepass_frame, self.resolved_frame)
    }

    fn evaluating_token(&self) -> Token {
        self.evaluating
            .map(|serial| self.ring[usize::from(serial) % RING])
            .filter(|token| token.raw && self.evaluating == Some(token.serial))
            .unwrap_or(Token::STOCK)
    }

    fn masks(&self) -> (u8, u8) {
        let token = self.shown_token.filter(|token| self.holds(*token)).unwrap_or(self.current);
        let seen = self.seen[usize::from(token.serial) % RING];
        (seen.programs, seen.siblings)
    }

    fn row(&self) -> Row {
        let (token, reason) = self.shown.unwrap_or((self.current.raw, self.reason));
        let (programs_seen, siblings_mask) = self.masks();
        Row {
            token,
            reason,
            programs_seen,
            siblings_mask,
            siblings_bound: siblings_mask.count_ones(),
            engaged: self.current.raw,
            totals: self.counters,
            ..Row::UNARMED
        }
    }

    fn check_prepass(&mut self, observed: u32) -> TokenCheck {
        let current = self.current;
        if !current.issued {
            return TokenCheck::Match;
        }
        let token = self.sight(Some(observed), Sight::Prepass);
        if token == current {
            return TokenCheck::Match;
        }
        if token.issued {
            self.counters.token_lags += 1;
            return TokenCheck::Lagged;
        }
        TokenCheck::Mismatch
    }

    fn holds_raw(&self, token: Token) -> bool {
        token.raw && self.holds(token)
    }

    fn shown_as(&self, raw: bool) -> (bool, Reason) {
        match (raw, self.current.raw) {
            (true, _) => (true, Reason::None),
            (false, true) => (false, self.last_reason),
            (false, false) => (false, self.reason),
        }
    }

    fn begin_eval(&mut self, consumed: Token) -> Eval {
        let reset = std::mem::take(&mut self.reset_pending) || self.reset_in_eval;
        self.reset_in_eval = reset;
        let raw = self.holds_raw(consumed);
        self.evaluating = raw.then_some(consumed.serial);
        self.shown = Some(self.shown_as(raw));
        self.shown_token = self.holds(consumed).then_some(consumed);
        Eval { raw, reset }
    }

    fn other_upscaler_ran(&mut self, consumed: Token) {
        let raw = self.holds_raw(consumed);
        self.shown = Some(self.shown_as(raw));
        self.shown_token = self.holds(consumed).then_some(consumed);
        if raw {
            self.seen[usize::from(consumed.serial) % RING].evaluated = true;
            self.fall_pending.get_or_insert(Reason::RrRefused);
            self.reset_pending = true;
            self.streak = 0;
            self.counters.raw_frames_without_rr += 1;
        }
    }

    fn evaluated(&mut self, reconstructed: Option<bool>) -> bool {
        if let Some(serial) = self.evaluating.take() {
            let slot = usize::from(serial) % RING;
            self.seen[slot].evaluated |= self.ring[slot].serial == serial;
        }
        let own_reset = std::mem::take(&mut self.reset_in_eval);
        if own_reset {
            match reconstructed {
                Some(_) => self.counters.own_resets += 1,
                None => self.reset_pending = true,
            }
        }
        let raw = self.shown.is_some_and(|(raw, _)| raw);
        if raw && reconstructed != Some(true) {
            self.fall_pending.get_or_insert(Reason::RrRefused);
            self.reset_pending = true;
            self.streak = 0;
            if reconstructed == Some(false) {
                self.counters.raw_frames_without_rr += 1;
            }
        }
        !own_reset
    }

    fn set_wanted(&mut self, wanted: bool) -> Result<(), &'static str> {
        if !self.armed {
            return Err("rr_raw needs a boot armed with LARP_RR_RAW=1");
        }
        match (self.title, wanted) {
            (TitleMode::Full, true) => return Err("title_full"),
            (TitleMode::Beer, false) => return Err("title_beer"),
            _ => {}
        }
        if self.wanted != wanted {
            self.wanted = wanted;
            self.dwell_until = None;
            self.fall_pending = None;
        }
        if wanted && self.ledger.retry() {
            self.short_falls = 0;
            self.mixed_run = 0;
            self.dwell_until = None;
            self.fall_pending = None;
        }
        Ok(())
    }

    fn probe(&self) -> Probe {
        Probe {
            armed: self.armed,
            wanted: self.wanted,
            engaged: self.current.raw,
            streak: self.streak,
            reason: if self.current.raw { self.last_reason } else { self.reason },
            knobs: self.current_knobs(),
            keep_asked: self.keep_asked,
            keep_refused: self.keep_refused,
            diagnostics: self.diagnostics,
            title: self.title,
            staged: self.staged.is_some(),
        }
    }

    fn current_knobs(&self) -> Knobs {
        if self.current.issued { self.current.knobs } else { self.knobs }
    }
}

/// What the hot swap reads to settle and acknowledge an `rr_raw` request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Probe {
    pub armed: bool,
    pub wanted: bool,
    pub engaged: bool,
    pub streak: u32,
    pub reason: Reason,
    pub knobs: Knobs,
    pub keep_asked: Option<u16>,
    pub keep_refused: Option<(u16, Refusal)>,
    pub diagnostics: bool,
    pub title: TitleMode,
    pub staged: bool,
}

impl Probe {
    pub const UNARMED: Self = Self {
        armed: false,
        wanted: false,
        engaged: false,
        streak: 0,
        reason: Reason::NotArmed,
        knobs: Knobs::BOOT,
        keep_asked: None,
        keep_refused: None,
        diagnostics: cfg!(feature = "diagnostics"),
        title: TitleMode::Hooks,
        staged: false,
    };

    /// Whether the chain has held the asked state for the settle count of consecutive clean tokens, with no request still staged.
    pub fn settled(&self, want_raw: bool) -> bool {
        self.armed && !self.staged && self.engaged == want_raw && self.streak >= SETTLE_TOKENS
    }

    /// Why this boot refuses the request whole, if it does.
    pub fn refusal(&self, request: Request) -> Option<StageRefusal> {
        if !self.armed {
            return Some(StageRefusal::NotArmed);
        }
        match (self.title, request.wanted) {
            (TitleMode::Full, Some(true)) => return Some(StageRefusal::TitleFull),
            (TitleMode::Beer, Some(_)) => return Some(StageRefusal::TitleBeer),
            _ => {}
        }
        (!self.knobs.selectable(self.diagnostics, request)).then_some(StageRefusal::Diagnostics)
    }
}

fn next_clock(prepass: u64, resolved: u64) -> Option<u64> {
    match (prepass, resolved) {
        (0, 0) => None,
        _ if prepass > resolved => Some(prepass),
        _ => Some(resolved + 1),
    }
}

/// One value per token still in the ring, found again only by the token that stored it.
pub struct PerToken<T> {
    slots: [Option<(u16, T)>; RING],
}

impl<T> PerToken<T> {
    pub const fn new() -> Self {
        Self { slots: [const { None }; RING] }
    }

    pub fn put(&mut self, token: Token, value: T) {
        self.slots[usize::from(token.serial) % RING] = Some((token.serial, value));
    }

    pub fn get(&self, token: Token) -> Option<&T> {
        self.slots[usize::from(token.serial) % RING]
            .as_ref()
            .filter(|(serial, _)| *serial == token.serial)
            .map(|(_, value)| value)
    }

    pub fn clear(&mut self) {
        self.slots = [const { None }; RING];
    }
}

/// The raw fields of one flicker row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Row {
    pub token: bool,
    pub reason: Reason,
    /// One bit per program of `PROGRAMS`, in that order, that was dispatched under the token whose image the present shows.
    pub programs_seen: u8,
    /// The same bits for the programs that bound their raw sibling under that token.
    pub siblings_mask: u8,
    pub siblings_bound: u32,
    pub energy_dispatches: u32,
    pub layer_dispatches: u32,
    pub hit_bound: bool,
    pub stamp_mismatch: u32,
    pub token_mismatch: u32,
    pub title_disobeyed: u32,
    pub tainted: u32,
    pub ssr_variant: u32,
    pub frames_without_rr: u32,
    pub words: Option<Words>,
    /// Whether the newest issued token is raw, which is what a hot-swap acknowledgement reports as engaged.
    pub engaged: bool,
    /// The last taint that tainted a frame since the previous present.
    pub taint: Option<Taint>,
    /// The counters of the whole boot as they stood at this present.
    pub totals: Counters,
}

/// One late count from the opt-in word-counting host pass, tagged with the serial of the token it ran under.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Words {
    pub serial: u16,
    pub sentinel: u32,
    pub canon_nan: u32,
}

struct Measured<T>(Option<T>);

impl<T: fmt::Display> fmt::Display for Measured<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            Some(value) => value.fmt(f),
            None => f.write_str("none"),
        }
    }
}

impl Row {
    pub const UNARMED: Self = Self {
        token: false,
        reason: Reason::NotArmed,
        programs_seen: 0,
        siblings_mask: 0,
        siblings_bound: 0,
        energy_dispatches: 0,
        layer_dispatches: 0,
        hit_bound: false,
        stamp_mismatch: 0,
        token_mismatch: 0,
        title_disobeyed: 0,
        tainted: 0,
        ssr_variant: 0,
        frames_without_rr: 0,
        words: None,
        engaged: false,
        taint: None,
        totals: Counters::ZERO,
    };
}

impl fmt::Display for Row {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "raw_token={} raw_reason={} raw_siblings_bound={} raw_energy_dispatches={} raw_layer_dispatches={} \
             raw_hit_bound={} raw_stamp_mismatch={} raw_token_mismatch={} raw_title_disobeyed={} raw_tainted={} \
             raw_ssr_variant={} raw_frames_without_rr={} raw_sentinel_words={} raw_canon_nan_words={} \
             raw_words_serial={} raw_programs_seen={} raw_siblings_mask={} raw_engaged={} raw_taint={} \
             raw_transitions_total={} raw_tainted_total={} raw_frames_without_rr_total={} raw_dither_keyed={} \
             raw_dither_guessed={} raw_dither_behind1={} raw_dither_same={} raw_dither_ahead1={} raw_dither_ahead2={} \
             raw_dither_other={} raw_dither_splits={} raw_dither_transition_splits={} raw_dither_value_misses={} \
             raw_held_title_stock_total={}",
            u8::from(self.token),
            self.reason,
            self.siblings_bound,
            self.energy_dispatches,
            self.layer_dispatches,
            u8::from(self.hit_bound),
            self.stamp_mismatch,
            self.token_mismatch,
            self.title_disobeyed,
            self.tainted,
            self.ssr_variant,
            self.frames_without_rr,
            Measured(self.words.map(|words| words.sentinel)),
            Measured(self.words.map(|words| words.canon_nan)),
            Measured(self.words.map(|words| words.serial)),
            self.programs_seen,
            self.siblings_mask,
            u8::from(self.engaged),
            Measured(self.taint),
            self.totals.transitions,
            self.totals.tainted_frames,
            self.totals.raw_frames_without_rr,
            self.totals.dither_keyed,
            self.totals.dither_guessed,
            self.totals.dither_lead[0],
            self.totals.dither_lead[1],
            self.totals.dither_lead[2],
            self.totals.dither_lead[3],
            self.totals.dither_lead[4],
            self.totals.dither_splits,
            self.totals.dither_transition_splits,
            self.totals.dither_value_misses,
            self.totals.held_title_stock_frames,
        )
    }
}

struct Present {
    energy: AtomicU32,
    layers: AtomicU32,
    hit_bound: AtomicU32,
    stamp_mismatch: AtomicU32,
    token_mismatch: AtomicU32,
    title_disobeyed: AtomicU32,
    tainted: AtomicU32,
    ssr_variant: AtomicU32,
    without_rr: AtomicU32,
}

static PRESENT: Present = Present {
    energy: AtomicU32::new(0),
    layers: AtomicU32::new(0),
    hit_bound: AtomicU32::new(0),
    stamp_mismatch: AtomicU32::new(0),
    token_mismatch: AtomicU32::new(0),
    title_disobeyed: AtomicU32::new(0),
    tainted: AtomicU32::new(0),
    ssr_variant: AtomicU32::new(0),
    without_rr: AtomicU32::new(0),
};

static WORDS: Mutex<Option<Words>> = Mutex::new(None);

static ARMED: AtomicBool = AtomicBool::new(false);
static CURRENT: AtomicU64 = AtomicU64::new(0);
static KEEP_ASKED: AtomicU32 = AtomicU32::new(u32::MAX);
static WANTED: AtomicU8 = AtomicU8::new(WANTED_FROM_BOOT);
static CHAIN: Mutex<Chain> = Mutex::new(Chain::new());
static READINESS_SAID: Mutex<Option<Reason>> = Mutex::new(None);
static TAINT_SAID: Mutex<Option<Taint>> = Mutex::new(None);
static TAINT_SHOWN: Mutex<Option<Taint>> = Mutex::new(None);
static ARM_BITS: AtomicU32 = AtomicU32::new(0);
static ARM_DECIDED: AtomicBool = AtomicBool::new(false);
/// Whether this run was armed; it stays so after raw reflections ended ([`stand_down`]).
static WAS_ARMED: AtomicBool = AtomicBool::new(false);
/// What the settings ask ([`ask`]): [`ASKED_BY_ENV`] before they are read.
static ASKED: AtomicU8 = AtomicU8::new(ASKED_BY_ENV);
const ASKED_BY_ENV: u8 = 0;
const ASKED_OFF: u8 = 1;
const ASKED_ON: u8 = 2;

const WANTED_FROM_BOOT: u8 = 0;
const WANTED_OFF: u8 = 1;
const WANTED_ON: u8 = 2;

fn chain() -> MutexGuard<'static, Chain> {
    CHAIN.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    match ASKED.load(Relaxed) {
        ASKED_OFF => Mode::Off,
        ASKED_ON => Mode::Wanted,
        _ => *MODE.get_or_init(|| parse_mode(std::env::var("LARP_RR_RAW").ok().as_deref())),
    }
}

/// Asks for raw reflections (the setting `raw_reflections`, or `LARP_RR_RAW` over it). Taken at
/// the start and kept for the run.
pub fn ask(on: bool) {
    ASKED.store(if on { ASKED_ON } else { ASKED_OFF }, Relaxed);
}

#[cfg(not(feature = "diagnostics"))]
fn boot_knobs() -> Knobs {
    Knobs::BOOT
}

/// Diagnostics builds take a keep mask and the specular motion from `LARP_RR_RAW_KEEP` and `LARP_RR_RAW_SPECMV`.
#[cfg(feature = "diagnostics")]
fn boot_knobs() -> Knobs {
    static KNOBS: OnceLock<Knobs> = OnceLock::new();
    *KNOBS.get_or_init(|| {
        let read = |name: &str| std::env::var(name).ok();
        let keep = read("LARP_RR_RAW_KEEP");
        let (knobs, refused) = Knobs::asked(keep.as_deref(), read("LARP_RR_RAW_SPECMV").as_deref());
        if let Some(why) = refused {
            tracing::warn!("{}", keep_refused_line(keep.as_deref().unwrap_or_default(), why, knobs.keep));
        }
        knobs
    })
}

/// The keep mask this boot starts with.
pub fn boot_keep() -> u16 {
    boot_knobs().keep
}

/// Whether raw programs and passes are to be made: the flag asked for them and arming has not failed.
pub fn preparing() -> bool {
    requested() && preparing_for(true, armed(), ARM_DECIDED.load(Relaxed))
}

fn preparing_for(requested: bool, armed: bool, arm_decided: bool) -> bool {
    requested && (armed || !arm_decided)
}

#[cfg(any(test, feature = "diagnostics"))]
fn keep_refused_line(asked: &str, why: KeepError, used: u16) -> String {
    let asked: String = asked.chars().filter(|c| c.is_ascii_alphanumeric()).take(8).collect();
    format!("LARP_RR_RAW_KEEP_REFUSED asked={asked} reason={why} keep={used:03x}")
}

fn arm_line(ok: bool, report: ArmReport, siblings: u32, host_pso: u32, reason: &str) -> String {
    format!(
        "LARP_RR_RAW_ARM ok={} sites={:07b} hooks={:02b} title={} siblings={siblings}/5 host_pso={host_pso}/4 reason={}",
        u8::from(ok),
        report.sites & ArmReport::ALL_SITES,
        report.hooks & ArmReport::ALL_HOOKS,
        report.title,
        reason.replace(char::is_whitespace, "_"),
    )
}

fn sibling_line(hash: u64, keep: u16, result: SiblingResult) -> String {
    if hash == CULL {
        format!("LARP_RR_RAW_SIBLING hash={hash:016x} keep={keep:03x} result={}", Shown(result))
    } else {
        format!("LARP_RR_RAW_SIBLING hash={hash:016x} result={}", Shown(result))
    }
}

/// Whether the player asks for raw reflections.
pub fn configured() -> bool {
    mode() != Mode::Off
}

/// Whether this run has raw reflections: once the start decided, whether it was armed; before,
/// and where nothing is started (preparing shaders), whether they are asked for and can be had.
pub fn requested() -> bool {
    if ARM_DECIDED.load(Relaxed) {
        return WAS_ARMED.load(Relaxed);
    }
    configured() && crate::rr::own_choice() && crate::dlss::dlss_chosen()
        && (!crate::vendor::selected() || crate::vendor::nvidia())
}

/// This run has no raw reflections, whatever is asked for from here on.
pub fn decline() {
    ARM_DECIDED.store(true, Relaxed);
}

/// Whether this boot is armed: the flag asked for it and the title-state report was complete.
#[inline]
pub fn armed() -> bool {
    ARMED.load(Relaxed)
}

/// Arms the raw chain for this boot from the title-state report; false leaves every token stock.
pub fn arm(report: ArmReport) -> bool {
    arm_when(configured(), report)
}

fn arm_when(asked: bool, report: ArmReport) -> bool {
    if !asked {
        return false;
    }
    let armed = report.complete();
    let reason = if armed { "ok" } else { report.reason };
    let wanted = wanted_at_boot(mode(), report.title);
    let (siblings, host_pso) = {
        let mut chain = chain();
        chain.title = report.title;
        chain.arm(armed, wanted, boot_knobs());
        (chain.ledger.siblings_made(chain.boot_keep), chain.ledger.host_made())
    };
    ARM_BITS.store(report.bits(), Relaxed);
    if armed {
        WANTED.store(if wanted { WANTED_ON } else { WANTED_OFF }, Relaxed);
    }
    ARMED.store(armed, Relaxed);
    if armed && report.title == TitleMode::Beer && wanted {
        HISTORY.store(boot_generation(), Relaxed);
        enter(Phase::Raw);
    }
    WAS_ARMED.store(armed, Relaxed);
    ARM_DECIDED.store(true, Relaxed);
    tracing::info!("{}", arm_line(armed, report, siblings, host_pso, reason));
    if armed {
        say_readiness(&chain());
    }
    armed
}

/// Decides the title frame that publishes this reflection frame counter; true asks the title for the raw state, which the frame token follows only after `CONFIRM_FRAMES` frames were seen in it.
pub fn issue_token(title_frame: u32) -> bool {
    if !armed() {
        return false;
    }
    issue_with(|chain, inputs| Some(chain.issue(title_frame, inputs)))
}

fn wanted_at_boot(mode: Mode, title: TitleMode) -> bool {
    match title {
        TitleMode::Hooks => mode == Mode::Wanted,
        TitleMode::Full => false,
        TitleMode::Beer => mode != Mode::Off,
    }
}

fn issue_with(issue: impl FnOnce(&mut Chain, Inputs) -> Option<Token>) -> bool {
    let inputs = Inputs {
        presents: crate::queue::presented(),
        rr_denoising: crate::rr::ready(),
        rr_broken: crate::rr::given_up(),
    };
    let (token, judged, asked, compute_form, wanted) = {
        let mut chain = chain();
        let before = chain.counters.compute_form_frames;
        let token = issue(&mut chain, inputs);
        let counted = chain.counters.compute_form_frames;
        (token, chain.judged.take(), chain.asked, (counted != before).then_some(counted), chain.wanted)
    };
    let Some(token) = token else {
        return asked;
    };
    CURRENT.store(token.pack(), Relaxed);
    WANTED.store(if wanted { WANTED_ON } else { WANTED_OFF }, Relaxed);
    if let Some(frames) = compute_form.filter(|frames| frames.is_power_of_two()) {
        tracing::info!("LARP_RR_RAW_COMPUTE_FORM frames={frames}");
    }
    if let Some(taint) = judged {
        count_taint(taint, true);
    }
    asked
}

/// The decision the last `issue_token` returned and how many times it has changed this boot.
pub fn decision() -> (bool, u64) {
    if !armed() {
        return (false, 0);
    }
    if boot_mode() {
        return (true, boot_generation());
    }
    let chain = chain();
    (chain.asked, chain.epoch)
}

/// Whether raw is wanted right now (`LARP_RR_RAW=1` at boot, or the last `rr_raw` hot swap).
pub fn wanted() -> bool {
    match WANTED.load(Relaxed) {
        WANTED_ON => true,
        WANTED_OFF => false,
        _ => mode() == Mode::Wanted,
    }
}

/// The token of the frame being recorded; stock on an unarmed boot.
#[inline]
pub fn frame_token() -> Token {
    if !armed() {
        return Token::STOCK;
    }
    boot_frame().map_or_else(|| Token::unpack(CURRENT.load(Relaxed)), |frame| frame.token)
}

/// The keep mask a hot swap asked for whose cull program is not made yet.
#[inline]
pub fn keep_asked() -> Option<u16> {
    u16::try_from(KEEP_ASKED.load(Relaxed)).ok()
}

fn say_readiness(chain: &Chain) {
    if !armed() {
        return;
    }
    let readiness = chain.ledger.readiness(chain.knobs.keep);
    if readiness == Reason::SiblingPending || matches!(readiness, Reason::NotReady(Piece::HostPso(_)) if chain.ledger.refused.is_none()) {
        return;
    }
    let mut said = READINESS_SAID.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if *said == Some(readiness) {
        return;
    }
    *said = Some(readiness);
    let report = ArmReport::from_bits(ARM_BITS.load(Relaxed));
    let ready = readiness == Reason::None;
    let reason = if ready { "ok".to_owned() } else { readiness.to_string() };
    tracing::info!(
        "{}",
        arm_line(ready, report, chain.ledger.siblings_made(chain.knobs.keep), chain.ledger.host_made(), &reason)
    );
}

/// Records how making the raw program of `hash` went; one refusal keeps the boot stock.
pub fn note_sibling(hash: u64, keep: u16, result: SiblingResult) {
    if !preparing() {
        return;
    }
    let result = faulted(fault(), hash, result);
    tracing::info!("{}", sibling_line(hash, keep, result));
    let mut chain = chain();
    chain.ledger.sibling(hash, keep, boot_keep(), result);
    if hash == CULL && chain.keep_asked == Some(keep) {
        KEEP_ASKED.store(u32::MAX, Relaxed);
    }
    stand_down_if_refused(&chain);
    say_readiness(&chain);
}

/// A program or pass that cannot be made will not be made later in the run either.
fn stand_down_if_refused(chain: &Chain) {
    if chain.ledger.refused.is_some() {
        stand_down("a program or pass of theirs could not be made");
    }
}

/// Records whether the host pass's pipeline was made; a failure keeps the boot stock.
pub fn note_host_pso(pass: HostPass, made: bool) {
    if !preparing() {
        return;
    }
    let mut chain = chain();
    chain.ledger.host(pass, made);
    stand_down_if_refused(&chain);
    say_readiness(&chain);
}

/// Keeps the boot stock because the capture stamps need the host's own acceleration structure compaction, which is off.
pub fn note_own_compaction_off() {
    if !preparing() {
        return;
    }
    let mut chain = chain();
    chain.ledger.unavailable(Piece::OwnCompactionOff);
    say_readiness(&chain);
}

/// Records that a program bound its raw sibling under this token, for the row of the present that shows it.
pub fn note_bound(program: u64, token: Token) {
    if !armed() {
        return;
    }
    chain().bound(program, token);
}

/// The token a dispatch of one of the four programs that carry the frame counter binds under, found by that counter; the
/// program is recorded on the token. A counter that could not be read binds stock, is counted and taints a raw frame.
pub fn bind(program: u64, observed: Option<u32>) -> Token {
    if !armed() {
        return Token::STOCK;
    }
    let Some(observed) = observed else {
        let tainted = chain().bind_unreadable(program);
        count_taint(Taint::Binding, tainted);
        return Token::STOCK;
    };
    let (token, split, line) = {
        let mut chain = chain();
        let (before, was_tainted) = (chain.counters, chain.frame_tainted);
        let token = chain.bind(program, observed);
        if chain.counters.token_mismatches != before.token_mismatches {
            count_stray(&chain, Some(observed), was_tainted);
        }
        let after = chain.counters;
        (token, (after.dither_splits != before.dither_splits).then_some(chain.current.raw), dither_line(before, after))
    };
    if let Some(tainted) = split {
        count_taint(Taint::Split, tainted);
    }
    if let Some(line) = line {
        tracing::warn!("{line}");
    }
    token
}

const DITHER_LINES: u64 = 8;
const DITHER_PERIOD: u64 = 1024;

fn dither_line(before: Counters, after: Counters) -> Option<String> {
    let settled = |counters: Counters| counters.dither_lead.iter().sum::<u64>();
    let events = after.dither_splits + after.dither_transition_splits + after.dither_value_misses;
    let kind = if settled(after) == settled(before) {
        return None;
    } else if after.dither_splits != before.dither_splits {
        "split"
    } else if after.dither_transition_splits != before.dither_transition_splits {
        "transition"
    } else if after.dither_value_misses != before.dither_value_misses {
        "value_miss"
    } else if settled(after) == 1 {
        "first"
    } else if settled(after) % DITHER_PERIOD == 0 {
        "count"
    } else {
        return None;
    };
    let [behind1, same, ahead1, ahead2, other] = after.dither_lead;
    (matches!(kind, "first" | "count") || events <= DITHER_LINES).then(|| {
        format!(
            "LARP_RR_RAW_DITHER kind={kind} keyed={} guessed={} behind1={behind1} same={same} ahead1={ahead1} ahead2={ahead2} \
             other={other} splits={} transition_splits={} value_misses={}",
            after.dither_keyed,
            after.dither_guessed,
            after.dither_splits,
            after.dither_transition_splits,
            after.dither_value_misses,
        )
    })
}

/// The token the dither binds under. It carries no frame counter of its own: it takes the token of the value its table
/// holds when one explains it, else it is raw only when the newest two tokens are, and the next opaque prepass checks it.
pub fn bind_dither(observed: Option<u32>) -> Token {
    if !armed() {
        return Token::STOCK;
    }
    chain().bind_dither(observed)
}

pub(crate) fn forget_resolve() {
    chain().consumed = None;
}

/// Records the opaque resolve of the frame that published this counter; the next evaluate runs under the token returned.
pub fn resolved(observed: u32, readable: bool) -> Token {
    if !armed() {
        return Token::STOCK;
    }
    let token = {
        let mut chain = chain();
        let (strays, was_tainted) = (chain.counters.token_mismatches, chain.frame_tainted);
        let token = chain.resolved(observed, readable);
        if !readable {
            chain.consumed = None;
        }
        if chain.counters.token_mismatches != strays {
            count_stray(&chain, Some(observed), was_tainted);
        }
        token
    };
    if token.raw && !readable {
        taint(Taint::Binding);
    }
    token
}

/// The frame number the trace recorded after this present must carry: the newest prepass seen, or the frame after the last resolve.
pub fn clock() -> Option<u64> {
    if !armed() {
        return None;
    }
    chain().clock()
}

/// The raw token of the evaluate begun last; stock when that evaluate is not raw.
pub fn evaluating() -> Token {
    if !armed() {
        return Token::STOCK;
    }
    chain().evaluating_token()
}

pub fn note_energy() {
    if !armed() {
        return;
    }
    PRESENT.energy.fetch_add(1, Relaxed);
}

pub fn note_layer() {
    if !armed() {
        return;
    }
    PRESENT.layers.fetch_add(1, Relaxed);
}

/// Whether `LARP_RR_RAW_WORDS=1` asks the host passes of a diagnostics build to count sentinel and
/// canonical-NaN words on an armed boot.
pub fn words_asked() -> bool {
    if !cfg!(any(test, feature = "diagnostics")) {
        return false;
    }
    static ASKED: OnceLock<bool> = OnceLock::new();
    armed() && *ASKED.get_or_init(|| std::env::var("LARP_RR_RAW_WORDS").ok().as_deref().and_then(parse_switch) == Some(true))
}

/// Reports a count of all-ones and canonical-NaN words read back from the host pass of the token with this serial.
pub fn note_words(words: Words) {
    if armed() {
        *WORDS.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(words);
    }
}

pub fn note_hit_bound(bound: bool) {
    if !armed() {
        return;
    }
    PRESENT.hit_bound.fetch_or(1 + u32::from(!bound), Relaxed);
}

/// Taints the frame being recorded: counted, RR is reset on the next evaluate and the next token is stock.
pub fn taint(taint: Taint) {
    if !armed() {
        return;
    }
    let tainted = chain().taint(taint);
    count_taint(taint, tainted);
}

fn count_taint(taint: Taint, tainted: bool) {
    let counted = match taint {
        Taint::TokenMismatch => Some(&PRESENT.token_mismatch),
        Taint::TitleDisobeyed => Some(&PRESENT.title_disobeyed),
        Taint::Stamp => Some(&PRESENT.stamp_mismatch),
        Taint::SsrVariant => Some(&PRESENT.ssr_variant),
        Taint::Binding | Taint::Unverified | Taint::Unevaluated | Taint::Split | Taint::Refused(_) => None,
    };
    if let Some(counted) = counted {
        counted.fetch_add(1, Relaxed);
    }
    if tainted {
        PRESENT.tainted.fetch_add(1, Relaxed);
        *TAINT_SHOWN.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(taint);
    }
    let mut said = TAINT_SAID.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if *said != Some(taint) {
        *said = Some(taint);
        match taint {
            Taint::Refused(why) => tracing::warn!("LARP_RR_RAW_TAINT what=refused why=\"{why}\" tainted={tainted}"),
            other => tracing::warn!("LARP_RR_RAW_TAINT what={other} tainted={tainted}"),
        }
    }
}

/// The token of the title frame that published this reflection frame counter; the latest token when no value is given or no token in the ring has it.
pub fn token_of(observed: Option<u32>) -> Token {
    if !armed() {
        return Token::STOCK;
    }
    chain().token_of(observed)
}

/// Records what the render path saw on the frame that published this reflection frame counter, and returns that frame's token.
pub fn note_sight(observed: Option<u32>, sight: Sight) -> Token {
    if !armed() {
        return Token::STOCK;
    }
    let token = {
        let mut chain = chain();
        let (strays, was_tainted) = (chain.counters.token_mismatches, chain.frame_tainted);
        let token = chain.sight(observed, sight);
        if chain.counters.token_mismatches != strays {
            count_stray(&chain, observed, was_tainted);
        }
        token
    };
    if token.raw {
        match sight {
            Sight::StockOnly | Sight::PartialTrace => taint(Taint::TitleDisobeyed),
            Sight::SsrVariant => taint(Taint::SsrVariant),
            Sight::Blocked => taint(Taint::Binding),
            Sight::Prepass | Sight::Resolve | Sight::ComputeForm | Sight::Sibling => {}
        }
    }
    token
}

fn stray_line(n: u64, value: Option<u32>, ring: [Option<u32>; RING]) -> String {
    let shown = |value: Option<u32>| value.map_or_else(|| "-".to_owned(), |value| value.to_string());
    format!("LARP_RR_RAW_UNEXPLAINED n={n} value={} ring={}", shown(value), ring.map(shown).join(","))
}

fn count_stray(chain: &Chain, observed: Option<u32>, was_tainted: bool) {
    PRESENT.token_mismatch.fetch_add(1, Relaxed);
    if chain.frame_tainted && !was_tainted {
        PRESENT.tainted.fetch_add(1, Relaxed);
    }
    if chain.counters.token_mismatches <= 8 {
        tracing::warn!("{}", stray_line(chain.counters.token_mismatches, observed, chain.ring_values()));
    }
}

/// What the program with this hash means to the raw chain; none on an unarmed boot and for every other program.
pub fn role_of(program: u64) -> Option<Role> {
    if !armed() {
        return None;
    }
    role_in(program, &STOCK_ONLY)
}

/// The count of tokens issued up to this one: a frame number that never wraps, for a token still in the ring.
pub fn frame_of(token: Token) -> u64 {
    if !armed() || !token.issued {
        return 0;
    }
    chain().frame_of(token)
}

/// The fault `LARP_RR_RAW_FAULT` asks for; always none without the diagnostics feature.
pub fn fault() -> Option<Fault> {
    if !cfg!(feature = "diagnostics") {
        return None;
    }
    static FAULT: OnceLock<Option<Fault>> = OnceLock::new();
    *FAULT.get_or_init(|| std::env::var("LARP_RR_RAW_FAULT").ok().as_deref().and_then(parse_fault))
}

/// Compares the frame counter in the opaque prepass constants with the tokens in the ring.
pub fn check_prepass(observed_title_frame: u32) -> TokenCheck {
    if !armed() {
        return TokenCheck::Match;
    }
    let mut chain = chain();
    let (strays, was_tainted) = (chain.counters.token_mismatches, chain.frame_tainted);
    let check = chain.check_prepass(observed_title_frame);
    if chain.counters.token_mismatches != strays {
        count_stray(&chain, Some(observed_title_frame), was_tainted);
    }
    check
}

/// Whether the upscaler evaluate that follows the last opaque resolve reads raw colour, and whether the chain asks it to reset history.
pub fn begin_eval(reconstruction_capable: bool) -> Eval {
    if !armed() {
        return Eval::STOCK;
    }
    let mut chain = chain();
    let consumed = chain.consumed.take().unwrap_or(Token::STOCK);
    if reconstruction_capable {
        return chain.begin_eval(consumed);
    }
    let before = chain.counters.raw_frames_without_rr;
    chain.other_upscaler_ran(consumed);
    if chain.counters.raw_frames_without_rr != before {
        PRESENT.without_rr.fetch_add(1, Relaxed);
    }
    Eval::STOCK
}

/// Reports how the evaluate ended; false means the result must not count as an RR fallback.
pub fn evaluated(reconstructed: Option<bool>) -> bool {
    if !armed() {
        return true;
    }
    let mut chain = chain();
    let before = chain.counters.raw_frames_without_rr;
    let counts = chain.evaluated(reconstructed);
    if reconstructed != Some(true) {
        PRESENT.hit_bound.store(0, Relaxed);
        PRESENT.energy.store(0, Relaxed);
        if chain.shown.is_some_and(|(raw, _)| raw) {
            chain.shown = Some((false, Reason::RrRefused));
        }
    }
    if chain.counters.raw_frames_without_rr != before {
        PRESENT.without_rr.fetch_add(1, Relaxed);
    }
    counts
}

/// Validates and stages a whole hot-swap request under one lock; it takes effect, with its reset, at the next distinct title frame.
pub fn stage(request: Request) -> Result<(), StageRefusal> {
    if !armed() {
        return Err(StageRefusal::NotArmed);
    }
    let mut chain = chain();
    chain.stage(request)?;
    KEEP_ASKED.store(chain.keep_asked.map_or(u32::MAX, u32::from), Relaxed);
    Ok(())
}

pub fn probe() -> Probe {
    if !armed() {
        return Probe::UNARMED;
    }
    let mut probe = chain().probe();
    if boot_mode() {
        let beer = beer();
        let submitted = crate::queue::presented();
        if let Some(work) = beer.frames.iter().filter(|work| {
            work.frame.generation == beer.generation && work.frame.sequence <= submitted && work.picture.stamp.is_some()
        }).max_by_key(|work| work.frame.sequence) {
            probe.engaged = work.raw();
            probe.reason = work.failure().map_or(
                if work.raw() { Reason::None } else { Reason::RrRefused },
                Reason::Tainted,
            );
            let mut sequence = work.frame.sequence;
            while beer.frames.iter().any(|previous| previous.frame.generation == beer.generation
                && previous.frame.sequence == sequence && previous.raw()) {
                probe.streak += 1;
                sequence = sequence.saturating_sub(1);
            }
        } else {
            probe.reason = Reason::Confirming;
        }
    }
    probe
}

pub fn counters() -> Counters {
    chain().counters
}

/// Takes the raw fields of the present that just ended; none on a boot that is not armed.
pub fn present_row() -> Option<Row> {
    if !armed() {
        return None;
    }
    if boot_mode() {
        crate::rrraw::poll_stamps();
        let beer = beer();
        let sequence = crate::queue::presented();
        let work = beer.frames.iter().rev().find(|work| work.frame.sequence == sequence);
        return Some(Row {
            words: WORDS.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).take(),
            ..work.copied().map_or(Row::UNARMED, BeerWork::present_row)
        });
    }
    let take = |counter: &AtomicU32| counter.swap(0, Relaxed);
    let row = chain().row();
    Some(Row {
        energy_dispatches: take(&PRESENT.energy),
        layer_dispatches: take(&PRESENT.layers),
        hit_bound: take(&PRESENT.hit_bound) == 1,
        stamp_mismatch: take(&PRESENT.stamp_mismatch),
        token_mismatch: take(&PRESENT.token_mismatch),
        title_disobeyed: take(&PRESENT.title_disobeyed),
        tainted: take(&PRESENT.tainted),
        ssr_variant: take(&PRESENT.ssr_variant),
        frames_without_rr: take(&PRESENT.without_rr),
        words: WORDS.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).take(),
        taint: TAINT_SHOWN.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).take(),
        ..row
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn cull_has_its_own_role_but_keeps_the_sibling_bit() {
        assert_eq!(role_in(CULL, &STOCK_ONLY), Some(Role::Cull));
        assert_eq!(role_in(CULL, &[]), Some(Role::Cull));
        assert_eq!(role_in(CULL, &[CULL]), Some(Role::StockOnly));
        assert_eq!(program_bit(CULL), 1 << 3);
    }

    const RAN: BootNote = BootNote::Dispatch { program: OPAQUE, sibling: true };

    const SIZE: [u32; 2] = [2560, 1440];

    /// What the card ran for one whole raw frame, in its order.
    const WHOLE: [BootNote; 4] = [
        RAN,
        BootNote::Producer(Producer::Rays),
        BootNote::Dispatch { program: MATERIAL, sibling: true },
        BootNote::Producer(Producer::Energy),
    ];

    /// Frame `sequence` was sent, with `notes` in it, and `shown` in the order it was upscaled.
    fn sent_with(beer: &mut Beer, sequence: u64, notes: &[BootNote], shown: &[([u32; 2], Outcome)]) {
        let frame = beer.frame(sequence, Knobs::BOOT);
        let work = beer.work(frame).unwrap();
        for &note in notes {
            if let Some(failure) = work.completed.note(note) {
                work.failure.get_or_insert(failure);
            }
        }
        for &(size, outcome) in shown {
            work.show(size, Picture { outcome, stamp: Some(true), ..Picture::default() });
        }
    }

    /// Frame `sequence` was sent: it traced reflections, and its upscale ended with `outcome`.
    fn sent(beer: &mut Beer, sequence: u64, outcome: Outcome) {
        let frame = beer.frame(sequence, Knobs::BOOT);
        let first = beer.work(frame).unwrap().completed.programs == 0;
        sent_with(beer, sequence, if first { &WHOLE } else { &[] }, &[(SIZE, outcome)]);
    }

    /// Sends frames with `outcome` and judges at every present; the frame it ended at.
    fn run(beer: &mut Beer, sequences: std::ops::Range<u64>, outcome: Outcome) -> Option<u64> {
        sequences.into_iter().find(|&sequence| {
            sent(beer, sequence, outcome);
            beer.judge(sequence).is_some()
        })
    }

    #[test]
    fn beer_ends_with_the_tenth_traced_frame_in_a_row_that_nothing_cleaned() {
        let mut beer = Beer::new();
        assert_eq!(run(&mut beer, 1..20, Outcome::Served), None);
        assert_eq!(run(&mut beer, 20..29, Outcome::Unfiltered), None, "nine");
        assert_eq!(run(&mut beer, 29..40, Outcome::Served), None, "a clean one starts the count again");
        assert_eq!(run(&mut beer, 40..80, Outcome::Unfiltered), Some(49 + REPORTED_BACK), "known once its reports are in");
    }

    #[test]
    fn beer_counts_a_frame_once_however_often_it_is_upscaled() {
        let mut beer = Beer::new();
        run(&mut beer, 1..20, Outcome::Served);
        for sequence in 20..25 {
            for _ in 0..10 {
                sent(&mut beer, sequence, Outcome::Unfiltered);
                assert_eq!(beer.judge(sequence), None);
            }
        }
        assert_eq!(beer.uncleaned, 2, "20 and 21, with 24 the last one shown");
    }

    #[test]
    fn beer_judges_in_the_order_of_the_frames_not_of_their_reports() {
        let mut beer = Beer::new();
        run(&mut beer, 1..20, Outcome::Served);
        for sequence in 20..40 {
            sent(&mut beer, sequence, Outcome::Unfiltered);
            let frame = beer.frame(sequence, Knobs::BOOT);
            beer.work(frame).unwrap().pending_reports = usize::from(sequence == 20);
            assert_eq!(beer.judge(sequence), None, "frame 20 has not reported");
        }
        let first = beer.frame(20, Knobs::BOOT);
        beer.work(first).unwrap().pending_reports = 0;
        assert!(beer.judge(39).is_some());
        assert_eq!(beer.judged_to, 29);

        // Reports that never come end the streak, not the run.
        let mut beer = Beer::new();
        run(&mut beer, 1..20, Outcome::Served);
        for sequence in 20..29 {
            sent(&mut beer, sequence, Outcome::Unfiltered);
        }
        let lost = beer.frame(29, Knobs::BOOT);
        beer.work(lost).unwrap().pending_reports = 1;
        assert_eq!(run(&mut beer, 30..39, Outcome::Unfiltered), None);
        assert_eq!(run(&mut beer, 39..29 + REPORTS_LATE, Outcome::Served), None);
        assert_eq!((beer.judged_to, beer.uncleaned), (28, 9));
        assert_eq!(run(&mut beer, 29 + REPORTS_LATE..80, Outcome::Served), None);
    }

    #[test]
    fn beer_never_ends_in_a_menu_a_map_or_a_loading_screen() {
        for cleaned in [false, true] {
            let mut beer = Beer::new();
            if cleaned {
                run(&mut beer, 1..100, Outcome::Served);
            }
            run(&mut beer, 100..109, Outcome::Unfiltered);
            // Upscaled without Ray Reconstruction, and nothing traced.
            for sequence in 109..2000 {
                let frame = beer.frame(sequence, Knobs::BOOT);
                beer.show(frame, SIZE, Picture { outcome: Outcome::Unfiltered, ..Picture::default() });
                assert_eq!(beer.judge(sequence), None);
            }
            // Nothing upscaled, or nothing at all.
            assert_eq!(run(&mut beer, 2000..2500, Outcome::None), None);
            assert_eq!(beer.judge(90_000), None);
            assert_eq!((beer.uncleaned, beer.failing), (0, 0));
        }
    }

    /// How frame 1 of a run is judged.
    fn judged(notes: &[BootNote], shown: &[([u32; 2], Outcome)]) -> Judged {
        let mut beer = Beer::new();
        sent_with(&mut beer, 1, notes, shown);
        beer.frames[0].judged(false)
    }

    #[test]
    fn beer_calls_only_a_whole_raw_frame_clean() {
        let served = [(SIZE, Outcome::Served)];
        let [ran, rays, material, energy] = WHOLE;
        assert_eq!(judged(&WHOLE, &served), Judged::Clean);
        for (what, notes) in [
            ("no material resolve", &[ran, rays, energy][..]),
            ("no energy", &[ran, rays, material]),
            ("energy twice", &[ran, rays, material, energy, energy]),
            ("energy ahead of its rays", &[ran, material, energy, rays]),
        ] {
            assert_eq!(judged(notes, &served), Judged::Flawed, "{what}");
            let mut beer = Beer::new();
            let ended = (1..400).find(|&sequence| {
                sent_with(&mut beer, sequence, notes, &served);
                beer.judge(sequence).is_some()
            });
            assert_eq!(ended, Some(u64::from(FAILING_LIMIT) + REPORTED_BACK), "{what}");
            assert!(!beer.cleaned, "{what}");
        }
        assert_eq!(judged(&WHOLE[1..], &served), Judged::Gap, "nothing traced");
        assert_eq!(judged(&WHOLE, &[(SIZE, Outcome::Flawed)]), Judged::Flawed);
    }

    #[test]
    fn beer_judges_the_picture_that_is_seen_in_either_order_of_the_upscales() {
        let small = [640, 360];
        for (large, inset, expected) in [
            (Outcome::Served, Outcome::Unfiltered, Judged::Clean),
            (Outcome::Unfiltered, Outcome::Served, Judged::Unfiltered),
            (Outcome::Menu, Outcome::Served, Judged::Gap),
            (Outcome::Held, Outcome::Flawed, Judged::Gap),
        ] {
            let mut shown = [(SIZE, large), (small, inset)];
            assert_eq!(judged(&WHOLE, &shown), expected);
            shown.reverse();
            assert_eq!(judged(&WHOLE, &shown), expected);
        }
        // Of one size the last lies over the others.
        for (first, last, expected) in [
            (Outcome::Served, Outcome::Unfiltered, Judged::Unfiltered),
            (Outcome::Unfiltered, Outcome::Served, Judged::Clean),
            (Outcome::Unfiltered, Outcome::Held, Judged::Gap),
        ] {
            assert_eq!(judged(&WHOLE, &[(SIZE, first), (SIZE, last)]), expected);
        }
    }

    #[test]
    fn beer_never_ends_in_a_menu_over_a_traced_world() {
        let mut beer = Beer::new();
        assert_eq!(run(&mut beer, 1..20, Outcome::Served), None);
        assert_eq!(run(&mut beer, 20..29, Outcome::Unfiltered), None);
        assert_eq!(run(&mut beer, 29..2000, Outcome::Menu), None);
        assert_eq!((beer.uncleaned, beer.failing), (0, 0));
        // And of the last clean picture shown once more neither.
        assert_eq!(run(&mut beer, 2000..2100, Outcome::Held), None);
    }

    #[test]
    fn beer_waits_longer_before_the_first_clean_frame_of_a_size() {
        let mut beer = Beer::new();
        let end = u64::from(FAILING_LIMIT) + REPORTED_BACK;
        assert_eq!(run(&mut beer, 1..1000, Outcome::Unfiltered), Some(end), "a cold cutscene may make its passes");
        let mut beer = Beer::new();
        run(&mut beer, 1..20, Outcome::Served);
        beer.next_generation();
        assert_eq!(run(&mut beer, 20..200, Outcome::Unfiltered), None, "and so may another render size");
    }

    #[test]
    fn beer_counts_what_was_cleaned_wrongly_but_not_a_program_still_being_made() {
        for (failure, ends) in [
            (Some(Taint::Refused(crate::rrraw::SIBLING_ABSENT)), false),
            (Some(Taint::Refused("no energy")), true),
            (Some(Taint::Stamp), true),
            (None, false),
        ] {
            let mut beer = Beer::new();
            let ended = (1..400).any(|sequence| {
                sent(&mut beer, sequence, Outcome::Served);
                let frame = beer.frame(sequence, Knobs::BOOT);
                beer.work(frame).unwrap().failure = failure;
                beer.judge(sequence).is_some()
            });
            assert_eq!((ended, beer.cleaned), (ends, failure.is_none()), "{failure:?}");
        }
        assert_eq!(run(&mut Beer::new(), 1..400, Outcome::Flawed), Some(u64::from(FAILING_LIMIT) + REPORTED_BACK));
    }

    #[test]
    fn beer_forgets_the_frames_of_the_render_size_before() {
        let mut beer = Beer::new();
        run(&mut beer, 1..20, Outcome::Served);
        for sequence in 20..29 {
            sent(&mut beer, sequence, Outcome::Unfiltered);
        }
        let old = beer.frame(28, Knobs::BOOT);
        beer.next_generation();
        assert_eq!(beer.judge(28), None);
        // A list of the old size that comes last: `boot_evaluated` leaves it out by this.
        assert_ne!(old.generation, beer.generation);
        assert_eq!(run(&mut beer, 29..60, Outcome::Unfiltered), None);
        assert!(!beer.cleaned);
        beer.leave();
        assert_eq!((beer.failing, beer.uncleaned, beer.frames.len(), beer.reports.len()), (0, 0, 0, 0));
    }

    #[test]
    fn beer_reads_a_count_only_behind_its_fence_and_never_after_the_device_is_gone() {
        for (done, reads, waits, programs) in [(6, 0, 1, 0), (7, 1, 0, program_bit(OPAQUE)), (u64::MAX, 0, 0, 0)] {
            let read = std::sync::Arc::new(AtomicU32::new(0));
            let mut beer = Beer::new();
            let frame = beer.frame(5, Knobs::BOOT);
            beer.work(frame).unwrap().pending_reports = 1;
            let fence = crate::host::QueueFence { queue: crate::queues::GRAPHICS, value: 7 };
            let count = read.clone();
            beer.reports.push_back(BootReport {
                frame,
                note: RAN,
                count: Some((fence, Box::new(move || {
                    count.fetch_add(1, Relaxed);
                    Some(true)
                }))),
            });
            beer.poll_reports_with(|_| done);
            let work = beer.work(frame).unwrap();
            assert_eq!((work.pending_reports, work.completed.programs, work.failure), (waits, programs, None), "{done}");
            assert_eq!(read.load(Relaxed), reads, "{done}");
        }
    }

    /// Runs the test it is called from in a process of its own, with raw reflections asked for;
    /// true in that process.
    pub(crate) fn alone(case: &str, env: &[(&str, &str)]) -> bool {
        if std::env::var_os(case).is_some() {
            return true;
        }
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command.args(["--exact", std::thread::current().name().unwrap(), "--nocapture"])
            .env_remove("LARP_UPSCALER").env_remove("LARP_RR")
            .env(case, "1").env("LARP_RR_RAW", "1").envs(env.iter().copied());
        let output = command.output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success() && stdout.contains("1 passed;"),
            "{stdout}{}", String::from_utf8_lossy(&output.stderr));
        false
    }

    pub(crate) fn arm_beer() {
        crate::rr::ask(Some(true));
        assert!(arm(ArmReport { sites: ArmReport::ALL_SITES, hooks: 0, title: TitleMode::Beer, reason: "ok" }));
    }

    static TURNS: AtomicU32 = AtomicU32::new(0);
    static TURNED: AtomicBool = AtomicBool::new(false);

    /// The title's side of the end, for a test in a process of its own.
    fn switch() {
        on_stand_down(TitleSwitch {
            turn: || {
                assert!(boot_mode(), "turned before any pass of ours is left out");
                TURNS.fetch_add(1, Relaxed);
            },
            turned: || TURNED.load(Relaxed),
        });
    }

    /// The title's `program` went to the card with fence value `value`; `count`: what the card
    /// finds in the count of an indirect one.
    fn dispatched(program: u64, value: u64, count: Option<bool>) {
        let fence = crate::host::QueueFence { queue: crate::queues::GRAPHICS, value };
        filter_sent(program, filter_era(program), fence, count.map(|ran| Box::new(move || Some(ran)) as ReadCount));
    }

    /// Ray Reconstruction and DLSS stay on whatever is chosen, and nothing says that raw
    /// reflections are over.
    fn held() {
        for other in [crate::dlss::OWN, crate::dlss::FSR, crate::dlss::XESS] {
            crate::dlss::ask_upscaler(Some(other));
            assert!(crate::dlss::dlss_chosen(), "DLSS stays on");
        }
        for scale in [None, Some(1.0 / 3.0), Some(0.5), Some(1.0)] {
            crate::dlss::ask_scale(scale);
            assert!(crate::dlss::dlss_chosen() && crate::rr::asked(), "a quality change keeps both");
        }
        assert!(running() && stood_down().is_none());
    }

    #[test]
    fn beer_leaves_the_run_at_a_frame_reset_and_holds_the_menus_until_the_title_filters_again() {
        if !alone("LARP_TEST_RR_RAW_STAND_DOWN", &[]) {
            return;
        }
        stand_down("too early");
        assert!(!reset_wanted(), "an unarmed run has nothing to end");
        assert_eq!((history_epoch(), running(), ever_armed()), (0, false, false));
        assert!(configured() && !requested(), "it needs Ray Reconstruction on");
        crate::rr::ask(Some(true));
        assert!(requested() && isolating());
        crate::dlss::ask_upscaler(Some(crate::dlss::FSR));
        assert!(!requested(), "and DLSS");
        crate::dlss::ask_upscaler(None);
        switch();
        arm_beer();
        assert!(boot_mode() && requested() && preparing() && running() && ever_armed() && isolating());
        assert_eq!(history_epoch(), boot_generation());

        crate::rr::ask(Some(false));
        assert!(crate::rr::asked() && !crate::rr::own_choice(), "Ray Reconstruction stays on, the choice is kept");
        held();
        assert!(!reset_wanted() && !frame_begins(true) && !frame_reset(), "none of these ends it, nor does a reset for them");
        assert_eq!(TURNS.load(Relaxed), 0);

        let old = boot_frame().unwrap();
        crate::rr::eval_failed(0xBAD0_0001);
        assert!(reset_wanted() && boot_mode(), "one refused frame ends it, at the next frame reset");
        assert!(reads() && isolating(), "until then its passes run, on textures of their own");
        crate::rr::creation_failed();
        note_host_pso(HostPass::Energy, false);
        assert_eq!(ending().why, "Ray Reconstruction refused a frame", "the first reason stays");
        held();
        assert!(!finish());

        let epoch = history_epoch();
        assert!(!frame_reset(), "one that was under way already: the next frame may be too");
        assert!(frame_begins(false) && !frame_reset(), "nor one that something else asked for");
        assert!(boot_mode() && isolating() && TURNS.load(Relaxed) == 0);
        assert!(frame_begins(true) && frame_reset() && !frame_reset());
        assert_eq!(TURNS.load(Relaxed), 1);
        assert!(!armed() && !boot_mode() && !preparing() && requested(), "what was made for this run stays valid");
        assert!(!reads() && !isolating());
        assert_eq!((boot_frame(), role_of(OPAQUE)), (None, None));
        assert!(history_epoch() > epoch, "the unfiltered history is dropped");
        boot_evaluated(old, [2560, 1440], served(1));
        assert!(beer().frames.is_empty(), "a list of before that comes late counts for nothing");

        // Its settings are in force, but the reset is not over, and no filter of its ran.
        TURNED.store(true, Relaxed);
        assert!(!watching());
        dispatched(SPATIAL_FILTER, 1, None);
        assert!(ending().sent.is_empty() && !finish_with(|_| 1));
        assert!(!frame_begins(true) && watched(SPATIAL_FILTER) && watched(OPAQUE) && !watched(CULL));
        assert!(!finish_with(|_| 1));
        dispatched(SPATIAL_FILTER, 2, None);
        assert!(ending().sent.is_empty(), "so soon it may have been written down ahead of the reset");
        crate::queue::present_for_test(REPORTED_BACK);

        dispatched(SPATIAL_FILTER, 10, Some(false));
        assert!(!finish_with(|_| 10), "the card had nothing to filter");
        dispatched(COMPUTE_TRACE, 11, Some(true));
        assert!(!finish_with(|_| 10), "it has not come to it yet");
        assert!(!finish_with(|_| u64::MAX) && !ending().filtered, "and says nothing once it is gone");
        TURNED.store(false, Relaxed);
        assert!(!finish_with(|_| 11), "it filtered, with settings that are not the title's own");
        dispatched(SPATIAL_FILTER, 12, Some(true));
        TURNED.store(true, Relaxed);
        assert!(!finish_with(|_| 11), "the settings are, but nothing filtered with them");
        assert!(!finish_with(|_| 12), "one from before them, finished behind them, says nothing");
        dispatched(SPATIAL_FILTER, 13, Some(true));
        crate::queue::present_for_test(REPORTED_BACK - 1);
        dispatched(SPATIAL_FILTER, 14, Some(true));
        assert!(!finish_with(|_| 14), "so soon it may have been written down ahead of them");
        crate::queue::present_for_test(1);
        dispatched(SPATIAL_FILTER, 15, Some(true));
        assert!(!finish_with(|_| 14));
        TURNED.store(false, Relaxed);
        assert!(!finish_with(|_| 14), "the settings are lost again before it is done");
        TURNED.store(true, Relaxed);
        crate::queue::present_for_test(REPORTED_BACK);
        assert!(!finish_with(|_| 15), "and what came back are others");
        held();
        assert!(status().contains("Switching to"), "{}", status());

        crate::queue::present_for_test(REPORTED_BACK);
        dispatched(COMPUTE_TRACE, 16, Some(true));
        let epoch = history_epoch();
        assert!(!finish_with(|_| 15));
        assert!(finish_with(|_| 16) && !finish_with(|_| 16));
        assert!(!running() && !watching() && !overdue() && history_epoch() > epoch);
        assert_eq!(stood_down(), Some("Ray Reconstruction refused a frame"));
        assert!(status().contains("filters are back"), "{}", status());
        assert!(!crate::rr::asked(), "the player's own choice counts again");
        crate::dlss::ask_upscaler(Some(crate::dlss::FSR));
        assert!(!crate::dlss::dlss_chosen());
        stand_down("again");
        assert!(!reset_wanted() && !frame_begins(true));
    }

    /// Its settings stay in force all the while, as this run sees them, and the filter it ran
    /// before the second one was a good one.
    #[test]
    fn beer_takes_no_filter_of_before_another_frame_reset() {
        if !alone("LARP_TEST_RR_RAW_SECOND_RESET", &[]) {
            return;
        }
        switch();
        arm_beer();
        stand_down("a pass");
        assert!(frame_begins(true) && frame_reset() && !frame_begins(true));
        TURNED.store(true, Relaxed);
        assert!(!finish_with(|_| 0));
        crate::queue::present_for_test(REPORTED_BACK);
        dispatched(SPATIAL_FILTER, 1, Some(true));
        // Written down now, and sent behind the reset.
        let before = filter_era(SPATIAL_FILTER);
        assert!(before.is_some() && ending().sent.len() == 1);

        assert!(!frame_reset(), "they ended with the first one");
        assert_eq!(TURNS.load(Relaxed), 1);
        assert!(!watching() && ending().sent.is_empty());
        assert!(!finish_with(|_| 1), "the filter of before is done");
        assert_eq!(filter_era(SPATIAL_FILTER), None);
        crate::queue::present_for_test(REPORTED_BACK);
        assert!(!finish_with(|_| 1), "the reset is not over");
        assert!(!frame_begins(true) && watching());
        assert!(!finish_with(|_| 1));
        crate::queue::present_for_test(REPORTED_BACK);
        let late = crate::host::QueueFence { queue: crate::queues::GRAPHICS, value: 2 };
        filter_sent(SPATIAL_FILTER, before, late, None);
        assert_eq!(ending().sent.len(), 1);
        assert!(!finish_with(|_| 2), "nor does one count that was written down before it");
        held();
        dispatched(SPATIAL_FILTER, 3, Some(true));
        assert!(!finish_with(|_| 2));
        assert!(finish_with(|_| 3) && !running());
        assert!(!frame_reset() && !frame_begins(true) && stood_down().is_some(), "and later ones change nothing");
    }

    /// The run is to be restarted, for good.
    fn stays_overdue() {
        assert!(overdue() && !watching());
        held();
        assert!(status().contains("could not be switched off"), "{}", status());
    }

    #[test]
    fn beer_that_never_saw_the_titles_filter_has_to_be_restarted_whatever_comes_later() {
        if !alone("LARP_TEST_RR_RAW_OVERDUE", &[]) {
            return;
        }
        switch();
        arm_beer();
        stand_down("a pass");
        assert!(frame_begins(true) && frame_reset() && !frame_begins(true));
        crate::queue::present_for_test(REPORTED_BACK);
        TURNED.store(true, Relaxed);
        let mut value = 0;
        let mut present = |program| {
            value += 1;
            dispatched(program, value, None);
            assert!(!finish_with(|_| value));
        };
        for _ in 0..2 * OVERDUE_AFTER {
            assert!(!finish_with(|_| 0), "a menu or a map: nothing to filter, and nothing missing");
        }
        for n in 0..OVERDUE_AFTER {
            assert!(!overdue(), "{n}");
            present(OPAQUE);
        }
        stays_overdue();
        // The filter after all, in a frame of before and in one of after.
        present(SPATIAL_FILTER);
        let mut late = ending();
        late.filtered = true;
        drop(late);
        assert!(!finish_with(|_| u64::MAX - 1));
        frame_begins(true);
        assert!(!frame_reset());
        stays_overdue();
    }

    #[test]
    fn beer_whose_reset_never_comes_has_to_be_restarted_even_if_it_comes_after_all() {
        if !alone("LARP_TEST_RR_RAW_NO_RESET", &[]) {
            return;
        }
        switch();
        TURNED.store(true, Relaxed);
        arm_beer();
        stand_down("a pass");
        for n in 0..OVERDUE_AFTER {
            assert!(!overdue(), "{n}");
            assert!(frame_begins(false) && !frame_reset() && !finish());
        }
        stays_overdue();
        assert!(isolating(), "its passes still run");
        assert!(frame_begins(true) && frame_reset(), "the title may have its filters back");
        assert!(!frame_begins(true) && !finish());
        crate::queue::present_for_test(REPORTED_BACK);
        dispatched(SPATIAL_FILTER, 1, None);
        assert!(!finish_with(|_| 1));
        stays_overdue();
    }

    #[test]
    fn beer_reads_nothing_once_its_textures_may_share_memory() {
        if !alone("LARP_TEST_RR_RAW_READS", &[]) {
            return;
        }
        arm_beer();
        assert!(reads() && isolating());
        refuse_reads("no memory");
        assert!(!reads() && !isolating() && reset_wanted());
    }

    #[test]
    fn beer_present_row_takes_word_counts_when_enabled() {
        if !alone("LARP_TEST_RR_RAW_BOOT_WORDS", &[("LARP_RR_RAW_WORDS", "1")]) {
            return;
        }

        assert!(arm(ArmReport {
            sites: ArmReport::ALL_SITES,
            hooks: 0,
            title: TitleMode::Beer,
            reason: "ok",
        }));
        assert!(boot_mode());
        assert!(words_asked());
        let frame = beer().frame(crate::queue::presented(), Knobs::BOOT);
        let words = Words { serial: frame.token.serial, sentinel: 12, canon_nan: 0 };
        note_words(words);
        let row = present_row().unwrap();
        assert!(row.token);
        assert_eq!(row.words, Some(words));
        assert!(row.to_string().contains("raw_sentinel_words=12 raw_canon_nan_words=0"));
        assert_eq!(present_row().unwrap().words, None);
    }

    const STEADY: Inputs = Inputs { presents: 0, rr_denoising: true, rr_broken: false };

    fn at(presents: u64) -> Inputs {
        Inputs { presents, ..STEADY }
    }

    fn ready_ledger(chain: &mut Chain) {
        for pass in HostPass::ALL {
            chain.ledger.host(pass, true);
        }
        let keep = chain.boot_keep;
        for hash in [OPAQUE, MATERIAL, CULL] {
            chain.ledger.sibling(hash, keep, keep, Ok(()));
        }
    }

    fn armed_chain(wanted: bool) -> Chain {
        let mut chain = Chain::new();
        chain.arm(true, wanted, Knobs::BOOT);
        chain.confirm = 0;
        chain
    }

    fn confirming_chain() -> Chain {
        let mut chain = armed_chain(true);
        chain.confirm = CONFIRM_FRAMES;
        ready_ledger(&mut chain);
        chain
    }

    fn clean_frame(chain: &mut Chain, entry: u32) -> Token {
        let token = chain.issue(entry, at(u64::from(entry)));
        chain.sight(Some(entry), Sight::Prepass);
        chain.sight(Some(entry), Sight::Resolve);
        chain.seen[usize::from(token.serial) % RING].evaluated = token.raw;
        token
    }

    fn evaluate(chain: &mut Chain, token: Token) {
        chain.begin_eval(token);
        chain.evaluated(Some(true));
    }

    fn engaged_chain() -> Chain {
        let mut chain = armed_chain(true);
        ready_ledger(&mut chain);
        assert!(chain.issue(1, STEADY).raw);
        chain
    }

    #[test]
    fn rr_raw_beer_boot_uses_host_sequence_without_title_bytes() {
        let mut beer = Beer::new();
        let first = beer.frame(70_001, Knobs::BOOT);
        assert!(first.token.raw);
        assert_eq!(beer.frame(70_001, Knobs::BOOT), first);
        assert_ne!(beer.frame(70_002, Knobs::BOOT), first);
        beer.generation += 1;
        let resized = beer.frame(70_002, Knobs::BOOT);
        assert_eq!(resized.generation, first.generation + 1);
        assert!(resized.token.raw);
    }

    #[test]
    fn own_layer_outputs_record_water_and_alpha_successes() {
        use super::super::{Binding, Bound, LAYER_OUTPUTS, Layered, boot_layer, energy, layer_outputs, layers, output_view};
        use crate::descriptor::View;
        use crate::resource::HostTexture;
        use std::sync::Arc;
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::*;

        if !alone("LARP_TEST_RR_RAW_LAYER_OUTPUTS", &[]) {
            return;
        }
        arm_beer();
        let host = crate::host::host().unwrap();
        let list = host.new_list().unwrap();
        let mut fixture = energy::tests::Fixture::on_device(host.device.clone());
        let extent = [4, 4];
        let mut bind = |format, write| {
            let (state, layout) = if write {
                (D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS)
            } else {
                (energy::GUIDES_READ, D3D12_BARRIER_LAYOUT_SHADER_RESOURCE)
            };
            let texture = fixture.texture(extent, format, 4, &[0; 64], state, write);
            Bound {
                copy: Arc::new(HostTexture::new_for_test(texture, layout.0 as u32)),
                words: None, title: std::ptr::null(), unordered: write,
                binding: if write { Binding::Write } else { Binding::Read },
            }
        };
        let samples = bind(DXGI_FORMAT_R11G11B10_FLOAT, false);
        let owners = bind(DXGI_FORMAT_R32_UINT, false);
        let outputs = layer_outputs(LAYER_OUTPUTS.map(|(_, slot)| {
            output_view(&list, View::Unordered(slot as usize, 0, None),
                |_| Some(bind(DXGI_FORMAT_R32_UINT, true)), true)
        })).unwrap();
        fixture.run();

        let frame = beer().frame(u64::MAX - 10, Knobs::BOOT);
        for layer in [layers::Layer::Water, layers::Layer::Alpha] {
            boot_layer(&list, frame, layer, Ok(Layered {
                samples: samples.clone(), owners: owners.clone(), outputs: outputs.clone(), extent,
            })).unwrap();
        }
        assert!(!list.untouched());
        list.close();
        host.wait_for_test(&[&list]);
        let mut beer = beer();
        let submitted = submitted_boot_frame(&mut beer, frame);
        let work = beer.work(submitted).unwrap();
        assert_eq!(work.layer_counts(), (2, 2));
    }

    #[test]
    fn the_verdict_reports_blocked_layers() {
        let mut beer = Beer::new();
        let frame = beer.frame(123, Knobs::BOOT);
        let work = beer.work(frame).unwrap();
        work.picture = Picture { stamp: Some(true), ..served(1) };
        work.completed.energy = 1;
        work.completed.siblings = program_bit(OPAQUE) | program_bit(MATERIAL);
        for recorded in [true, false] {
            assert_eq!(work.completed.note(BootNote::Producer(Producer::Layer { recorded })), None);
        }
        work.log_stamp_verdict();
        assert_eq!(work.stamp_logged, Some((true, true, 1, 2)));
    }

    #[test]
    fn rr_raw_beer_frame_collects_inverted_reports_without_early_credit() {
        let mut beer = Beer::new();
        let frame = beer.frame(123, Knobs::BOOT);
        let work = beer.work(frame).unwrap();
        work.picture = served(1);
        assert!(!work.raw());
        work.completed.energy = 1;
        work.completed.siblings = program_bit(OPAQUE) | program_bit(MATERIAL);
        assert!(!work.raw());
        assert!(beer.completed_stamp(1, true).unwrap().raw());
    }

    #[test]
    fn rr_raw_beer_present_reports_recorded_work_while_stamp_is_pending() {
        let mut beer = Beer::new();
        let frame = beer.frame(14376, Knobs::BOOT);
        let work = beer.work(frame).unwrap();
        work.completed.energy = 1;
        work.completed.layers = 2;
        work.completed.siblings = program_bit(OPAQUE) | program_bit(MATERIAL);
        work.picture = served(1);

        work.recorded = work.completed;
        let row = work.present_row();
        assert_eq!(row.reason, Reason::StampPending);
        assert!(row.token && row.hit_bound && !row.engaged);
        assert_eq!((row.siblings_bound, row.energy_dispatches, row.layer_dispatches), (2, 1, 2));
        assert_eq!(row.stamp_mismatch, 0);

        let mut refused = *work;
        refused.completed.energy = 0;
        assert_eq!(refused.present_row().reason, Reason::RrRefused);
        let mut tainted = *work;
        tainted.failure = Some(Taint::Refused("the exposure is not bound"));
        assert_eq!(tainted.present_row().reason, Reason::Tainted(tainted.failure.unwrap()));
        assert!(!tainted.present_row().engaged);

        let mut indirect = *work;
        indirect.recorded = indirect.completed;
        indirect.completed = BeerPasses::default();
        indirect.pending_reports = 1;
        let row = indirect.present_row();
        assert_eq!(row.reason, Reason::StampPending);
        assert_eq!((row.siblings_bound, row.energy_dispatches, row.layer_dispatches), (2, 1, 2));
        assert!(!row.engaged);

        let matched = beer.completed_stamp(1, true).unwrap().present_row();
        assert_eq!(matched.reason, Reason::None);
        assert!(matched.engaged);
        let mismatch = beer.completed_stamp(1, false).unwrap().present_row();
        assert_eq!(mismatch.reason, Reason::Tainted(Taint::Stamp));
        assert!(mismatch.token && mismatch.hit_bound && !mismatch.engaged);
        assert_eq!(mismatch.stamp_mismatch, 1);
    }

    #[test]
    fn rr_raw_beer_never_credits_missing_energy_hit_or_ngx_result() {
        for (energy, outcome) in [(0, Outcome::Served), (1, Outcome::Flawed), (1, Outcome::Unfiltered)] {
            let mut beer = Beer::new();
            let frame = beer.frame(124, Knobs::BOOT);
            let work = beer.work(frame).unwrap();
            work.completed.energy = energy;
            work.picture = Picture { outcome, ..served(1) };
            work.completed.siblings = program_bit(OPAQUE) | program_bit(MATERIAL);
            assert!(!beer.completed_stamp(1, true).unwrap().raw());
        }
    }

    const INSET: [u32; 2] = [640, 360];

    /// Of evaluate `id`, with the frame's own distances as far as the CPU knows.
    fn served(id: u64) -> Picture {
        Picture { id, outcome: Outcome::Served, ..Picture::default() }
    }

    /// A whole raw frame with the picture it shows (evaluate 1) and an inset (2), sent in either
    /// order, and what the card says of the distances of each, in the order of `stamps`.
    fn with_inset(large_first: bool, inset: Picture, stamps: &[(u64, bool)]) -> BeerWork {
        let mut beer = Beer::new();
        sent_with(&mut beer, 1, &WHOLE, &[]);
        let frame = beer.frame(1, Knobs::BOOT);
        let mut shown = [(SIZE, served(1)), (INSET, inset)];
        if !large_first {
            shown.reverse();
        }
        for (size, picture) in shown {
            beer.show(frame, size, picture);
        }
        for &(id, matched) in stamps {
            beer.completed_stamp(id, matched);
        }
        *beer.work(frame).unwrap()
    }

    #[test]
    fn beer_takes_a_stamp_only_for_the_picture_it_is_about() {
        for large_first in [false, true] {
            let judged = |stamps: &[(u64, bool)]| {
                let work = with_inset(large_first, served(2), stamps);
                assert_eq!(work.present_row().engaged, work.raw());
                (work.judged(false), work.present_row().reason)
            };
            let mismatched = (Judged::Flawed, Reason::Tainted(Taint::Stamp));
            assert_eq!(judged(&[]), (Judged::Later, Reason::StampPending));
            assert_eq!(judged(&[(2, true)]), (Judged::Later, Reason::StampPending), "the inset's matched, its own is not in");
            assert_eq!(judged(&[(2, false)]), (Judged::Later, Reason::StampPending));
            for reports in [[(1, true), (2, false)], [(2, false), (1, true)]] {
                assert_eq!(judged(&reports), (Judged::Clean, Reason::None), "the inset's does not taint it: {reports:?}");
            }
            for reports in [[(1, false), (2, true)], [(2, true), (1, false)]] {
                assert_eq!(judged(&reports), mismatched, "nor vouch for it: {reports:?}");
            }
        }
    }

    #[test]
    fn beer_takes_a_refusal_only_for_the_evaluate_it_is_about() {
        let refused = |id| Picture { outcome: Outcome::Flawed, failure: Some("no camera"), ..served(id) };
        for large_first in [false, true] {
            let work = with_inset(large_first, refused(2), &[(1, true)]);
            assert_eq!((work.judged(false), work.failure()), (Judged::Clean, None));
        }
        let mut shown = [(SIZE, refused(1)), (INSET, served(2))];
        for _ in 0..2 {
            let mut beer = Beer::new();
            sent_with(&mut beer, 1, &WHOLE, &[]);
            let frame = beer.frame(1, Knobs::BOOT);
            for (size, picture) in shown {
                beer.show(frame, size, picture);
            }
            beer.completed_stamp(2, true);
            let work = beer.work(frame).unwrap();
            assert_eq!((work.judged(false), work.failure()), (Judged::Flawed, Some(Taint::Refused("no camera"))));
            shown.reverse();
        }
        // What the frame's own passes lack counts for whichever it shows.
        let mut work = with_inset(true, served(2), &[(1, true)]);
        work.failure = Some(Taint::Refused("no energy"));
        assert_eq!(work.judged(false), Judged::Flawed);
    }

    #[test]
    fn beer_takes_a_stamp_that_comes_ahead_of_its_lists_report() {
        for (matched, expected) in [(true, Judged::Clean), (false, Judged::Flawed)] {
            let mut beer = Beer::new();
            sent_with(&mut beer, 1, &WHOLE, &[]);
            let frame = beer.frame(1, Knobs::BOOT);
            assert!(beer.completed_stamp(7, matched).is_none());
            for lost in 100..100 + EARLY as u64 - 1 {
                assert!(beer.completed_stamp(lost, false).is_none(), "of a list that was thrown away");
            }
            beer.show(frame, SIZE, served(7));
            assert_eq!(beer.work(frame).unwrap().judged(false), expected);
            assert_eq!(beer.early.len(), EARLY);
        }
    }

    #[test]
    fn rr_raw_beer_late_stamp_never_taints_the_current_frame() {
        let mut beer = Beer::new();
        let old = beer.frame(124, Knobs::BOOT);
        beer.show(old, SIZE, served(1));
        beer.generation += 1;
        let new = beer.frame(125, Knobs::BOOT);
        beer.show(new, SIZE, served(2));
        assert_eq!(beer.completed_stamp(1, false).unwrap().failure(), Some(Taint::Stamp));
        assert_eq!(beer.work(new).unwrap().failure(), None);
        assert_eq!(beer.work(new).unwrap().picture.stamp, None);
    }

    #[test]
    fn rr_raw_programs_are_the_translator_set() {
        let mut ours = PROGRAMS;
        let mut theirs = larp_shader::emit::RR_RAW;
        ours.sort_unstable();
        theirs.sort_unstable();
        assert_eq!(ours, theirs);
        assert_eq!(DEFAULT_KEEP, larp_shader::emit::RrRaw::default().keep);
    }

    #[test]
    fn rr_raw_flag_is_on_with_one_and_nothing_else() {
        for off in [None, Some(""), Some("0"), Some("on"), Some("true"), Some("2"), Some("raw"), Some("arm")] {
            assert_eq!(parse_mode(off), Mode::Off, "{off:?}");
        }
        assert_eq!(parse_mode(Some("1")), Mode::Wanted);
        assert_eq!(parse_mode(Some(" 1 ")), Mode::Wanted);
    }

    #[test]
    fn rr_raw_keep_parses_twelve_bit_hex_only() {
        assert_eq!(parse_keep("444"), Ok(0x444));
        assert_eq!(parse_keep("0x244"), Ok(0x244));
        assert_eq!(parse_keep(" 0X744 "), Ok(0x744));
        assert_eq!(parse_keep("0x440"), Ok(0x440));
        assert_eq!(parse_keep("1"), Ok(1));
        for bad in ["", "0x", "1444", "0x1000", "44g", "-1", "+44", "0x+4"] {
            assert_eq!(parse_keep(bad), Err(KeepError::NotHex12), "{bad:?}");
        }
        for zero in ["0", "000", "0x000", " 0X0 "] {
            assert_eq!(parse_keep(zero), Err(KeepError::AllZero), "{zero:?}");
        }
        assert_eq!(KeepError::AllZero.to_string(), "all_zero");
        assert_eq!(KeepError::NotHex12.to_string(), "not_12_bit_hex");
        assert_eq!(parse_switch("1"), Some(true));
        assert_eq!(parse_switch("0"), Some(false));
        assert_eq!(parse_switch("yes"), None);
        let knobs = Knobs::asked(Some("0x244"), Some("1"));
        assert_eq!(knobs, (Knobs { keep: 0x244, guides: true, specmv: true }, None));
        assert_eq!(Knobs::asked(Some("zz"), None), (Knobs::BOOT, Some(KeepError::NotHex12)));
        assert_eq!(Knobs::asked(None, None), (Knobs::BOOT, None));
    }

    #[test]
    fn rr_raw_keep_mask_that_can_make_no_sibling_is_refused_by_name() {
        assert_eq!(Knobs::asked(Some("0x000"), None), (Knobs::BOOT, Some(KeepError::AllZero)));
        assert_eq!(
            keep_refused_line("0x000 \n", KeepError::AllZero, DEFAULT_KEEP),
            "LARP_RR_RAW_KEEP_REFUSED asked=0x000 reason=all_zero keep=444"
        );
        let mut chain = armed_chain(true);
        ready_ledger(&mut chain);
        assert_eq!(chain.ledger.readiness(DEFAULT_KEEP), Reason::None);
        assert_eq!(chain.ledger.readiness(0), Reason::SiblingPending, "which is where a zero mask would leave the boot were it accepted");
    }

    #[test]
    fn rr_raw_build_without_diagnostics_selects_only_the_boot_settings() {
        if !cfg!(feature = "diagnostics") {
            assert_eq!(boot_knobs(), Knobs::BOOT);
        }
        let boot = Knobs::BOOT;
        assert!(boot.guides);
        assert!(boot.selectable(false, Request::default()));
        assert!(boot.selectable(false, Request { keep: Some(DEFAULT_KEEP), guides: Some(true), specmv: Some(false), ..Request::default() }));
        let diagnostic = Request { keep: Some(0x244), guides: Some(false), specmv: Some(true), ..Request::default() };
        assert!(!boot.selectable(false, Request { keep: diagnostic.keep, ..Request::default() }));
        assert!(!boot.selectable(false, Request { guides: diagnostic.guides, ..Request::default() }));
        assert!(!boot.selectable(false, Request { specmv: diagnostic.specmv, ..Request::default() }));
        assert!(boot.selectable(true, diagnostic));
    }

    #[test]
    fn rr_raw_token_packs_and_unpacks_every_field() {
        let token = Token {
            title_frame: 0xfffe_1234,
            serial: 0xbeef,
            raw: true,
            issued: true,
            knobs: Knobs { keep: 0x744, guides: true, specmv: true },
        };
        assert_eq!(Token::unpack(token.pack()), token);
        let plain = Token { title_frame: 63, serial: 1, raw: false, issued: true, knobs: Knobs::BOOT };
        assert_eq!(Token::unpack(plain.pack()), plain);
        assert_eq!(Token::unpack(0), Token::STOCK);
        assert!(!Token::STOCK.raw);
    }

    #[test]
    fn rr_raw_precedence_follows_the_table_row_by_row() {
        let mut unarmed = Chain::new();
        ready_ledger(&mut unarmed);
        assert!(!unarmed.issue(1, STEADY).raw);
        assert_eq!(unarmed.reason, Reason::NotArmed);

        let mut failed_arm = Chain::new();
        failed_arm.arm(false, true, Knobs::BOOT);
        ready_ledger(&mut failed_arm);
        assert!(!failed_arm.issue(1, STEADY).raw);
        assert_eq!(failed_arm.reason, Reason::NotArmed);

        let mut not_wanted = armed_chain(false);
        ready_ledger(&mut not_wanted);
        assert!(!not_wanted.issue(1, STEADY).raw);
        assert_eq!(not_wanted.reason, Reason::NotWanted);

        let mut pending = armed_chain(true);
        for pass in HostPass::ALL {
            pending.ledger.host(pass, true);
        }
        assert!(!pending.issue(1, STEADY).raw);
        assert_eq!(pending.reason, Reason::SiblingPending);

        let mut not_ready = armed_chain(true);
        ready_ledger(&mut not_ready);
        not_ready.ledger.sibling(WATER, 0, DEFAULT_KEEP, Err(Refusal::Abi("user_data")));
        assert!(!not_ready.issue(1, STEADY).raw);
        assert_eq!(not_ready.reason.to_string(), "not_ready:sibling:049459e0c78e0d50:abi:user_data");

        let mut not_denoising = armed_chain(true);
        ready_ledger(&mut not_denoising);
        assert!(!not_denoising.issue(1, Inputs { rr_denoising: false, ..STEADY }).raw);
        assert_eq!(not_denoising.reason, Reason::RrNotDenoising);

        let mut broken = armed_chain(true);
        ready_ledger(&mut broken);
        assert!(!broken.issue(1, Inputs { rr_broken: true, ..STEADY }).raw);
        assert_eq!(broken.reason, Reason::RrBroken);

        let mut dwelling = engaged_chain();
        assert!(!dwelling.issue(2, Inputs { rr_denoising: false, ..at(10) }).raw);
        assert!(!dwelling.issue(3, at(11)).raw);
        assert_eq!(dwelling.reason, Reason::Dwell);

        let mut raw = armed_chain(true);
        ready_ledger(&mut raw);
        let token = raw.issue(7, STEADY);
        assert!(token.raw);
        assert_eq!(raw.reason, Reason::None);
        assert_eq!(token.knobs, Knobs::BOOT);
        assert_eq!(token.title_frame, 7);
    }

    #[test]
    fn rr_raw_not_ready_outranks_rr_state_and_rr_state_outranks_dwell() {
        let mut chain = armed_chain(true);
        for pass in HostPass::ALL {
            chain.ledger.host(pass, true);
        }
        chain.issue(1, Inputs { rr_denoising: false, rr_broken: true, ..STEADY });
        assert_eq!(chain.reason, Reason::SiblingPending);

        let mut chain = engaged_chain();
        chain.issue(2, Inputs { rr_denoising: false, ..at(5) });
        chain.issue(3, Inputs { rr_denoising: false, ..at(6) });
        assert_eq!(chain.reason, Reason::RrNotDenoising);
        chain.issue(4, Inputs { rr_broken: true, ..at(7) });
        assert_eq!(chain.reason, Reason::RrBroken);
    }

    #[test]
    fn rr_raw_energy_pass_absent_means_ready_is_false() {
        let mut chain = armed_chain(true);
        for pass in [HostPass::Water, HostPass::Alpha, HostPass::Distance] {
            chain.ledger.host(pass, true);
        }
        for hash in PROGRAMS {
            chain.ledger.sibling(hash, DEFAULT_KEEP, DEFAULT_KEEP, Ok(()));
        }
        for frame in 0..300 {
            assert!(!chain.issue(frame, at(u64::from(frame))).raw, "frame {frame}");
        }
        assert_eq!(chain.reason.to_string(), "not_ready:host_pso:energy");
        assert_eq!(chain.counters.raw_tokens, 0);

        chain.ledger.host(HostPass::Energy, false);
        assert!(!chain.issue(300, at(300)).raw);
        chain.ledger.host(HostPass::Energy, true);
        assert!(!chain.issue(301, at(301)).raw, "a failed host pass keeps the boot stock");

        let mut with_energy = armed_chain(true);
        ready_ledger(&mut with_energy);
        assert!(with_energy.issue(0, STEADY).raw, "positive control: the same ledger with the energy pass is ready");
    }

    #[test]
    fn rr_raw_refused_sibling_keeps_the_boot_stock_and_pending_says_so() {
        for refused in PROGRAMS {
            let mut chain = armed_chain(true);
            for pass in HostPass::ALL {
                chain.ledger.host(pass, true);
            }
            assert_eq!(chain.ledger.readiness(DEFAULT_KEEP), Reason::SiblingPending);
            for hash in PROGRAMS {
                let result = if hash == refused { Err(Refusal::PsoRefused) } else { Ok(()) };
                chain.ledger.sibling(hash, DEFAULT_KEEP, DEFAULT_KEEP, result);
            }
            assert!(!chain.issue(1, STEADY).raw, "{refused:016x}");
            assert_eq!(chain.reason, Reason::NotReady(Piece::Sibling(refused, Refusal::PsoRefused)));
            chain.ledger.sibling(refused, DEFAULT_KEEP, DEFAULT_KEEP, Ok(()));
            assert!(!chain.issue(2, at(500)).raw, "{refused:016x}: a later success does not undo a refusal");
        }
    }

    #[test]
    fn rr_raw_water_program_made_later_and_refused_ends_raw() {
        let mut chain = engaged_chain();
        assert!(chain.issue(2, at(1)).raw);
        chain.ledger.sibling(WATER_SSR, 0, DEFAULT_KEEP, Err(Refusal::NoDxil));
        assert!(!chain.issue(3, at(2)).raw);
        assert_eq!(chain.reason.to_string(), "not_ready:sibling:11276d0c8bbe180a:no_dxil");
        assert_eq!(chain.counters.falls, 1);
        assert!(!chain.issue(4, at(10_000)).raw);
    }

    #[test]
    fn rr_raw_ring_keeps_the_last_four_tokens_by_title_frame() {
        let mut chain = engaged_chain();
        for frame in 2..=6 {
            chain.issue(frame, at(u64::from(frame)));
        }
        let entries = |chain: &Chain| {
            let mut kept: Vec<(u16, u32)> = chain.ring.iter().filter(|token| token.issued).map(|token| (token.serial, token.title_frame)).collect();
            kept.sort_unstable();
            kept
        };
        assert_eq!(entries(&chain), vec![(3, 3), (4, 4), (5, 5), (6, 6)]);
        assert_eq!(chain.slot_of(2), None, "the fifth token back is gone");
        assert_eq!(chain.slot_of(3).map(|slot| chain.ring[slot].serial), Some(3));
        chain.issue(3, at(7));
        assert_eq!(entries(&chain), vec![(4, 4), (5, 5), (6, 6), (7, 3)]);
    }

    #[test]
    fn rr_raw_repeated_entry_value_is_the_same_frame() {
        let mut chain = engaged_chain();
        let first = chain.issue(9, at(1));
        let (transitions, streak, raw_tokens) = (chain.counters.transitions, chain.streak, chain.counters.raw_tokens);
        for present in 2..40 {
            assert_eq!(chain.issue(9, at(present)), first, "present {present}");
        }
        assert_eq!(chain.serial, first.serial);
        assert_eq!((chain.counters.transitions, chain.streak, chain.counters.raw_tokens), (transitions, streak, raw_tokens));
        assert!(!chain.probe().settled(true), "a counter that stands still never settles a request");

        let next = chain.issue(10, at(40));
        assert_eq!(next.serial, first.serial.wrapping_add(1), "the negative control: a new value is a new frame");
        assert_eq!(chain.streak, streak + 1);
    }

    #[test]
    fn rr_raw_repeated_entry_value_still_stands_down_when_rr_is_lost() {
        let mut chain = engaged_chain();
        let raw = chain.issue(9, at(1));
        assert!(raw.raw);
        let stock = chain.issue(9, Inputs { rr_denoising: false, ..at(2) });
        assert!(!stock.raw, "a frozen counter must not freeze a raw decision");
        assert_eq!(stock.serial, raw.serial.wrapping_add(1));
        assert_eq!(chain.counters.transitions, 1);
        assert_eq!(chain.counters.falls, 1);
        assert_eq!(chain.slot_of(9).map(|slot| chain.ring[slot].serial), Some(stock.serial), "the newer token replaces the older one for that value");
        assert_eq!(chain.check_prepass(9), TokenCheck::Match);
        assert_eq!(chain.counters.token_mismatches, 0);
    }

    #[test]
    fn rr_raw_prepass_counter_matches_only_the_value_its_token_was_issued_with() {
        let mut chain = engaged_chain();
        chain.issue(20, at(1));
        assert_eq!(chain.check_prepass(20), TokenCheck::Match);
        assert_eq!((chain.counters.token_lags, chain.counters.token_mismatches), (0, 0));
        assert_eq!(chain.check_prepass(21), TokenCheck::Mismatch, "the negative control: one ahead belongs to no token");
        assert_eq!(chain.counters.token_mismatches, 1);
        assert_eq!(chain.counters.tainted_frames, 1);

        let mut chain = engaged_chain();
        chain.issue(20, at(1));
        assert_eq!(chain.check_prepass(19), TokenCheck::Mismatch, "one behind belongs to no token either");
        assert_eq!(stray_line(1, Some(19), chain.ring_values()), "LARP_RR_RAW_UNEXPLAINED n=1 value=19 ring=-,-,1,20");
    }

    #[test]
    fn rr_raw_prepass_of_an_older_token_in_the_ring_is_late_not_wrong() {
        let mut chain = engaged_chain();
        chain.issue(30, at(1));
        chain.issue(31, at(2));
        assert_eq!(chain.check_prepass(31), TokenCheck::Match);
        assert_eq!(chain.check_prepass(30), TokenCheck::Lagged);
        assert_eq!((chain.counters.token_lags, chain.counters.token_mismatches, chain.counters.tainted_frames), (1, 0, 0));
    }

    #[test]
    fn rr_raw_frame_values_are_matched_as_published_without_a_mask() {
        let mut chain = engaged_chain();
        for value in [63, 0, 234, 235, 64, 0xffff, 0] {
            chain.issue(value, at(1));
            assert_eq!(chain.check_prepass(value), TokenCheck::Match, "{value}");
        }
        assert_eq!(chain.counters.token_mismatches, 0);
        assert_eq!(chain.check_prepass(0x1_0000), TokenCheck::Mismatch, "the negative control: a value never published");
    }

    #[test]
    fn rr_raw_resolve_without_its_prepass_taints_as_unverified_when_the_token_leaves_the_ring() {
        let mut chain = engaged_chain();
        let first = chain.issue(100, at(1));
        assert!(first.raw);
        assert_eq!(chain.sight(Some(100), Sight::Resolve), first, "the resolve carries the counter its own frame published");
        for frame in 101..104 {
            assert!(chain.issue(frame, at(1)).raw, "the token is still in the ring of {RING}");
        }
        assert_eq!(chain.counters.tainted_frames, 0);
        assert!(!chain.issue(104, at(1)).raw, "the unverified token left the ring");
        assert_eq!(chain.reason, Reason::Tainted(Taint::Unverified));
        assert_eq!(chain.judged, Some(Taint::Unverified));

        let mut verified = engaged_chain();
        let first = verified.issue(100, at(1));
        assert_eq!(verified.sight(Some(100), Sight::Resolve), first);
        for frame in 101..103 {
            verified.issue(frame, at(1));
        }
        assert_eq!(verified.check_prepass(100), TokenCheck::Lagged, "the prepass arrives two tokens late and still pairs by value");
        evaluate(&mut verified, first);
        for frame in 103..108 {
            assert!(verified.issue(frame, at(1)).raw, "the control: a prepass seen before ring exit keeps the chain raw");
        }
        assert_eq!(verified.counters.tainted_frames, 0);
    }

    #[test]
    fn rr_raw_prepass_without_the_opaque_resolve_taints_as_disobeyed() {
        let mut chain = engaged_chain();
        chain.issue(100, at(1));
        assert_eq!(chain.check_prepass(100), TokenCheck::Match);
        for frame in 101..104 {
            assert!(chain.issue(frame, at(1)).raw);
        }
        assert!(!chain.issue(104, at(1)).raw);
        assert_eq!(chain.reason, Reason::Tainted(Taint::TitleDisobeyed));

        let mut idle = engaged_chain();
        for frame in 100..110 {
            assert!(idle.issue(frame, at(1)).raw, "the control: a token with neither pass seen is not judged");
        }
    }

    #[test]
    fn rr_raw_token_is_found_by_the_value_a_pass_carries_not_by_record_order() {
        let mut chain = engaged_chain();
        let a = chain.issue(62, at(1));
        let b = chain.issue(63, at(1));
        let c = chain.issue(0, at(1));
        assert_eq!(chain.token_of(Some(62)), a);
        assert_eq!(chain.token_of(Some(63)), b);
        assert_eq!(chain.token_of(Some(0)), c);
        assert_eq!(chain.token_of(Some(900)), c, "a value no token has falls back to the latest token");
        assert_eq!(chain.token_of(None), c);
        assert_eq!(chain.counters.token_mismatches, 0, "looking a token up counts nothing");
        assert_eq!(chain.sight(Some(900), Sight::Resolve), Token::STOCK, "an unexplained resolve marks no token");
        assert_eq!(chain.counters.token_mismatches, 1, "and is counted");
    }

    #[test]
    fn rr_raw_refusal_reason_prints_as_one_word() {
        let reason = Reason::Tainted(Taint::Refused("no raw trace matches this frame, depth and jitter"));
        assert_eq!(reason.to_string(), "tainted:no_raw_trace_matches_this_frame__depth_and_jitter");
        assert_eq!(Reason::Tainted(Taint::Unverified).to_string(), "tainted:unverified");
    }

    #[test]
    fn rr_raw_prepass_of_the_frame_before_a_flip_keeps_its_own_decision() {
        let mut chain = armed_chain(false);
        ready_ledger(&mut chain);
        let stock = chain.issue(40, STEADY);
        chain.set_wanted(true).unwrap();
        let raw = chain.issue(41, at(1));
        assert!(raw.raw && !stock.raw);
        assert_eq!(chain.check_prepass(41), TokenCheck::Match);
        assert_eq!(chain.sight(Some(41), Sight::Resolve), raw);
        evaluate(&mut chain, raw);
        assert_eq!(chain.token_of(Some(40)), stock, "a pass of frame 40 recorded after the next hook call keeps the stock decision");
        assert_eq!(chain.check_prepass(40), TokenCheck::Lagged, "and is late, not half raw");
        assert_eq!((chain.counters.tainted_frames, chain.counters.token_mismatches), (0, 0));
        for frame in 42..50 {
            let token = chain.issue(frame, at(1));
            assert!(token.raw, "the flip settles with one lagged prepass");
            chain.sight(Some(frame), Sight::Prepass);
            chain.sight(Some(frame), Sight::Resolve);
            evaluate(&mut chain, token);
        }
        assert!(chain.probe().settled(true));
        assert_eq!(chain.check_prepass(900), TokenCheck::Mismatch, "the negative control: a value no token explains");
        assert_eq!(chain.counters.tainted_frames, 1);
    }

    #[test]
    fn rr_raw_token_stays_stock_until_three_clean_frames_were_seen_in_the_asked_state() {
        let mut chain = confirming_chain();
        let mut raw_at = None;
        for entry in 10..30 {
            let token = clean_frame(&mut chain, entry);
            assert!(chain.asked, "the title is asked for the raw state from the first ready token");
            if token.raw {
                raw_at = Some(entry);
                break;
            }
            assert_eq!(chain.reason, Reason::Confirming);
        }
        assert_eq!(raw_at, Some(10 + CONFIRM_FRAMES + RING as u32 - 1), "three clean frames, each judged when it leaves the ring of four");
        assert_eq!(chain.epoch, 1);

        let mut silent = confirming_chain();
        for entry in 10..40 {
            assert!(!silent.issue(entry, at(u64::from(entry))).raw, "the negative control: asked, nothing observed, never raw");
        }
        assert_eq!(silent.reason, Reason::Confirming);
    }

    #[test]
    fn rr_raw_mixed_frame_restarts_the_confirmation_run() {
        for mixed in [Sight::StockOnly, Sight::SsrVariant, Sight::PartialTrace, Sight::Blocked] {
            let mut chain = confirming_chain();
            clean_frame(&mut chain, 10);
            clean_frame(&mut chain, 11);
            clean_frame(&mut chain, 12);
            chain.sight(Some(12), mixed);
            for entry in 13..(13 + CONFIRM_FRAMES + RING as u32 - 1) {
                assert!(!clean_frame(&mut chain, entry).raw, "{mixed:?} on frame 12 voids the run at entry {entry}");
            }
            assert!(clean_frame(&mut chain, 13 + CONFIRM_FRAMES + RING as u32 - 1).raw);
            assert_eq!(chain.counters.mixed_frames, 1);
        }

        let mut no_prepass = confirming_chain();
        for entry in 10..30 {
            let token = no_prepass.issue(entry, at(u64::from(entry)));
            no_prepass.sight(Some(entry), Sight::Resolve);
            assert!(!token.raw, "a frame whose opaque prepass never showed is the screen-space variant, not a clean frame");
        }
    }

    #[test]
    fn rr_raw_blocked_frames_never_engage_and_stand_down_at_the_limit() {
        let mut chain = confirming_chain();
        for entry in 0..MIXED_LIMIT + RING as u32 {
            assert!(!chain.issue(entry, at(u64::from(entry))).raw, "entry {entry}");
            chain.sight(Some(entry), Sight::Prepass);
            chain.sight(Some(entry), Sight::Resolve);
            chain.sight(Some(entry), Sight::Blocked);
        }
        assert_eq!(chain.counters.mixed_frames, u64::from(MIXED_LIMIT));
        assert!(!chain.issue(1000, at(1000)).raw);
        assert_eq!(chain.reason.to_string(), "not_ready:unconfirmed");
        assert!(!chain.asked, "the title is no longer held in the raw state");
        assert_eq!(chain.counters.tainted_frames, 0);

        assert!(chain.set_wanted(true).is_ok());
        chain.issue(1001, at(1001));
        assert!(chain.asked, "asking for rr_raw again retries");

        let mut valued = confirming_chain();
        let engaged = (0..MIXED_LIMIT + RING as u32).any(|entry| clean_frame(&mut valued, entry).raw);
        assert!(engaged, "positive control: the same frames without the blocked sight engage");
    }

    #[test]
    fn rr_raw_three_short_raw_runs_stand_down_instead_of_tainting_forever() {
        let run = |raw_tokens: u32, falls: u32| {
            let mut chain = engaged_chain();
            let (mut entry, mut present) = (2, 10);
            for _ in 0..falls {
                for _ in 1..raw_tokens {
                    assert!(chain.issue(entry, at(present)).raw);
                    entry += 1;
                    present += 1;
                }
                assert!(chain.taint(Taint::Refused("no rays")));
                assert!(!chain.issue(entry, at(present)).raw);
                present += DWELL_PRESENTS;
                chain.issue(entry + 1, at(present));
                entry += 2;
                present += 1;
            }
            chain
        };
        let short = run(1, SHORT_FALLS);
        assert!(!short.current.raw);
        assert_eq!(short.reason.to_string(), "not_ready:refusing:no_rays");
        assert!(!short.asked);
        assert_eq!(short.counters.falls, u64::from(SHORT_FALLS));

        let almost = run(1, SHORT_FALLS - 1);
        assert!(almost.current.raw, "one fall fewer returns to raw after the dwell");

        let long = run(SETTLE_TOKENS, SHORT_FALLS + 2);
        assert!(long.current.raw, "positive control: falls after settled raw runs keep returning");
    }

    #[test]
    fn rr_raw_frame_numbers_do_not_wrap_with_the_serial() {
        let mut chain = armed_chain(false);
        chain.serial = u16::MAX - 1;
        let tokens = [1, 2, 3].map(|entry| chain.issue(entry, STEADY));
        assert_eq!(tokens.map(|token| token.serial), [u16::MAX, 0, 1]);
        assert_eq!(tokens.map(|token| chain.frame_of(token)), [1, 2, 3]);
    }

    #[test]
    fn rr_raw_frames_of_an_older_epoch_do_not_confirm_the_new_one() {
        let mut chain = confirming_chain();
        clean_frame(&mut chain, 10);
        clean_frame(&mut chain, 11);
        clean_frame(&mut chain, 12);
        chain.set_wanted(false).unwrap();
        assert!(!chain.issue(13, at(13)).raw);
        assert!(!chain.asked);
        chain.set_wanted(true).unwrap();
        let mut raw_at = None;
        for entry in 14..40 {
            if clean_frame(&mut chain, entry).raw {
                raw_at = Some(entry);
                break;
            }
        }
        assert_eq!(chain.epoch, 3);
        assert_eq!(raw_at, Some(14 + CONFIRM_FRAMES + RING as u32 - 1), "only frames issued after the last change count");
    }

    #[test]
    fn rr_raw_stock_only_program_on_a_raw_frame_taints_it_at_once() {
        let mut chain = engaged_chain();
        let token = chain.issue(50, at(1));
        assert_eq!(chain.sight(Some(50), Sight::StockOnly), token);
        assert!(chain.seen[usize::from(token.serial) % RING].stock_only);
        for entry in 51..54 {
            chain.issue(entry, at(1));
        }
        assert!(!chain.issue(54, at(1)).raw, "judged as disobeyed when it leaves the ring");
        assert_eq!(chain.reason, Reason::Tainted(Taint::TitleDisobeyed));
    }

    #[test]
    fn rr_raw_compute_form_frame_is_counted_and_not_disobeyed() {
        let mut chain = engaged_chain();
        let token = chain.issue(50, at(1));
        for sight in [Sight::Prepass, Sight::Resolve, Sight::ComputeForm] {
            assert_eq!(chain.sight(Some(50), sight), token);
        }
        evaluate(&mut chain, token);
        let raw_token = chain.issue(51, at(1));
        for sight in [Sight::Prepass, Sight::Resolve] {
            chain.sight(Some(51), sight);
        }
        evaluate(&mut chain, raw_token);
        for entry in 52..55 {
            clean_frame(&mut chain, entry);
        }
        assert!(chain.current.raw, "frame 50 left the ring raw");
        assert_eq!((chain.counters.compute_form_frames, chain.counters.mixed_frames), (1, 0));
        assert!(raw_token.raw);
        let mut control = engaged_chain();
        control.issue(50, at(1));
        for sight in [Sight::Prepass, Sight::Resolve, Sight::StockOnly] {
            control.sight(Some(50), sight);
        }
        for entry in 51..55 {
            clean_frame(&mut control, entry);
        }
        assert_eq!(control.reason, Reason::Tainted(Taint::TitleDisobeyed), "the same program listed stock-only taints the frame");
        assert_eq!(control.counters.compute_form_frames, 0);
    }

    #[test]
    fn rr_raw_stock_only_list_is_data_amended_without_a_code_change() {
        assert_eq!(role_in(COMPUTE_TRACE, &STOCK_ONLY), Some(Role::ComputeTrace));
        assert_eq!(role_in(SPATIAL_FILTER, &STOCK_ONLY), Some(Role::ComputeForm));
        assert_eq!(role_in(0x7188_3e40_620a_567a, &STOCK_ONLY), Some(Role::StockOnly));
        assert_eq!(role_in(SSR_VARIANT, &STOCK_ONLY), Some(Role::SsrVariant));
        assert_eq!(role_in(OPAQUE, &STOCK_ONLY), Some(Role::Prepass));
        assert_eq!(role_in(RESOLVE, &STOCK_ONLY), Some(Role::Resolve));
        assert_eq!(role_in(WATER_RESOLVE, &STOCK_ONLY), Some(Role::Water));
        assert_eq!(role_in(ALPHA_RESOLVE, &STOCK_ONLY), Some(Role::Alpha));
        assert_eq!(role_in(WATER, &STOCK_ONLY), Some(Role::Sibling));
        assert_eq!(role_in(0x5701_473f_4641_b30f, &STOCK_ONLY), None);
    }

    #[test]
    fn rr_raw_repeated_hook_entry_judges_no_frame_still_in_the_ring() {
        let mut chain = engaged_chain();
        let first = chain.issue(100, at(1));
        chain.sight(Some(100), Sight::Resolve);
        for frame in 101..104 {
            chain.issue(frame, at(1));
        }
        for _ in 0..5 {
            assert!(chain.issue(103, at(1)).raw, "the same entry again issues no token, so nothing leaves the ring");
        }
        assert!(!chain.seen[usize::from(first.serial) % RING].judged);
        assert!(!chain.issue(104, at(1)).raw);
    }

    #[test]
    fn rr_raw_fault_parses_its_four_forms_and_refuses_only_the_named_sibling() {
        assert_eq!(parse_fault("energy"), Some(Fault::Energy));
        assert_eq!(parse_fault("tint"), Some(Fault::Tint));
        assert_eq!(parse_fault(" stamp\n"), Some(Fault::Stamp));
        let opaque = parse_fault("sibling:fd8393c7");
        assert_eq!(opaque, Some(Fault::Sibling { prefix: 0xfd83_93c7, digits: 8 }));
        for bad in ["", "sibling:", "sibling:xyz", "sibling:+1", "sibling:00000000000000000", "cut", "Energy"] {
            assert_eq!(parse_fault(bad), None, "{bad:?}");
        }
        assert_eq!(faulted(opaque, OPAQUE, Ok(())), Err(Refusal::Fault));
        assert_eq!(faulted(opaque, WATER, Ok(())), Ok(()), "the negative control: another program is left alone");
        assert_eq!(faulted(parse_fault("sibling:fd8393c7f4e0e3da"), OPAQUE, Ok(())), Err(Refusal::Fault));
        assert_eq!(faulted(Some(Fault::Energy), OPAQUE, Ok(())), Ok(()));
        assert_eq!(faulted(None, OPAQUE, Err(Refusal::NoDxil)), Err(Refusal::NoDxil));

        let mut chain = armed_chain(true);
        ready_ledger(&mut chain);
        chain.ledger.sibling(OPAQUE, 0, DEFAULT_KEEP, faulted(opaque, OPAQUE, Ok(())));
        assert!(!chain.issue(1, STEADY).raw);
        assert_eq!(chain.reason.to_string(), "not_ready:sibling:fd8393c7f4e0e3da:fault");
    }

    #[test]
    fn rr_raw_prepass_check_matches_lags_and_taints_on_mismatch() {
        let mut chain = engaged_chain();
        chain.issue(2, at(1));
        assert_eq!(chain.check_prepass(2), TokenCheck::Match);
        assert_eq!(chain.check_prepass(1), TokenCheck::Lagged);
        assert_eq!(chain.counters.token_lags, 1);
        assert_eq!(chain.counters.tainted_frames, 0);

        assert_eq!(chain.check_prepass(40), TokenCheck::Mismatch);
        assert_eq!(chain.counters.token_mismatches, 1);
        assert_eq!(chain.counters.tainted_frames, 1);
        assert!(chain.begin_eval(chain.current).reset, "a tainted frame resets RR on the next evaluate");
        assert!(!chain.issue(3, at(2)).raw);
        assert_eq!(chain.reason, Reason::Tainted(Taint::TokenMismatch));

        let mut stock_then_raw = armed_chain(false);
        ready_ledger(&mut stock_then_raw);
        stock_then_raw.issue(1, STEADY);
        stock_then_raw.set_wanted(true).unwrap();
        stock_then_raw.issue(2, at(1));
        assert_eq!(stock_then_raw.check_prepass(1), TokenCheck::Lagged, "the stock frame's own prepass recorded under a raw token belongs to the stock frame");
        assert_eq!(stock_then_raw.counters.tainted_frames, 0);

        let mut unissued = armed_chain(true);
        assert_eq!(unissued.check_prepass(5), TokenCheck::Match, "before the first token every frame is stock and nothing is compared");
        assert_eq!(unissued.counters.token_mismatches, 0);
    }

    #[test]
    fn rr_raw_taint_is_counted_once_per_frame_and_ignored_on_stock_frames() {
        let mut chain = engaged_chain();
        assert!(chain.taint(Taint::TitleDisobeyed));
        assert!(chain.taint(Taint::Stamp));
        assert_eq!(chain.counters.tainted_frames, 1);
        assert!(!chain.issue(2, at(1)).raw);
        assert_eq!(chain.reason, Reason::Tainted(Taint::TitleDisobeyed));
        assert!(!chain.taint(Taint::Binding), "a stock frame has nothing raw to taint");
        assert_eq!(chain.counters.tainted_frames, 1);
        assert_eq!(chain.falls, vec![(Reason::Tainted(Taint::TitleDisobeyed), 1)]);
    }

    #[test]
    fn rr_raw_dwell_holds_stock_for_120_presents_after_an_automatic_fall() {
        let mut chain = engaged_chain();
        assert!(!chain.issue(2, Inputs { rr_denoising: false, ..at(100) }).raw);
        for present in 101..100 + DWELL_PRESENTS {
            assert!(!chain.issue(3, at(present)).raw, "present {present}");
            assert_eq!(chain.reason, Reason::Dwell);
        }
        assert!(chain.issue(4, at(100 + DWELL_PRESENTS)).raw);
        assert_eq!(chain.counters.falls, 1);
        assert_eq!(chain.counters.transitions, 2);
    }

    fn transitions_while_rr_flaps(chain: &mut Chain) -> Vec<u64> {
        let mut transitions = Vec::new();
        let mut was = chain.current.raw;
        let mut note = |present: u64, raw: bool, transitions: &mut Vec<u64>| {
            if raw != was {
                transitions.push(present);
                was = raw;
            }
        };
        for present in 1..200u64 {
            let raw = chain.issue(present as u32, at(present)).raw;
            note(present, raw, &mut transitions);
        }
        for present in 200..800u64 {
            let rr_denoising = (present / 5) % 2 == 1;
            let raw = chain.issue(present as u32, Inputs { rr_denoising, ..at(present) }).raw;
            note(present, raw, &mut transitions);
        }
        for present in 800..1200u64 {
            let raw = chain.issue(present as u32, at(present)).raw;
            note(present, raw, &mut transitions);
        }
        transitions
    }

    #[test]
    fn rr_raw_flapping_rr_gives_at_most_one_transition_per_120_presents() {
        let mut chain = engaged_chain();
        let transitions = transitions_while_rr_flaps(&mut chain);
        assert_eq!(transitions.first(), Some(&200), "the chain falls on the first frame RR is not denoising");
        for pair in transitions.windows(2) {
            assert!(pair[1] - pair[0] >= DWELL_PRESENTS, "transitions at presents {} and {}", pair[0], pair[1]);
        }
        assert_eq!(transitions, vec![200, 794 + DWELL_PRESENTS], "one fall, one return 120 presents after RR was last off");
        assert!(chain.current.raw);
    }

    #[test]
    fn rr_raw_requested_transitions_skip_the_dwell() {
        let mut chain = engaged_chain();
        chain.issue(2, Inputs { rr_denoising: false, ..at(10) });
        assert!(!chain.issue(3, at(11)).raw);
        chain.set_wanted(false).unwrap();
        assert!(!chain.issue(4, at(12)).raw);
        assert_eq!(chain.reason, Reason::NotWanted);
        chain.set_wanted(true).unwrap();
        assert!(chain.issue(5, at(13)).raw, "a requested return does not wait out the dwell");
        chain.set_wanted(false).unwrap();
        assert!(!chain.issue(6, at(14)).raw);
        assert_eq!(chain.counters.falls, 1, "a requested stand-down is not a fall");
    }

    #[test]
    fn rr_raw_rr_broken_latches_for_the_boot() {
        let mut chain = engaged_chain();
        assert!(!chain.issue(2, Inputs { rr_broken: true, ..at(1) }).raw);
        for present in 2..2000u64 {
            assert!(!chain.issue(present as u32, at(present)).raw, "present {present}");
            assert_eq!(chain.reason, Reason::RrBroken);
        }
        chain.set_wanted(false).unwrap();
        chain.set_wanted(true).unwrap();
        assert!(!chain.issue(1, at(3000)).raw, "a request does not clear the latch");
    }

    #[test]
    fn rr_raw_refused_evaluate_stands_down_from_the_next_token() {
        let mut chain = engaged_chain();
        assert_eq!(chain.begin_eval(chain.current), Eval { raw: true, reset: false });
        assert!(chain.evaluated(Some(true)));
        assert!(chain.issue(2, at(1)).raw);

        assert!(chain.begin_eval(chain.current).raw);
        assert!(chain.evaluated(Some(false)), "a genuine refusal counts toward the RR fallback run");
        assert_eq!(chain.counters.raw_frames_without_rr, 1);
        assert!(!chain.issue(3, at(2)).raw);
        assert_eq!(chain.reason, Reason::RrRefused);
        assert!(!chain.issue(4, at(3)).raw);
        assert_eq!(chain.reason, Reason::Dwell);
        assert!(chain.issue(5, at(2 + DWELL_PRESENTS)).raw);

        chain.begin_eval(chain.current);
        chain.evaluated(None);
        assert_eq!(chain.counters.raw_frames_without_rr, 1, "an evaluate that ran nothing showed no raw colour through SR");
        assert!(!chain.issue(6, at(3 + DWELL_PRESENTS)).raw);
    }

    #[test]
    fn rr_raw_evaluate_runs_under_the_token_its_resolve_consumed() {
        let mut chain = engaged_chain();
        let first = chain.current;
        chain.set_wanted(false).unwrap();
        assert!(!chain.issue(2, at(1)).raw);
        assert_eq!(chain.begin_eval(first), Eval { raw: true, reset: true }, "frame 1 is evaluated after token 2 exists");
        assert_eq!(chain.shown, Some((true, Reason::None)));
        assert!(!chain.evaluated(Some(true)));
        assert!(chain.seen[usize::from(first.serial) % RING].evaluated);

        assert!(!chain.begin_eval(chain.current).raw, "the control: the stock frame after it is evaluated as stock");
        assert_eq!(chain.shown, Some((false, Reason::NotWanted)));
        chain.evaluated(Some(true));
        for entry in 3..=5 {
            chain.issue(entry, at(u64::from(entry)));
        }
        assert!(!chain.begin_eval(first).raw, "a token that left the ring explains no evaluate");
    }

    #[test]
    fn rr_raw_token_retired_without_an_evaluate_report_is_tainted_unevaluated() {
        let run = |report: bool| {
            let mut chain = engaged_chain();
            for entry in 1..=4 {
                let token = if entry == 1 { chain.current } else { chain.issue(entry, at(u64::from(entry))) };
                assert!(token.raw, "entry {entry}");
                chain.sight(Some(entry), Sight::Prepass);
                chain.sight(Some(entry), Sight::Resolve);
                if report || entry != 1 {
                    assert!(chain.begin_eval(token).raw);
                    chain.evaluated(Some(true));
                }
            }
            let raw = chain.issue(5, at(5)).raw;
            (chain.judged, raw, chain.reason)
        };
        assert_eq!(run(false), (Some(Taint::Unevaluated), false, Reason::Tainted(Taint::Unevaluated)));
        assert_eq!(run(true), (None, true, Reason::None), "the control: the same frames with the report stay raw");
        assert_eq!(Reason::Tainted(Taint::Unevaluated).to_string(), "tainted:unevaluated");
    }

    #[test]
    fn rr_raw_every_evaluate_outcome_but_a_reconstruction_stands_a_raw_token_down_and_shown_colour_is_counted() {
        #[derive(Clone, Copy, Debug)]
        enum Exit {
            Reconstructed,
            SuperResolution,
            Nothing,
            OtherUpscaler,
        }
        let run = |chain: &mut Chain, exit: Exit| {
            let token = chain.current;
            match exit {
                Exit::OtherUpscaler => chain.other_upscaler_ran(token),
                Exit::Reconstructed | Exit::SuperResolution | Exit::Nothing => {
                    chain.begin_eval(token);
                    chain.evaluated(match exit {
                        Exit::Reconstructed => Some(true),
                        Exit::SuperResolution => Some(false),
                        _ => None,
                    });
                }
            }
        };
        for (exit, stays_raw, counted) in [
            (Exit::Reconstructed, true, 0),
            (Exit::SuperResolution, false, 1),
            (Exit::Nothing, false, 0),
            (Exit::OtherUpscaler, false, 1),
        ] {
            let mut chain = engaged_chain();
            run(&mut chain, exit);
            assert_eq!(chain.counters.raw_frames_without_rr, counted, "{exit:?}: raw colour shown without RR");
            assert_eq!(chain.issue(2, at(1)).raw, stays_raw, "{exit:?}");
            assert_eq!(chain.reason == Reason::RrRefused, !stays_raw, "{exit:?}");
            assert_eq!(chain.reset_pending || chain.reset_in_eval, !stays_raw, "{exit:?}: the next evaluate owes a reset");

            let mut stock = armed_chain(false);
            ready_ledger(&mut stock);
            stock.issue(1, STEADY);
            run(&mut stock, exit);
            assert_eq!(stock.counters.raw_frames_without_rr, 0, "{exit:?}: the control, a stock token counts nothing");
            stock.issue(2, at(1));
            assert_eq!(stock.reason, Reason::NotWanted, "{exit:?}: and nothing stands down");
        }
    }

    #[test]
    fn rr_raw_colour_through_another_upscaler_is_counted_and_stands_down() {
        let mut chain = engaged_chain();
        let raw = chain.current;
        chain.other_upscaler_ran(raw);
        assert_eq!(chain.counters.raw_frames_without_rr, 1);
        assert_eq!(chain.shown, Some((true, Reason::None)), "the row says the colour of that frame was raw");
        assert!(!chain.issue(2, at(1)).raw);
        assert_eq!(chain.reason, Reason::RrRefused);

        let mut control = armed_chain(false);
        ready_ledger(&mut control);
        let stock = control.issue(1, STEADY);
        control.other_upscaler_ran(stock);
        assert_eq!(control.counters.raw_frames_without_rr, 0, "the control: a stock frame through another upscaler counts nothing");
        assert_eq!(control.shown, Some((false, Reason::NotWanted)));
    }

    #[test]
    fn rr_raw_own_reset_survives_an_evaluate_that_ran_nothing() {
        let mut chain = armed_chain(false);
        ready_ledger(&mut chain);
        chain.issue(1, STEADY);
        chain.set_wanted(true).unwrap();
        chain.issue(2, at(1));
        assert!(chain.begin_eval(chain.current).reset);
        assert!(!chain.evaluated(None));
        assert_eq!(chain.counters.own_resets, 0);
        assert!(chain.begin_eval(chain.current).reset, "the reset is asked again until an evaluate carries it");
        assert!(chain.begin_eval(chain.current).reset, "a dispatch that never reported keeps the reset owed");
        assert!(!chain.evaluated(Some(true)));
        assert_eq!(chain.counters.own_resets, 1);
        assert!(!chain.begin_eval(chain.current).reset);
    }

    #[test]
    fn rr_raw_own_reset_is_not_counted_as_an_rr_fallback() {
        let mut chain = armed_chain(false);
        ready_ledger(&mut chain);
        chain.issue(1, STEADY);
        assert_eq!(chain.begin_eval(chain.current), Eval { raw: false, reset: false });
        assert!(chain.evaluated(Some(false)), "with no reset of our own the fallback counts");

        chain.set_wanted(true).unwrap();
        assert!(chain.issue(2, at(1)).raw);
        assert_eq!(chain.begin_eval(chain.current), Eval { raw: true, reset: true });
        assert!(!chain.evaluated(Some(false)), "the evaluate that carries our reset is excluded");
        assert_eq!(chain.counters.own_resets, 1);

        chain.issue(3, at(2));
        let eval = chain.begin_eval(chain.current);
        assert!(eval.reset, "standing down is a transition and resets once more");
        assert!(!chain.evaluated(Some(false)));
        chain.issue(4, at(3));
        assert_eq!(chain.begin_eval(chain.current), Eval { raw: false, reset: false });
        assert!(chain.evaluated(Some(false)), "later fallbacks count again");
    }

    #[test]
    fn rr_raw_settles_after_eight_clean_tokens_in_the_asked_state() {
        let mut chain = armed_chain(false);
        ready_ledger(&mut chain);
        chain.issue(0, STEADY);
        chain.set_wanted(true).unwrap();
        for frame in 1..SETTLE_TOKENS {
            chain.issue(frame, at(u64::from(frame)));
            assert!(chain.probe().engaged);
            assert!(!chain.probe().settled(true), "token {frame}");
        }
        chain.issue(SETTLE_TOKENS, at(u64::from(SETTLE_TOKENS)));
        assert!(chain.probe().settled(true));
        assert!(!chain.probe().settled(false));

        chain.taint(Taint::Stamp);
        assert!(!chain.probe().settled(true), "a tainted frame restarts the count");
    }

    #[test]
    fn rr_raw_requests_fail_closed_on_an_unarmed_boot() {
        let mut chain = Chain::new();
        chain.diagnostics = true;
        assert!(chain.set_wanted(true).is_err());
        for request in [
            Request { wanted: Some(true), ..Request::default() },
            keep_request(0x244),
            Request { guides: Some(true), ..Request::default() },
        ] {
            assert_eq!(chain.stage(request), Err(StageRefusal::NotArmed));
        }
        assert!(!chain.wanted);
        assert_eq!((chain.knobs, chain.keep_asked, chain.staged), (Knobs::BOOT, None, None));
        assert!(!Probe::UNARMED.settled(false), "an unarmed boot never settles an rr_raw request, even for 0");
    }

    fn keep_request(mask: u16) -> Request {
        Request { keep: Some(mask), ..Request::default() }
    }

    #[test]
    fn rr_raw_staged_request_takes_effect_whole_at_the_next_distinct_title_frame() {
        let mut chain = armed_chain(false);
        chain.diagnostics = true;
        ready_ledger(&mut chain);
        let first = chain.issue(1, STEADY);
        chain.stage(Request { wanted: Some(true), keep: Some(0x244), guides: Some(false), specmv: Some(true) }).unwrap();
        assert_eq!(chain.keep_asked, Some(0x244), "the cull program of the new mask is prepared from now on");
        assert_eq!((chain.wanted, chain.knobs), (false, Knobs::BOOT), "nothing of a staged request is in effect");
        assert_eq!(chain.issue(1, at(1)), first, "a repeat of the same title frame publishes nothing");
        assert_eq!((chain.wanted, chain.knobs, chain.asked), (false, Knobs::BOOT, false));
        assert!(chain.probe().staged && !chain.probe().settled(false), "a request that is not published is not settled");

        chain.issue(2, at(2));
        assert_eq!((chain.wanted, chain.knobs), (false, Knobs::BOOT), "the whole request waits for the cull program of its mask");
        chain.ledger.sibling(CULL, 0x244, DEFAULT_KEEP, Ok(()));
        assert_eq!(chain.issue(2, at(3)).knobs, Knobs::BOOT, "still the same title frame");
        let published = chain.issue(3, at(4));
        let knobs = Knobs { keep: 0x244, guides: false, specmv: true };
        assert_eq!((chain.wanted, chain.knobs, chain.asked), (true, knobs, true), "every setting lands in one title frame");
        assert_eq!((published.knobs, published.raw, chain.staged, chain.keep_asked), (knobs, true, None, None));
        assert!(chain.begin_eval(published).reset, "the frame that publishes the request carries its reset");

        let mut direct = armed_chain(false);
        ready_ledger(&mut direct);
        direct.issue(1, STEADY);
        direct.set_wanted(true).unwrap();
        direct.issue(1, at(1));
        assert!(direct.asked, "the control: a setting written past the stage changes the decision inside the title frame");

        let mut refused = armed_chain(false);
        refused.diagnostics = true;
        ready_ledger(&mut refused);
        refused.issue(1, STEADY);
        refused.stage(Request { wanted: Some(true), keep: Some(0x744), ..Request::default() }).unwrap();
        refused.ledger.sibling(CULL, 0x744, DEFAULT_KEEP, Err(Refusal::PsoRefused));
        refused.issue(2, at(1));
        assert_eq!(
            (refused.wanted, refused.staged, refused.probe().keep_refused),
            (false, None, Some((0x744, Refusal::PsoRefused))),
            "a refused mask drops the whole request"
        );
    }

    #[test]
    fn rr_raw_request_is_refused_whole_by_an_unarmed_boot_its_title_mode_and_its_build() {
        let on = Request { wanted: Some(true), ..Request::default() };
        let off = Request { wanted: Some(false), ..Request::default() };
        let boot = |title| Probe { armed: true, title, diagnostics: false, ..Probe::UNARMED };
        assert_eq!(Probe::UNARMED.refusal(off), Some(StageRefusal::NotArmed));
        assert_eq!((boot(TitleMode::Hooks).refusal(on), boot(TitleMode::Hooks).refusal(off)), (None, None), "the control: a hooked boot takes both");
        assert_eq!((boot(TitleMode::Full).refusal(on), boot(TitleMode::Full).refusal(off)), (Some(StageRefusal::TitleFull), None));
        assert_eq!(
            (boot(TitleMode::Beer).refusal(on), boot(TitleMode::Beer).refusal(off)),
            (Some(StageRefusal::TitleBeer), Some(StageRefusal::TitleBeer)),
            "refused in both directions"
        );
        assert_eq!(boot(TitleMode::Beer).refusal(keep_request(DEFAULT_KEEP)), None);
        assert_eq!(boot(TitleMode::Hooks).refusal(keep_request(0x244)), Some(StageRefusal::Diagnostics));
        assert_eq!(Probe { diagnostics: true, ..boot(TitleMode::Hooks) }.refusal(keep_request(0x244)), None);
        assert_eq!(
            [StageRefusal::NotArmed, StageRefusal::Diagnostics, StageRefusal::TitleFull, StageRefusal::TitleBeer].map(|refusal| refusal.to_string()),
            ["not_armed", "diagnostics", "title_full", "title_beer"]
        );

        for title in [TitleMode::Full, TitleMode::Beer] {
            let mut chain = armed_chain(false);
            chain.title = title;
            assert!(chain.stage(on).is_err(), "{title}");
            assert_eq!((chain.staged, chain.wanted), (None, false), "{title}: a refused request stages nothing");
        }
    }

    #[test]
    fn rr_raw_keep_change_waits_for_its_cull_program() {
        let mut chain = engaged_chain();
        chain.diagnostics = true;
        chain.stage(keep_request(0x244)).unwrap();
        let token = chain.issue(2, at(1));
        assert!(token.raw);
        assert_eq!(token.knobs.keep, DEFAULT_KEEP, "the old mask stays until the new cull program exists");

        chain.ledger.sibling(CULL, 0x244, DEFAULT_KEEP, Ok(()));
        let token = chain.issue(3, at(2));
        assert!(token.raw);
        assert_eq!(token.knobs.keep, 0x244);
        assert!(chain.begin_eval(chain.current).reset, "a mask change resets RR");

        chain.stage(keep_request(0x744)).unwrap();
        chain.ledger.sibling(CULL, 0x744, DEFAULT_KEEP, Err(Refusal::PsoRefused));
        let token = chain.issue(4, at(3));
        assert!(token.raw, "a refused extra mask does not end raw");
        assert_eq!(token.knobs.keep, 0x244);
        assert_eq!(chain.probe().keep_refused, Some((0x744, Refusal::PsoRefused)));
    }

    #[test]
    fn rr_raw_arm_report_is_complete_only_with_the_hooks_its_title_mode_places() {
        let report = |title, hooks| ArmReport { sites: ArmReport::ALL_SITES, hooks, title, reason: "ok" };
        for title in [TitleMode::Hooks, TitleMode::Full] {
            assert!(report(title, 0b11).complete(), "{title}");
            for hooks in [0b00, 0b01, 0b10] {
                assert!(!report(title, hooks).complete(), "{title} without both hook bits ({hooks:02b})");
            }
        }
        assert!(report(TitleMode::Beer, 0).complete());
        for hooks in [0b01, 0b10, 0b11] {
            assert!(!report(TitleMode::Beer, hooks).complete(), "beer with a hook bit set ({hooks:02b})");
        }
        for title in TitleMode::ALL {
            let missing = ArmReport { sites: 0b101_1111, ..report(title, title.hooks()) };
            assert!(!missing.complete(), "{title} with a site that did not match");
            let kept = ArmReport::from_bits(report(title, title.hooks()).bits());
            assert_eq!((kept.title, kept.hooks, kept.sites), (title, title.hooks(), ArmReport::ALL_SITES));
        }
        assert_eq!(TitleMode::ALL.map(|title| title.to_string()), ["hooks", "full", "beer"]);
    }

    #[test]
    fn rr_raw_arm_and_sibling_lines_keep_their_field_names() {
        let report = ArmReport { sites: 0x7f, hooks: 0b11, title: TitleMode::Hooks, reason: "ok" };
        assert_eq!(
            arm_line(true, report, 0, 4, "ok"),
            "LARP_RR_RAW_ARM ok=1 sites=1111111 hooks=11 title=hooks siblings=0/5 host_pso=4/4 reason=ok"
        );
        let failed = ArmReport { sites: 0b101_1111, hooks: 0, title: TitleMode::Beer, reason: "site 6 bytes differ" };
        assert_eq!(
            arm_line(false, failed, 0, 0, failed.reason),
            "LARP_RR_RAW_ARM ok=0 sites=1011111 hooks=00 title=beer siblings=0/5 host_pso=0/4 reason=site_6_bytes_differ"
        );
        assert!(!failed.complete());
        assert_eq!(sibling_line(OPAQUE, 0, Ok(())), "LARP_RR_RAW_SIBLING hash=fd8393c7f4e0e3da result=ok");
        assert_eq!(
            sibling_line(CULL, 0x444, Err(Refusal::Abi("user_data"))),
            "LARP_RR_RAW_SIBLING hash=03e3e26783a5799b keep=444 result=abi:user_data"
        );
        for (refusal, text) in [
            (Refusal::CachedOnly, "cached_only"),
            (Refusal::NoDxil, "no_dxil"),
            (Refusal::PsoRefused, "pso_refused"),
            (Refusal::SameAsStock, "same_as_stock"),
        ] {
            assert_eq!(refusal.to_string(), text);
        }
    }

    struct Title {
        chain: Chain,
        rays: PerToken<u32>,
        newest_only: Option<(u16, u32)>,
        lost_by_newest_only: u32,
        rays_missing: u32,
    }

    impl Title {
        fn engaged() -> Self {
            Self { chain: engaged_chain(), rays: PerToken::new(), newest_only: None, lost_by_newest_only: 0, rays_missing: 0 }
        }

        fn issue(&mut self, entry: u32) -> Token {
            self.chain.issue(entry, at(u64::from(entry)))
        }

        fn dither(&mut self, value: Option<u32>) -> Token {
            let token = self.chain.bind_dither(value);
            if token.raw {
                self.chain.bound(MATERIAL, token);
            }
            token
        }

        fn prepass(&mut self, entry: u32) -> Token {
            let token = self.chain.bind(OPAQUE, entry);
            if token.raw {
                self.chain.bound(OPAQUE, token);
            }
            if token.issued {
                self.rays.put(token, entry);
                self.newest_only = Some((token.serial, entry));
            }
            token
        }

        fn resolve(&mut self, entry: u32) -> Eval {
            let token = self.chain.resolved(entry, true);
            if self.rays.get(token) != Some(&entry) {
                self.rays_missing += 1;
            }
            if self.newest_only != Some((token.serial, entry)) {
                self.lost_by_newest_only += 1;
            }
            let consumed = self.chain.consumed.take().unwrap_or(Token::STOCK);
            let eval = self.chain.begin_eval(consumed);
            self.chain.evaluated(Some(true));
            eval
        }

        fn masks_of(&self, entry: u32) -> (u8, u8) {
            let seen = self.chain.seen[self.chain.slot_of(entry).expect("in the ring")];
            (seen.programs, seen.siblings)
        }

        fn verdict(&self) -> [u64; 6] {
            let counters = &self.chain.counters;
            [
                counters.tainted_frames,
                counters.mixed_frames,
                counters.dither_splits,
                counters.token_mismatches,
                counters.falls,
                u64::from(self.rays_missing),
            ]
        }
    }

    const CLEAN: [u64; 6] = [0; 6];
    const BOTH: u8 = program_bit(OPAQUE) | program_bit(MATERIAL);

    #[test]
    fn rr_raw_two_prepasses_in_one_present_interval_and_none_in_the_next_stay_clean() {
        let run = |second_prepass: bool| {
            let mut title = Title::engaged();
            title.dither(Some(1));
            title.prepass(1);
            title.issue(2);
            title.dither(Some(2));
            if second_prepass {
                assert!(title.prepass(2).raw);
            }
            assert!(title.resolve(1).raw, "the resolve of frame 1 follows the prepass of frame 2");
            assert!(title.chain.current.raw);
            assert_eq!(title.chain.clock(), Some(2));
            assert!(title.resolve(2).raw, "the next interval holds a resolve and no prepass");
            assert_eq!(title.chain.clock(), Some(3));
            if second_prepass {
                assert_eq!((title.masks_of(1), title.masks_of(2)), ((BOTH, BOTH), (BOTH, BOTH)));
            }
            for entry in 3..=7 {
                title.issue(entry);
                title.dither(Some(entry));
                title.prepass(entry);
                title.resolve(entry);
            }
            (title.verdict(), title.lost_by_newest_only)
        };
        let (verdict, lost_by_newest_only) = run(true);
        assert_eq!(verdict, CLEAN);
        assert_eq!(lost_by_newest_only, 1, "the control: one slot for the newest prepass would have lost the rays of frame 1");
        let (without, _) = run(false);
        assert_eq!((without[0], without[4], without[5]), (1, 1, 1), "the control: frame 2 without its own prepass has no rays, is tainted and falls");
    }

    #[test]
    fn rr_raw_resolve_of_one_frame_before_the_dither_and_prepass_of_the_next_stays_clean() {
        let run = |skipped_resolve: Option<u32>| {
            let mut title = Title::engaged();
            title.dither(Some(1));
            title.prepass(1);
            for entry in 1..=7 {
                if skipped_resolve != Some(entry) {
                    assert!(title.resolve(entry).raw || skipped_resolve.is_some(), "frame {entry}");
                    assert_eq!(title.chain.clock(), Some(u64::from(entry) + 1));
                }
                title.issue(entry + 1);
                title.dither(Some(entry + 1));
                title.prepass(entry + 1);
                assert_eq!(title.chain.clock(), Some(u64::from(entry) + 1), "the present between prepass and trace of frame {}", entry + 1);
                if skipped_resolve.is_none() {
                    assert_eq!(title.masks_of(entry + 1), (BOTH, BOTH));
                }
            }
            title.verdict()
        };
        assert_eq!(run(None), CLEAN);
        let without = run(Some(2));
        assert_eq!((without[0], without[1], without[4]), (1, 1, 1), "the control: a frame whose resolve never ran is mixed, tainted and falls");
    }

    #[test]
    fn rr_raw_prepass_before_the_trace_and_resolve_of_its_own_interval_stays_clean() {
        let run = |stray: Option<u32>| {
            let mut title = Title::engaged();
            for entry in 1..=7 {
                if entry != 1 {
                    title.issue(entry);
                }
                title.dither(Some(entry));
                title.prepass(entry);
                if stray == Some(entry) {
                    title.chain.bind(OPAQUE, 900);
                }
                assert_eq!(title.chain.clock(), Some(u64::from(entry)), "the trace of frame {entry} is recorded next");
                assert!(title.resolve(entry).raw || stray.is_some());
                assert_eq!(title.chain.clock(), Some(u64::from(entry) + 1));
            }
            title.verdict()
        };
        assert_eq!(run(None), CLEAN);
        let strayed = run(Some(3));
        assert_eq!((strayed[0], strayed[3], strayed[4]), (1, 1, 1), "the control: a prepass value no token explains taints and falls");
    }

    const RAW_FRAMES: std::ops::RangeInclusive<u32> = 3..=5;

    fn transition_run(lead: u32, by_value: bool) -> (Title, [u32; 2], Vec<(u8, u8)>) {
        let mut title = Title { chain: armed_chain(false), ..Title::engaged() };
        ready_ledger(&mut title.chain);
        let mut issued = 0;
        let mut raw_dither_on_stock = [0; 2];
        let mut raw_masks = Vec::new();
        for entry in 1..=8 {
            while issued < entry + lead {
                issued += 1;
                if issued == *RAW_FRAMES.start() {
                    title.chain.set_wanted(true).unwrap();
                }
                if issued == *RAW_FRAMES.end() + 1 {
                    title.chain.set_wanted(false).unwrap();
                }
                assert_eq!(title.issue(issued).raw, RAW_FRAMES.contains(&issued), "token {issued}");
            }
            let newest_alone = title.chain.current.raw;
            let dither = title.dither(by_value.then_some(entry));
            let frame = title.prepass(entry);
            assert_eq!(frame.raw, RAW_FRAMES.contains(&entry), "frame {entry}");
            raw_dither_on_stock[0] += u32::from(dither.raw && !frame.raw);
            raw_dither_on_stock[1] += u32::from(newest_alone && !frame.raw);
            if frame.raw {
                raw_masks.push(title.masks_of(entry));
            }
            title.resolve(entry);
        }
        (title, raw_dither_on_stock, raw_masks)
    }

    #[test]
    fn rr_raw_guessed_dither_is_raw_only_under_two_raw_tokens_and_never_on_a_stock_frame() {
        let dither = program_bit(MATERIAL);
        for (lead, split_frame, timing) in [(0, 3, [8, 0]), (1, 5, [0, 8])] {
            let (title, raw_dither_on_stock, raw_masks) = transition_run(lead, false);
            let counters = title.chain.counters;
            assert_eq!(raw_dither_on_stock[0], 0, "lead {lead}: no stock frame got the raw dither");
            assert_eq!(
                (counters.dither_transition_splits, counters.dither_splits, counters.falls, counters.tainted_frames),
                (1, 0, 0, 0),
                "lead {lead}: one stock dither on a raw frame per cycle, counted apart and not a fall"
            );
            assert_eq!(title.chain.short_falls, 0, "lead {lead}");
            assert_eq!([counters.dither_lead[1], counters.dither_lead[2]], timing, "lead {lead}: the counters name the timing");
            assert_eq!((counters.dither_keyed, counters.dither_guessed), (0, 8));
            for (entry, (programs, siblings)) in RAW_FRAMES.zip(raw_masks) {
                assert_eq!(programs & dither, dither);
                assert_eq!(siblings & dither == 0, entry == split_frame, "lead {lead}: frame {entry} shows the split in its masks");
            }
            assert_eq!(raw_dither_on_stock[1], lead, "the control: the newest token alone puts a raw dither on a stock frame when the hook leads");
        }
    }

    #[test]
    fn rr_raw_dither_that_reads_its_frame_value_binds_that_token_and_a_wrong_value_is_distrusted() {
        for lead in [0, 1] {
            let (title, raw_dither_on_stock, raw_masks) = transition_run(lead, true);
            assert_eq!(raw_masks, [(BOTH, BOTH); 3]);
            assert_eq!((title.chain.counters.dither_keyed, title.chain.counters.dither_guessed), (8, 0));
            let counters = title.chain.counters;
            assert_eq!(raw_dither_on_stock[0], 0);
            assert_eq!(
                (counters.dither_transition_splits, counters.dither_splits, counters.dither_value_misses, counters.falls),
                (0, 0, 0, 0),
                "lead {lead}: a read value leaves no guess to split"
            );
        }

        let mut stale = Title::engaged();
        for entry in 2..=4 {
            stale.issue(entry);
            let bound = stale.dither(Some(entry - 1));
            assert_eq!(bound.title_frame, if entry == 2 { 1 } else { entry }, "the value of the frame before is believed once");
            stale.prepass(entry);
            stale.resolve(entry);
        }
        assert_eq!(stale.chain.counters.dither_value_misses, 1, "the first disagreement with the prepass ends the trust");
        assert!(stale.chain.dither_by_guess);
        assert_eq!((stale.chain.counters.dither_splits, stale.chain.counters.falls), (0, 0));

        let mut unexplained = Title::engaged();
        unexplained.issue(2);
        assert_eq!(unexplained.dither(Some(900)), unexplained.chain.current, "a value no token explains falls back to the guess");
        unexplained.prepass(2);
        assert_eq!((unexplained.chain.counters.dither_value_misses, unexplained.chain.counters.token_mismatches), (0, 0));
        assert!(!unexplained.chain.dither_by_guess);
    }

    #[test]
    fn rr_raw_dither_lead_counters_say_where_the_newest_token_stood() {
        let mut title = Title::engaged();
        title.issue(2);
        title.dither(None);
        title.prepass(2);
        title.issue(3);
        title.issue(4);
        title.dither(Some(3));
        title.prepass(3);
        title.issue(5);
        title.issue(6);
        title.dither(None);
        title.prepass(4);
        title.dither(None);
        title.issue(7);
        title.prepass(7);
        title.dither(Some(7));
        title.prepass(4);
        let counters = title.chain.counters;
        assert_eq!(counters.dither_lead, [1, 1, 1, 1, 1], "one behind, same, one ahead, two ahead, three ahead");
        assert_eq!((counters.dither_keyed, counters.dither_guessed), (2, 3));
        assert_eq!(counters.dither_value_misses, 1, "the keyed dither of frame 7 before the prepass of frame 4");
        let mut period = (counters, counters);
        period.0.dither_lead[1] = DITHER_PERIOD - 5;
        period.1.dither_lead[1] = DITHER_PERIOD - 4;
        assert!(dither_line(period.0, period.1).unwrap().starts_with("LARP_RR_RAW_DITHER kind=count keyed=2 guessed=3 "));
        period.0.dither_lead[1] += 1;
        period.1.dither_lead[1] += 1;
        assert_eq!(dither_line(period.0, period.1), None, "the control: no line between the periods");
        assert_eq!(dither_line(counters, counters), None);
    }

    #[test]
    fn rr_raw_unreadable_or_unexplained_frame_value_binds_stock_is_counted_and_taints_a_raw_frame() {
        for program in [OPAQUE, WATER, WATER_SSR, CULL] {
            let mut chain = engaged_chain();
            let raw = chain.current;
            assert!(chain.bind_unreadable(program), "{program:016x}: the raw frame is tainted");
            assert_eq!((chain.counters.unreadable_binds, chain.counters.tainted_frames), (1, 1));
            assert_eq!(chain.seen[usize::from(raw.serial) % RING].programs, 0, "nothing is recorded as bound under the token");
            assert!(!chain.issue(2, at(1)).raw);
            assert_eq!(chain.reason, Reason::Tainted(Taint::Binding));

            let mut chain = engaged_chain();
            assert_eq!(chain.bind(program, 900), Token::STOCK, "{program:016x}: a value no token explains");
            assert_eq!((chain.counters.token_mismatches, chain.counters.tainted_frames), (1, 1));
            assert!(!chain.issue(2, at(1)).raw);

            let mut control = engaged_chain();
            assert_eq!(control.bind(program, 1), raw, "the control: the value of the token binds it");
            assert_eq!((control.counters.unreadable_binds, control.counters.token_mismatches, control.counters.tainted_frames), (0, 0, 0));
        }
        let mut stock = armed_chain(false);
        ready_ledger(&mut stock);
        stock.issue(1, STEADY);
        assert!(!stock.bind_unreadable(OPAQUE), "a stock frame is counted and not tainted");
        assert_eq!((stock.counters.unreadable_binds, stock.counters.tainted_frames), (1, 0));
        assert!(stock.seen[1].blocked, "and never counts toward the confirmation run");
        assert!(!stock.bind_unreadable(RESOLVE), "a program outside the five is not a bind");
        assert_eq!(stock.counters.unreadable_binds, 1);
    }

    fn finishes_while_the_chain_is_held(run: impl FnOnce() + Send + 'static) -> bool {
        let held = chain();
        let (done, finished) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            run();
            done.send(()).ok();
        });
        let finished = finished.recv_timeout(std::time::Duration::from_millis(500)).is_ok();
        drop(held);
        worker.join().unwrap();
        finished
    }

    #[test]
    fn rr_raw_arm_on_an_unset_flag_takes_no_lock_writes_nothing_and_returns_false() {
        let report = ArmReport { sites: ArmReport::ALL_SITES, hooks: ArmReport::ALL_HOOKS, title: TitleMode::Hooks, reason: "ok" };
        assert!(!requested(), "the test process runs with LARP_RR_RAW unset");
        let before = (ARM_BITS.load(Relaxed), ARM_DECIDED.load(Relaxed), ARMED.load(Relaxed));
        assert!(finishes_while_the_chain_is_held(move || assert!(!arm(report))));
        assert!(finishes_while_the_chain_is_held(move || assert!(!arm_when(false, report))));
        assert_eq!((ARM_BITS.load(Relaxed), ARM_DECIDED.load(Relaxed), ARMED.load(Relaxed)), before);
        assert_eq!(before, (0, false, false));
        assert!(!finishes_while_the_chain_is_held(|| drop(chain())), "the control: an entry that takes the chain lock waits for it");
    }

    #[test]
    fn rr_raw_dither_bound_under_another_decision_than_its_prepass_is_a_counted_split() {
        let run = |value: Option<u32>, prepass: u32| {
            let mut chain = armed_chain(false);
            ready_ledger(&mut chain);
            let stock = chain.issue(1, STEADY);
            chain.set_wanted(true).unwrap();
            chain.issue(2, at(1));
            let raw = chain.issue(3, at(2));
            assert!(raw.raw && !stock.raw);
            let before = chain.counters;
            let dither = chain.bind_dither(value);
            assert!(dither.raw, "both newest tokens are raw");
            chain.bound(MATERIAL, dither);
            let frame = chain.bind(OPAQUE, prepass);
            let line = dither_line(before, chain.counters);
            let partial = chain.seen[usize::from(frame.serial) % RING].partial;
            let next = chain.issue(4, at(3)).raw;
            (chain.counters.dither_splits, chain.counters.dither_transition_splits, partial, next, chain.reason, line)
        };
        let split = run(None, 1);
        assert_eq!(
            (split.0, split.1, split.2, split.3, split.4),
            (1, 0, true, false, Reason::Tainted(Taint::Split)),
            "a raw dither before the prepass of a stock frame is a split: that frame never counts as clean and the chain stands down"
        );
        assert_eq!(
            split.5.as_deref(),
            Some(
                "LARP_RR_RAW_DITHER kind=split keyed=0 guessed=1 behind1=0 same=0 ahead1=0 ahead2=1 other=0 splits=1 \
                 transition_splits=0 value_misses=0"
            )
        );
        let clean = run(None, 3);
        assert_eq!((clean.0, clean.1, clean.2, clean.3, clean.4), (0, 0, false, true, Reason::None), "the control: the prepass of the newest frame");
        assert_eq!(
            clean.5.as_deref(),
            Some(
                "LARP_RR_RAW_DITHER kind=first keyed=0 guessed=1 behind1=0 same=1 ahead1=0 ahead2=0 other=0 splits=0 \
                 transition_splits=0 value_misses=0"
            )
        );
        let valued = run(Some(2), 1);
        assert_eq!((valued.0, valued.2, valued.3), (1, true, false), "a read value that the prepass contradicts across decisions is the same split");
        assert_eq!(Reason::Tainted(Taint::Split).to_string(), "tainted:split");
    }

    #[test]
    fn rr_raw_row_masks_are_those_of_the_token_the_present_shows() {
        let mut chain = engaged_chain();
        let first = chain.current;
        for (program, sibling) in [(OPAQUE, true), (CULL, true), (WATER_SSR, false)] {
            assert_eq!(chain.bind(program, 1), first);
            if sibling {
                chain.bound(program, first);
            }
        }
        chain.resolved(1, true);
        let consumed = chain.consumed.take().unwrap();
        assert!(chain.begin_eval(consumed).raw);
        chain.evaluated(Some(true));
        let seen = program_bit(OPAQUE) | program_bit(CULL) | program_bit(WATER_SSR);
        assert_eq!(chain.masks(), (seen, program_bit(OPAQUE) | program_bit(CULL)), "a program without its sibling shows as a difference");

        let second = chain.issue(2, at(1));
        chain.bind(OPAQUE, 2);
        chain.bound(OPAQUE, second);
        assert_eq!(chain.masks().0, seen, "the present still shows frame 1 while frame 2 is being recorded");
        chain.resolved(2, true);
        let consumed = chain.consumed.take().unwrap();
        chain.begin_eval(consumed);
        assert_eq!(chain.masks(), (program_bit(OPAQUE), program_bit(OPAQUE)), "the control: the next evaluate moves the row to frame 2");

        let mut stock = armed_chain(false);
        ready_ledger(&mut stock);
        let token = stock.issue(1, STEADY);
        stock.bind(WATER_SSR, 1);
        stock.bound(WATER_SSR, Token { raw: true, ..token });
        stock.bind(OPAQUE, 1);
        assert_eq!(stock.masks(), (program_bit(OPAQUE) | program_bit(WATER_SSR), 0), "a stock token of an armed boot fills the programs and no sibling");
        assert_eq!(
            [OPAQUE, WATER, WATER_SSR, CULL, MATERIAL].map(program_bit),
            [1, 2, 4, 8, 16],
            "the documented bit order of both masks"
        );
        assert_eq!(program_bit(RESOLVE), 0);
    }

    #[test]
    fn rr_raw_clock_follows_the_newest_prepass_or_the_frame_after_the_last_resolve() {
        assert_eq!(next_clock(0, 0), None);
        assert_eq!(next_clock(7, 7), Some(8), "present of frame 7 before frame 8 was recorded");
        assert_eq!(next_clock(8, 7), Some(8), "the prepass of frame 8 was recorded before the present of frame 7");
        assert_eq!(next_clock(0, 3), Some(4));
        assert_eq!(next_clock(5, 0), Some(5));
        assert_ne!(next_clock(8, 7), next_clock(9, 7), "the control: a different prepass frame gives a different clock");
    }

    #[test]
    fn rr_raw_row_is_one_space_free_token_per_design_field() {
        let row = Row {
            token: true,
            reason: Reason::None,
            programs_seen: 0b11101,
            siblings_mask: 0b11101,
            siblings_bound: 4,
            energy_dispatches: 1,
            hit_bound: true,
            ..Row::UNARMED
        };
        assert_eq!(
            row.to_string(),
            "raw_token=1 raw_reason=none raw_siblings_bound=4 raw_energy_dispatches=1 raw_layer_dispatches=0 raw_hit_bound=1 \
             raw_stamp_mismatch=0 raw_token_mismatch=0 raw_title_disobeyed=0 raw_tainted=0 raw_ssr_variant=0 raw_frames_without_rr=0 \
             raw_sentinel_words=none raw_canon_nan_words=none raw_words_serial=none raw_programs_seen=29 raw_siblings_mask=29 \
             raw_engaged=0 raw_taint=none raw_transitions_total=0 raw_tainted_total=0 raw_frames_without_rr_total=0 \
             raw_dither_keyed=0 raw_dither_guessed=0 raw_dither_behind1=0 raw_dither_same=0 raw_dither_ahead1=0 \
             raw_dither_ahead2=0 raw_dither_other=0 raw_dither_splits=0 raw_dither_transition_splits=0 raw_dither_value_misses=0 \
             raw_held_title_stock_total=0"
        );
        let counted = Row { words: Some(Words { serial: 41, sentinel: 12, canon_nan: 0 }), ..row };
        assert!(counted.to_string().contains(" raw_sentinel_words=12 raw_canon_nan_words=0 raw_words_serial=41 "));
        let stock = Row { reason: Reason::NotReady(Piece::HostPso(HostPass::Energy)), ..Row::UNARMED };
        assert!(stock.to_string().starts_with("raw_token=0 raw_reason=not_ready:host_pso:energy "));
        for field in Row::UNARMED.to_string().split(' ') {
            let (name, value) = field.split_once('=').expect("name=value");
            assert!(name.starts_with("raw_") && !value.is_empty(), "{field}");
        }
    }

    #[test]
    fn rr_raw_row_carries_the_engaged_state_the_taint_name_and_the_counters_of_the_boot() {
        let mut chain = armed_chain(false);
        ready_ledger(&mut chain);
        chain.issue(1, STEADY);
        let stock = chain.row();
        assert_eq!((stock.engaged, stock.totals), (false, chain.counters), "the control: a stock boot so far");
        assert_eq!(stock.totals.transitions, 0);

        chain.set_wanted(true).unwrap();
        assert!(chain.issue(2, at(1)).raw);
        chain.taint(Taint::Refused("no hit distance target"));
        let raw = chain.row();
        assert_eq!((raw.engaged, raw.totals.transitions, raw.totals.tainted_frames), (true, 1, 1));

        let totals = Counters {
            transitions: 3,
            tainted_frames: 2,
            raw_frames_without_rr: 1,
            dither_keyed: 40,
            dither_guessed: 5,
            dither_lead: [6, 7, 8, 9, 10],
            dither_splits: 11,
            dither_transition_splits: 12,
            dither_value_misses: 13,
            held_title_stock_frames: 14,
            ..Counters::ZERO
        };
        let shown = Row { engaged: true, taint: Some(Taint::Refused("no hit distance target")), totals, ..Row::UNARMED }.to_string();
        assert!(
            shown.ends_with(
                " raw_engaged=1 raw_taint=no_hit_distance_target raw_transitions_total=3 raw_tainted_total=2 \
                 raw_frames_without_rr_total=1 raw_dither_keyed=40 raw_dither_guessed=5 raw_dither_behind1=6 raw_dither_same=7 \
                 raw_dither_ahead1=8 raw_dither_ahead2=9 raw_dither_other=10 raw_dither_splits=11 raw_dither_transition_splits=12 \
                 raw_dither_value_misses=13 raw_held_title_stock_total=14"
            ),
            "{shown}"
        );
        assert!(Row { taint: Some(Taint::Split), ..Row::UNARMED }.to_string().contains(" raw_taint=split "));
        for field in shown.split(' ') {
            let (name, value) = field.split_once('=').expect("name=value");
            assert!(name.starts_with("raw_") && !value.is_empty() && !value.contains('='), "{field}");
        }
    }

    fn title_chain(title: TitleMode, mode: Mode) -> Chain {
        let mut chain = Chain::new();
        chain.title = title;
        chain.arm(true, wanted_at_boot(mode, title), Knobs::BOOT);
        ready_ledger(&mut chain);
        chain
    }

    fn self_issued_frame(chain: &mut Chain, entry: u32) -> Token {
        chain.self_issue(entry, at(u64::from(entry)), true);
        let dither = chain.bind_dither(Some(entry));
        chain.self_issue(entry, at(u64::from(entry)), false);
        let token = chain.bind(OPAQUE, entry);
        assert_eq!(dither, token, "entry {entry}: the dither and the prepass bind under one token");
        chain.sight(Some(entry), Sight::Prepass);
        chain.resolved(entry, true);
        let consumed = chain.consumed.take().unwrap_or(Token::STOCK);
        chain.begin_eval(consumed);
        chain.evaluated(Some(true));
        token
    }

    #[test]
    fn rr_raw_request_at_boot_follows_the_title_mode() {
        for mode in [Mode::Off, Mode::Wanted] {
            assert_eq!(wanted_at_boot(mode, TitleMode::Hooks), mode == Mode::Wanted, "{mode:?}");
            assert!(!wanted_at_boot(mode, TitleMode::Full), "{mode:?}: a full title replacement is never asked");
            assert_eq!(wanted_at_boot(mode, TitleMode::Beer), mode != Mode::Off, "{mode:?}: a held title is asked on every armed boot");
        }
    }

    #[test]
    fn rr_raw_full_title_boot_is_never_asked_and_never_gets_a_raw_token() {
        let on = Request { wanted: Some(true), ..Request::default() };
        let mut chain = title_chain(TitleMode::Full, Mode::Wanted);
        assert_eq!(chain.stage(on), Err(StageRefusal::TitleFull));
        assert_eq!(chain.set_wanted(true), Err("title_full"));
        for entry in 1..40 {
            let token = clean_frame(&mut chain, entry);
            assert!(!chain.asked && !token.raw, "entry {entry}");
            assert!(!chain.bind(OPAQUE, entry).raw && !chain.bind(CULL, entry).raw, "entry {entry}: no program binds a sibling");
        }
        assert_eq!((chain.counters.raw_tokens, chain.counters.held_title_stock_frames), (0, 0));

        let mut hooked = title_chain(TitleMode::Hooks, Mode::Wanted);
        let engaged = (1..40).any(|entry| clean_frame(&mut hooked, entry).raw);
        assert!(hooked.asked && engaged, "the control: the same boot with a hooked title is asked and engages");
    }

    #[test]
    fn rr_raw_held_title_issues_its_own_token_on_first_sight_and_engages_after_the_confirmation_run() {
        let mut chain = title_chain(TitleMode::Beer, Mode::Wanted);
        assert!(chain.wanted);
        assert_eq!(chain.set_wanted(false), Err("title_beer"));
        assert_eq!(chain.stage(Request { wanted: Some(false), ..Request::default() }), Err(StageRefusal::TitleBeer));

        let first = chain.self_issue(100, at(100), true).expect("a frame value no token explains is issued on first sight");
        assert_eq!((first.title_frame, first.raw, first.issued), (100, false, true));
        assert_eq!(chain.self_issue(100, at(100), false), None, "a value the ring explains is not issued again");
        assert_eq!(chain.counters.stock_tokens, 1);

        let mut raw_at = None;
        for entry in 100..140 {
            if self_issued_frame(&mut chain, entry).raw {
                raw_at = Some(entry);
                break;
            }
        }
        let engaged = 100 + CONFIRM_FRAMES + RING as u32 - 1;
        assert_eq!(raw_at, Some(engaged), "raw after the same confirmation run a hooked title needs");
        assert_eq!(chain.counters.held_title_stock_frames, u64::from(engaged - 100), "every frame bound stock before that is a shown mix");
        assert_eq!((chain.counters.token_mismatches, chain.counters.tainted_frames), (0, 0));
        assert!(self_issued_frame(&mut chain, engaged + 1).raw);
        assert_eq!(chain.counters.held_title_stock_frames, u64::from(engaged - 100), "a raw frame is not counted");

        chain.dither_by_guess = true;
        assert_eq!(chain.self_issue(900, at(900), true), None, "a dither whose value has proved unreliable issues nothing");
        assert!(chain.self_issue(900, at(900), false).is_some(), "the prepass of that frame still does");

        let mut hooked = title_chain(TitleMode::Hooks, Mode::Wanted);
        hooked.issue(1, STEADY);
        assert_eq!(hooked.self_issue(100, at(100), false), None, "the control: a hooked title issues nothing on its own");
        assert_eq!(hooked.bind(CULL, 100), Token::STOCK);
        assert_eq!(hooked.counters.token_mismatches, 1, "there an unexplained value binds stock and is counted");
        assert_eq!(hooked.counters.held_title_stock_frames, 0);
    }

    #[test]
    fn rr_raw_programs_are_prepared_only_while_the_flag_can_still_arm() {
        assert!(!preparing_for(false, false, false));
        assert!(!preparing_for(false, false, true));
        assert!(preparing_for(true, false, false), "a program made before the title-state report still gets its sibling");
        assert!(preparing_for(true, true, true));
        assert!(!preparing_for(true, false, true), "a boot whose arming failed makes no more siblings");
    }

    #[test]
    fn rr_raw_unset_flag_leaves_every_global_entry_stock() {
        assert!(!requested(), "the test process runs with LARP_RR_RAW unset");
        assert!(!preparing());
        assert_eq!(boot_keep(), DEFAULT_KEEP);
        assert!(!armed(), "no test arms the process-wide chain");
        assert!(!issue_token(5));
        assert_eq!(frame_token(), Token::STOCK);
        assert_eq!(begin_eval(true), Eval::STOCK);
        assert!(evaluated(Some(false)));
        assert_eq!(check_prepass(9), TokenCheck::Match);
        taint(Taint::Stamp);
        note_sibling(OPAQUE, 0, Err(Refusal::PsoRefused));
        note_host_pso(HostPass::Energy, false);
        note_own_compaction_off();
        assert_eq!(role_of(OPAQUE), None);
        assert_eq!(role_of(RESOLVE), None);
        assert_eq!(note_sight(Some(7), Sight::StockOnly), Token::STOCK);
        assert_eq!(token_of(Some(7)), Token::STOCK);
        assert_eq!(frame_of(Token::STOCK), 0);
        note_bound(OPAQUE, Token::STOCK);
        assert_eq!(bind(OPAQUE, Some(9)), Token::STOCK);
        assert_eq!(bind(OPAQUE, None), Token::STOCK);
        assert_eq!(bind_dither(Some(9)), Token::STOCK);
        assert_eq!(resolved(9, true), Token::STOCK);
        assert_eq!(clock(), None);
        assert_eq!(evaluating(), Token::STOCK);
        note_energy();
        note_layer();
        note_hit_bound(true);
        assert_eq!(PRESENT.energy.load(Relaxed), 0);
        assert_eq!(PRESENT.layers.load(Relaxed), 0);
        assert_eq!(PRESENT.hit_bound.load(Relaxed), 0);
        note_words(Words { serial: 1, sentinel: 2, canon_nan: 3 });
        assert!(!words_asked());
        assert_eq!(present_row(), None);
        assert_eq!(probe(), Probe::UNARMED);
        assert_eq!(stage(Request { wanted: Some(true), keep: Some(0x244), ..Request::default() }), Err(StageRefusal::NotArmed));
        assert_eq!(keep_asked(), None);
        assert_eq!(chain().counters, Counters::default());
        assert_eq!(chain().ledger, Ledger::new());
    }
}

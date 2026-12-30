//! `meshemu-conv check <dump>`: each mesh shader's corner vertex shader with its whole first run and with the one
//! slice.rs cut down, run side by side on made-up memory. Every corner of every slot must write the same outputs,
//! bit for bit. Also counts what each corner costs in both, in instructions run.
//!
//! An interpreter of the text, on the processor: nothing here touches the graphics card.

use crate::ir::{label_of, re, ConvertError, R};
use regex::Regex;
use std::collections::HashMap;
use std::sync::LazyLock;

fn bad<T>(why: impl Into<String>) -> R<T> {
    Err(ConvertError(why.into()))
}

#[derive(Clone, Copy)]
enum Arg {
    Reg(usize),
    Is(u32),
}

#[derive(Clone, Copy, PartialEq)]
enum Ty {
    Bit,
    Int,
    Float,
}

type Calc = fn(u32, u32) -> u32;

enum Op {
    Two(Calc, Arg, Arg),
    Select(Arg, Arg, Arg),
    Copy(Arg),
    One(fn(u32) -> u32, Arg),
    Three(fn(u32, u32, u32) -> u32, Arg, Arg, Arg),
    /// Part of a result of several (a load, a wide multiply).
    Part(usize, usize),
    /// Two results: high and low halves, or quotient and remainder.
    Pair(fn(u32, u32) -> (u32, u32), Arg, Arg),
    /// A number for a handle or a texture read, from everything it is made from.
    Made(u32, Vec<Arg>),
    Load(Arg, Arg, Arg),
    Constants(Arg, Arg),
    Cell(usize, Arg),
    Table(usize),
    Get(usize),
    Set(usize, Arg),
    Vertex,
    Instance,
    Write(u32, Arg),
    Phi(Vec<(usize, Arg)>),
}

enum End {
    Go(usize),
    If(Arg, usize, usize),
    Stop,
}

struct Block {
    ops: Vec<(usize, Op)>,
    end: End,
    /// Arithmetic steps and memory reads.
    cost: [u32; 2],
}

pub struct Program {
    blocks: Vec<Block>,
    regs: usize,
    tables: Vec<Vec<u32>>,
    /// A run asked for a descriptor past `HEAP`.
    far: std::sync::atomic::AtomicBool,
}

fn f(x: u32) -> f32 {
    f32::from_bits(x)
}

/// One pattern for every "not a number": which one an operation gives is not promised.
fn b(x: f32) -> u32 {
    if x.is_nan() { 0x7fc0_0000 } else { x.to_bits() }
}

pub fn mix(a: u32, b: u32) -> u32 {
    let mut h = (a as u64 ^ 0x9e37_79b9_7f4a_7c15).wrapping_mul(0xff51_afd7_ed55_8ccd) ^ (b as u64).wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    h ^= h >> 32;
    h = h.wrapping_mul(0x9fb2_1c65_1e98_df25);
    (h ^ (h >> 29)) as u32
}

/// The word at `at` of the memory `what` names: a mix of what shaders read (small counts, packed fields, floats).
fn memory(seed: u32, what: u32, at: u32) -> u32 {
    let h = mix(mix(seed, what), at & !3);
    let v = mix(h, 77);
    match (v & 7) + if seed & 1 == 0 { 0 } else { 8 } {
        0 | 1 | 8 => h & 0xff,
        2 | 9 => h & 0x7f7f_7f7f,
        3 | 10 => b((h & 0xffff) as f32 / 32768.0 - 1.0),
        4 => b((h & 0xffff) as f32 / 100.0),
        5 | 11 => 0,
        12 => 1 << (h & 31),
        13 => 0x8000_0000 | (h & 0x000f_ffff),
        _ => h,
    }
}

/// What the made-up memory looks like.
#[derive(Clone, Copy)]
pub enum Memory<'a> {
    /// Every buffer has its own endless content.
    Mixed(u32),
    /// As `Mixed`, with what the emulator promises of its own words (recipe.rs).
    Ruled(&'a Rules),
    /// All buffers are one of `FLAT` bytes (zeros after it), as the card test binds it (meshemu-work/gpucheck).
    Flat(u32),
}

/// Bytes of the one buffer of `Memory::Flat`; a constant buffer sees its first 64 KiB.
pub const FLAT: u32 = 1 << 20;

/// Descriptors the card test's heap has (gpucheck.cpp's HEAP).
const HEAP: u32 = 990_000;

/// A made-up memory whose buffers can be named from outside a program, by where they are bound. Two things hold in it as
/// they do in the emulator's: a dword of the root constants that is always 0, and table lists whose entries are views and
/// places in a buffer that can be.
pub struct Rules {
    seed: u32,
    zero: Option<u32>,
    constants: u32,
    tables: u32,
}

impl Rules {
    pub fn new(seed: u32, zero: Option<u32>) -> Rules {
        Rules { seed, zero, constants: bound(seed, 0, 0, 2) ^ 0x5555, tables: bound(seed, 252, 1, 0) }
    }

    /// The buffer at register t`n`, space 2.
    pub fn view(&self, n: u32) -> u32 {
        bound(self.seed, n, 2, 0)
    }

    /// The view at `at` of the heap.
    pub fn heap(&self, at: u32) -> u32 {
        mix(mix(mix(self.seed, 218), at), 0)
    }

    /// A word of a buffer.
    pub fn word(&self, what: u32, at: u32) -> u32 {
        let h = mix(mix(mix(self.seed, what), at & !3), 31);
        if what == self.constants {
            // Every second memory a cluster a group and no list, every fourth no list (recipe.rs, the draw's word).
            let clear = [0xf000_0000, 0, 0x1000_0000, 0][self.seed as usize & 3];
            if self.zero.is_some_and(|z| z * 4 == at) { 0 } else { h & !clear }
        } else if what == self.tables {
            if h >> 31 != 0 { h & 0x83ff_ffff } else { h & 0x300f_ffff }
        } else {
            match (h >> 5 & 15, self.seed >> 2 & 1) {
                (0, _) => h | 0x7fff,
                // Small clusters, small vertex numbers, few instances.
                (1..=11, 1) => h & 0x0003_c78f,
                (1..=3, 0) => h & 0x0003_c78f,
                _ => memory(self.seed, what, at),
            }
        }
    }

    /// Dword `n` of the root constants.
    pub fn constant(&self, n: u32) -> u32 {
        self.word(self.constants, n * 4)
    }

    /// The dword at `at` of the table lists.
    pub fn table(&self, at: u32) -> u32 {
        self.word(self.tables, at)
    }

    /// Element `at` of a typed buffer.
    pub fn typed(&self, what: u32, at: u32) -> u32 {
        mix(mix(mix(mix(self.seed, 68), what), at), 0)
    }
}

/// The handle `createHandleFromBinding` gives in `Memory`, of register `n` of `space`, class 0 (t) or 2 (b).
fn bound(seed: u32, n: u32, space: u32, class: u32) -> u32 {
    mix(mix(seed, binding(&format!("%dx.types.ResBind {{ i32 {n}, i32 {n}, i32 {space}, i8 {class} }}"))), n)
}

fn binding(text: &str) -> u32 {
    text.bytes().fold(217, |h, c| mix(h, c as u32))
}

impl Memory<'_> {
    fn seed(self) -> u32 {
        match self { Memory::Mixed(s) | Memory::Flat(s) => s, Memory::Ruled(r) => r.seed }
    }

    fn word(self, what: u32, at: u32, end: u32) -> u32 {
        match self {
            Memory::Mixed(s) => memory(s, what, at),
            Memory::Ruled(r) => r.word(what, at),
            Memory::Flat(s) => if at < end { memory(s, 0, at) } else { 0 },
        }
    }
}

fn half_to_float(x: u32) -> u32 {
    let (s, e, m) = ((x >> 15) & 1, (x >> 10) & 31, x & 1023);
    let v = match e {
        0 => m as f32 / 16_777_216.0,
        31 if m == 0 => f32::INFINITY,
        31 => f32::NAN,
        _ => f32::from_bits(((e + 112) << 23) | (m << 13)),
    };
    b(if s == 1 { -v } else { v })
}

fn float_to_half(x: u32) -> u32 {
    let (s, v) = ((x >> 16) & 0x8000, f(x & 0x7fff_ffff));
    s | if v.is_nan() { 0x7e00 } else if v >= 65520.0 { 0x7c00 } else if v < 6.103_515_6e-5 { (v * 16_777_216.0) as u32 } else {
        let r = v.to_bits();
        ((r >> 13) - (112 << 10)) & 0x7fff
    }
}

fn unary(op: u32) -> Option<fn(u32) -> u32> {
    Some(match op {
        6 => |x| x & 0x7fff_ffff,
        7 => |x| { let v = f(x); b(if v.is_nan() { 0.0 } else { v.clamp(0.0, 1.0) }) },
        8 => |x| f(x).is_nan() as u32,
        9 => |x| f(x).is_infinite() as u32,
        10 => |x| f(x).is_finite() as u32,
        11 => |x| f(x).is_normal() as u32,
        12 => |x| b(f(x).cos()),
        13 => |x| b(f(x).sin()),
        14 => |x| b(f(x).tan()),
        15 => |x| b(f(x).acos()),
        16 => |x| b(f(x).asin()),
        17 => |x| b(f(x).atan()),
        21 => |x| b(f(x).exp2()),
        22 => |x| b(f(x) - f(x).floor()),
        23 => |x| b(f(x).log2()),
        24 => |x| b(f(x).sqrt()),
        25 => |x| b(1.0 / f(x).sqrt()),
        26 => |x| b(f(x).round_ties_even()),
        27 => |x| b(f(x).floor()),
        28 => |x| b(f(x).ceil()),
        29 => |x| b(f(x).trunc()),
        30 => |x| x.reverse_bits(),
        31 => |x| x.count_ones(),
        32 => |x| if x == 0 { !0 } else { x.trailing_zeros() },
        33 => |x| if x == 0 { !0 } else { x.leading_zeros() },
        130 => float_to_half,
        131 => half_to_float,
        _ => return None,
    })
}

fn binary(op: u32) -> Option<Calc> {
    Some(match op {
        35 => |x, y| b(f(x).max(f(y))),
        36 => |x, y| b(f(x).min(f(y))),
        37 => |x, y| (x as i32).max(y as i32) as u32,
        38 => |x, y| (x as i32).min(y as i32) as u32,
        39 => |x, y| x.max(y),
        40 => |x, y| x.min(y),
        _ => return None,
    })
}

fn tertiary(op: u32) -> Option<fn(u32, u32, u32) -> u32> {
    Some(match op {
        46 => |x, y, z| b(f(x) * f(y) + f(z)),
        48 | 49 => |x, y, z| x.wrapping_mul(y).wrapping_add(z),
        51 => |w, o, x| {
            let (w, o) = (w & 31, o & 31);
            if w == 0 { 0 } else if w + o < 32 { (((x << (32 - w - o)) as i32) >> (32 - w)) as u32 } else { ((x as i32) >> o) as u32 }
        },
        52 => |w, o, x| {
            let (w, o) = (w & 31, o & 31);
            if w == 0 { 0 } else if w + o < 32 { (x >> o) & ((1 << w) - 1) } else { x >> o }
        },
        _ => return None,
    })
}

fn pair(op: u32) -> Option<fn(u32, u32) -> (u32, u32)> {
    Some(match op {
        41 => |x, y| { let r = (x as i32 as i64 * y as i32 as i64) as u64; ((r >> 32) as u32, r as u32) },
        42 => |x, y| { let r = x as u64 * y as u64; ((r >> 32) as u32, r as u32) },
        43 => |x, y| (x.checked_div(y).unwrap_or(!0), x.checked_rem(y).unwrap_or(!0)),
        _ => return None,
    })
}

fn plain(name: &str, bit: bool) -> Option<Calc> {
    Some(match name {
        "add" if !bit => |x, y| x.wrapping_add(y),
        "sub" if !bit => |x, y| x.wrapping_sub(y),
        "mul" if !bit => |x, y| x.wrapping_mul(y),
        "and" => |x, y| x & y,
        "or" => |x, y| x | y,
        "xor" => |x, y| x ^ y,
        "shl" if !bit => |x, y| x << (y & 31),
        "lshr" if !bit => |x, y| x >> (y & 31),
        "ashr" if !bit => |x, y| ((x as i32) >> (y & 31)) as u32,
        "udiv" if !bit => |x, y| x.checked_div(y).unwrap_or(!0),
        "urem" if !bit => |x, y| x.checked_rem(y).unwrap_or(!0),
        "sdiv" if !bit => |x, y| (x as i32).checked_div(y as i32).unwrap_or(-1) as u32,
        "srem" if !bit => |x, y| (x as i32).checked_rem(y as i32).unwrap_or(-1) as u32,
        "fadd" => |x, y| b(f(x) + f(y)),
        "fsub" => |x, y| b(f(x) - f(y)),
        "fmul" => |x, y| b(f(x) * f(y)),
        "fdiv" => |x, y| b(f(x) / f(y)),
        _ => return None,
    })
}

fn compare(float: bool, how: &str) -> Option<Calc> {
    Some(if float {
        match how {
            "oeq" => |x, y| (f(x) == f(y)) as u32,
            "one" => |x, y| (f(x) != f(y) && !f(x).is_nan() && !f(y).is_nan()) as u32,
            "olt" => |x, y| (f(x) < f(y)) as u32,
            "ole" => |x, y| (f(x) <= f(y)) as u32,
            "ogt" => |x, y| (f(x) > f(y)) as u32,
            "oge" => |x, y| (f(x) >= f(y)) as u32,
            "ueq" => |x, y| (f(x) == f(y) || f(x).is_nan() || f(y).is_nan()) as u32,
            "une" => |x, y| (f(x) != f(y)) as u32,
            "ult" => |x, y| !(f(x) >= f(y)) as u32,
            "ule" => |x, y| !(f(x) > f(y)) as u32,
            "ugt" => |x, y| !(f(x) <= f(y)) as u32,
            "uge" => |x, y| !(f(x) < f(y)) as u32,
            "ord" => |x, y| !(f(x).is_nan() || f(y).is_nan()) as u32,
            "uno" => |x, y| (f(x).is_nan() || f(y).is_nan()) as u32,
            _ => return None,
        }
    } else {
        match how {
            "eq" => |x, y| (x == y) as u32,
            "ne" => |x, y| (x != y) as u32,
            "ult" => |x, y| (x < y) as u32,
            "ule" => |x, y| (x <= y) as u32,
            "ugt" => |x, y| (x > y) as u32,
            "uge" => |x, y| (x >= y) as u32,
            "slt" => |x, y| ((x as i32) < y as i32) as u32,
            "sle" => |x, y| (x as i32 <= y as i32) as u32,
            "sgt" => |x, y| (x as i32 > y as i32) as u32,
            "sge" => |x, y| (x as i32 >= y as i32) as u32,
            _ => return None,
        }
    })
}

/// The top-level parts of an argument list.
fn parts(s: &str) -> Vec<&str> {
    let (mut out, mut deep, mut from) = (vec![], 0, 0);
    for (i, c) in s.char_indices() {
        match c {
            '(' | '{' | '[' | '<' => deep += 1,
            ')' | '}' | ']' | '>' => deep -= 1,
            ',' if deep == 0 => {
                out.push(s[from..i].trim());
                from = i + 1;
            }
            _ => {}
        }
    }
    if !s[from..].trim().is_empty() {
        out.push(s[from..].trim());
    }
    out
}

fn kind(ty: &str) -> R<Ty> {
    match ty {
        "i1" => Ok(Ty::Bit),
        "i32" | "i8" => Ok(Ty::Int),
        "float" => Ok(Ty::Float),
        _ => bad(format!("type {ty}")),
    }
}

struct Reader {
    regs: HashMap<String, usize>,
    labels: HashMap<String, usize>,
    tables: HashMap<String, usize>,
}

impl Reader {
    fn reg(&mut self, name: &str) -> usize {
        let n = self.regs.len();
        *self.regs.entry(name.to_string()).or_insert(n)
    }

    fn arg(&mut self, ty: Ty, v: &str) -> R<Arg> {
        let v = v.trim();
        if v.starts_with('%') {
            return Ok(Arg::Reg(self.reg(v)));
        }
        Ok(Arg::Is(match v {
            "true" => 1,
            "false" | "undef" | "zeroinitializer" => 0,
            _ if ty == Ty::Float => match v.strip_prefix("0x") {
                Some(h) => b(f64::from_bits(u64::from_str_radix(h, 16).map_err(|e| ConvertError(e.to_string()))?) as f32),
                None => b(v.parse::<f64>().map_err(|e| ConvertError(format!("{v}: {e}")))? as f32),
            },
            _ => v.parse::<i64>().map_err(|e| ConvertError(format!("{v}: {e}")))? as u32,
        }))
    }

    /// `type value`.
    fn typed(&mut self, s: &str) -> R<Arg> {
        let Some((ty, v)) = s.trim().split_once(' ') else { return bad(format!("argument {s}")) };
        if ty.starts_with("%dx.types.Handle") {
            return self.arg(Ty::Int, v);
        }
        self.arg(kind(ty)?, v)
    }

    fn label(&self, name: &str) -> R<usize> {
        self.labels.get(name).copied().ok_or_else(|| ConvertError(format!("label {name}")))
    }

    fn call(&mut self, text: &str) -> R<Op> {
        let Some(c) = re!(r"@dx\.op\.(\w+)(?:\.\w+)?\((.*)\)$").captures(text) else { return bad(text.to_string()) };
        let args = parts(c.get(2).unwrap().as_str());
        let op: u32 = args[0].trim_start_matches("i32 ").parse().map_err(|_| ConvertError(text.to_string()))?;
        let unknown = || ConvertError(format!("operation {} {op}", &c[1]));
        Ok(match &c[1] {
            "loadInput" => if args[1] == "i32 0" { Op::Vertex } else { Op::Instance },
            "storeOutput" => {
                let n = |k: usize| args[k].rsplit(' ').next().unwrap_or("").parse::<u32>().map_err(|_| ConvertError(text.to_string()));
                Op::Write(n(1)? << 16 | n(2)? << 8 | n(3)?, self.typed(args[4])?)
            }
            "annotateHandle" => Op::Copy(self.typed(args[1])?),
            "createHandleFromHeap" => Op::Made(218, vec![self.typed(args[1])?, self.typed(args[2])?]),
            "createHandleFromBinding" => {
                Op::Made(binding(args[1]), vec![self.typed(args[2])?])
            }
            "rawBufferLoad" => Op::Load(self.typed(args[1])?, self.typed(args[2])?, self.typed(args[3])?),
            "cbufferLoadLegacy" => Op::Constants(self.typed(args[1])?, self.typed(args[2])?),
            "bufferLoad" | "textureLoad" | "sampleLevel" | "textureGather" | "getDimensions" => {
                Op::Made(op, args[1..].iter().map(|a| self.typed(a)).collect::<R<_>>()?)
            }
            "unary" | "unaryBits" | "isSpecialFloat" | "legacyF16ToF32" | "legacyF32ToF16" => {
                Op::One(unary(op).ok_or_else(unknown)?, self.typed(args[1])?)
            }
            "binary" => Op::Two(binary(op).ok_or_else(unknown)?, self.typed(args[1])?, self.typed(args[2])?),
            "tertiary" => Op::Three(tertiary(op).ok_or_else(unknown)?, self.typed(args[1])?, self.typed(args[2])?, self.typed(args[3])?),
            "binaryWithTwoOuts" => Op::Pair(pair(op).ok_or_else(unknown)?, self.typed(args[1])?, self.typed(args[2])?),
            // Only of values all threads compute alike (ir::vs_mode_blocker).
            "waveReadLaneFirst" => Op::Copy(self.typed(args[1])?),
            _ => return Err(unknown()),
        })
    }

    fn op(&mut self, text: &str) -> R<Op> {
        let (word, rest) = text.split_once(' ').unwrap_or((text, ""));
        Ok(match word {
            "call" => self.call(text)?,
            "phi" => {
                let Some((ty, _)) = rest.split_once(' ') else { return bad(text.to_string()) };
                let ty = kind(ty)?;
                let mut from = vec![];
                for c in re!(r"\[ ([^,\]]+), (%[\w.$-]+) \]").captures_iter(rest) {
                    from.push((self.label(&c[2])?, self.arg(ty, &c[1])?));
                }
                Op::Phi(from)
            }
            "select" => {
                let a = parts(rest);
                Op::Select(self.typed(a[0])?, self.typed(a[1])?, self.typed(a[2])?)
            }
            "icmp" | "fcmp" => {
                let c = re!(r"^(?:fast )?(\w+) (\w+) (.+)$").captures(rest).ok_or_else(|| ConvertError(text.to_string()))?;
                let (ty, a) = (kind(&c[2])?, parts(c.get(3).unwrap().as_str()));
                let how = compare(word == "fcmp", &c[1]).ok_or_else(|| ConvertError(text.to_string()))?;
                Op::Two(how, self.arg(ty, a[0])?, self.arg(ty, a[1])?)
            }
            "extractvalue" => {
                let a = parts(rest);
                let Some((_, v)) = a[0].rsplit_once(' ') else { return bad(text.to_string()) };
                Op::Part(self.reg(v), a[1].parse().map_err(|_| ConvertError(text.to_string()))?)
            }
            "bitcast" | "zext" | "sext" | "trunc" | "uitofp" | "sitofp" | "fptoui" | "fptosi" => {
                let Some((from, to)) = rest.split_once(" to ") else { return bad(text.to_string()) };
                let (narrow, arg) = (from.starts_with("i1 "), self.typed(from)?);
                kind(to)?;
                match word {
                    "bitcast" | "zext" => Op::Copy(arg),
                    "sext" if narrow => Op::One(|x| x.wrapping_neg(), arg),
                    "trunc" if to == "i1" => Op::One(|x| x & 1, arg),
                    "uitofp" => Op::One(|x| b(x as f32), arg),
                    "sitofp" => Op::One(|x| b(x as i32 as f32), arg),
                    "fptoui" => Op::One(|x| f(x) as u32, arg),
                    "fptosi" => Op::One(|x| f(x) as i32 as u32, arg),
                    _ => return bad(text.to_string()),
                }
            }
            "getelementptr" => {
                let a = parts(rest);
                let table = a.get(1).and_then(|s| s.rsplit(' ').next()).and_then(|t| self.tables.get(t)).copied();
                let Some(table) = table else { return bad(text.to_string()) };
                Op::Cell(table, self.typed(a[3])?)
            }
            "alloca" => return bad("alloca"),
            "load" => {
                let c = re!(r"^i32, i32\* (%[\w.$-]+)").captures(rest).ok_or_else(|| ConvertError(text.to_string()))?;
                match own(&c[1]) {
                    Some(k) => Op::Get(k),
                    None => Op::Table(self.reg(&c[1])),
                }
            }
            "store" => {
                let c = re!(r"^i32 ([^,]+), i32\* (%[\w.$-]+)").captures(rest).ok_or_else(|| ConvertError(text.to_string()))?;
                let Some(k) = own(&c[2]) else { return bad(text.to_string()) };
                Op::Set(k, self.arg(Ty::Int, &c[1])?)
            }
            _ => {
                let c = re!(r"^(?:(?:fast|nnan|ninf|nsz|arcp|nuw|nsw|exact) )*(\w+) (.+)$").captures(rest).ok_or_else(|| ConvertError(text.to_string()))?;
                let (ty, a) = (kind(&c[1])?, parts(c.get(2).unwrap().as_str()));
                let Some(how) = plain(word, ty == Ty::Bit) else { return bad(text.to_string()) };
                Op::Two(how, self.arg(ty, a[0])?, self.arg(ty, a[1])?)
            }
        })
    }
}

/// The corner shader's own variables.
fn own(name: &str) -> Option<usize> {
    ["%emu.pi0", "%emu.pi1", "%emu.pi2", "%emu.pnp"].iter().position(|n| *n == name)
}

impl Program {
    /// The entry function of a corner vertex shader's text.
    pub fn read(ll: &str) -> R<Program> {
        let mut r = Reader { regs: HashMap::new(), labels: HashMap::new(), tables: HashMap::new() };
        let mut tables = vec![];
        let (mut body, mut inside) = (vec![], false);
        for ln in ll.split('\n') {
            if let Some(c) = re!(r"^(@[\w.$?@-]+) = .*constant \[\d+ x i32\] \[(.*?)\]").captures(ln) {
                r.tables.insert(c[1].to_string(), tables.len());
                tables.push(c[2].split(',').map(|x| x.trim().trim_start_matches("i32 ").parse::<i64>().unwrap_or(0) as u32).collect());
            } else if ln.starts_with("define ") {
                inside = true;
            } else if inside && ln.starts_with('}') {
                break;
            } else if inside {
                body.push(ln);
            }
        }
        // The first block has no label in a corner shader.
        r.labels.insert("%0".into(), 0);
        for ln in &body {
            if let Some(l) = label_of(ln) {
                let n = r.labels.len();
                r.labels.insert(l, n);
            }
        }
        let mut blocks = vec![];
        let (mut ops, cost, mut end) = (vec![], [0u32; 2], None);
        for ln in &body {
            if label_of(ln).is_some() {
                blocks.push(Block { ops: std::mem::take(&mut ops), end: end.take().ok_or_else(|| ConvertError("a block without an end".into()))?, cost });
                continue;
            }
            let text = ln.split(';').next().unwrap_or("").trim();
            if text.is_empty() || text.contains(" = alloca i32") {
                continue;
            }
            if let Some(c) = re!(r"^br i1 ([^,]+), label (%[\w.$-]+), label (%[\w.$-]+)").captures(text) {
                end = Some(End::If(r.arg(Ty::Bit, &c[1])?, r.label(&c[2])?, r.label(&c[3])?));
            } else if let Some(c) = re!(r"^br label (%[\w.$-]+)").captures(text) {
                end = Some(End::Go(r.label(&c[1])?));
            } else if text == "ret void" {
                end = Some(End::Stop);
            } else {
                let (name, text) = match re!(r"^(%[\w.$-]+) = (.*)$").captures(text) {
                    Some(c) => (r.reg(&c[1]), c[2].to_string()),
                    None => (usize::MAX, text.to_string()),
                };
                ops.push((name, r.op(&text)?));
            }
        }
        blocks.push(Block { ops, end: end.take().ok_or_else(|| ConvertError("a block without an end".into()))?, cost });
        let mut p = Program { blocks, regs: r.regs.len(), tables, far: false.into() };
        p.drop_unused();
        Ok(p)
    }

    /// What any compiler does before a shader runs: instructions whose result nothing reads go, so that the cost is
    /// that of what is left. (Branches stay.)
    fn drop_unused(&mut self) {
        let mut read = vec![false; self.regs];
        let mut made: HashMap<usize, (usize, usize)> = HashMap::new();
        let mut todo = vec![];
        let regs = |op: &Op| -> Vec<usize> {
            let of = |a: &[&Arg]| a.iter().filter_map(|a| if let Arg::Reg(r) = a { Some(*r) } else { None }).collect::<Vec<_>>();
            match op {
                Op::Two(_, x, y) | Op::Pair(_, x, y) | Op::Constants(x, y) => of(&[x, y]),
                Op::Select(x, y, z) | Op::Three(_, x, y, z) | Op::Load(x, y, z) => of(&[x, y, z]),
                Op::Copy(x) | Op::One(_, x) | Op::Cell(_, x) | Op::Set(_, x) | Op::Write(_, x) => of(&[x]),
                Op::Part(r, _) | Op::Table(r) => vec![*r],
                Op::Made(_, a) => of(&a.iter().collect::<Vec<_>>()),
                Op::Phi(ways) => of(&ways.iter().map(|w| &w.1).collect::<Vec<_>>()),
                Op::Get(_) | Op::Vertex | Op::Instance => vec![],
            }
        };
        for (bi, block) in self.blocks.iter().enumerate() {
            for (i, (to, op)) in block.ops.iter().enumerate() {
                if *to != usize::MAX {
                    made.insert(*to, (bi, i));
                } else {
                    todo.extend(regs(op));
                }
            }
            if let End::If(Arg::Reg(r), ..) = block.end {
                todo.push(r);
            }
        }
        while let Some(r) = todo.pop() {
            if !std::mem::replace(&mut read[r], true) {
                if let Some(&(bi, i)) = made.get(&r) {
                    todo.extend(regs(&self.blocks[bi].ops[i].1));
                }
            }
        }
        for block in &mut self.blocks {
            block.ops.retain(|(to, _)| *to == usize::MAX || read[*to]);
            block.cost = [matches!(block.end, End::If(..)) as u32, 0];
            for (_, op) in &block.ops {
                match op {
                    Op::Load(..) => block.cost[1] += 1,
                    Op::Made(k, _) if [62, 66, 68, 73].contains(k) => block.cost[1] += 1,
                    Op::Constants(..) | Op::Made(..) | Op::Pair(..) | Op::Two(..) | Op::Three(..) | Op::One(..) | Op::Select(..) => block.cost[0] += 1,
                    _ => {}
                }
            }
        }
    }

    /// Runs vertex `vertex` of instance `instance`: `out` gets (which output, its bits), later writes over
    /// earlier ones. The cost, or None after too many steps.
    pub fn run(&self, vertex: u32, instance: u32, mem: Memory, regs: &mut Vec<[u32; 5]>, out: &mut Vec<(u32, u32)>) -> Option<[u32; 2]> {
        let seed = mem.seed();
        regs.resize(self.regs.max(regs.len()), [0; 5]);
        out.clear();
        let (mut own, mut cost) = ([0u32; 4], [0u32; 2]);
        let (mut at, mut from) = (0usize, usize::MAX);
        let mut phis: Vec<(usize, u32)> = vec![];
        for _ in 0..4000 {
            let block = &self.blocks[at];
            cost[0] += block.cost[0];
            cost[1] += block.cost[1];
            phis.clear();
            let mut first = true;
            for (to, op) in &block.ops {
                let v = |a: &Arg| match *a { Arg::Reg(r) => regs[r][0], Arg::Is(x) => x };
                if let Op::Phi(ways) = op {
                    // All of a block's phis read before any is written. No way in listed: the text is wrong.
                    let (_, a) = ways.iter().find(|(b, _)| *b == from).unwrap_or_else(|| panic!("a phi without the way taken"));
                    phis.push((*to, v(a)));
                    continue;
                }
                if std::mem::take(&mut first) {
                    for &(r, x) in &phis {
                        regs[r][0] = x;
                    }
                }
                let v = |a: &Arg| match *a { Arg::Reg(r) => regs[r][0], Arg::Is(x) => x };
                let one = match op {
                    Op::Two(how, x, y) => how(v(x), v(y)),
                    Op::Select(c, x, y) => if v(c) != 0 { v(x) } else { v(y) },
                    Op::Copy(x) => v(x),
                    Op::One(how, x) => how(v(x)),
                    Op::Three(how, x, y, z) => how(v(x), v(y), v(z)),
                    Op::Part(r, k) => regs[*r][*k],
                    Op::Pair(how, x, y) => {
                        let (x, y) = how(v(x), v(y));
                        regs[*to] = [x, y, 0, 0, 0];
                        continue;
                    }
                    Op::Made(k, args) => {
                        if *k == 218 && v(&args[0]) >= HEAP {
                            self.far.store(true, std::sync::atomic::Ordering::Relaxed);
                        }
                        let h = args.iter().fold(mix(seed, *k), |h, a| mix(h, v(a)));
                        // A read gives several values; a handle is the first.
                        regs[*to] = [h, memory(seed, h, 4), memory(seed, h, 8), memory(seed, h, 12), 1];
                        continue;
                    }
                    Op::Load(h, i, o) => {
                        let (h, i) = (v(h), v(i).wrapping_add(v(o)));
                        regs[*to] = [0, 4, 8, 12, 0].map(|k| mem.word(h, i.wrapping_add(k), FLAT));
                        continue;
                    }
                    Op::Constants(h, i) => {
                        let (h, i) = (v(h) ^ 0x5555, v(i).wrapping_mul(16));
                        regs[*to] = [0, 4, 8, 12, 0].map(|k| mem.word(h, i.wrapping_add(k), 65536));
                        continue;
                    }
                    Op::Cell(t, i) => {
                        regs[*to] = [*t as u32, v(i), 0, 0, 0];
                        continue;
                    }
                    Op::Table(r) => {
                        let [t, i, ..] = regs[*r];
                        self.tables[t as usize].get(i as usize).copied().unwrap_or(0)
                    }
                    Op::Get(k) => own[*k],
                    Op::Set(k, x) => {
                        own[*k] = v(x);
                        continue;
                    }
                    Op::Vertex => vertex,
                    Op::Instance => instance,
                    Op::Write(k, x) => {
                        out.push((*k, v(x)));
                        continue;
                    }
                    Op::Phi(_) => unreachable!(),
                };
                regs[*to][0] = one;
            }
            if first {
                for &(r, x) in &phis {
                    regs[r][0] = x;
                }
            }
            from = at;
            at = match &block.end {
                End::Go(b) => *b,
                End::If(c, yes, no) => if (match *c { Arg::Reg(r) => regs[r][0], Arg::Is(x) => x }) != 0 { *yes } else { *no },
                End::Stop => {
                    out.reverse();
                    out.sort_by_key(|x| x.0);
                    out.dedup_by_key(|x| x.0);
                    return Some(cost);
                }
            };
        }
        None
    }
}

#[derive(Default, Clone)]
pub struct Tally {
    pub corners: u64,
    pub live: u64,
    pub wrong: u64,
    pub unfinished: u64,
    /// Arithmetic steps and memory reads of [whole, short], for live corners and for empty ones.
    pub cost: [[[u64; 2]; 2]; 2],
    /// The short one's cost over the whole one's, one entry a shader: steps and reads, live and empty corners.
    pub ratios: Vec<[Option<f64>; 4]>,
    pub first: Option<String>,
}

impl Tally {
    pub fn add(&mut self, o: &Tally) {
        self.corners += o.corners;
        self.live += o.live;
        self.wrong += o.wrong;
        self.unfinished += o.unfinished;
        for i in 0..8 {
            self.cost[i >> 2][i >> 1 & 1][i & 1] += o.cost[i >> 2][i >> 1 & 1][i & 1];
        }
        if self.first.is_none() {
            self.first.clone_from(&o.first);
        }
        let of = |k: usize, w: usize| (o.cost[k][0][w] > 0).then(|| o.cost[k][1][w] as f64 / o.cost[k][0][w] as f64);
        self.ratios.push([of(0, 0), of(0, 1), of(1, 0), of(1, 1)]);
    }
}

/// Both programs over every corner of a group's slots, for `seeds` different memories.
pub fn compare_runs(whole: &Program, short: &Program, slots: u32, seeds: u32) -> Tally {
    let mut t = Tally::default();
    let (mut regs, mut a, mut b) = (vec![], vec![], vec![]);
    for seed in 1..=seeds {
        let group = mix(seed, 5) % 2000;
        for vertex in 0..slots * 3 {
            // An empty slot is empty for all its corners: one is enough most of the time.
            if vertex % 3 == 1 && a.len() == 4 && vertex % 16 != 1 {
                continue;
            }
            t.corners += 1;
            let ca = whole.run(vertex, group, Memory::Mixed(seed), &mut regs, &mut a);
            let cb = short.run(vertex, group, Memory::Mixed(seed), &mut regs, &mut b);
            let (Some(ca), Some(cb)) = (ca, cb) else {
                // Memory without an end (a list that runs in a circle). The short one may stop where the whole one
                // does not (it leaves loops out), never the other way round.
                t.unfinished += 1;
                if ca.is_some() {
                    t.wrong += 1;
                    t.first.get_or_insert_with(|| format!("seed {seed} vertex {vertex}: only the short one does not end"));
                }
                a.clear();
                continue;
            };
            let empty = a.len() == 4 && a.iter().map(|x| x.1).eq([0x4000_0000, 0x4000_0000, 0x4000_0000, 0x3f80_0000]);
            t.live += !empty as u64;
            for (k, c) in [ca, cb].iter().enumerate() {
                t.cost[empty as usize][k][0] += c[0] as u64;
                t.cost[empty as usize][k][1] += c[1] as u64;
            }
            if a != b {
                t.wrong += 1;
                t.first.get_or_insert_with(|| format!("seed {seed} vertex {vertex}: {} outputs, {} outputs, first difference {:?}",
                                                      a.len(), b.len(), a.iter().zip(&b).find(|(x, y)| x != y)));
            }
        }
    }
    t
}

/// For the card test: whether a program reads only plain buffers and never runs in a circle, so that made-up memory
/// cannot make a card wait for ever or read a texture that is not there.
pub fn simple(ll: &str, p: &Program) -> bool {
    if re!(r"@dx\.op\.(textureLoad|sampleLevel|textureGather|getDimensions|bufferLoad)\b").is_match(&ll[ll.find("define void @").unwrap_or(0)..]) {
        return false;
    }
    // Handles from the heap: raw buffers all.
    let heap: Vec<String> = re!(r"(%[\w.$-]+) = call %dx\.types\.Handle @dx\.op\.createHandleFromHeap\(").captures_iter(ll).map(|c| c[1].to_string()).collect();
    let raw: std::collections::HashSet<String> = re!(r"annotateHandle\(i32 216, %dx\.types\.Handle (%[\w.$-]+), %dx\.types\.ResourceProperties \{ i32 11, i32 0 \}\)")
        .captures_iter(ll).map(|c| c[1].to_string()).collect();
    // Blocks come before those they lead to where there is no loop.
    heap.iter().all(|h| raw.contains(h)) && p.blocks.iter().enumerate().all(|(i, b)| match b.end {
        End::Go(t) => t > i,
        End::If(_, y, n) => y > i && n > i,
        End::Stop => true,
    })
}

/// The memory (of the first `seeds`) in which most corners of groups 0..`groups` belong to a triangle, and their share.
pub fn busiest(p: &Program, slots: u32, groups: u32, seeds: u32) -> (u32, f64) {
    let (mut regs, mut out, mut best) = (vec![], vec![], (0, 0.0));
    for seed in 1..=seeds {
        p.far.store(false, std::sync::atomic::Ordering::Relaxed);
        let mut live = 0;
        for group in 0..groups {
            for slot in (0..slots).step_by(3) {
                p.run(slot * 3, group, Memory::Flat(seed), &mut regs, &mut out);
                live += (out.len() > 4 || out.iter().any(|x| x.0 < 4 && x.1 != 0x4000_0000 && x.1 != 0x3f80_0000)) as u32;
            }
        }
        let share = live as f64 / (groups * slots.div_ceil(3)) as f64;
        if share > best.1 {
            // No descriptor past the heap's end for any corner.
            for group in 0..groups {
                for vertex in 0..slots * 3 {
                    p.run(vertex, group, Memory::Flat(seed), &mut regs, &mut out);
                }
            }
            if !p.far.load(std::sync::atomic::Ordering::Relaxed) {
                best = (seed, share);
            }
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bit_fields_and_halves() {
        assert_eq!(tertiary(52).unwrap()(7, 7, 0x3fff), 127);
        assert_eq!(tertiary(51).unwrap()(4, 0, 8) as i32, -8);
        for x in [0.0f32, 1.0, -2.5, 65504.0, 0.000_061_035_156] {
            assert_eq!(f(half_to_float(float_to_half(x.to_bits()))), x);
        }
        assert_eq!(pair(42).unwrap()(0xffff_ffff, 2), (1, 0xffff_fffe));
    }

    #[test]
    fn a_small_program_runs() {
        let p = Program::read("\
@t = internal unnamed_addr constant [3 x i32] [i32 5, i32 6, i32 7]
define void @main() {
  %v = call i32 @dx.op.loadInput.i32(i32 4, i32 0, i32 0, i8 0, i32 undef)
  %g = call i32 @dx.op.loadInput.i32(i32 4, i32 1, i32 0, i8 0, i32 undef)
  %emu.pi0 = alloca i32, align 4
  store i32 %g, i32* %emu.pi0, align 4
  %c = icmp ult i32 %v, 3
  br i1 %c, label %a.1, label %a.2
a.1:
  %p = getelementptr [3 x i32], [3 x i32]* @t, i32 0, i32 %v
  %q = load i32, i32* %p, align 4
  br label %a.2
a.2:
  %r = phi i32 [ %q, %a.1 ], [ -1, %0 ]
  %s = load i32, i32* %emu.pi0, align 4
  %x = uitofp i32 %r to float
  call void @dx.op.storeOutput.f32(i32 5, i32 0, i32 0, i8 1, float %x)
  call void @dx.op.storeOutput.i32(i32 5, i32 1, i32 0, i8 0, i32 %s)
  ret void
}").unwrap();
        let (mut regs, mut out) = (vec![], vec![]);
        p.run(2, 9, Memory::Mixed(1), &mut regs, &mut out).unwrap();
        assert_eq!(out, [(1, 7.0f32.to_bits()), (0x10000, 9)]);
        p.run(3, 9, Memory::Mixed(1), &mut regs, &mut out).unwrap();
        assert_eq!(out[0], (1, (u32::MAX as f32).to_bits()));
    }
}

//! The index half of a corner vertex shader, cut down to what its triangle needs.
//!
//! A corner runs the mesh shader twice (ir.rs, "ABI v11"): as its primitive's thread, to learn which vertex it
//! is, then as that vertex's thread. The first run is made for every corner of every slot, empty ones too, and
//! is wanted for four numbers: the primitive count and the three indices. Removing unused code leaves most of
//! the vertex work in it all the same. The compiler of these shaders keeps the packed indices in a register that
//! held a vertex value before, so that
//!
//! ```text
//!   packed = phi [ vertex value, thread >= primitives ], [ index data, thread < primitives ]
//! ```
//!
//! and the vertex value stays in use, though the one place that reads `packed` runs under `thread < primitives`.
//!
//! `index_half` follows the only way to the instruction that emits the slot's triangle:
//!  - what is known there (the outcome of every branch that leads to it) rules out other branches' edges: whoever
//!    takes one of those never emits, so the edge goes to the culled exit, and the phis lose that input;
//!  - an edge from which the triangle cannot be reached goes to the culled exit as well;
//!  - of the rest, only what the emitted numbers and the remaining branches need is kept (dead branches too: a
//!    branch stays if something that stays depends on it).
//! A slot gets the same triangle as before, or none in both. (Letting the second run use what the first has already
//! worked out from the same operands was tried too: 2 % fewer steps, no difference in time on a GTX 1060, whose
//! driver finds those by itself.)
//!
//! The idea of cutting the index half is PIVOPASCAL's (lex021, tools/pascal-corner), whose version drops blocks
//! that no store follows; following the branches' outcomes is new here.

use crate::ir::{label_of, re};
use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

/// Why a program keeps its whole index half.
pub type Why = &'static str;

struct Inst {
    block: usize,
    /// `%name` of its result.
    def: Option<String>,
    /// The instruction without result, indentation and comment.
    text: String,
}

struct Block {
    /// `%label`.
    name: String,
    /// Its label line, as it stood.
    line: String,
    /// The last one is the terminator.
    insts: Vec<usize>,
    succ: Vec<usize>,
    pred: Vec<usize>,
}

struct Code {
    insts: Vec<Inst>,
    blocks: Vec<Block>,
    def: HashMap<String, usize>,
}

/// `(yes, no)` of a conditional branch, with its condition.
fn branch(text: &str) -> Option<(&str, &str, &str)> {
    let c = re!(r"^br i1 ([^,]+), label (%[\w.$-]+), label (%[\w.$-]+)$").captures(text)?;
    Some((c.get(1)?.as_str().trim(), c.get(2)?.as_str(), c.get(3)?.as_str()))
}

/// `(value, block)` of each input of a phi.
fn inputs(text: &str) -> Vec<(String, String)> {
    re!(r"\[ ([^,\]]+), (%[\w.$-]+) \]").captures_iter(text).map(|c| (c[1].trim().to_string(), c[2].to_string())).collect()
}

impl Code {
    /// `body` begins with a label. `exits`: labels outside of it a branch may name (they end the code).
    fn parse(body: &[String], exits: &[&str]) -> Result<Code, Why> {
        let (mut insts, mut blocks): (Vec<Inst>, Vec<Block>) = (vec![], vec![]);
        for ln in body {
            if let Some(name) = label_of(ln) {
                blocks.push(Block { name, line: ln.clone(), insts: vec![], succ: vec![], pred: vec![] });
                continue;
            }
            let code = ln.split(';').next().unwrap_or("").trim();
            if code.is_empty() {
                continue;
            }
            let Some(block) = blocks.len().checked_sub(1) else { return Err("code before the first label") };
            let (def, text) = match re!(r"^(%[\w.$-]+) = (.*)$").captures(code) {
                Some(c) => (Some(c[1].to_string()), c[2].to_string()),
                None => (None, code.to_string()),
            };
            blocks[block].insts.push(insts.len());
            insts.push(Inst { block, def, text });
        }
        let index: HashMap<String, usize> = blocks.iter().enumerate().map(|(i, b)| (b.name.clone(), i)).collect();
        if index.len() != blocks.len() || blocks.is_empty() {
            return Err("labels");
        }
        for b in 0..blocks.len() {
            let Some((&last, rest)) = blocks[b].insts.split_last() else { return Err("an empty block") };
            let ends = |i: usize| re!(r"^(br|ret|switch|indirectbr|unreachable|invoke|resume)\b").is_match(&insts[i].text);
            if rest.iter().any(|&i| ends(i)) {
                return Err("a branch inside a block");
            }
            let text = &insts[last].text;
            let names: Vec<&str> = if let Some((_, yes, no)) = branch(text) {
                vec![yes, no]
            } else if let Some(c) = re!(r"^br label (%[\w.$-]+)$").captures(text) {
                vec![c.get(1).unwrap().as_str()]
            } else if text == "ret void" {
                vec![]
            } else {
                return Err("a terminator of another kind");
            };
            let mut succ = vec![];
            for name in names {
                match index.get(name) {
                    Some(&s) if !succ.contains(&s) => succ.push(s),
                    Some(_) => {}
                    None if exits.contains(&name) => {}
                    None => return Err("a branch to an unknown label"),
                }
            }
            blocks[b].succ = succ;
        }
        let def = insts.iter().enumerate().filter_map(|(i, x)| x.def.clone().map(|d| (d, i))).collect();
        let mut code = Code { insts, blocks, def };
        // Blocks nothing leads to have no say.
        let on = code.reached(0, |b| code.blocks[b].succ.clone());
        if on.iter().any(|r| !r) {
            return Err("a block nothing leads to");
        }
        for b in 0..code.blocks.len() {
            for s in code.blocks[b].succ.clone() {
                code.blocks[s].pred.push(b);
            }
        }
        Ok(code)
    }

    fn end(&self, b: usize) -> usize {
        *self.blocks[b].insts.last().unwrap()
    }

    fn reached(&self, from: usize, next: impl Fn(usize) -> Vec<usize>) -> Vec<bool> {
        let mut seen = vec![false; self.blocks.len()];
        let mut todo = vec![from];
        seen[from] = true;
        while let Some(b) = todo.pop() {
            for s in next(b) {
                if !seen[s] {
                    seen[s] = true;
                    todo.push(s);
                }
            }
        }
        seen
    }

    /// Definitions an instruction reads.
    fn uses(&self, i: usize) -> impl Iterator<Item = usize> + '_ {
        re!(r"%[\w.$-]+").find_iter(&self.insts[i].text).filter_map(|m| self.def.get(m.as_str()).copied())
    }
}

/// Immediate dominators from `root` along `succ` (usize::MAX: not reached; the root's is itself). Cooper,
/// Harvey, Kennedy: "A Simple, Fast Dominance Algorithm". Over the reversed edges: postdominators.
fn idoms(root: usize, succ: &[Vec<usize>]) -> Vec<usize> {
    const NONE: usize = usize::MAX;
    let n = succ.len();
    let (mut post, mut seen, mut stack) = (vec![], vec![false; n], vec![(root, 0usize)]);
    seen[root] = true;
    while let Some((b, i)) = stack.pop() {
        if let Some(&s) = succ[b].get(i) {
            stack.push((b, i + 1));
            if !seen[s] {
                seen[s] = true;
                stack.push((s, 0));
            }
        } else {
            post.push(b);
        }
    }
    let mut num = vec![NONE; n];
    for (k, &b) in post.iter().enumerate() {
        num[b] = k;
    }
    let mut pred = vec![vec![]; n];
    for &b in &post {
        for &s in &succ[b] {
            pred[s].push(b);
        }
    }
    let mut idom = vec![NONE; n];
    idom[root] = root;
    let mut changed = true;
    while changed {
        changed = false;
        for &b in post.iter().rev().skip(1) {
            let mut new = NONE;
            for &p in &pred[b] {
                if idom[p] == NONE {
                    continue;
                }
                new = if new == NONE { p } else {
                    let (mut x, mut y) = (p, new);
                    while x != y {
                        while num[x] < num[y] {
                            x = idom[x];
                        }
                        while num[y] < num[x] {
                            y = idom[y];
                        }
                    }
                    x
                };
            }
            if new != NONE && idom[b] != new {
                idom[b] = new;
                changed = true;
            }
        }
    }
    idom
}

/// Outcomes of conditions, each as (what is asked, the answer). A comparison is asked in one form whichever way
/// it was written, so `a > b`, `b < a` and "not `a <= b`" are the same outcome.
type Known = HashSet<(String, bool)>;

struct Outcomes<'a> {
    code: &'a Code,
    /// Blocks that can run more than once: a value made there is not one value.
    again: Vec<bool>,
    /// A wave read of a value every thread computes alike is that value (ir.rs takes it so everywhere), as is a
    /// copy (`add x, 0`, which ir.rs writes for one).
    same: HashMap<&'a str, &'a str>,
}

impl<'a> Outcomes<'a> {
    fn new(code: &'a Code) -> Self {
        let again = (0..code.blocks.len())
            .map(|b| code.blocks[b].succ.iter().any(|&s| code.reached(s, |x| code.blocks[x].succ.clone())[b]))
            .collect();
        let read = re!(r"^(?:call i32 @dx\.op\.waveReadLaneFirst\.i32\(i32 118, i32 (?P<read>%[\w.$-]+)\)|add i32 (?P<copy>%[\w.$-]+), 0)$");
        let same = code.insts.iter()
            .filter_map(|x| {
                let c = read.captures(&x.text)?;
                Some((x.def.as_deref()?, c.name("read").or_else(|| c.name("copy"))?.as_str()))
            })
            .collect();
        Outcomes { code, again, same }
    }

    fn value<'b>(&self, mut v: &'b str) -> &'b str where 'a: 'b {
        while let Some(&s) = self.same.get(v) {
            v = s;
        }
        v
    }

    /// What `cond` being `yes` says.
    fn learn(&self, cond: &str, yes: bool, out: &mut Known, depth: u32) {
        let cond = self.value(cond.trim());
        let Some(&i) = self.code.def.get(cond) else { return };
        let inst = &self.code.insts[i];
        if depth > 40 || self.again[inst.block] {
            return;
        }
        out.insert((cond.to_string(), yes));
        let text = inst.text.as_str();
        if let Some(c) = re!(r"^icmp (\w+) \w+ ([^,]+), (.+)$").captures(text) {
            let (x, y) = (self.value(c.get(2).unwrap().as_str().trim()), self.value(c.get(3).unwrap().as_str().trim()));
            let (ask, a, b, answer) = match &c[1] {
                "ult" => ("ult", x, y, yes),
                "ugt" => ("ult", y, x, yes),
                "uge" => ("ult", x, y, !yes),
                "ule" => ("ult", y, x, !yes),
                "slt" => ("slt", x, y, yes),
                "sgt" => ("slt", y, x, yes),
                "sge" => ("slt", x, y, !yes),
                "sle" => ("slt", y, x, !yes),
                "eq" => ("eq", x.min(y), x.max(y), yes),
                "ne" => ("eq", x.min(y), x.max(y), !yes),
                _ => return,
            };
            out.insert((format!("{ask} {a} {b}"), answer));
        } else if let Some(c) = re!(r"^(and|or|xor) i1 ([^,]+), (.+)$").captures(text) {
            let (a, b) = (c.get(2).unwrap().as_str(), c.get(3).unwrap().as_str());
            match (&c[1], yes) {
                ("and", true) | ("or", false) => {
                    self.learn(a, yes, out, depth + 1);
                    self.learn(b, yes, out, depth + 1);
                }
                ("xor", _) if b.trim() == "true" => self.learn(a, !yes, out, depth + 1),
                _ => {}
            }
        } else if let Some(c) = re!(r"^select i1 ([^,]+), i1 ([^,]+), i1 (.+)$").captures(text) {
            let part = |k: usize| c.get(k).unwrap().as_str().trim();
            let (asked, a, b) = (part(1), part(2), part(3));
            let (first, other) = match (a, b, yes) {
                (_, "true", false) | (_, "false", true) => (true, a),   // asked, and a the other way / as well
                ("true", _, false) | ("false", _, true) => (false, b),  // not asked, and b
                _ => return,
            };
            self.learn(asked, first, out, depth + 1);
            self.learn(other, yes, out, depth + 1);
        }
    }

    /// What going from `from` to `to` says.
    fn edge(&self, from: usize, to: usize) -> Known {
        let mut out = Known::new();
        if self.again[from] {
            return out;
        }
        if let Some((cond, yes, no)) = branch(&self.code.insts[self.code.end(from)].text) {
            if yes != no {
                self.learn(cond, self.code.blocks[to].name == yes, &mut out, 0);
            }
        }
        out
    }
}

/// The parts of the body that work out the primitive count and slot p's indices as thread p. Ends in branches
/// to `%emu.mid` (after the triangle) and `%emu.cull` (this slot has none). Err: keep the whole body.
pub fn index_half(body: &[String]) -> Result<Vec<String>, Why> {
    let code = Code::parse(body, &[])?;
    let n = code.blocks.len();
    let outcomes = Outcomes::new(&code);
    let reach: Vec<Vec<bool>> = (0..n).map(|b| {
        let mut r = vec![false; n];
        for &s in &code.blocks[b].succ {
            for (x, hit) in code.reached(s, |x| code.blocks[x].succ.clone()).into_iter().enumerate() {
                r[x] |= hit;
            }
        }
        r
    }).collect();

    // The one instruction that emits the slot's triangle, and the one that says how many there are.
    let thread = re!(r"^call i32 @dx\.op\.(threadIdInGroup\.i32\(i32 95, i32 0\)|flattenedThreadIdInGroup\.i32\(i32 96\))$");
    let is_thread = |v: &str| code.def.get(v).is_some_and(|&i| thread.is_match(&code.insts[i].text));
    let emit = re!(r"^call void @dx\.op\.emitIndices\(i32 169, i32 ([^,]+), i32 ([^,]+), i32 ([^,]+), i32 ([^)]+)\)$");
    let count = re!(r"^call void @dx\.op\.setMeshOutputCounts\(i32 168, i32 ([^,]+), i32 ([^)]+)\)$");
    let (mut triangle, mut fills, mut counts) = (None, vec![], None);
    for (i, x) in code.insts.iter().enumerate() {
        if let Some(c) = emit.captures(&x.text) {
            if !is_thread(&c[1]) {
                // The thread plus a constant (ir::corner_blocker): another thread's slot, never this one's.
                let plus = code.def.get(&c[1]).and_then(|&j| re!(r"^add (?:nuw |nsw )*i32 ([^,]+), ([^,]+)$").captures(&code.insts[j].text));
                let far = plus.is_some_and(|p| [(1, 2), (2, 1)].iter()
                    .any(|&(t, k)| is_thread(&p[t]) && p[k].parse::<i64>().is_ok_and(|k| k as u32 != 0)));
                if !far {
                    return Err("a slot of another form");
                }
            } else if c[2] == c[3] || c[3] == c[4] || c[2] == c[4] {
                fills.push(i); // no area: the slot blanked before the triangle goes in
            } else if triangle.replace(i).is_some() {
                return Err("more than one triangle for a slot");
            }
        } else if count.is_match(&x.text) {
            if counts.replace(i).is_some() {
                return Err("more than one count");
            }
        } else if x.def.is_none() && x.text.starts_with("call") && !x.text.contains("@dx.op.storeVertexOutput.") {
            return Err("a call with an effect");
        } else if x.text.starts_with("store ") {
            return Err("a store");
        }
    }
    let (Some(triangle), Some(counts)) = (triangle, counts) else { return Err("no triangle or no count") };
    let goal = code.insts[triangle].block;
    if outcomes.again[goal] || outcomes.again[code.insts[counts].block] {
        return Err("a triangle or count in a loop");
    }
    if fills.iter().any(|&f| (code.insts[f].block == goal && f > triangle) || reach[goal][code.insts[f].block]) {
        return Err("a slot blanked after its triangle");
    }
    let idom = idoms(0, &code.blocks.iter().map(|b| b.succ.clone()).collect::<Vec<_>>());
    let over = |d: usize, mut b: usize| loop {
        if b == d {
            return true;
        }
        if b == 0 {
            return false;
        }
        b = idom[b];
    };
    let at = code.insts[counts].block;
    if !(over(at, goal) && (at != goal || counts < triangle)) {
        return Err("the count does not always come before the triangle");
    }

    // What is known when the triangle is emitted: a block with one way in was entered that way.
    let mut known = Known::new();
    let mut b = goal;
    while b != 0 {
        if let [p] = code.blocks[b].pred[..] {
            known.extend(outcomes.edge(p, b));
        }
        b = idom[b];
    }
    let ruled_out = |from: usize, to: usize| {
        outcomes.edge(from, to).into_iter().any(|(ask, answer)| known.contains(&(ask, !answer)))
    };

    // The ways to the triangle that nothing known rules out.
    let mut leads = vec![false; n];
    leads[goal] = true;
    let mut todo = vec![goal];
    while let Some(s) = todo.pop() {
        for &p in &code.blocks[s].pred {
            if !leads[p] && !ruled_out(p, s) {
                leads[p] = true;
                todo.push(p);
            }
        }
    }
    if !leads[0] {
        return Err("no way to the triangle");
    }
    let go: Vec<Vec<usize>> = (0..n).map(|b| {
        if !leads[b] || b == goal {
            return vec![];
        }
        code.blocks[b].succ.iter().copied().filter(|&s| leads[s] && !ruled_out(b, s)).collect()
    }).collect();
    let on = code.reached(0, |b| go[b].clone());

    // A branch decides whether a block runs if the block does not follow it every time (the goal always does).
    let mut back = vec![vec![]; n];
    for b in (0..n).filter(|&b| on[b]) {
        for &s in &go[b] {
            back[s].push(b);
        }
    }
    let after = idoms(goal, &back);
    if (0..n).any(|b| on[b] && after[b] == usize::MAX) {
        return Err("a block with no way to the triangle");
    }
    let mut deciders: Vec<Vec<usize>> = vec![vec![]; n];
    for b in (0..n).filter(|&b| on[b] && go[b].len() > 1) {
        for &s in &go[b] {
            let mut r = s;
            while r != after[b] {
                deciders[r].push(b);
                r = after[r];
            }
        }
    }

    // What stays: the triangle, the count, the ways out, and all they need.
    let leaves = |b: usize| b != goal && go[b].len() < code.blocks[b].succ.len();
    let primitives = count.captures(&code.insts[counts].text).unwrap()[2].to_string();
    let mut live = vec![false; code.insts.len()];
    let mut settled = vec![false; n];
    let mut todo = vec![triangle, counts];
    todo.extend((0..n).filter(|&b| on[b] && leaves(b)).map(|b| code.end(b)));
    let index: HashMap<&str, usize> = code.blocks.iter().enumerate().map(|(i, b)| (b.name.as_str(), i)).collect();
    while let Some(i) = todo.pop() {
        if std::mem::replace(&mut live[i], true) {
            continue;
        }
        let b = code.insts[i].block;
        let mut runs = vec![b];
        if code.insts[i].text.starts_with("phi ") {
            for (v, from) in inputs(&code.insts[i].text) {
                let from = *index.get(from.as_str()).ok_or("a phi from an unknown block")?;
                if !(on[from] && go[from].contains(&b)) {
                    continue;
                }
                todo.extend(code.def.get(&v));
                if go[from].len() > 1 {
                    todo.push(code.end(from));
                }
                runs.push(from);
            }
        } else if i == counts {
            todo.extend(code.def.get(&primitives));
        } else {
            todo.extend(code.uses(i));
        }
        for b in runs {
            if !std::mem::replace(&mut settled[b], true) {
                todo.extend(deciders[b].iter().map(|&d| code.end(d)));
            }
        }
    }

    // The code again. A branch that decides nothing goes where both its ways meet.
    let name = |b: usize| code.blocks[b].name.as_str();
    let end = |b: usize| -> (String, Vec<usize>) {
        if b == goal {
            return ("br label %emu.mid".into(), vec![]);
        }
        let text = &code.insts[code.end(b)].text;
        match branch(text) {
            Some((cond, yes, no)) if yes != no && (leaves(b) || live[code.end(b)]) => {
                let to = |l: &'_ str| if go[b].iter().any(|&s| name(s) == l) { l.to_string() } else { "%emu.cull".to_string() };
                (format!("br i1 {cond}, label {}, label {}", to(yes), to(no)), go[b].clone())
            }
            _ => {
                let to = if go[b].len() == 1 { go[b][0] } else { after[b] };
                (format!("br label {}", name(to)), vec![to])
            }
        }
    };
    let ends: Vec<(String, Vec<usize>)> = (0..n).map(|b| if on[b] { end(b) } else { (String::new(), vec![]) }).collect();
    let on_now = code.reached(0, |b| ends[b].1.clone());
    let mut out = vec![];
    for b in (0..n).filter(|&b| on_now[b]) {
        out.push(code.blocks[b].line.clone());
        for &i in &code.blocks[b].insts {
            if !live[i] || i == code.end(b) {
                continue;
            }
            let x = &code.insts[i];
            if i == counts {
                out.push(format!("  call void @dx.op.setMeshOutputCounts(i32 168, i32 0, i32 {primitives})"));
            } else if let Some(d) = &x.def {
                if let Some(ty) = re!(r"^phi ([^\[]+?) \[").captures(&x.text) {
                    let now: Vec<usize> = (0..n).filter(|&p| on_now[p] && ends[p].1.contains(&b)).collect();
                    let kept: Vec<(String, String)> = inputs(&x.text).into_iter()
                        .filter(|(_, from)| now.contains(&index[from.as_str()]))
                        .collect();
                    if kept.is_empty() || kept.len() != now.len() {
                        return Err("a phi that lost an input");
                    }
                    let kept: Vec<String> = kept.iter().map(|(v, from)| format!("[ {v}, {from} ]")).collect();
                    out.push(format!("  {d} = phi {} {}", &ty[1], kept.join(", ")));
                } else {
                    out.push(format!("  {d} = {}", x.text));
                }
            } else {
                out.push(format!("  {}", x.text));
            }
            if i == triangle {
                break;
            }
        }
        out.push(format!("  {}", ends[b].0));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(s: &str) -> Vec<String> {
        s.lines().map(String::from).collect()
    }

    fn half(s: &str) -> Result<String, Why> {
        index_half(&lines(s)).map(|v| v.join("\n"))
    }

    /// The title's shape: a register shared by a vertex value and the packed indices.
    const SHARED: &str = "\
; <label>:0
  %1 = call i32 @dx.op.flattenedThreadIdInGroup.i32(i32 96)  ; FlattenedThreadIdInGroup()
  %2 = call i32 @dx.op.groupId.i32(i32 94, i32 0)
  %3 = mul i32 %2, 7
  %4 = icmp ult i32 %1, %3
  br i1 %4, label %5, label %8

; <label>:5
  %6 = mul i32 %1, 100
  %7 = add i32 %6, 5
  br label %8

; <label>:8
  %9 = phi i32 [ %7, %5 ], [ 0, %0 ]
  %10 = and i32 %2, 63
  %11 = icmp ult i32 %1, %10
  br i1 %11, label %12, label %14

; <label>:12
  %13 = xor i32 %1, 77
  br label %14

; <label>:14
  %15 = phi i32 [ %9, %8 ], [ %13, %12 ]
  call void @dx.op.setMeshOutputCounts(i32 168, i32 %3, i32 %10)
  %16 = icmp ugt i32 %10, %1
  br i1 %16, label %17, label %20

; <label>:17
  %18 = add i32 %15, 1
  %19 = add i32 %15, 2
  call void @dx.op.emitIndices(i32 169, i32 %1, i32 %15, i32 %18, i32 %19)
  br label %20

; <label>:20
  %21 = uitofp i32 %15 to float
  call void @dx.op.storeVertexOutput.f32(i32 171, i32 0, i32 0, i8 0, float %21, i32 %1)
  ret void";

    #[test]
    fn a_shared_register_loses_the_vertex_value() {
        assert_eq!(half(SHARED).unwrap(), "\
; <label>:0
  %1 = call i32 @dx.op.flattenedThreadIdInGroup.i32(i32 96)
  %2 = call i32 @dx.op.groupId.i32(i32 94, i32 0)
  br label %8
; <label>:8
  %10 = and i32 %2, 63
  %11 = icmp ult i32 %1, %10
  br i1 %11, label %12, label %emu.cull
; <label>:12
  %13 = xor i32 %1, 77
  br label %14
; <label>:14
  %15 = phi i32 [ %13, %12 ]
  call void @dx.op.setMeshOutputCounts(i32 168, i32 0, i32 %10)
  %16 = icmp ugt i32 %10, %1
  br i1 %16, label %17, label %emu.cull
; <label>:17
  %18 = add i32 %15, 1
  %19 = add i32 %15, 2
  call void @dx.op.emitIndices(i32 169, i32 %1, i32 %15, i32 %18, i32 %19)
  br label %emu.mid");
    }

    #[test]
    fn another_comparison_rules_nothing_out() {
        // `thread < primitives + 1` is not what the triangle's branch asked: both inputs stay, and their work.
        let s = SHARED.replace("%11 = icmp ult i32 %1, %10", "%11 = icmp ult i32 %1, %3");
        let h = half(&s).unwrap();
        assert!(h.contains("%15 = phi i32 [ %9, %8 ], [ %13, %12 ]") && h.contains("%7 = add i32 %6, 5"), "{h}");
        assert!(h.contains("br i1 %11, label %12, label %14") && h.contains("br i1 %4, label %5, label %8"), "{h}");
    }

    #[test]
    fn the_same_question_in_other_words() {
        for (ask, swap) in [("%11 = icmp ugt i32 %10, %1", false), ("%11 = icmp uge i32 %1, %10", true), ("%11 = icmp ule i32 %10, %1", true)] {
            let mut s = SHARED.replace("%11 = icmp ult i32 %1, %10", ask);
            if swap {
                s = s.replace("br i1 %11, label %12, label %14", "br i1 %11, label %14, label %12");
            }
            let h = half(&s).unwrap();
            assert!(h.contains("%15 = phi i32 [ %13, %12 ]") && !h.contains("%7 ="), "{ask}: {h}");
        }
        // The outcome of a condition made of others: `not (thread >= primitives or primitives == 0)`.
        let s = SHARED.replace("  %16 = icmp ugt i32 %10, %1\n  br i1 %16, label %17, label %20",
            "  %16 = icmp ule i32 %10, %1\n  %30 = icmp eq i32 %10, 0\n  %31 = select i1 %16, i1 true, i1 %30\n  br i1 %31, label %20, label %17");
        let h = half(&s).unwrap();
        assert!(h.contains("%15 = phi i32 [ %13, %12 ]") && h.contains("br i1 %31, label %emu.cull, label %17"), "{h}");
    }

    #[test]
    fn a_loop_that_makes_the_indices_stays_and_one_that_does_not_goes() {
        let s = SHARED.replace("  %13 = xor i32 %1, 77\n  br label %14", "\
  br label %40

; <label>:40
  %41 = phi i32 [ 0, %12 ], [ %43, %40 ]
  %42 = phi i32 [ %1, %12 ], [ %44, %40 ]
  %43 = add i32 %41, 1
  %44 = mul i32 %42, 3
  %45 = icmp ult i32 %43, 4
  br i1 %45, label %40, label %14")
            .replace("[ %13, %12 ]", "[ %44, %40 ]")
            .replace("  %6 = mul i32 %1, 100\n  %7 = add i32 %6, 5\n  br label %8", "\
  br label %50

; <label>:50
  %51 = phi i32 [ 0, %5 ], [ %7, %50 ]
  %7 = add i32 %51, 1
  %52 = icmp ult i32 %7, 9
  br i1 %52, label %50, label %8")
            .replace("%9 = phi i32 [ %7, %5 ], [ 0, %0 ]", "%9 = phi i32 [ %7, %50 ], [ 0, %0 ]");
        let h = half(&s).unwrap();
        assert!(h.contains("br i1 %45, label %40, label %14") && h.contains("%42 = phi i32 [ %1, %12 ], [ %44, %40 ]"), "{h}");
        assert!(!h.contains("%51") && !h.contains("label>:50") && !h.contains("label>:5\n"), "{h}");
    }

    #[test]
    fn a_choice_the_indices_depend_on_stays() {
        let s = SHARED.replace("  %13 = xor i32 %1, 77\n  br label %14", "\
  %60 = icmp eq i32 %3, 21
  br i1 %60, label %61, label %62

; <label>:61
  br label %62

; <label>:62
  %13 = phi i32 [ 8, %61 ], [ 9, %12 ]
  br label %14").replace("[ %13, %12 ]", "[ %13, %62 ]");
        let h = half(&s).unwrap();
        assert!(h.contains("br i1 %60, label %61, label %62") && h.contains("%13 = phi i32 [ 8, %61 ], [ 9, %12 ]"), "{h}");
        assert!(h.contains("%3 = mul i32 %2, 7"), "{h}");
    }

    #[test]
    fn what_does_not_fit_is_refused() {
        let twice = SHARED.replace("  %18 = add", "  call void @dx.op.emitIndices(i32 169, i32 %1, i32 0, i32 1, i32 2)\n  %18 = add");
        assert_eq!(half(&twice), Err("more than one triangle for a slot"));
        let after = SHARED.replace("  %21 = uitofp", "  call void @dx.op.emitIndices(i32 169, i32 %1, i32 0, i32 0, i32 0)\n  %21 = uitofp");
        assert_eq!(half(&after), Err("a slot blanked after its triangle"));
        let before = SHARED.replace("  %10 = and", "  call void @dx.op.emitIndices(i32 169, i32 %1, i32 0, i32 0, i32 0)\n  %10 = and");
        assert!(!half(&before).unwrap().contains("i32 0, i32 0, i32 0)"));
        let writes = SHARED.replace("  %10 = and", "  call void @dx.op.rawBufferStore.i32(i32 140)\n  %10 = and");
        assert_eq!(half(&writes), Err("a call with an effect"));
        let other = SHARED.replace("emitIndices(i32 169, i32 %1,", "emitIndices(i32 169, i32 %3,");
        assert_eq!(half(&other), Err("a slot of another form"));
        let late = SHARED.replace("  call void @dx.op.setMeshOutputCounts(i32 168, i32 %3, i32 %10)\n", "")
            .replace("  %21 = uitofp", "  call void @dx.op.setMeshOutputCounts(i32 168, i32 %3, i32 %10)\n  %21 = uitofp");
        assert_eq!(half(&late), Err("the count does not always come before the triangle"));
    }
}

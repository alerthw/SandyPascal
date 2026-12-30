//! What the index half of a corner vertex shader does (ir.rs, slice.rs), as a few numbers.
//!
//! The mesh shaders of the title all find a group's cluster and its triangles in the same few ways. What differs is where
//! the buffers are bound and which of the ways it is. With those numbers the emulator can write the index buffer of many
//! draws in one pass of its own and draw them indexed (the second way in of the corner shader): each vertex of a cluster
//! then runs once for all the triangles around it, and no vertex looks for its triangle.
//!
//! Nothing here is trusted because of how a program looks. Its text only says which registers, places and constants to
//! try; the recipe kept is the only one that gives the same triangles as the program itself, run on made-up memory by the
//! interpreter of check.rs. A program none fits has no recipe and stays with corner draws.
//!
//! The geometry buffer, from its byte `shift` on: word 0, bits 0-16: the clusters. Then 12 bytes in, 16 bytes a cluster:
//! bits 0-6 its vertices less one, bits 7-13 its triangles less one, bit 15 and the upper half of the second word where
//! its triangles start. After the clusters a word a triangle: three vertex numbers of 7 bits.
//!
//! The draw's word in the root constants (`list`): bit 28, there is a list of visible clusters; bits 0-9 its view in the
//! heap, bits 6-26 less the lowest four its first element. A packed program's: bits 29-31, a group draws two to that power
//! instances of a small model (0: one cluster, as the others); bit 27, bits 0-26 are the place (in words) of an instance
//! record instead: bits 15-31 the instances, bits 0-14 the list's first element over 16 (all set: no list), whose view is
//! named in a buffer of its own (byte 2040).

use crate::check::{Memory, Program, Rules};
use crate::ir::R;
use std::collections::{BTreeSet, HashMap};

/// The triangles a group can have, and its vertices.
const SLOTS: u32 = 128;
/// Where the views of the emulator's heap end, and the view of the memory that table entries give places in.
const LAST: u32 = 999_999;
const MEMORY: u32 = 606_783;
/// The bytes a buffer's reads stay below.
const REACH: u32 = 0x7fff_ff80;

/// Where a buffer is bound.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Place {
    /// A raw view of its own: register t, space 2. A dword of the constants packs the views' shifts, 2 bits each.
    View { t: u32, shifts: u32 },
    /// The emulator's table lists (t252, space 1): the dword `at` bytes into the list that starts where dword `list` of
    /// the constants says. It names a view of the heap and its shift.
    Table { at: u32, list: u32 },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Order {
    /// A group past the last cluster draws the first.
    Clamp,
    /// The groups go around the clusters.
    Wrap,
    /// `Wrap`, and a group can draw several instances of a small model.
    Packed,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Recipe {
    pub order: Order,
    pub geometry: Place,
    /// The draw's word in the constants; None where the program goes through no list.
    pub list: Option<u32>,
    /// The dword the program adds to its constants' rows. The emulator always writes 0 there.
    pub zero: Option<u32>,
    /// `Order::Packed`: the instance records, and the buffer that names the lists' views (None: it goes through none).
    pub instances: Option<Place>,
    pub lists: Option<Place>,
}

/// What a program does where the emulator promises it never comes: any result is right.
struct Any;

impl Recipe {
    /// As the cache's .meta11 has it: the order (1 clamp, 2 wrap, 3 packed), the geometry buffer (1 and its register, or
    /// 2 and the place in the table list; the dword that goes with it), the two dwords, the two other buffers. -1: none.
    pub fn text(&self) -> String {
        let place = |p: Option<Place>| match p {
            Some(Place::View { t, shifts }) => format!("1 {t} {shifts}"),
            Some(Place::Table { at, list }) => format!("2 {at} {list}"),
            None => "-1 -1 -1".into(),
        };
        let or = |x: Option<u32>| x.map_or(-1, i64::from);
        let order = match self.order { Order::Clamp => 1, Order::Wrap => 2, Order::Packed => 3 };
        format!("ix {order} {} {} {} {} {}", place(Some(self.geometry)), or(self.list), or(self.zero), place(self.instances), place(self.lists))
    }

    /// The vertices of triangle slot `slot` of group `group`, None if it draws nothing.
    fn triangle(&self, m: &Rules, group: u32, slot: u32) -> Result<Option<[u32; 3]>, Any> {
        let (geometry, shift) = view(m, self.geometry);
        let word = |at: u32| m.word(geometry, shift.wrapping_add(at));
        let clusters = word(0) & 0x1_ffff;
        let group = group & 0x1ff_ffff;
        let says = self.list.map_or(0, |d| m.constant(d));
        let packed = if self.order == Order::Packed { says >> 29 } else { 0 };
        // The first instance (or cluster) of the group, the one the slot's thread works on, the one its triangle is of.
        let (first, this, copy) = if packed == 0 { (group, group, 0) } else {
            let head = word(12);
            let first = group << packed;
            (first, first.wrapping_add(slot / ((head & 127) + 1)), slot / ((head >> 7 & 127) + 1))
        };
        let (mut instances, mut listed) = (0, None);
        if self.order == Order::Packed {
            // Without lists, the record is only read where it says how many instances there are.
            let record = |p: Place| {
                let (buffer, shift) = view(m, p);
                m.word(buffer, (says << 2 & 0x1fff_fffc).wrapping_add(shift).min(REACH))
            };
            let by_record = says & 0x0800_0000 != 0;
            match (self.instances, self.lists) {
                (Some(p), None) => if by_record && packed != 0 { instances = record(p) >> 15 },
                (Some(p), Some(lists)) if says & 0x1000_0000 != 0 => {
                    if !by_record {
                        listed = Some((says & 1023, (says >> 6 & 0x1f_fff0).wrapping_add(this)));
                    } else {
                        let r = record(p);
                        let this = if packed == 0 { this } else {
                            instances = r >> 15;
                            instances.wrapping_sub(1).min(this)
                        };
                        if r & 0x7fff != 0x7fff {
                            let (buffer, shift) = view(m, lists);
                            let named = m.word(buffer, shift.wrapping_add(2040)) & 0x7ff_ffff;
                            listed = Some((named.min(MEMORY - 1), ((r & 0x7fff) << 4).wrapping_add(this)));
                        }
                    }
                }
                _ => {}
            }
        } else if says & 0x1000_0000 != 0 {
            listed = Some((says & 1023, group.wrapping_add(says >> 6 & 0x1f_fff0)));
        }
        let listed = listed.map(|(list, at)| if self.order == Order::Packed { m.typed(m.heap(list), at.min(0x7ff_ffff)) } else { m.typed(m.heap(list), at) & 0xffff });
        let cluster = match listed {
            Some(c) if c >> 31 == 0 => c & 0xffff,
            _ if self.order == Order::Clamp => if group < clusters { group } else { 0 },
            _ => this.checked_rem(clusters).ok_or(Any)?,
        };
        let head = word(12 + cluster * 16);
        let start = word(16 + cluster * 16) >> 16 | head << 1 & 0x1_0000;
        let (vertices, triangles) = ((head & 127) + 1, (head >> 7 & 127) + 1);
        let (all_vertices, all_triangles) = if packed == 0 { (vertices, triangles) } else {
            let n = first.wrapping_add(1 << packed).min(instances).wrapping_sub(first);
            (n.wrapping_mul(vertices), n.wrapping_mul(triangles))
        };
        if slot >= all_triangles || !(1..=SLOTS).contains(&all_vertices) || !(1..=SLOTS).contains(&all_triangles) {
            return Ok(None);
        }
        let t = word(12 + clusters * 16 + (slot.wrapping_sub(triangles * copy).wrapping_add(start)) * 4);
        let v = [0, 7, 14].map(|k| (t >> k & 127) + vertices * copy);
        let drawn = v.iter().all(|&v| v < all_vertices) && v[0] != v[1] && v[1] != v[2] && v[0] != v[2];
        Ok(drawn.then_some(v))
    }
}

/// The buffer at `p` and its shift.
fn view(m: &Rules, p: Place) -> (u32, u32) {
    match p {
        Place::View { t, shifts } => (m.view(t), m.constant(shifts) >> (28 - 2 * t) & 12),
        Place::Table { at, list } => {
            let d = m.table((m.constant(list) >> 5 << 2).wrapping_add(at));
            if d >> 31 != 0 { (m.heap(MEMORY), d << 4) } else { (m.heap((d & 0x0fff_ffff).min(LAST)), d >> 26 & 12) }
        }
    }
}

/// What the program itself says of a triangle slot, in one made-up memory.
struct Case {
    memory: usize,
    group: u32,
    slot: u32,
    drawn: Option<[u32; 3]>,
}

/// Runs the index half over `seeds` memories; None if it does not end in one.
fn cases(half: &Program, zero: Option<u32>, seeds: u32) -> Option<(Vec<Rules>, Vec<Case>)> {
    let (mut memories, mut out) = (vec![], vec![]);
    let (mut regs, mut said) = (vec![], vec![]);
    for seed in 1..=seeds {
        let rules = Rules::new(seed, zero);
        for k in 0..3u32 {
            let h = crate::check::mix(seed, 900 + k);
            // A first group, one of many, one of very many.
            let group = [h % 4, h % 2000, h % 70_000][k as usize];
            for j in 0..12u32 {
                // The first slots more often: most made-up clusters are small.
                let slot = if j < 6 { crate::check::mix(h, j) % 12 } else { crate::check::mix(h, j) % SLOTS };
                half.run(slot * 3, group, Memory::Ruled(&rules), &mut regs, &mut said)?;
                let of = |n: u32| said.iter().find(|x| x.0 >> 16 == n).map_or(0, |x| x.1);
                out.push(Case { memory: memories.len(), group, slot, drawn: (of(3) != 0).then(|| [of(0), of(1), of(2)]) });
            }
        }
        memories.push(rules);
    }
    Some((memories, out))
}

/// The recipe of the program whose index half is `half` (ir::CornerMeta::half), None if none does what it does.
pub fn find(half: &str, seeds: u32) -> R<Option<Recipe>> {
    let Ok(hints) = Hints::read(half) else { return Ok(None) };
    let program = Program::read(half)?;
    let Some((memories, mut cases)) = cases(&program, hints.zero, seeds) else { return Ok(None) };
    // Those that draw first: they tell the wrong ones apart soonest.
    cases.sort_by_key(|c| c.drawn.is_none());
    let drawn = |c: &[&Case]| c.iter().filter(|c| c.drawn.is_some()).count();
    let fits = |r: &Recipe, some: &[&Case]| {
        some.iter().all(|c| r.triangle(&memories[c.memory], c.group, c.slot).map_or(true, |t| t == c.drawn))
    };
    let all: Vec<&Case> = cases.iter().collect();
    if drawn(&all) < seeds as usize {
        return Ok(None);
    }
    // Two that fit: the memory did not tell them apart, and neither is to be trusted.
    let one = |found: Vec<Recipe>| if let [r] = found[..] { Some(r) } else { None };
    let places = hints.places();
    let mut found = vec![];
    for &geometry in &places {
        for list in std::iter::once(None).chain(hints.dwords.iter().copied().map(Some)) {
            for order in [Order::Clamp, Order::Wrap] {
                let r = Recipe { order, geometry, list, zero: hints.zero, instances: None, lists: None };
                if fits(&r, &all) {
                    found.push(r);
                }
            }
        }
    }
    if !found.is_empty() {
        return Ok(one(found));
    }
    // Packed: where its geometry and its word are, from the memories in which it draws a cluster a group and no list.
    for &geometry in &places {
        for &list in &hints.dwords {
            let plain: Vec<&Case> = cases.iter().filter(|c| memories[c.memory].constant(list) & 0xf000_0000 == 0).collect();
            let r = Recipe { order: Order::Packed, geometry, list: Some(list), zero: hints.zero, instances: None, lists: None };
            if drawn(&plain) < 8 || !fits(&r, &plain) {
                continue;
            }
            for &instances in &places {
                let r = Recipe { instances: Some(instances), ..r };
                if fits(&r, &all) {
                    found.push(r);
                }
                for &lists in places.iter().filter(|p| matches!(p, Place::Table { .. })) {
                    let r = Recipe { lists: Some(lists), ..r };
                    if fits(&r, &all) {
                        found.push(r);
                    }
                }
            }
        }
    }
    Ok(one(found))
}

/// What a program's text says there is to try.
struct Hints {
    /// The registers of its own raw views.
    views: BTreeSet<u32>,
    /// The numbers it adds that could be places in a table list.
    adds: BTreeSet<u32>,
    /// The dwords of the rows of constants it reads.
    dwords: BTreeSet<u32>,
    /// The dword added to the rows of others.
    zero: Option<u32>,
}

impl Hints {
    /// Err: rows of constants are computed in another way.
    fn read(half: &str) -> Result<Hints, ()> {
        let mut made = HashMap::new();
        for l in half.lines() {
            if let Some((name, text)) = l.split(';').next().unwrap_or("").trim().split_once(" = ") {
                made.insert(name, text);
            }
        }
        let mut h = Hints { views: BTreeSet::new(), adds: [0].into(), dwords: BTreeSet::new(), zero: None };
        for text in made.values() {
            if let Some(range) = text.split("%dx.types.ResBind { ").nth(1).and_then(|t| t.split(" }").next()) {
                if let [t, _, "i32 2", "i8 0"] = range.split(", ").collect::<Vec<_>>()[..] {
                    h.views.extend(t.trim_start_matches("i32 ").parse::<u32>());
                }
            } else if let Some((x, y)) = text.strip_prefix("add i32 ").and_then(|t| t.split_once(", ")) {
                h.adds.extend([x, y].iter().filter_map(|n| n.parse::<u32>().ok()).filter(|n| n % 4 == 0 && *n < 4096));
            } else if text.contains("@dx.op.cbufferLoadLegacy.") {
                let row = text.trim_end_matches(')').rsplit("i32 ").next().unwrap_or("");
                let row: u32 = if !row.starts_with('%') { row.parse().map_err(|_| ())? } else {
                    // A number and the dword that is always 0.
                    let (x, y) = made.get(row).and_then(|t| t.strip_prefix("add i32 ")).and_then(|t| t.split_once(", ")).ok_or(())?;
                    let (k, n) = if x.starts_with('%') { (x, y) } else { (y, x) };
                    let (load, part) = made.get(k).and_then(|t| t.strip_prefix("extractvalue ")).and_then(|t| t.split_once(", ")).ok_or(())?;
                    let from = made.get(load.rsplit(' ').next().unwrap_or("")).filter(|t| t.contains("@dx.op.cbufferLoadLegacy.")).ok_or(())?;
                    let at: u32 = from.trim_end_matches(')').rsplit("i32 ").next().unwrap_or("").parse().map_err(|_| ())?;
                    let dword = at * 4 + part.trim().parse::<u32>().map_err(|_| ())?;
                    if h.zero.is_some_and(|z| z != dword) {
                        return Err(());
                    }
                    h.zero = Some(dword);
                    n.parse().map_err(|_| ())?
                };
                if row > 15 {
                    return Err(());
                }
                h.dwords.extend(row * 4..row * 4 + 4);
            }
        }
        // It names no list and no shifts: with it, a recipe is the one without a list again.
        if let Some(z) = h.zero {
            h.dwords.remove(&z);
        }
        Ok(h)
    }

    fn places(&self) -> Vec<Place> {
        let views = self.views.iter().filter(|t| **t < 15).flat_map(|&t| self.dwords.iter().map(move |&shifts| Place::View { t, shifts }));
        let tables = self.adds.iter().flat_map(|&at| self.dwords.iter().map(move |&list| Place::Table { at, list }));
        views.chain(tables).collect()
    }
}

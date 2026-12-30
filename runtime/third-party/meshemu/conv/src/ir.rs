//! The DXIL text rewrites. First a line for line port of converter/convert.py (ABI v10), whose docstrings explain the
//! design; most function names and the order of the edits are still its own. Since then: the corner form (v11),
//! 64 MB of scratch, and windows of an indirect record (v12, add_group_offset).

use regex::Regex;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::LazyLock;

pub const EMU_SPACE: i64 = 999;
pub const SCRATCH_CAP: i64 = 64 << 20; // must match kScratchCap in proxy.cpp
const DRAW_ARGS: i64 = SCRATCH_CAP;
const TRASH: i64 = SCRATCH_CAP + 256;

const SYSTEM_GENERATED_PS_INPUTS: [&str; 8] = ["SV_PrimitiveID", "SV_SampleIndex", "SV_IsFrontFace", "SV_Coverage",
                                               "SV_InnerCoverage", "SV_Barycentrics", "SV_ViewID", "SV_ShadingRate"];

fn comp_type(c: i64) -> Option<&'static str> {
    Some(match c {
        4 => "int",
        5 => "uint",
        8 => "min16float",
        9 => "float",
        2 => "min16int",
        3 => "min16uint",
        1 => "bool",
        _ => return None,
    })
}

fn interp_name(i: i64) -> &'static str {
    match i {
        1 => "nointerpolation",
        3 => "centroid",
        4 => "noperspective",
        5 => "noperspective centroid",
        6 => "sample",
        7 => "noperspective sample",
        _ => "",
    }
}

#[derive(Debug)]
pub struct ConvertError(pub String);

impl std::fmt::Display for ConvertError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

pub type R<T> = Result<T, ConvertError>;

macro_rules! bail {
    ($($t:tt)*) => { return Err(ConvertError(format!($($t)*))) };
}

macro_rules! re {
    ($s:expr) => {{
        static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new($s).unwrap());
        &*RE
    }};
}
pub(crate) use re;

// ------------------------------------------------------------------------------------------------
// LLVM text helpers
// ------------------------------------------------------------------------------------------------

pub struct Module {
    pub lines: Vec<String>,
    pub md: HashMap<i64, String>,
    next_md: i64,
}

fn parse_md(lines: &[String]) -> HashMap<i64, String> {
    let mut md = HashMap::new();
    for ln in lines {
        if let Some(c) = re!(r"^!(\d+) = (.*)$").captures(ln) {
            md.insert(c[1].parse().unwrap(), c[2].to_string());
        }
    }
    md
}

impl Module {
    pub fn new(text: &str) -> Module {
        let lines: Vec<String> = text.split('\n').map(String::from).collect();
        let md = parse_md(&lines);
        let next_md = md.keys().max().map_or(0, |m| m + 1);
        Module { lines, md, next_md }
    }

    fn named_md(&self, name: &str) -> Option<String> {
        let re = Regex::new(&format!(r"^!{} = !\{{(.*)\}}$", regex::escape(name))).unwrap();
        self.lines.iter().find_map(|ln| re.captures(ln).map(|c| c[1].to_string()))
    }

    fn set_md(&mut self, i: i64, body: &str) -> R<()> {
        self.md.insert(i, body.to_string());
        let prefix = format!("!{i} = ");
        for ln in self.lines.iter_mut() {
            if ln.starts_with(&prefix) {
                *ln = format!("!{i} = {body}");
                return Ok(());
            }
        }
        bail!("metadata !{i} not found")
    }

    fn add_md(&mut self, body: &str) -> i64 {
        let i = self.next_md;
        self.next_md += 1;
        self.md.insert(i, body.to_string());
        self.lines.push(format!("!{i} = {body}"));
        i
    }

    /// md_items(mod.md[md_ref(item)]): the items of the tuple an item refers to.
    fn items_of(&self, item: &str) -> Vec<String> {
        md_items(&self.md[&md_ref(item).expect("metadata reference")]).expect("metadata tuple")
    }

    pub fn text(&self) -> String {
        self.lines.join("\n")
    }
}

/// Split a metadata tuple body '!{a, b, c}' into top-level items.
fn md_items(body: &str) -> Option<Vec<String>> {
    let body = body.trim();
    if body == "null" {
        return None;
    }
    assert!(body.starts_with("!{") && body.ends_with('}'), "{body}");
    let inner = &body[2..body.len() - 1];
    let (mut items, mut depth, mut cur) = (Vec::new(), 0, String::new());
    for ch in inner.chars() {
        if "{[(<".contains(ch) {
            depth += 1;
        } else if "}])>".contains(ch) {
            depth -= 1;
        }
        if ch == ',' && depth == 0 {
            items.push(cur.trim().to_string());
            cur.clear();
        } else {
            cur.push(ch);
        }
    }
    if !cur.trim().is_empty() {
        items.push(cur.trim().to_string());
    }
    Some(items)
}

fn md_ref(item: &str) -> Option<i64> {
    re!(r"^!(\d+)$").captures(item.trim()).map(|c| c[1].parse().unwrap())
}

fn int_val(item: &str) -> i64 {
    item.split_whitespace().last().unwrap().parse().unwrap()
}

#[derive(Clone, Debug)]
pub struct SigElem {
    pub id: i64,
    pub name: String,
    pub comp: i64,
    pub sem_idx: Vec<i64>,
    pub interp: i64,
    pub rows: i64,
    pub cols: i64,
    pub start_row: i64,
    pub start_col: i64,
}

/// One signature element tuple (metadata !eid).
fn parse_sig_element(m: &Module, eid: i64) -> SigElem {
    let it = md_items(&m.md[&eid]).expect("metadata tuple");
    let name = re!(r#"^!"(.*)"$"#).captures(&it[1]).unwrap()[1].to_string();
    let sem_idx = m.items_of(&it[4]).iter().map(|x| int_val(x)).collect();
    SigElem { id: int_val(&it[0]), name, comp: int_val(&it[2]), sem_idx, interp: int_val(&it[5]),
              rows: int_val(&it[6]), cols: int_val(&it[7]), start_row: int_val(&it[8]), start_col: int_val(&it[9]) }
}

/// Signature element list -> elements.
fn parse_sig_elements(m: &Module, list_ref: Option<i64>) -> Vec<SigElem> {
    let Some(lr) = list_ref else { return vec![] };
    md_items(&m.md[&lr]).unwrap_or_default().iter()
        .map(|r| parse_sig_element(m, md_ref(r).expect("metadata reference")))
        .collect()
}

/// (entry metadata id, entry items, signature items {inputs, outputs, patch constants}).
fn entry_info(m: &Module) -> (i64, Vec<String>, Vec<String>) {
    let ep = md_items(&format!("!{{{}}}", m.named_md("dx.entryPoints").unwrap())).unwrap();
    let eid = md_ref(&ep[0]).unwrap();
    let items = md_items(&m.md[&eid]).unwrap();
    let sig = match md_ref(&items[2]) {
        Some(_) => m.items_of(&items[2]),
        None => vec!["null".into(); 3],
    };
    (eid, items, sig)
}

fn shader_kind(m: &Module) -> (String, i64, i64) {
    let sm = &m.md[&md_ref(&m.named_md("dx.shaderModel").unwrap()).unwrap()];
    let c = re!(r#"!\{!"(\w+)", i32 (\d+), i32 (\d+)\}"#).captures(sm).unwrap();
    (c[1].to_string(), c[2].parse().unwrap(), c[3].parse().unwrap())
}

fn attr_group(m: &mut Module, want: &str) -> i64 {
    for ln in &m.lines {
        if let Some(c) = re!(r"^attributes #(\d+) = \{ (.*) \}$").captures(ln) {
            if &c[2] == want {
                return c[1].parse().unwrap();
            }
        }
    }
    let n = m.lines.iter()
        .filter_map(|ln| re!(r"^attributes #(\d+)").captures(ln).map(|c| c[1].parse::<i64>().unwrap()))
        .max()
        .map_or(0, |x| x + 1);
    m.lines.push(format!("attributes #{n} = {{ {want} }}"));
    n
}

fn ensure_type(m: &mut Module, name: &str, body: &str) {
    let prefix = format!("{name} = type");
    if !m.lines.iter().any(|ln| ln.starts_with(&prefix)) {
        // Insert after the last existing type definition.
        let idx = m.lines.iter().enumerate()
            .filter(|(_, ln)| re!(r#"^%[\w."<>, ]+ = type"#).is_match(ln))
            .map(|(k, _)| k)
            .max()
            .unwrap_or(2);
        m.lines.insert(idx + 1, format!("{name} = type {body}"));
    }
}

/// The validator rejects declared but unused external functions (e.g. a store type a rewrite no longer
/// emits): drop every declaration whose function is not called.
fn drop_unused_decls(lines: Vec<String>) -> Vec<String> {
    let call = re!(r"@([\w.$]+)\(");
    let mut used = HashSet::new();
    for ln in &lines {
        if !ln.starts_with("declare") {
            used.extend(call.captures_iter(ln).map(|c| c[1].to_string()));
        }
    }
    lines.into_iter()
        .filter(|ln| !ln.starts_with("declare") || used.contains(&call.captures(ln).unwrap()[1]))
        .collect()
}

fn ensure_decl(m: &mut Module, name: &str, decl: String) {
    let call = format!("@{name}(");
    if !m.lines.iter().any(|ln| ln.contains(&call) && ln.starts_with("declare")) {
        m.lines.push(decl);
    }
}

fn list_of(m: &Module, item: &str) -> Vec<String> {
    if item != "null" { m.items_of(item) } else { vec![] }
}

/// ABI v10: declare the group offset cbuffer (b0 space999: the proxy's 3 root constants {ox, oy, oz}) in
/// the resource list res (modified in place) and return the entry-block lines that load it into %emu.ox,
/// %emu.oy, %emu.oz.
///
/// ABI v12: ox with its top bit set is no offset but the first group of a window (%emu.base): one indirect record
/// drawn in several goes, each for the groups [base, base + max_groups) of it (EmulateIndirect in proxy.cpp).
fn add_group_offset(m: &mut Module, res: &mut [String]) -> Vec<String> {
    ensure_type(m, "%dx.types.CBufRet.i32", "{ i32, i32, i32, i32 }");
    ensure_type(m, "%struct.EmuGroupOffset", "{ <3 x i32> }");
    let mut lst = list_of(m, &res[2]);
    let nid = m.add_md(&format!("!{{i32 {}, %struct.EmuGroupOffset* undef, !\"\", i32 {EMU_SPACE}, i32 0, i32 1, \
                                 i32 12, null}}", lst.len()));
    lst.push(format!("!{nid}"));
    res[2] = format!("!{}", m.add_md(&format!("!{{{}}}", lst.join(", "))));
    let ro = attr_group(m, "nounwind readonly");
    ensure_decl(m, "dx.op.cbufferLoadLegacy.i32",
                format!("declare %dx.types.CBufRet.i32 @dx.op.cbufferLoadLegacy.i32(i32, %dx.types.Handle, i32) #{ro}"));
    vec![
        format!("  %emu.hc = call %dx.types.Handle @dx.op.createHandleFromBinding(i32 217, %dx.types.ResBind \
                 {{ i32 0, i32 0, i32 {EMU_SPACE}, i8 2 }}, i32 0, i1 false)"),
        "  %emu.cb = call %dx.types.Handle @dx.op.annotateHandle(i32 216, %dx.types.Handle %emu.hc, \
         %dx.types.ResourceProperties { i32 13, i32 12 })".into(),
        "  %emu.o = call %dx.types.CBufRet.i32 @dx.op.cbufferLoadLegacy.i32(i32 59, %dx.types.Handle %emu.cb, i32 0)".into(),
        "  %emu.o0 = extractvalue %dx.types.CBufRet.i32 %emu.o, 0".into(),
        "  %emu.win = icmp slt i32 %emu.o0, 0".into(),
        "  %emu.wb = and i32 %emu.o0, 2147483647".into(),
        "  %emu.base = select i1 %emu.win, i32 %emu.wb, i32 0".into(),
        "  %emu.ox = select i1 %emu.win, i32 0, i32 %emu.o0".into(),
        "  %emu.oy = extractvalue %dx.types.CBufRet.i32 %emu.o, 1".into(),
        "  %emu.oz = extractvalue %dx.types.CBufRet.i32 %emu.o, 2".into(),
    ]
}

// ------------------------------------------------------------------------------------------------
// Mesh shader -> compute shader
// ------------------------------------------------------------------------------------------------

const ALWAYS_KEPT: [&str; 3] = ["SV_POSITION", "SV_CULLDISTANCE", "SV_CLIPDISTANCE"];

/// Mesh shader outputs worth storing: what the paired PS reads, plus position and clip/cull distances.
fn kept_outputs<'a>(outputs: &'a [SigElem], ps_inputs: Option<&[SigElem]>) -> Vec<&'a SigElem> {
    let wanted: HashSet<(String, i64)> = ps_inputs.unwrap_or_default().iter()
        .filter(|e| !SYSTEM_GENERATED_PS_INPUTS.contains(&e.name.as_str()))
        .map(|e| (e.name.to_uppercase(), e.sem_idx[0]))
        .collect();
    outputs.iter()
        .filter(|e| {
            let n = e.name.to_uppercase();
            ALWAYS_KEPT.contains(&n.as_str()) || wanted.contains(&(n, e.sem_idx[0]))
        })
        .collect()
}

/// Bytes one row of a signature element occupies in the vertex.
fn row_bytes(e: &SigElem) -> i64 {
    if e.cols == 3 && e.rows > 1 { 16 } else { 4 * e.cols }
}

/// Vertex layout for aligned vector stores and loads (see convert.py). Returns ({sig id: byte offset},
/// vertex_bytes).
fn plan_layout(outputs: &[SigElem], ps_inputs: Option<&[SigElem]>) -> (HashMap<i64, i64>, i64) {
    let kept = kept_outputs(outputs, ps_inputs);
    let pick = |n: i64| kept.iter().copied().filter(|e| row_bytes(e) == n).collect::<Vec<_>>();
    let (b16, b12, b8, mut b4) = (pick(16), pick(12), pick(8), std::collections::VecDeque::from(pick(4)));
    let mut order: Vec<Option<&SigElem>> = b16.into_iter().map(Some).collect();
    for e in b12 {
        order.push(Some(e));
        order.push(b4.pop_front()); // None: 4 bytes of padding
    }
    order.extend(b8.into_iter().map(Some));
    order.extend(b4.into_iter().map(Some));
    let (mut layout, mut off) = (HashMap::new(), 0);
    for e in order {
        match e {
            None => off += 4,
            Some(e) => {
                layout.insert(e.id, off);
                off += e.rows * row_bytes(e);
            }
        }
    }
    let (s8, s16) = ((off + 7) & !7, (off + 15) & !15);
    (layout, (if s16 - off <= 4 { s16 } else { s8 }).max(4))
}

/// Largest power of two (<= 16) dividing both off and stride.
fn alignment(off: i64, stride: i64) -> i64 {
    let mut a = 16;
    while a > 4 && (off % a != 0 || stride % a != 0) {
        a /= 2;
    }
    a
}

fn gcd(a: i64, b: i64) -> i64 {
    if b == 0 { a.abs() } else { gcd(b, a % b) }
}

pub(crate) fn label_of(ln: &str) -> Option<String> {
    re!(r"^; <label>:(\d+)").captures(ln).or_else(|| re!(r"^([\w.$]+):").captures(ln)).map(|c| format!("%{}", &c[1]))
}

/// True if the function body has exactly one call matching call_re and every path from the entry block to
/// a return passes through its basic block.
fn call_post_dominates(body: &[String], call_re: &Regex) -> bool {
    let mut cur = "%0".to_string();
    let mut succ: HashMap<String, Vec<String>> = HashMap::from([(cur.clone(), vec![])]);
    let mut rets = HashSet::new();
    let (mut call_block, mut calls) = (None, 0);
    for ln in body {
        if let Some(l) = label_of(ln) {
            cur = l;
            succ.insert(cur.clone(), vec![]);
            continue;
        }
        if call_re.is_match(ln) {
            calls += 1;
            call_block = Some(cur.clone());
        }
        let s = ln.trim();
        if s.starts_with("br ") || s.starts_with("switch ") || s.starts_with("indirectbr ") {
            succ.insert(cur.clone(), re!(r"label (%[\w.$]+)").captures_iter(s).map(|c| c[1].to_string()).collect());
        } else if s.starts_with("ret") || s.starts_with("unreachable") {
            rets.insert(cur.clone());
        }
    }
    let Some(call_block) = call_block.filter(|_| calls == 1) else { return false };
    let mut seen = HashSet::from(["%0".to_string()]);
    let mut todo = vec!["%0".to_string()];
    while let Some(b) = todo.pop() {
        if b == call_block {
            continue; // paths through the call block are fine
        }
        if rets.contains(&b) {
            return false;
        }
        for n in succ.get(&b).into_iter().flatten() {
            if seen.insert(n.clone()) {
                todo.push(n.clone());
            }
        }
    }
    true
}

pub struct Meta {
    pub max_verts: i64,
    pub max_prims: i64,
    pub vertex_bytes: i64,
    pub max_groups: i64,
    pub idx_region: i64,
    pub layout: HashMap<i64, i64>,
}

impl Meta {
    /// The .meta10 file the proxy reads.
    pub fn file(&self) -> String {
        format!("{} {} {} {} {}\n", self.max_verts, self.max_prims, self.vertex_bytes, self.max_groups, self.idx_region)
    }
}

fn entry_fn_name(eitems: &[String]) -> String {
    re!(r"@([\w.$]+)").captures(&eitems[0]).unwrap()[1].to_string()
}

/// Mesh shader -> compute shader. index_only (ABI v7 VS mode): store no vertex outputs, only indices + draw
/// arguments; the vertices are computed by the mesh shader itself running as the vertex shader.
pub fn convert_ms(ms_ll: &str, ps_inputs: Option<&[SigElem]>, index_only: bool) -> R<(String, Meta, Vec<SigElem>)> {
    let mut m = Module::new(ms_ll);
    let (kind, smaj, smin) = shader_kind(&m);
    if kind != "ms" {
        bail!("not a mesh shader ({kind})");
    }
    if (smaj, smin) < (6, 6) {
        bail!("mesh shaders below SM 6.6 not supported yet");
    }
    for bad in ["getMeshPayload", "storePrimitiveOutput"] {
        if ms_ll.contains(&format!("@dx.op.{bad}")) {
            bail!("unsupported op {bad}");
        }
    }

    let (eid, mut eitems, sig) = entry_info(&m);
    let outputs = parse_sig_elements(&m, if sig[1] != "null" { md_ref(&sig[1]) } else { None });
    if outputs.is_empty() {
        bail!("no vertex outputs");
    }
    let (layout, vertex_bytes) = if index_only { (HashMap::new(), 0) } else { plan_layout(&outputs, ps_inputs) };

    let props = m.items_of(&eitems[4]);
    let (mut ms_state, mut flags, mut other_props) = (None, 0i64, vec![]);
    for pair in props.chunks(2) {
        let (tag, val) = (&pair[0], &pair[1]);
        match int_val(tag) {
            9 => ms_state = Some(m.items_of(val)), // mesh state: {numthreads, maxVerts, maxPrims, topology, payload}
            0 => flags = int_val(val),             // shader flags
            _ => other_props.extend([tag.clone(), val.clone()]),
        }
    }
    let Some(ms_state) = ms_state else { bail!("no mesh shader state") };
    // Compute: shader flags (+ raw/structured buffers for the scratch UAV), numthreads from the MS state.
    let mut new_props = vec!["i32 0".to_string(), format!("i64 {}", flags | 0x10), "i32 4".into(), ms_state[0].clone()];
    new_props.extend(other_props);
    let (max_verts, max_prims) = (int_val(&ms_state[1]), int_val(&ms_state[2]));
    if int_val(&ms_state[3]) != 2 {
        bail!("only triangle topology supported");
    }
    let tdims: Vec<i64> = m.items_of(&ms_state[0]).iter().map(|x| int_val(x)).collect();
    let nthreads = tdims[0] * tdims[1] * tdims[2];
    let idx_bytes = max_prims * 12;
    let vtx_bytes = max_verts * vertex_bytes;
    let mut max_groups = SCRATCH_CAP / (idx_bytes + vtx_bytes);
    if let Some(cap) = std::env::var("MESHEMU_TEST_MAX_GROUPS").ok().filter(|v| !v.is_empty()) {
        max_groups = max_groups.min(cap.parse().unwrap());
    }
    let idx_region = (max_groups * idx_bytes + 255) & !255;
    while idx_region + max_groups * vtx_bytes > SCRATCH_CAP {
        max_groups -= 1;
    }

    // Metadata: shader model, entry (no signatures, no MS state), resources (+UAV, +CBV).
    let sm_id = md_ref(&m.named_md("dx.shaderModel").unwrap()).unwrap();
    m.set_md(sm_id, &format!("!{{!\"cs\", i32 {smaj}, i32 {smin}}}"))?;
    let props_id = m.add_md(&format!("!{{{}}}", new_props.join(", ")));

    ensure_type(&mut m, "%struct.RWByteAddressBuffer", "{ i32 }");
    ensure_type(&mut m, "%struct.ByteAddressBuffer", "{ i32 }");
    ensure_type(&mut m, "%dx.types.ResRet.i32", "{ i32, i32, i32, i32, i32 }");

    let res_ref = match md_ref(&eitems[3]) {
        Some(r) => r,
        None => {
            let r = m.add_md("!{null, null, null, null}");
            m.lines.push(format!("!dx.resources = !{{!{r}}}"));
            r
        }
    };
    let mut res = md_items(&m.md[&res_ref]).unwrap();

    let append_res = |m: &mut Module, res: &mut Vec<String>, slot: usize, entry: &dyn Fn(usize) -> String| {
        let mut lst = list_of(m, &res[slot]);
        let nid = m.add_md(&entry(lst.len()));
        lst.push(format!("!{nid}"));
        res[slot] = format!("!{}", m.add_md(&format!("!{{{}}}", lst.join(", "))));
    };
    append_res(&mut m, &mut res, 1, &|id| format!("!{{i32 {id}, %struct.RWByteAddressBuffer* undef, !\"\", i32 {EMU_SPACE}, \
                                                    i32 0, i32 1, i32 11, i1 false, i1 false, i1 false, null}}"));
    append_res(&mut m, &mut res, 0, &|id| format!("!{{i32 {id}, %struct.ByteAddressBuffer* undef, !\"\", i32 {EMU_SPACE}, \
                                                    i32 1, i32 1, i32 11, i32 0, null}}"));
    let offset_lines = add_group_offset(&mut m, &mut res);
    m.set_md(res_ref, &format!("!{{{}}}", res.join(", ")))?;
    eitems[2] = "null".into();
    eitems[3] = format!("!{res_ref}");
    eitems[4] = format!("!{props_id}");
    m.set_md(eid, &format!("!{{{}}}", eitems.join(", ")))?;
    m.lines.retain(|ln| !ln.starts_with("!dx.viewIdState"));

    // Unused primitive slots must hold degenerate triangles (see convert.py).
    let entry_fn = entry_fn_name(&eitems);
    let define = format!("define void @{entry_fn}()");
    let start = m.lines.iter().position(|ln| ln.starts_with(&define)).unwrap();
    let end = (start..m.lines.len()).find(|&k| m.lines[k].starts_with('}')).unwrap();
    let tail_fill = call_post_dominates(&m.lines[start + 1..end], re!(r"@dx\.op\.setMeshOutputCounts\("));

    // Declarations.
    let nounwind = attr_group(&mut m, "nounwind");
    let readnone = attr_group(&mut m, "nounwind readnone");
    let readonly = attr_group(&mut m, "nounwind readonly");
    ensure_decl(&mut m, "dx.op.rawBufferStore.i32",
                format!("declare void @dx.op.rawBufferStore.i32(i32, %dx.types.Handle, i32, i32, i32, i32, i32, i32, i8, i32) #{nounwind}"));
    ensure_decl(&mut m, "dx.op.rawBufferStore.f32",
                format!("declare void @dx.op.rawBufferStore.f32(i32, %dx.types.Handle, i32, i32, float, float, float, float, i8, i32) #{nounwind}"));
    ensure_decl(&mut m, "dx.op.rawBufferLoad.i32",
                format!("declare %dx.types.ResRet.i32 @dx.op.rawBufferLoad.i32(i32, %dx.types.Handle, i32, i32, i8, i32) #{readonly}"));
    ensure_decl(&mut m, "dx.op.groupId.i32", format!("declare i32 @dx.op.groupId.i32(i32, i32) #{readnone}"));
    ensure_decl(&mut m, "dx.op.flattenedThreadIdInGroup.i32",
                format!("declare i32 @dx.op.flattenedThreadIdInGroup.i32(i32) #{readnone}"));
    if !tail_fill {
        let nodup = attr_group(&mut m, "noduplicate nounwind");
        ensure_decl(&mut m, "dx.op.barrier", format!("declare void @dx.op.barrier(i32, i32) #{nodup}"));
    }
    ensure_decl(&mut m, "dx.op.createHandleFromBinding",
                format!("declare %dx.types.Handle @dx.op.createHandleFromBinding(i32, %dx.types.ResBind, i32, i1) #{readnone}"));
    ensure_decl(&mut m, "dx.op.annotateHandle",
                format!("declare %dx.types.Handle @dx.op.annotateHandle(i32, %dx.types.Handle, %dx.types.ResourceProperties) #{readnone}"));
    ensure_type(&mut m, "%dx.types.ResBind", "{ i32, i32, i32, i8 }");
    ensure_type(&mut m, "%dx.types.ResourceProperties", "{ i32, i32 }");
    m.lines.retain(|ln| !re!(r"^declare .*@dx\.op\.(setMeshOutputCounts|emitIndices|storeVertexOutput)").is_match(ln));

    let by_id: HashMap<i64, &SigElem> = outputs.iter().map(|e| (e.id, e)).collect();
    let mut out: Vec<String> = Vec::new();
    let mut counter = 0;
    let mut tmp = || {
        counter += 1;
        format!("%emu.t{counter}")
    };

    /// Emit base + const + sum(dyn) and return the value name.
    fn addr_expr(lines: &mut Vec<String>, tmp: &mut dyn FnMut() -> String, base: &str, parts_const: i64,
                 parts_dyn: &[String]) -> String {
        let mut cur = base.to_string();
        for d in parts_dyn {
            let t = tmp();
            lines.push(format!("  {t} = add i32 {cur}, {d}"));
            cur = t;
        }
        if parts_const != 0 {
            let t = tmp();
            lines.push(format!("  {t} = add i32 {cur}, {parts_const}"));
            cur = t;
        }
        cur
    }

    let fill_steps = (max_prims + nthreads - 1) / nthreads;

    // Store a degenerate triangle into every primitive slot p of this group with lo <= p < maxPrims.
    let degenerate_fill = |tag: &str, lo: Option<&str>| -> Vec<String> {
        let mut lines = vec![];
        for j in 0..fill_steps {
            let p = format!("%emu.{tag}p{j}");
            let cond = format!("%emu.{tag}in{j}");
            lines.push(format!("  {p} = add i32 %emu.tid, {}", j * nthreads));
            lines.push(format!("  {cond} = icmp ult i32 {p}, {max_prims}"));
            if let Some(lo) = lo {
                lines.extend([
                    format!("  %emu.{tag}ge{j} = icmp uge i32 {p}, {lo}"),
                    format!("  %emu.{tag}k{j} = and i1 {cond}, %emu.{tag}ge{j}"),
                    format!("  br i1 %emu.{tag}k{j}, label %emu.{tag}s{j}, label %emu.{tag}n{j}"),
                    format!("emu.{tag}s{j}:"),
                    format!("  %emu.{tag}a{j}x = mul i32 {p}, 12"),
                    format!("  %emu.{tag}a{j} = add i32 %emu.ib, %emu.{tag}a{j}x"),
                ]);
            } else {
                lines.extend([
                    format!("  %emu.{tag}a{j}x = mul i32 {p}, 12"),
                    format!("  %emu.{tag}a{j}y = add i32 %emu.ib, %emu.{tag}a{j}x"),
                    format!("  %emu.{tag}a{j} = select i1 {cond}, i32 %emu.{tag}a{j}y, i32 {TRASH}"),
                ]);
            }
            lines.push(format!("  call void @dx.op.rawBufferStore.i32(i32 140, %dx.types.Handle %emu.uav, i32 %emu.{tag}a{j}, \
                                i32 undef, i32 %emu.gv, i32 %emu.gv, i32 %emu.gv, i32 undef, i8 7, i32 4)"));
            if lo.is_some() {
                lines.push(format!("  br label %emu.{tag}n{j}"));
                lines.push(format!("emu.{tag}n{j}:"));
            }
        }
        lines
    };

    // Vertex output stores of one basic block are collected per (element, row, vertex), in first-seen order,
    // and emitted as vector stores (one per run of consecutive components) before the next other instruction.
    type Pending = Vec<((i64, String, String), std::collections::BTreeMap<i64, (String, String)>)>;
    let mut pending: Pending = vec![];

    let flush_stores = |out: &mut Vec<String>, tmp: &mut dyn FnMut() -> String, pending: &mut Pending| -> R<()> {
        for ((sig_id, row, vi), comps) in pending.drain(..) {
            let rb = row_bytes(by_id[&sig_id]);
            let t1 = tmp();
            out.push(format!("  {t1} = mul i32 {vi}, {vertex_bytes}"));
            let (mut dyn_, mut cnst, mut row_align) = (vec![t1], layout[&sig_id], vertex_bytes);
            if re!(r"^-?\d+$").is_match(&row) {
                cnst += row.parse::<i64>().unwrap() * rb;
            } else {
                let t2 = tmp();
                out.push(format!("  {t2} = mul i32 {row}, {rb}"));
                dyn_.push(t2);
                row_align = gcd(vertex_bytes, rb);
            }
            let mut runs: Vec<Vec<i64>> = vec![];
            for &c in comps.keys() {
                match runs.last_mut() {
                    Some(r) if *r.last().unwrap() == c - 1 => r.push(c),
                    _ => runs.push(vec![c]),
                }
            }
            for run in runs {
                let (mut vals, mut st) = (vec![], "");
                for c in &run {
                    let (ty, val) = &comps[c];
                    let sv = match ty.as_str() {
                        "f32" => { st = "f32"; val.clone() }
                        "i32" => { st = "i32"; val.clone() }
                        "f16" => {
                            let sv = tmp();
                            out.push(format!("  {sv} = fpext half {val} to float"));
                            st = "f32";
                            sv
                        }
                        "i16" => {
                            let sv = tmp();
                            out.push(format!("  {sv} = sext i16 {val} to i32"));
                            st = "i32";
                            sv
                        }
                        _ => bail!("storeVertexOutput.{ty} unsupported"),
                    };
                    vals.push(sv);
                }
                let vt = if st == "f32" { "float" } else { "i32" };
                let a = addr_expr(out, tmp, "%emu.vb", cnst + run[0] * 4, &dyn_);
                let n = vals.len();
                vals.extend(std::iter::repeat_n("undef".to_string(), 4 - n));
                let ops = vals.iter().map(|v| format!("{vt} {v}")).collect::<Vec<_>>().join(", ");
                let al = alignment(cnst + run[0] * 4, row_align);
                out.push(format!("  call void @dx.op.rawBufferStore.{st}(i32 140, %dx.types.Handle %emu.uav, i32 {a}, \
                                  i32 undef, {ops}, i8 {}, i32 {al})", (1 << run.len()) - 1));
            }
        }
        Ok(())
    };

    let mut in_main = false;
    let mut cur_block = "%emu.cont".to_string(); // the original entry block %0 is emitted as %emu.cont
    let mut split_block: Option<String> = None;
    let lines = std::mem::take(&mut m.lines);
    for ln in &lines {
        if ln.starts_with(&define) {
            in_main = true;
            out.push(ln.clone());
            out.extend([
                format!("  %emu.hu = call %dx.types.Handle @dx.op.createHandleFromBinding(i32 217, %dx.types.ResBind \
                         {{ i32 0, i32 0, i32 {EMU_SPACE}, i8 1 }}, i32 0, i1 false)"),
                "  %emu.uav = call %dx.types.Handle @dx.op.annotateHandle(i32 216, %dx.types.Handle %emu.hu, \
                 %dx.types.ResourceProperties { i32 4107, i32 0 })".into(),
                format!("  %emu.ha = call %dx.types.Handle @dx.op.createHandleFromBinding(i32 217, %dx.types.ResBind \
                         {{ i32 1, i32 1, i32 {EMU_SPACE}, i8 0 }}, i32 1, i1 false)"),
                "  %emu.args = call %dx.types.Handle @dx.op.annotateHandle(i32 216, %dx.types.Handle %emu.ha, \
                 %dx.types.ResourceProperties { i32 11, i32 0 })".into(),
                "  %emu.d = call %dx.types.ResRet.i32 @dx.op.rawBufferLoad.i32(i32 139, %dx.types.Handle %emu.args, \
                 i32 0, i32 undef, i8 7, i32 4)".into(),
                "  %emu.dimx = extractvalue %dx.types.ResRet.i32 %emu.d, 0".into(),
                "  %emu.dimy = extractvalue %dx.types.ResRet.i32 %emu.d, 1".into(),
                "  %emu.dimz = extractvalue %dx.types.ResRet.i32 %emu.d, 2".into(),
                "  %emu.gx = call i32 @dx.op.groupId.i32(i32 94, i32 0)".into(),
                "  %emu.gy = call i32 @dx.op.groupId.i32(i32 94, i32 1)".into(),
                "  %emu.gz = call i32 @dx.op.groupId.i32(i32 94, i32 2)".into(),
                "  %emu.l0 = mul i32 %emu.gz, %emu.dimy".into(),
                "  %emu.l1 = add i32 %emu.l0, %emu.gy".into(),
                "  %emu.l2 = mul i32 %emu.l1, %emu.dimx".into(),
                "  %emu.gr = add i32 %emu.l2, %emu.gx".into(),
            ]);
            // Scratch addressing below stays chunk- or window-local; the game's own group/dispatch thread ids get
            // the chunk's offset (see add_group_offset).
            out.extend(offset_lines.iter().cloned());
            out.extend([
                "  %emu.g = sub i32 %emu.gr, %emu.base".into(),
                format!("  %emu.ok = icmp ult i32 %emu.g, {max_groups}"),
                format!("  %emu.ib0 = mul i32 %emu.g, {idx_bytes}"),
                format!("  %emu.ib = select i1 %emu.ok, i32 %emu.ib0, i32 {TRASH}"),
                format!("  %emu.vb0 = mul i32 %emu.g, {vtx_bytes}"),
                format!("  %emu.vb1 = add i32 %emu.vb0, {idx_region}"),
                format!("  %emu.vb = select i1 %emu.ok, i32 %emu.vb1, i32 {TRASH}"),
                format!("  %emu.gv = mul i32 %emu.g, {max_verts}"),
                "  %emu.tid = call i32 @dx.op.flattenedThreadIdInGroup.i32(i32 96)".into(),
            ]);
            for (a, n) in "xyz".chars().zip(&tdims) {
                out.push(format!("  %emu.t{a} = mul i32 %emu.o{a}, {n}"));
            }
            if !tail_fill {
                // Fallback: pre-fill every primitive slot with a degenerate triangle, then a group barrier.
                out.extend(degenerate_fill("pf", None));
                out.push("  call void @dx.op.barrier(i32 80, i32 3)".into());
            }
            // Group 0 thread 0 writes the DrawIndexed arguments for the whole draw, or for the window. Groups that are
            // not in it (or past what scratch holds) end there.
            out.extend([
                "  %emu.w0 = or i32 %emu.gr, %emu.tid".into(),
                "  %emu.w = icmp eq i32 %emu.w0, 0".into(),
                "  br i1 %emu.w, label %emu.wr, label %emu.go".into(),
                "emu.wr:".into(),
                "  %emu.n0 = mul i32 %emu.dimx, %emu.dimy".into(),
                "  %emu.na = mul i32 %emu.n0, %emu.dimz".into(),
                "  %emu.nb = sub i32 %emu.na, %emu.base".into(),
                "  %emu.nc = icmp ugt i32 %emu.na, %emu.base".into(),
                "  %emu.n1 = select i1 %emu.nc, i32 %emu.nb, i32 0".into(),
                format!("  %emu.n2 = icmp ult i32 %emu.n1, {max_groups}"),
                format!("  %emu.n3 = select i1 %emu.n2, i32 %emu.n1, i32 {max_groups}"),
                format!("  %emu.ic = mul i32 %emu.n3, {}", max_prims * 3),
                format!("  call void @dx.op.rawBufferStore.i32(i32 140, %dx.types.Handle %emu.uav, i32 {DRAW_ARGS}, i32 undef, \
                         i32 %emu.ic, i32 1, i32 0, i32 0, i8 15, i32 4)"),
                format!("  call void @dx.op.rawBufferStore.i32(i32 140, %dx.types.Handle %emu.uav, i32 {}, \
                         i32 undef, i32 0, i32 undef, i32 undef, i32 undef, i8 1, i32 4)", DRAW_ARGS + 16),
                "  br label %emu.go".into(),
                "emu.go:".into(),
                "  br i1 %emu.ok, label %emu.cont, label %emu.out".into(),
                "emu.out:".into(),
                "  ret void".into(),
                "emu.cont:".into(),
            ]);
            continue;
        }
        if in_main && ln.starts_with('}') {
            flush_stores(&mut out, &mut tmp, &mut pending)?;
            in_main = false;
        }
        if !in_main {
            out.push(ln.clone());
            continue;
        }
        if let Some(l) = label_of(ln) {
            cur_block = l;
        }
        let mut ln = ln.clone();
        if ln.contains(" = phi ") {
            // The original entry block (implicitly %0) is now %emu.cont.
            ln = re!(r"(\[ [^\[\]]+, )%0 \]").replace_all(&ln, "${1}%emu.cont ]").into_owned();
        }

        let code = if ln.contains("@dx.op.") { ln.split(';').next().unwrap().trim_end().to_string() } else { ln.clone() };
        if let Some(c) = re!(r"^\s*(%[\w.]+) = call i32 @dx\.op\.(groupId|threadId)\.i32\(i32 (?:94|93), i32 ([012])\)$")
            .captures(&code)
        {
            let (lhs, op, comp) = (&c[1], &c[2], c[3].parse::<usize>().unwrap());
            let (raw, a) = (tmp(), &"xyz"[comp..comp + 1]);
            out.push(format!("  {raw} = call i32 @dx.op.{op}.i32(i32 {}, i32 {comp})", if op == "groupId" { 94 } else { 93 }));
            out.push(format!("  {lhs} = add i32 {raw}, %emu.{}{a}", if op == "groupId" { "o" } else { "t" }));
            continue;
        }
        if let Some(c) = re!(r"^\s*call void @dx\.op\.storeVertexOutput\.(\w+)\(i32 171, i32 (\d+), i32 ([^,]+), i8 (\d+), (\w+) ([^,]+), i32 ([^)]+)\)$")
            .captures(&code)
        {
            let sig_id: i64 = c[2].parse().unwrap();
            if layout.contains_key(&sig_id) {
                // else never read by the paired PS: drop the store (and its math)
                let key = (sig_id, c[3].to_string(), c[7].to_string());
                let col: i64 = c[4].parse().unwrap();
                let v = (c[1].to_string(), c[6].to_string());
                match pending.iter_mut().find(|(k, _)| *k == key) {
                    Some((_, comps)) => { comps.insert(col, v); }
                    None => pending.push((key, std::collections::BTreeMap::from([(col, v)]))),
                }
            }
            continue;
        }
        flush_stores(&mut out, &mut tmp, &mut pending)?;
        if let Some(c) = re!(r"^\s*call void @dx\.op\.setMeshOutputCounts\(i32 168, i32 ([^,]+), i32 ([^)]+)\)$").captures(&code) {
            // Counts are implied by the degenerate slots: fill [numPrims, maxPrims) here (see tail_fill).
            if tail_fill {
                out.extend(degenerate_fill("tf", Some(&c[2])));
                split_block = Some(cur_block.clone()); // its terminator now sits in %emu.tfn<last>
            }
            continue;
        }
        if let Some(c) = re!(r"^\s*call void @dx\.op\.emitIndices\(i32 169, i32 ([^,]+), i32 ([^,]+), i32 ([^,]+), i32 ([^)]+)\)$")
            .captures(&code)
        {
            let t = tmp();
            out.push(format!("  {t} = mul i32 {}, 12", &c[1]));
            let a = addr_expr(&mut out, &mut tmp, "%emu.ib", 0, &[t]);
            let mut gvs = vec![];
            for v in [&c[2], &c[3], &c[4]] {
                let g = tmp();
                out.push(format!("  {g} = add i32 {v}, %emu.gv"));
                gvs.push(g);
            }
            out.push(format!("  call void @dx.op.rawBufferStore.i32(i32 140, %dx.types.Handle %emu.uav, i32 {a}, i32 undef, \
                              i32 {}, i32 {}, i32 {}, i32 undef, i8 7, i32 4)", gvs[0], gvs[1], gvs[2]));
            continue;
        }
        if re!(r"@dx\.op\.(setMeshOutputCounts|emitIndices|storeVertexOutput)").is_match(&code) {
            bail!("unhandled mesh op form: {}", code.trim());
        }
        out.push(ln);
    }

    if let Some(split) = split_block {
        // Successors of the split block name it as a phi predecessor; the edge now comes from the last
        // continuation block.
        let cont = format!("%emu.tfn{}", fill_steps - 1);
        let re = Regex::new(&format!(r"(\[ [^\[\]]+, ){} \]", regex::escape(&split))).unwrap();
        for ln in out.iter_mut() {
            if ln.contains(" = phi ") {
                *ln = re.replace_all(ln, format!("${{1}}{cont} ]").as_str()).into_owned();
            }
        }
    }
    m.lines = drop_unused_decls(out);
    let meta = Meta { max_verts, max_prims, vertex_bytes, max_groups, idx_region, layout };
    Ok((m.text(), meta, outputs))
}

// ------------------------------------------------------------------------------------------------
// Exact multiply-adds
// ------------------------------------------------------------------------------------------------

/// Every `FMad` of `ll` as a multiply and an add with no fast-math flags, which a driver may not fuse.
///
/// A driver decides for each FMad, shader by shader, whether it fuses the two (one rounding) or not
/// (two): the same mesh shader as a corner vertex shader, as a VS mode vertex shader and as a compute
/// shader then gives positions that differ in the last bit, and a pass that tests depth against what
/// another one wrote (the title's depth pass, then its colour pass with "greater or equal") fails where
/// the two went through different conversions. Run 2026-11-29 on a GTX 1070: walls and faces black with
/// the depth pass drawn as corners and the colour pass through compute. With this every conversion
/// rounds alike, whatever the driver would have chosen.
pub fn unfuse_mad(ll: &str) -> String {
    let re = re!(r"^(\s*)%([\w.$]+) = call (float|half|double) @dx\.op\.tertiary\.f(?:16|32|64)\(i32 46, (?:float|half|double) ([^,]+), (?:float|half|double) ([^,]+), (?:float|half|double) ([^)]+)\)");
    let mut out = String::with_capacity(ll.len() + ll.len() / 16);
    for ln in ll.lines() {
        match re.captures(ln) {
            Some(c) => {
                let (pad, name, ty) = (&c[1], &c[2], &c[3]);
                out.push_str(&format!("{pad}%um.{name} = fmul {ty} {}, {}\n", c[4].trim(), c[5].trim()));
                out.push_str(&format!("{pad}%{name} = fadd {ty} %um.{name}, {}\n", c[6].trim()));
            }
            None => {
                out.push_str(ln);
                out.push('\n');
            }
        }
    }
    out
}

// ------------------------------------------------------------------------------------------------
// Mesh shader -> vertex shader (ABI v7 VS mode)
// ------------------------------------------------------------------------------------------------

const THREAD_ID_OPS: &str = r"@dx\.op\.(threadIdInGroup|flattenedThreadIdInGroup|groupId|threadId)\.i32";

fn ms_state_of(m: &Module, eitems: &[String]) -> R<Vec<String>> {
    let props = m.items_of(&eitems[4]);
    props.chunks(2).find(|p| int_val(&p[0]) == 9).map(|p| m.items_of(&p[1]))
        .ok_or_else(|| ConvertError("no mesh shader state".into()))
}

/// The operands of `waveReadLaneFirst.i32` calls that the threads of one group may hold differently; empty
/// when every such wave read is of a value all threads compute alike.
///
/// VIctory translates the console's scalar registers with WaveReadLaneFirst, so every mesh shader of the
/// title has a few, and none has another wave op, a barrier or groupshared memory. A read of a value
/// that no thread computes differently is that value, and the mesh shader can still run one vertex per
/// invocation (VS mode). Divergent here: a value that depends on the thread id through its operands, or a
/// phi whose incoming edge a branch on such a value picks (any conditional branch between the phi's
/// immediate dominator and its block). The result of a wave read counts as uniform whatever it reads.
pub fn divergent_wave_reads(ms_ll: &str) -> Vec<String> {
    // The entry function's body.
    let mut body: Vec<&str> = vec![];
    let mut inside = false;
    for ln in ms_ll.split('\n') {
        if ln.starts_with("define ") {
            inside = true;
            continue;
        }
        if inside && ln.starts_with('}') {
            break;
        }
        if inside {
            body.push(ln);
        }
    }

    // Blocks (the entry is %0), their successors and branch conditions, and every value's definition.
    let mut index: HashMap<String, usize> = HashMap::from([("%0".to_string(), 0)]);
    let mut succ_names: Vec<Vec<String>> = vec![vec![]];
    let mut cond: Vec<Option<String>> = vec![None];
    let mut defs: Vec<(String, String, usize)> = vec![]; // name, right-hand side, block
    let (mut cur, mut in_switch) = (0usize, false);
    for ln in &body {
        if let Some(l) = label_of(ln) {
            cur = succ_names.len();
            index.insert(l, cur);
            succ_names.push(vec![]);
            cond.push(None);
            in_switch = false;
            continue;
        }
        let s = ln.split(';').next().unwrap_or("").trim();
        if s.is_empty() {
            continue;
        }
        if in_switch {
            succ_names[cur].extend(re!(r"label (%[\w.$]+)").captures_iter(s).map(|c| c[1].to_string()));
            in_switch = !s.starts_with(']');
            continue;
        }
        if let Some(c) = re!(r"^(%[\w.$]+) = (.*)$").captures(s) {
            defs.push((c[1].to_string(), c[2].to_string(), cur));
        } else if let Some(c) = re!(r"^br i1 ([^,]+), label (%[\w.$]+), label (%[\w.$]+)").captures(s) {
            cond[cur] = Some(c[1].trim().to_string());
            succ_names[cur] = vec![c[2].to_string(), c[3].to_string()];
        } else if let Some(c) = re!(r"^br label (%[\w.$]+)").captures(s) {
            succ_names[cur] = vec![c[1].to_string()];
        } else if let Some(c) = re!(r"^switch \w+ ([^,]+), label (%[\w.$]+)").captures(s) {
            cond[cur] = Some(c[1].trim().to_string());
            succ_names[cur] = re!(r"label (%[\w.$]+)").captures_iter(s).map(|c| c[1].to_string()).collect();
            in_switch = !s.contains(']');
        }
    }
    let n = succ_names.len();
    let succ: Vec<Vec<usize>> =
        succ_names.iter().map(|v| v.iter().filter_map(|b| index.get(b).copied()).collect()).collect();
    let mut preds: Vec<Vec<usize>> = vec![vec![]; n];
    for (b, ss) in succ.iter().enumerate() {
        for &s in ss {
            preds[s].push(b);
        }
    }

    // Immediate dominators (Cooper, Harvey, Kennedy: "A Simple, Fast Dominance Algorithm").
    let mut post = vec![];
    let mut seen = vec![false; n];
    let mut stack = vec![(0usize, 0usize)];
    seen[0] = true;
    while let Some((b, i)) = stack.pop() {
        if i < succ[b].len() {
            stack.push((b, i + 1));
            let s = succ[b][i];
            if !seen[s] {
                seen[s] = true;
                stack.push((s, 0));
            }
        } else {
            post.push(b);
        }
    }
    let rpo: Vec<usize> = post.iter().rev().copied().collect();
    let mut order = vec![usize::MAX; n];
    for (k, &b) in rpo.iter().enumerate() {
        order[b] = k;
    }
    let none = usize::MAX;
    let mut idom = vec![none; n];
    idom[0] = 0;
    let intersect = |idom: &[usize], mut a: usize, mut b: usize| {
        while a != b {
            while order[a] > order[b] {
                a = idom[a];
            }
            while order[b] > order[a] {
                b = idom[b];
            }
        }
        a
    };
    let mut changed = true;
    while changed {
        changed = false;
        for &b in rpo.iter().skip(1) {
            let mut new = none;
            for &p in &preds[b] {
                if idom[p] != none {
                    new = if new == none { p } else { intersect(&idom, p, new) };
                }
            }
            if new != none && idom[b] != new {
                idom[b] = new;
                changed = true;
            }
        }
    }
    // The blocks on paths from d to p, p left out.
    let region = |d: usize, p: usize| -> Vec<usize> {
        let mut fwd = vec![false; n];
        let mut todo = vec![d];
        while let Some(x) = todo.pop() {
            if x != p && !fwd[x] {
                fwd[x] = true;
                todo.extend(&succ[x]);
            }
        }
        let mut bwd = vec![false; n];
        let mut todo = preds[p].clone();
        while let Some(x) = todo.pop() {
            if !bwd[x] {
                bwd[x] = true;
                if x != d {
                    todo.extend(&preds[x]);
                }
            }
        }
        (0..n).filter(|&x| fwd[x] && bwd[x]).collect()
    };

    // Divergence, to a fixed point.
    let def_ix: HashMap<&str, usize> = defs.iter().enumerate().map(|(i, d)| (d.0.as_str(), i)).collect();
    let operands: Vec<Vec<usize>> = defs.iter()
        .map(|(_, rhs, _)| re!(r"%[\w.$]+").find_iter(rhs).filter_map(|m| def_ix.get(m.as_str()).copied()).collect())
        .collect();
    let tid = re!(r"@dx\.op\.(threadIdInGroup|flattenedThreadIdInGroup|threadId|waveGetLaneIndex)\b");
    let mut div: Vec<bool> = defs.iter().map(|(_, rhs, _)| tid.is_match(rhs)).collect();
    let control: Vec<Vec<usize>> = defs.iter()
        .map(|(_, rhs, b)| {
            let d = idom[*b];
            if !rhs.starts_with("phi ") || d == none || d == *b {
                return vec![];
            }
            region(d, *b).into_iter()
                .filter_map(|x| cond[x].as_deref().and_then(|c| def_ix.get(c).copied()))
                .collect()
        })
        .collect();
    let read = |rhs: &str| rhs.contains("@dx.op.waveReadLaneFirst");
    let mut changed = true;
    while changed {
        changed = false;
        for i in 0..defs.len() {
            if !div[i] && !read(&defs[i].1)
                && (operands[i].iter().any(|&o| div[o]) || control[i].iter().any(|&c| div[c]))
            {
                div[i] = true;
                changed = true;
            }
        }
    }
    defs.iter()
        .filter_map(|(_, rhs, _)| re!(r"waveReadLaneFirst\.i32\(i32 118, i32 (%[\w.$]+)\)").captures(rhs))
        .map(|c| c[1].to_string())
        .filter(|o| def_ix.get(o.as_str()).is_some_and(|&i| div[i]))
        .collect()
}

/// The mesh shader for a thread that is alone in its wave, if all its threads do together is ask whether they are
/// in the same cell. None: it holds nothing of the kind, or something else.
///
/// 38 of this title's mesh shaders walk a list that belongs to the cell a vertex lies in. They ask whether any
/// thread is in another cell than the first one's (`any(cell != first(cell))`). If none is, all walk that one list;
/// if not, each walks its own, in step (the lowest index left of any thread first: a wave minimum). HLSL leaves the
/// width of a wave open and both ways give a thread the same sum, so the two-step route is not needed for them: a
/// vertex shader's thread agrees with itself, and walks its own cell's list.
pub fn lone_thread(ms_ll: &str) -> Option<String> {
    let read = re!(r"^\s*(%[\w.$-]+) = call i32 @dx\.op\.waveReadLaneFirst\.i32\(i32 118, i32 (%[\w.$-]+)\)");
    let any = re!(r"^\s*(%[\w.$-]+) = call i1 @dx\.op\.waveAnyTrue\(i32 113, i1 (%[\w.$-]+)\)");
    let least = re!(r"^\s*(%[\w.$-]+) = call i32 @dx\.op\.waveActiveOp\.i32\(i32 119, i32 (%[\w.$-]+), i8 2, i8 1\)");
    let (mut first, mut equal, mut not) = (HashMap::new(), HashMap::new(), HashMap::new());
    for ln in ms_ll.split('\n') {
        if let Some(c) = read.captures(ln) {
            first.insert(c[1].to_string(), c[2].to_string());
        } else if let Some(c) = re!(r"^\s*(%[\w.$-]+) = icmp eq i32 (%[\w.$-]+), (%[\w.$-]+)\s*$").captures(ln) {
            equal.insert(c[1].to_string(), (c[2].to_string(), c[3].to_string()));
        } else if let Some(c) = re!(r"^\s*(%[\w.$-]+) = xor i1 (%[\w.$-]+), true\s*$").captures(ln) {
            not.insert(c[1].to_string(), c[2].to_string());
        }
    }
    let mut own: HashSet<String> = HashSet::new(); // the reads of the first thread's cell
    let mut out = Vec::new();
    for ln in ms_ll.split('\n') {
        if let Some(c) = any.captures(ln) {
            let (x, y) = equal.get(not.get(&c[2])?)?;
            let cell = if first.get(x) == Some(y) { x } else if first.get(y) == Some(x) { y } else { return None };
            own.insert(cell.clone());
            out.push(format!("  {} = or i1 {}, false", &c[1], &c[2]));
        } else if let Some(c) = least.captures(ln) {
            out.push(format!("  {} = add i32 {}, 0", &c[1], &c[2]));
        } else {
            out.push(ln.to_string());
        }
    }
    if own.is_empty() {
        return None;
    }
    for ln in out.iter_mut() {
        if let Some(c) = read.captures(ln).filter(|c| own.contains(&c[1])) {
            *ln = format!("  {} = add i32 {}, 0", &c[1], &c[2]);
        }
    }
    let out = drop_unused_decls(out);
    // Another wave operation needs the others after all.
    let other = re!(r"@dx\.op\.(wave\w+)");
    let left = out.iter().any(|ln| other.captures_iter(ln).any(|c| &c[1] != "waveReadLaneFirst"));
    (!left).then(|| out.join("\n"))
}

/// None if the mesh shader can run as a vertex shader, else the reason it cannot (see convert.py).
pub fn vs_mode_blocker(ms_ll: &str) -> R<Option<String>> {
    let m = Module::new(ms_ll);
    let (_, eitems, sig) = entry_info(&m);
    let ms_state = ms_state_of(&m, &eitems)?;
    let dims: Vec<i64> = m.items_of(&ms_state[0]).iter().map(|x| int_val(x)).collect();
    if dims[1] != 1 || dims[2] != 1 {
        return Ok(Some(format!("numthreads {dims:?}")));
    }
    if sig.len() > 2 && sig[2] != "null" {
        return Ok(Some("per-primitive outputs".into()));
    }
    if ms_ll.contains("addrspace(3)") {
        return Ok(Some("groupshared memory".into()));
    }
    if re!(r"call [^@]*@dx\.op\.(barrier|quad\w*)\.?").is_match(ms_ll) {
        return Ok(Some("barrier or wave/quad op".into()));
    }
    // Wave reads of values every thread computes alike are those values (convert_ms_to_vs writes them so);
    // any other wave op needs the threads of the group together.
    if re!(r"call [^@]*@dx\.op\.(wave\w*)(?:\.(\w+))?\(").captures_iter(ms_ll)
        .any(|c| &c[1] != "waveReadLaneFirst" || c.get(2).map(|t| t.as_str()) != Some("i32"))
    {
        return Ok(Some("barrier or wave/quad op".into()));
    }
    // MESHEMU_WAVE_READS=all (meshemu\wave-reads-all.txt): those of values the analysis cannot show to be
    // uniform are taken as the values too. The console's compiler reads a lane only of values it treats as
    // uniform (proven, assumed for a resource index HLSL leaves unmarked, or a waterfall loop, where the
    // value itself is right), so this is wrong only for a deliberate broadcast in the game's source.
    let divergent = divergent_wave_reads(ms_ll);
    if !divergent.is_empty() && std::env::var("MESHEMU_WAVE_READS").as_deref() != Ok("all") {
        return Ok(Some(format!("wave reads of per-thread values ({})", divergent.join(", "))));
    }
    if re!(r"call [^@]*@dx\.op\.(bufferStore|rawBufferStore|textureStore\w*|atomic\w+|bufferUpdateCounter)").is_match(ms_ll) {
        return Ok(Some("UAV writes".into()));
    }
    if ms_ll.contains("@dx.op.getMeshPayload") {
        return Ok(Some("payload".into()));
    }
    let mut tids: HashSet<&str> = HashSet::new();
    for c in re!(r"(%[\w.]+) = call i32 @dx\.op\.threadIdInGroup\.i32\(i32 95, i32 0\)").captures_iter(ms_ll) {
        tids.insert(c.get(1).unwrap().as_str());
    }
    for c in re!(r"(%[\w.]+) = call i32 @dx\.op\.flattenedThreadIdInGroup\.i32\(i32 96\)").captures_iter(ms_ll) {
        tids.insert(c.get(1).unwrap().as_str());
    }
    let vis: Vec<&str> = re!(r"@dx\.op\.storeVertexOutput\.\w+\(i32 171, [^)]*, i32 (%[\w.]+|\d+)\)")
        .captures_iter(ms_ll).map(|c| c.get(1).unwrap().as_str()).collect();
    if vis.is_empty() || vis.iter().any(|v| !tids.contains(v)) {
        return Ok(Some("vertex outputs not indexed by the thread id".into()));
    }
    Ok(None)
}

/// The mesh shader as a vertex shader for one vertex (see convert.py convert_ms_to_vs).
pub fn convert_ms_to_vs(ms_ll: &str) -> R<String> {
    let mut m = Module::new(ms_ll);
    let (_, smaj, smin) = shader_kind(&m);
    let (eid, mut eitems, sig) = entry_info(&m);
    let props = m.items_of(&eitems[4]);
    let (mut new_props, mut ms_state, mut flags) = (vec![], None, 0i64);
    for p in props.chunks(2) {
        match int_val(&p[0]) {
            9 => ms_state = Some(m.items_of(&p[1])),
            0 => flags = int_val(&p[1]),
            _ => new_props.extend([p[0].clone(), p[1].clone()]),
        }
    }
    let Some(ms_state) = ms_state else { bail!("no mesh shader state") };
    let max_verts = int_val(&ms_state[1]);
    let nthreads = int_val(&m.items_of(&ms_state[0])[0]);
    // The wave reads (of uniform values: vs_mode_blocker) become those values below, and no wave op is left:
    // the validator wants the WaveOps flag (bit 19) to match.
    let flags = if ms_ll.contains("@dx.op.waveReadLaneFirst") { flags & !0x80000 } else { flags };
    let mut np = vec!["i32 0".to_string(), format!("i64 {}", flags | 0x10)];
    np.extend(new_props);
    let new_props = np;

    let sm_id = md_ref(&m.named_md("dx.shaderModel").unwrap()).unwrap();
    m.set_md(sm_id, &format!("!{{!\"vs\", i32 {smaj}, i32 {smin}}}"))?;
    let mask = m.add_md("!{i32 3, i32 1}");
    let semidx = m.add_md("!{i32 0}");
    let vid = m.add_md(&format!("!{{i32 0, !\"SV_VertexID\", i8 5, i8 1, !{semidx}, i8 0, i32 1, i8 1, i32 0, i8 0, !{mask}}}"));
    let inputs = m.add_md(&format!("!{{!{vid}}}"));
    let sig_id = m.add_md(&format!("!{{!{inputs}, {}, null}}", sig[1]));

    ensure_type(&mut m, "%struct.ByteAddressBuffer", "{ i32 }");
    ensure_type(&mut m, "%dx.types.ResRet.i32", "{ i32, i32, i32, i32, i32 }");
    ensure_type(&mut m, "%dx.types.ResBind", "{ i32, i32, i32, i8 }");
    ensure_type(&mut m, "%dx.types.ResourceProperties", "{ i32, i32 }");
    let res_ref = match md_ref(&eitems[3]) {
        Some(r) => r,
        None => {
            let r = m.add_md("!{null, null, null, null}");
            m.lines.push(format!("!dx.resources = !{{!{r}}}"));
            r
        }
    };
    let mut res = md_items(&m.md[&res_ref]).unwrap();
    let mut lst = list_of(&m, &res[0]);
    let nid = m.add_md(&format!("!{{i32 {}, %struct.ByteAddressBuffer* undef, !\"\", i32 {EMU_SPACE}, i32 1, i32 1, \
                                 i32 11, i32 0, null}}", lst.len()));
    lst.push(format!("!{nid}"));
    res[0] = format!("!{}", m.add_md(&format!("!{{{}}}", lst.join(", "))));
    let offset_lines = add_group_offset(&mut m, &mut res);
    m.set_md(res_ref, &format!("!{{{}}}", res.join(", ")))?;
    eitems[2] = format!("!{sig_id}");
    eitems[3] = format!("!{res_ref}");
    eitems[4] = format!("!{}", m.add_md(&format!("!{{{}}}", new_props.join(", "))));
    m.set_md(eid, &format!("!{{{}}}", eitems.join(", ")))?;
    m.lines.retain(|ln| !ln.starts_with("!dx.viewIdState"));

    let nounwind = attr_group(&mut m, "nounwind");
    let readnone = attr_group(&mut m, "nounwind readnone");
    let readonly = attr_group(&mut m, "nounwind readonly");
    ensure_decl(&mut m, "dx.op.loadInput.i32", format!("declare i32 @dx.op.loadInput.i32(i32, i32, i32, i8, i32) #{readnone}"));
    ensure_decl(&mut m, "dx.op.rawBufferLoad.i32",
                format!("declare %dx.types.ResRet.i32 @dx.op.rawBufferLoad.i32(i32, %dx.types.Handle, i32, i32, i8, i32) #{readonly}"));
    ensure_decl(&mut m, "dx.op.createHandleFromBinding",
                format!("declare %dx.types.Handle @dx.op.createHandleFromBinding(i32, %dx.types.ResBind, i32, i1) #{readnone}"));
    ensure_decl(&mut m, "dx.op.annotateHandle",
                format!("declare %dx.types.Handle @dx.op.annotateHandle(i32, %dx.types.Handle, %dx.types.ResourceProperties) #{readnone}"));
    let tys: BTreeSet<&str> = re!(r"@dx\.op\.storeVertexOutput\.(\w+)\(").captures_iter(ms_ll)
        .map(|c| c.get(1).unwrap().as_str()).collect();
    for ty in tys {
        let llty = match ty {
            "f32" => "float",
            "i32" => "i32",
            "f16" => "half",
            "i16" => "i16",
            _ => bail!("storeVertexOutput.{ty} unsupported"),
        };
        ensure_decl(&mut m, &format!("dx.op.storeOutput.{ty}"),
                    format!("declare void @dx.op.storeOutput.{ty}(i32, i32, i32, i8, {llty}) #{nounwind}"));
    }
    let decl_tid = Regex::new(&format!("^declare .*{THREAD_ID_OPS}")).unwrap();
    m.lines.retain(|ln| !(re!(r"^declare .*@dx\.op\.(setMeshOutputCounts|emitIndices|storeVertexOutput)").is_match(ln)
                          || decl_tid.is_match(ln)));

    let call_tid = Regex::new(&format!(r"^\s*(%[\w.]+) = call i32 {THREAD_ID_OPS}\(i32 (\d+)(?:, i32 (\d+))?\)$")).unwrap();
    let left = Regex::new(&format!(r"@dx\.op\.(setMeshOutputCounts|emitIndices|storeVertexOutput)|{THREAD_ID_OPS}")).unwrap();
    let define = format!("define void @{}()", entry_fn_name(&eitems));
    let (mut out, mut in_main) = (Vec::new(), false);
    for ln in &m.lines {
        if ln.starts_with(&define) {
            in_main = true;
            out.push(ln.clone());
            out.extend([
                "  %emu.vid = call i32 @dx.op.loadInput.i32(i32 4, i32 0, i32 0, i8 0, i32 undef)".to_string(),
                format!("  %emu.gw = udiv i32 %emu.vid, {max_verts}"),
                format!("  %emu.t = urem i32 %emu.vid, {max_verts}"),
            ]);
            out.extend(offset_lines.iter().cloned());
            out.extend([
                "  %emu.g = add i32 %emu.gw, %emu.base".to_string(),
                format!("  %emu.ha = call %dx.types.Handle @dx.op.createHandleFromBinding(i32 217, %dx.types.ResBind \
                         {{ i32 1, i32 1, i32 {EMU_SPACE}, i8 0 }}, i32 1, i1 false)"),
                "  %emu.args = call %dx.types.Handle @dx.op.annotateHandle(i32 216, %dx.types.Handle %emu.ha, \
                 %dx.types.ResourceProperties { i32 11, i32 0 })".into(),
                "  %emu.d = call %dx.types.ResRet.i32 @dx.op.rawBufferLoad.i32(i32 139, %dx.types.Handle %emu.args, \
                 i32 0, i32 undef, i8 3, i32 4)".into(),
                "  %emu.dimx = extractvalue %dx.types.ResRet.i32 %emu.d, 0".into(),
                "  %emu.dimy = extractvalue %dx.types.ResRet.i32 %emu.d, 1".into(),
                "  %emu.cx = urem i32 %emu.g, %emu.dimx".into(),
                "  %emu.q = udiv i32 %emu.g, %emu.dimx".into(),
                "  %emu.cy = urem i32 %emu.q, %emu.dimy".into(),
                "  %emu.cz = udiv i32 %emu.q, %emu.dimy".into(),
                // Chunk-local group coordinates (G, the dims) plus the chunk's offset: the game's SV_GroupID.
                "  %emu.gx = add i32 %emu.cx, %emu.ox".into(),
                "  %emu.gy = add i32 %emu.cy, %emu.oy".into(),
                "  %emu.gz = add i32 %emu.cz, %emu.oz".into(),
                format!("  %emu.dx0 = mul i32 %emu.gx, {nthreads}"),
                "  %emu.dx = add i32 %emu.dx0, %emu.t".into(),
            ]);
            continue;
        }
        if in_main && ln.starts_with('}') {
            in_main = false;
        }
        if !in_main {
            out.push(ln.clone());
            continue;
        }
        let code = if ln.contains("@dx.op.") { ln.split(';').next().unwrap().trim_end().to_string() } else { ln.clone() };
        if let Some(c) = call_tid.captures(&code) {
            let c_ = c.get(4).map_or(0, |v| v.as_str().parse::<usize>().unwrap());
            let src: &[&str] = match &c[2] {
                "threadIdInGroup" => &["%emu.t", "0", "0"],
                "flattenedThreadIdInGroup" => &["%emu.t"],
                "groupId" => &["%emu.gx", "%emu.gy", "%emu.gz"],
                _ => &["%emu.dx", "%emu.gy", "%emu.gz"],
            };
            out.push(format!("  {} = add i32 {}, 0", &c[1], src[c_]));
            continue;
        }
        if re!(r"^\s*call void @dx\.op\.(setMeshOutputCounts|emitIndices)\(").is_match(&code) {
            continue;
        }
        // A wave read of a value every thread of the group computes alike (vs_mode_blocker checked each) is
        // that value; kept as a wave read it would read another meshlet's vertex in the VS's wave.
        if let Some(c) = re!(r"^\s*(%[\w.$]+) = call i32 @dx\.op\.waveReadLaneFirst\.i32\(i32 118, i32 ([^)]+)\)$")
            .captures(&code)
        {
            out.push(format!("  {} = add i32 {}, 0", &c[1], &c[2]));
            continue;
        }
        if let Some(c) = re!(r"^\s*call void @dx\.op\.storeVertexOutput\.(\w+)\(i32 171, i32 (\d+), i32 ([^,]+), i8 (\d+), (\w+) ([^,]+), i32 ([^)]+)\)$")
            .captures(&code)
        {
            out.push(format!("  call void @dx.op.storeOutput.{}(i32 5, i32 {}, i32 {}, i8 {}, {} {})",
                             &c[1], &c[2], &c[3], &c[4], &c[5], &c[6]));
            continue;
        }
        if left.is_match(&code) {
            bail!("unhandled op form in VS mode: {}", code.trim());
        }
        out.push(ln.clone());
    }
    m.lines = drop_unused_decls(out);
    Ok(m.text())
}

// ------------------------------------------------------------------------------------------------
// Vertex shader generation
// ------------------------------------------------------------------------------------------------

fn hlsl_type(comp: i64, cols: i64) -> R<String> {
    let Some(base) = comp_type(comp) else { bail!("unsupported component type {comp}") };
    Ok(if cols == 1 { base.to_string() } else { format!("{base}{cols}") })
}

/// HLSL for the pass-through VS. ps_inputs None -> depth-only (position + cull distance).
pub fn gen_vs(meta: &Meta, ms_outputs: &[SigElem], ps_inputs: Option<&[SigElem]>) -> R<String> {
    let mut ms_by_sem: HashMap<(String, i64), &SigElem> = HashMap::new();
    for e in ms_outputs {
        for &si in &e.sem_idx {
            ms_by_sem.insert((e.name.to_uppercase(), si), e);
        }
    }
    let wanted: Vec<SigElem> = match ps_inputs {
        None => ms_outputs.iter()
            .filter(|e| ["SV_POSITION", "SV_CULLDISTANCE", "SV_CLIPDISTANCE"].contains(&e.name.to_uppercase().as_str()))
            .cloned()
            .collect(),
        Some(ps) => {
            let mut w: Vec<SigElem> = ps.iter()
                .filter(|e| !SYSTEM_GENERATED_PS_INPUTS.contains(&e.name.as_str()))
                .cloned()
                .collect();
            let names: HashSet<String> = w.iter().map(|e| e.name.to_uppercase()).collect();
            // Keep culling/clipping semantics even if the PS does not read them; position is mandatory.
            for e in ms_outputs {
                let n = e.name.to_uppercase();
                if ["SV_CULLDISTANCE", "SV_CLIPDISTANCE", "SV_POSITION"].contains(&n.as_str()) && !names.contains(&n) {
                    w.push(e.clone());
                }
            }
            w
        }
    };
    let stride = meta.vertex_bytes;
    let unit = if stride % 16 == 0 { 16 } else if stride % 8 == 0 { 8 } else { 4 };
    let n = unit / 4;
    let mut rows = BTreeSet::new();
    let mut comp = |byte: i64| -> String {
        let (r, lane) = (byte / unit, (byte % unit) / 4);
        rows.insert(r);
        if n == 1 { format!("r{r}") } else { format!("r{r}.{}", &"xyzw"[lane as usize..lane as usize + 1]) }
    };
    let (mut fields, mut reads) = (vec![], vec![]);
    for (i, e) in wanted.iter().enumerate() {
        if e.rows != 1 || e.sem_idx.len() != 1 {
            bail!("array signature element {} unsupported", e.name);
        }
        let si = e.sem_idx[0];
        let sv = e.name.to_uppercase().starts_with("SV_");
        let sem = if !sv || si != 0 { format!("{}{si}", e.name) } else { e.name.clone() };
        let ty = hlsl_type(e.comp, e.cols)?;
        let interp = interp_name(e.interp);
        fields.push(format!("    {interp} {ty} f{i} : {sem};").replace("     ", "    "));
        let Some(me) = ms_by_sem.get(&(e.name.to_uppercase(), si)) else {
            reads.push(format!("    o.f{i} = ({ty})0;  // not written by the mesh shader"));
            continue;
        };
        let off = meta.layout[&me.id];
        let comps: Vec<String> = (0..e.cols).map(|k| comp(off + 4 * k)).collect();
        let vec = if e.cols == 1 { comps[0].clone() } else { format!("uint{}({})", e.cols, comps.join(", ")) };
        match comp_type(e.comp).unwrap() {
            "float" | "min16float" => reads.push(format!("    o.f{i} = ({ty})asfloat({vec});")),
            "int" | "min16int" => reads.push(format!("    o.f{i} = ({ty})asint({vec});")),
            _ => reads.push(format!("    o.f{i} = ({ty})({vec});")),
        }
    }
    let row_ty = if n == 1 { "uint".to_string() } else { format!("uint{n}") };
    let loads: Vec<String> = rows.iter().map(|r| format!("    {row_ty} r{r} = Emu[vb + {r}];")).collect();
    Ok(format!(
        "// Generated by meshemu converter (ABI v5).\n\
         StructuredBuffer<{row_ty}> Emu : register(t0, space{EMU_SPACE});\n\
         \n\
         struct VSOut {{\n\
         {}\n\
         }};\n\
         \n\
         VSOut main(uint vid : SV_VertexID)\n\
         {{\n\
         \x20   VSOut o;\n\
         \x20   uint vb = {} + vid * {};\n\
         {}\n\
         {}\n\
         \x20   return o;\n\
         }}\n",
        fields.join("\n"), meta.idx_region / unit, stride / unit, loads.join("\n"), reads.join("\n")))
}

/// VS outputs must sit at the same rows/cols as the PS inputs they feed.
pub fn check_linkage(vs_ll: &str, ps_ll: &str) -> Vec<String> {
    let vs = Module::new(vs_ll);
    let (_, _, vsig) = entry_info(&vs);
    let vouts: HashMap<(String, Vec<i64>), SigElem> = parse_sig_elements(&vs, md_ref(&vsig[1])).into_iter()
        .map(|e| ((e.name.to_uppercase(), e.sem_idx.clone()), e))
        .collect();
    let ps = Module::new(ps_ll);
    let (_, _, psig) = entry_info(&ps);
    let mut problems = vec![];
    for e in parse_sig_elements(&ps, md_ref(&psig[0])) {
        if SYSTEM_GENERATED_PS_INPUTS.contains(&e.name.as_str()) {
            continue;
        }
        match vouts.get(&(e.name.to_uppercase(), e.sem_idx.clone())) {
            None => problems.push(format!("{}{:?} missing", e.name, e.sem_idx)),
            Some(v) if (v.start_row, v.start_col) != (e.start_row, e.start_col) => problems.push(format!(
                "{}{:?} at {}.{} vs PS {}.{}", e.name, e.sem_idx, v.start_row, v.start_col, e.start_row, e.start_col)),
            _ => {}
        }
    }
    problems
}

/// DXC packs the generated VS's outputs its own way, and that can differ from the pixel shader's packing
/// (fixed by whoever compiled the game's PS): an output then lands at another row/col than the input it feeds
/// (convert.log: "VS/PS linkage mismatch: TEXCOORD[22] at 8.3 vs PS 11.3"). Moves every VS output the PS reads
/// to the PS's row/col, and the ones it does not read (position, clip/cull distances) to rows the PS leaves
/// empty. Only the signature changes: dx.op.storeOutput addresses rows/cols within its element, and the usage
/// masks are relative to the element too. The view-ID state is dropped as for the other rewrites.
pub fn repack_vs_outputs(vs_ll: &str, ps_ll: &str) -> R<String> {
    let mut vs = Module::new(vs_ll);
    let (_, _, vsig) = entry_info(&vs);
    let Some(out_list) = md_ref(&vsig[1]) else { return Ok(vs_ll.to_string()) };
    let ps = Module::new(ps_ll);
    let (_, _, psig) = entry_info(&ps);
    let pins: Vec<SigElem> = parse_sig_elements(&ps, md_ref(&psig[0])).into_iter()
        .filter(|e| !SYSTEM_GENERATED_PS_INPUTS.contains(&e.name.as_str()) && e.start_row >= 0)
        .collect();
    let by_sem: HashMap<(String, Vec<i64>), &SigElem> =
        pins.iter().map(|e| ((e.name.to_uppercase(), e.sem_idx.clone()), e)).collect();
    let mut used = [[false; 4]; 32];
    let mark = |used: &mut [[bool; 4]; 32], row: i64, rows: i64, col: i64, cols: i64| -> R<()> {
        for r in row..row + rows {
            for c in col..col + cols {
                if !(0..32).contains(&r) || !(0..4).contains(&c) {
                    bail!("signature location {r}.{c} out of range");
                }
                used[r as usize][c as usize] = true;
            }
        }
        Ok(())
    };
    for e in &pins {
        mark(&mut used, e.start_row, e.rows, e.start_col, e.cols)?;
    }
    let refs: Vec<i64> = md_items(&vs.md[&out_list]).unwrap_or_default().iter().filter_map(|r| md_ref(r)).collect();
    let mut moves: Vec<(i64, i64, i64)> = vec![];
    let mut extras: Vec<(i64, SigElem)> = vec![];
    for &id in &refs {
        let e = parse_sig_element(&vs, id);
        match by_sem.get(&(e.name.to_uppercase(), e.sem_idx.clone())) {
            Some(p) => {
                if (p.rows, p.cols) != (e.rows, e.cols) {
                    bail!("{}{:?}: VS writes {}x{}, PS reads {}x{}", e.name, e.sem_idx, e.rows, e.cols, p.rows, p.cols);
                }
                moves.push((id, p.start_row, p.start_col));
            }
            None => extras.push((id, e)),
        }
    }
    // Outputs the PS does not read: whole empty rows, so no packing rule can object.
    for (id, e) in extras {
        let free = |used: &[[bool; 4]; 32], r: i64| (r..r + e.rows).all(|rr| rr < 32 && used[rr as usize].iter().all(|u| !u));
        let Some(row) = (0..32).find(|&r| free(&used, r)) else { bail!("no free row for {}", e.name) };
        mark(&mut used, row, e.rows, 0, 4)?;
        moves.push((id, row, 0));
    }
    for (id, row, col) in moves {
        let mut it = md_items(&vs.md[&id]).unwrap();
        it[8] = format!("i32 {row}");
        it[9] = format!("i8 {col}");
        vs.set_md(id, &format!("!{{{}}}", it.join(", ")))?;
    }
    vs.lines.retain(|ln| !ln.starts_with("!dx.viewIdState"));
    Ok(vs.text())
}

/// Input signature of a pixel shader (for kept_outputs / gen_vs).
pub fn ps_inputs(ps_ll: &str) -> Vec<SigElem> {
    let pm = Module::new(ps_ll);
    let (_, _, psig) = entry_info(&pm);
    parse_sig_elements(&pm, md_ref(&psig[0]))
}

// ------------------------------------------------------------------------------------------------
// Barycentrics removal (GPUs without SV_Barycentrics, e.g. Pascal)
// ------------------------------------------------------------------------------------------------

/// DXIL ShaderFlags bit 22: the shader reads SV_Barycentrics.
const SHADER_FLAG_BARYCENTRICS: i64 = 0x400000;

fn is_float_comp(c: i64) -> bool {
    matches!(c, 8 | 9 | 11 | 12 | 13 | 14)
}

/// Pixel shaders that interpolate attributes by hand read nointerpolation inputs at each corner
/// (GetAttributeAtVertex) and weight them with SV_Barycentrics: attr = A0 + b1*(A1-A0) + b2*(A2-A0). GPUs
/// without barycentrics reject them. Rewritten here: those inputs are interpolated by the hardware in the
/// barycentrics' own mode, every GetAttributeAtVertex reads the interpolated value, and the barycentrics become
/// constants (1/3 each). With A0 = A1 = A2 the expression is the interpolated value for any weights, so the
/// usual hand interpolation gives the same result. Other uses of barycentrics see the triangle's centre.
/// Integer inputs cannot be interpolated and read the provoking vertex. Returns the text unchanged when the
/// shader has no SV_Barycentrics input.
pub fn remove_barycentrics(ll: &str) -> R<String> {
    if !ll.contains("\"SV_Barycentrics\"") {
        return Ok(ll.to_string());
    }
    let mut m = Module::new(ll);
    let (_, eitems, sig) = entry_info(&m);
    let Some(in_list) = md_ref(&sig[0]) else { return Ok(ll.to_string()) };
    let elems = parse_sig_elements(&m, Some(in_list));
    let bary: Vec<i64> = elems.iter().filter(|e| e.name == "SV_Barycentrics").map(|e| e.id).collect();
    if bary.is_empty() {
        return Ok(ll.to_string());
    }
    let mode = elems.iter().find(|e| e.name == "SV_Barycentrics").unwrap().interp;

    // Inputs read per corner.
    let aav = re!(r"call (\w+) @dx\.op\.attributeAtVertex\.(\w+)\(i32 137, i32 (\d+), (i32 [^,]+), (i8 [^,]+), i8 [^)]+\)");
    let mut pulled: BTreeSet<i64> = BTreeSet::new();
    for ln in &m.lines {
        for c in aav.captures_iter(ln) {
            pulled.insert(c[3].parse().unwrap());
        }
    }
    // Barycentrics loads (and centroid/sample evaluations) -> 1/3.
    let bary_load = re!(r"^(\s*%[\w.]+) = call (float|half) @dx\.op\.(?:loadInput|evalSnapped|evalSampleIndex|evalCentroid)\.\w+\(i32 (?:4|87|88|89), i32 (\d+),[^)]*\)(.*)$");
    let mut lines = Vec::with_capacity(m.lines.len());
    for ln in &m.lines {
        if let Some(c) = bary_load.captures(ln) {
            if bary.contains(&c[3].parse::<i64>().unwrap()) {
                let third = if &c[2] == "half" { "0xH3555" } else { "0x3FD5555560000000" };
                let zero = if &c[2] == "half" { "0xH0000" } else { "0.000000e+00" };
                lines.push(format!("{} = fadd {} {zero}, {third}{}", &c[1], &c[2], &c[4]));
                continue;
            }
        }
        if ln.contains("@dx.op.") && bary.iter().any(|b| ln.contains(&format!(", i32 {b},"))) &&
            re!(r"@dx\.op\.(loadInput|evalSnapped|evalSampleIndex|evalCentroid|attributeAtVertex)\.").is_match(ln) {
            // A barycentrics read of a form not handled above (only scalar float/half loads are expected).
            if let Some(c) = re!(r"\(i32 (?:4|87|88|89|137), i32 (\d+),").captures(ln) {
                if bary.contains(&c[1].parse::<i64>().unwrap()) {
                    bail!("unexpected barycentrics read: {}", ln.trim().chars().take(160).collect::<String>());
                }
            }
        }
        lines.push(aav.replace_all(ln, "call $1 @dx.op.loadInput.$2(i32 4, i32 $3, $4, $5, i32 undef)").into_owned());
    }
    m.lines = lines;
    m.md = parse_md(&m.lines);

    // Interpolation: pulled float inputs take the barycentrics' mode, unless they share a row with an input
    // that keeps another mode (elements packed in one row must share their interpolation mode).
    let rows_of = |e: &SigElem| -> std::ops::Range<i64> { e.start_row..e.start_row + e.rows };
    let switch: BTreeSet<i64> = pulled.iter().copied().filter(|id| {
        let Some(e) = elems.iter().find(|e| e.id == *id) else { return false };
        if !is_float_comp(e.comp) || e.start_row < 0 {
            return false;
        }
        elems.iter().all(|o| {
            o.id == e.id || o.start_row < 0 || !rows_of(o).any(|r| rows_of(e).contains(&r)) ||
                o.interp == mode || (pulled.contains(&o.id) && is_float_comp(o.comp))
        })
    }).collect();

    // Rewrite the input list: switched modes, barycentrics dropped, later ids renumbered.
    let refs = md_items(&m.md[&in_list]).unwrap_or_default();
    let mut kept = vec![];
    let mut dropped = vec![];
    let mut renumber: HashMap<i64, i64> = HashMap::new();
    for r in &refs {
        let mut it = m.items_of(r);
        let id = int_val(&it[0]);
        if bary.contains(&id) {
            dropped.push(md_ref(r).unwrap());
            continue;
        }
        let new_id = kept.len() as i64;
        renumber.insert(id, new_id);
        it[0] = format!("i32 {new_id}");
        if switch.contains(&id) {
            it[5] = format!("i8 {mode}");
        }
        m.set_md(md_ref(r).unwrap(), &format!("!{{{}}}", it.join(", ")))?;
        kept.push(r.clone());
    }
    m.set_md(in_list, &format!("!{{{}}}", kept.join(", ")))?;
    if renumber.iter().any(|(a, b)| a != b) {
        let sig_op = re!(r"(@dx\.op\.(?:loadInput|evalSnapped|evalSampleIndex|evalCentroid|attributeAtVertex)\.\w+\(i32 (?:4|87|88|89|137), i32 )(\d+),");
        for ln in m.lines.iter_mut() {
            if ln.starts_with('!') || ln.starts_with("declare") {
                continue;
            }
            *ln = sig_op.replace_all(ln, |c: &regex::Captures| {
                let id: i64 = c[2].parse().unwrap();
                format!("{}{},", &c[1], renumber.get(&id).copied().unwrap_or(id))
            }).into_owned();
        }
    }

    // Shader flags: no longer reads barycentrics.
    let props_ref = md_ref(&eitems[4]).unwrap();
    let mut props = m.items_of(&eitems[4]);
    let mut k = 0;
    while k + 1 < props.len() {
        if int_val(&props[k]) == 0 {
            props[k + 1] = format!("i64 {}", int_val(&props[k + 1]) & !SHADER_FLAG_BARYCENTRICS);
        }
        k += 2;
    }
    m.set_md(props_ref, &format!("!{{{}}}", props.join(", ")))?;

    // loadInput declarations for the types attributeAtVertex used; attributeAtVertex declarations go.
    let text = m.text();
    let types: BTreeSet<(String, String)> = re!(r"call (\w+) @dx\.op\.loadInput\.(\w+)\(")
        .captures_iter(&text).map(|c| (c[1].to_string(), c[2].to_string())).collect();
    for (ret, ov) in types {
        let name = format!("dx.op.loadInput.{ov}");
        let call = format!("@{name}(");
        if !m.lines.iter().any(|ln| ln.starts_with("declare") && ln.contains(&call)) {
            let readnone = attr_group(&mut m, "nounwind readnone");
            ensure_decl(&mut m, &name, format!("declare {ret} @{name}(i32, i32, i32, i8, i32) #{readnone}"));
        }
    }
    // The dropped barycentrics element tuples (no longer referenced).
    m.lines.retain(|ln| !dropped.iter().any(|d| ln.starts_with(&format!("!{d} = "))));
    m.lines.retain(|ln| !ln.starts_with("!dx.viewIdState"));
    let lines = drop_unused_decls(std::mem::take(&mut m.lines));
    let out = lines.join("\n");
    if out.contains("@dx.op.attributeAtVertex") {
        bail!("attributeAtVertex left after barycentrics removal");
    }
    Ok(out)
}

// ------------------------------------------------------------------------------------------------
// Native 16-bit lowering (GPUs without Native16BitShaderOps, e.g. Pascal)
// ------------------------------------------------------------------------------------------------

const LOWER16_LOADS: [&str; 10] = ["bufferLoad", "textureLoad", "sample", "sampleLevel", "sampleGrad", "sampleBias",
                                   "sampleCmp", "sampleCmpLevelZero", "textureGather", "textureGatherCmp"];

/// 16-bit-float loads from typed resources become 32-bit loads (see convert.py lower_native16). Anything else
/// 16-bit is an error. Returns ll unchanged when the shader has no 16-bit types.
pub fn lower_native16(ll: &str) -> R<String> {
    if !re!(r"\bhalf\b|\bi16\b").is_match(ll) {
        return Ok(ll.to_string());
    }
    let mut m = Module::new(ll);
    let (_, eitems, _) = entry_info(&m);
    let loads = re!(r"@dx\.op\.(bufferLoad|textureLoad|sample|sampleLevel|sampleGrad|sampleBias|sampleCmp|sampleCmpLevelZero|textureGather|textureGatherCmp)\.f16\(");
    let mut lines = vec![];
    for ln in &m.lines {
        if ln.starts_with("%dx.types.ResRet.f16 = type") || re!(r"^declare .*@dx\.op\.\w+\.f16\(").is_match(ln) {
            continue; // replaced by the f32 forms below
        }
        let ln = if let Some(c) = re!(r"^(\s*%[\w.]+) = fpext half (%[\w.]+) to float(.*)$").captures(ln) {
            format!("{} = fmul float {}, 1.000000e+00{}", &c[1], &c[2], &c[3])
        } else {
            let mut l = loads.replace_all(ln, "@dx.op.${1}.f32(").into_owned();
            l = l.replace("%dx.types.ResRet.f16", "%dx.types.ResRet.f32");
            // Typed resource element type F16 (8) -> F32 (9) in handle annotations: props word 1, low byte.
            l = re!(r"%dx\.types\.ResourceProperties \{ i32 (\d+), i32 (\d+) \}")
                .replace_all(&l, |c: &regex::Captures| {
                    let w: i64 = c[2].parse().unwrap();
                    format!("%dx.types.ResourceProperties {{ i32 {}, i32 {} }}", &c[1], if w & 0xff == 8 { w + 1 } else { w })
                })
                .into_owned();
            // Resource struct type bodies: <N x half> / half -> float (the type names keep "half").
            if let Some(c) = re!(r#"^(%"?class\.[^=]+ = type )(.*)$"#).captures(&l) {
                l = format!("{}{}", &c[1], re!(r"\bhalf\b").replace_all(&c[2], "float"));
            }
            l
        };
        lines.push(ln);
    }
    m.lines = lines;
    m.md = parse_md(&m.lines);
    // Resource metadata: element type tag {0, 8 (F16)} -> {0, 9 (F32)} on SRV/UAV entries, in file order.
    let order: Vec<(i64, String)> = m.lines.iter()
        .filter_map(|ln| re!(r"^!(\d+) = (.*)$").captures(ln).map(|c| (c[1].parse().unwrap(), c[2].to_string())))
        .collect();
    for (i, body) in order {
        if let Some(c) = re!(r"^!\{i32 \d+, .*, !(\d+)\}$").captures(&body) {
            let tag: i64 = c[1].parse().unwrap();
            if body.contains("undef") && m.md.get(&tag).map(String::as_str) == Some("!{i32 0, i32 8}") {
                let new = m.add_md("!{i32 0, i32 9}");
                m.set_md(i, &format!("{}!{new}}}", &body[..body.rfind('!').unwrap()]))?;
            }
        }
    }
    // Shader flags: no longer uses native low precision (0x20).
    let props_ref = md_ref(&eitems[4]).unwrap();
    let mut props = m.items_of(&eitems[4]);
    let mut k = 0;
    while k + 1 < props.len() {
        if int_val(&props[k]) == 0 {
            props[k + 1] = format!("i64 {}", int_val(&props[k + 1]) & !0x20);
        }
        k += 2;
    }
    m.set_md(props_ref, &format!("!{{{}}}", props.join(", ")))?;
    ensure_type(&mut m, "%dx.types.ResRet.f32", "{ float, float, float, float, i32 }");
    let mut text = m.text();
    let ops: BTreeSet<String> = re!(r"@dx\.op\.(\w+)\.f32\(").captures_iter(&text).map(|c| c[1].to_string()).collect();
    for op in ops {
        let declared = Regex::new(&format!(r"(?m)^declare .*@dx\.op\.{op}\.f32\(")).unwrap();
        if LOWER16_LOADS.contains(&op.as_str()) && !declared.is_match(&text) {
            let call = Regex::new(&format!(r"call %dx\.types\.ResRet\.f32 @dx\.op\.{op}\.f32\(([^)]*)\)")).unwrap();
            let c = call.captures(&text).unwrap();
            let args = c[1].split(',')
                .map(|a| { let a = a.trim(); a.rsplit_once(' ').map_or(a, |(t, _)| t).to_string() })
                .collect::<Vec<_>>()
                .join(", ");
            let readonly = attr_group(&mut m, "nounwind readonly");
            m.lines.push(format!("declare %dx.types.ResRet.f32 @dx.op.{op}.f32({args}) #{readonly}"));
            text = m.text();
        }
    }
    let body = re!(r"(?sm)^define void @[\w.$]+\(\) \{\n(.*?)^\}").captures(&text).unwrap()[1].to_string();
    let left: BTreeSet<&str> = body.lines().filter(|l| re!(r"\bhalf\b|\bi16\b").is_match(l)).map(str::trim).collect();
    if let Some(first) = left.iter().next() {
        bail!("native 16-bit ops other than typed loads: {}", first.chars().take(160).collect::<String>());
    }
    Ok(text)
}

// ------------------------------------------------------------------------------------------------
// Packed 8-bit dot products written out as integer math
// ------------------------------------------------------------------------------------------------
// The console's neural-network passes (a title's upscaler/denoiser layers) are translated into compute
// shaders of ~1000-6000 dx.op.dot4AddPacked each (DXIL ops 163 Dot4AddI8Packed / 164 Dot4AddU8Packed),
// with the network's weights as the constant operand. On a GTX 1070 those shaders run every dot at
// ~16 G/s, about 200x below the card's integer rate. Written out as byte extracts, multiplies and
// adds, with the constant operand's bytes folded in (zero weights drop out), the driver gets plain
// integer code it schedules well. Same result bit for bit: sum of four 8-bit products into i32,
// wrapping like the hardware.

#[derive(Clone)]
enum Byte {
    K(i64),
    V(String),
}

fn dot4_const(tok: &str) -> Option<i64> {
    if tok == "undef" || tok == "zeroinitializer" {
        return Some(0);
    }
    tok.parse::<i64>().ok()
}

fn dot4_bytes(op: &str, signed: bool, memo: &mut HashMap<(String, bool), Vec<Byte>>, out: &mut Vec<String>,
              ind: &str, n: &mut usize) -> Vec<Byte> {
    if let Some(k) = dot4_const(op) {
        let k = k as u32;
        return (0..4)
            .map(|i| {
                let b = (k >> (8 * i)) & 255;
                Byte::K(if signed { b as u8 as i8 as i64 } else { b as i64 })
            })
            .collect();
    }
    if let Some(v) = memo.get(&(op.to_string(), signed)) {
        return v.clone();
    }
    *n += 1;
    let base = format!("%d4x.{}", *n);
    let mut v = Vec::with_capacity(4);
    for i in 0..4u32 {
        let name = format!("{base}.{i}");
        if signed {
            if i < 3 {
                out.push(format!("{ind}{base}.s{i} = shl i32 {op}, {}", 24 - 8 * i));
                out.push(format!("{ind}{name} = ashr i32 {base}.s{i}, 24"));
            } else {
                out.push(format!("{ind}{name} = ashr i32 {op}, 24"));
            }
        } else if i == 0 {
            out.push(format!("{ind}{name} = and i32 {op}, 255"));
        } else if i < 3 {
            out.push(format!("{ind}{base}.s{i} = lshr i32 {op}, {}", 8 * i));
            out.push(format!("{ind}{name} = and i32 {base}.s{i}, 255"));
        } else {
            out.push(format!("{ind}{name} = lshr i32 {op}, 24"));
        }
        v.push(Byte::V(name));
    }
    memo.insert((op.to_string(), signed), v.clone());
    v
}

/// Rewrites every dx.op.dot4AddPacked call; returns the module unchanged when there is none.
pub fn expand_dot4(ll: &str) -> R<String> {
    if !ll.contains("@dx.op.dot4AddPacked") {
        return Ok(ll.to_string());
    }
    // DXC's disassembly ends each dx.op call with a comment ("  ; Dot4AddI8Packed(acc,a,b)"); nothing after
    // the closing parenthesis is an operand.
    let call = re!(r"^(\s*)(%[\w.$]+) = call i32 @dx\.op\.dot4AddPacked\.i32\(i32 (163|164), i32 ([^,()]+), i32 ([^,()]+), i32 ([^,()]+)\)(\s*(?:[,;].*)?)$");
    let mut out: Vec<String> = Vec::new();
    let mut memo: HashMap<(String, bool), Vec<Byte>> = HashMap::new();
    let mut n = 0usize;
    for ln in ll.lines() {
        // Byte extracts are reused only inside the block that made them (they dominate the rest of it).
        if label_of(ln).is_some() || ln.starts_with("define ") || ln.starts_with('}') {
            memo.clear();
        }
        let Some(c) = call.captures(ln) else {
            if ln.contains("@dx.op.dot4AddPacked") && !ln.starts_with("declare") {
                return Err(ConvertError(format!("dot4 expansion: unrecognized call: {}", ln.trim())));
            }
            out.push(ln.to_string());
            continue;
        };
        let (ind, res, signed) = (c[1].to_string(), c[2].to_string(), &c[3] == "163");
        let (acc, a, b) = (c[4].trim().to_string(), c[5].trim().to_string(), c[6].trim().to_string());
        let ba = dot4_bytes(&a, signed, &mut memo, &mut out, &ind, &mut n);
        let bb = dot4_bytes(&b, signed, &mut memo, &mut out, &ind, &mut n);
        let mut konst: i64 = 0;
        let mut terms: Vec<String> = Vec::new();
        for i in 0..4 {
            match (&ba[i], &bb[i]) {
                (Byte::K(x), Byte::K(y)) => konst += x * y,
                (Byte::K(0), _) | (_, Byte::K(0)) => {}
                (Byte::K(1), Byte::V(v)) | (Byte::V(v), Byte::K(1)) => terms.push(v.clone()),
                (Byte::K(k), Byte::V(v)) | (Byte::V(v), Byte::K(k)) => {
                    n += 1;
                    let t = format!("%d4m.{n}");
                    out.push(format!("{ind}{t} = mul i32 {v}, {k}"));
                    terms.push(t);
                }
                (Byte::V(x), Byte::V(y)) => {
                    n += 1;
                    let t = format!("%d4m.{n}");
                    out.push(format!("{ind}{t} = mul i32 {x}, {y}"));
                    terms.push(t);
                }
            }
        }
        // acc + konst + terms, the last add named as the call was.
        let acc_v = match dot4_const(&acc) {
            Some(k) => {
                konst += k;
                None
            }
            None => Some(acc),
        };
        let konst = konst as i32;  // wraps like the i32 accumulation does
        let mut parts: Vec<String> = Vec::new();
        if let Some(a) = acc_v {
            parts.push(a);
        }
        parts.extend(terms);
        if konst != 0 || parts.is_empty() {
            parts.push(konst.to_string());
        }
        if parts.len() == 1 {
            out.push(format!("{ind}{res} = add i32 {}, 0", parts[0]));
            continue;
        }
        let mut cur = parts[0].clone();
        for (j, p) in parts.iter().enumerate().skip(1) {
            let name = if j + 1 == parts.len() {
                res.clone()
            } else {
                n += 1;
                format!("%d4a.{n}")
            };
            out.push(format!("{ind}{name} = add i32 {cur}, {p}"));
            cur = name;
        }
    }
    let out = drop_unused_decls(out);
    if out.iter().any(|l| l.contains("@dx.op.dot4AddPacked") && !l.starts_with("declare")) {
        return Err(ConvertError("dot4 expansion left a call behind".into()));
    }
    let mut s = out.join("\n");
    s.push('\n');
    Ok(s)
}

// ------------------------------------------------------------------------------------------------
// ABI v11 "corner": the mesh shader as a vertex shader for one primitive corner. No compute pass, no
// index buffer, no scratch: DrawInstanced(3 * min(maxPrims, threads), groups), SV_InstanceID is the group
// (one-dimensional dispatches only: the group id is (instance, 0, 0)), SV_VertexID / 3 the primitive slot
// and SV_VertexID % 3 its corner. The body runs twice: as thread p up to its EmitIndices, which gives the
// corner's vertex index t, then as thread t for the vertex outputs. A slot whose primitive is not emitted
// or has two equal indices gets a position outside the clip volume in all three corners.
//
// Tried in FF7 Rebirth as "v8" and dropped there (3,000 groups a draw: the extra vertex work cost more than
// the pass it saved). Where a frame is thousands of draws of a few groups each, the pass and its two
// barriers per draw are the cost, and a draw that depends on nothing can be one record of a longer
// ExecuteIndirect.
// ------------------------------------------------------------------------------------------------

pub struct CornerMeta {
    pub verts: i64,
    pub threads: i64,
    pub max_prims: i64,
    /// Why the first run was not cut down to the indices (slice.rs); None: it was.
    pub whole: Option<&'static str>,
    /// The first run alone, as a program whose outputs are the three vertices of a triangle slot and whether it is
    /// drawn, for the interpreter of check.rs (recipe.rs).
    pub half: Option<String>,
}

/// Why the mesh shader cannot run as a corner VS (None: it can). Everything VS mode needs, and each
/// EmitIndices must name its primitive by the thread id (or the thread id plus a constant: the slots past
/// the threads, which no thread fills with a triangle).
pub fn corner_blocker(ms_ll: &str) -> R<Option<String>> {
    if let Some(why) = vs_mode_blocker(ms_ll)? {
        return Ok(Some(why));
    }
    if re!(r"(?m)^\s*%[\w.$-]+ = alloca ").is_match(ms_ll) {
        return Ok(Some("alloca in the body".into()));
    }
    let mut tids: HashSet<&str> = HashSet::new();
    for c in re!(r"(%[\w.]+) = call i32 @dx\.op\.threadIdInGroup\.i32\(i32 95, i32 0\)").captures_iter(ms_ll) {
        tids.insert(c.get(1).unwrap().as_str());
    }
    for c in re!(r"(%[\w.]+) = call i32 @dx\.op\.flattenedThreadIdInGroup\.i32\(i32 96\)").captures_iter(ms_ll) {
        tids.insert(c.get(1).unwrap().as_str());
    }
    let mut adds: HashMap<&str, (&str, &str)> = HashMap::new();
    for c in re!(r"(?m)^\s*(%[\w.]+) = add (?:nuw |nsw )*i32 (%[\w.]+|-?\d+), (%[\w.]+|-?\d+)\s*$").captures_iter(ms_ll) {
        adds.insert(c.get(1).unwrap().as_str(), (c.get(2).unwrap().as_str(), c.get(3).unwrap().as_str()));
    }
    let number = |s: &str| s.parse::<i64>().is_ok();
    let mut any = false;
    for c in re!(r"@dx\.op\.emitIndices\(i32 169, i32 (%[\w.]+|\d+),").captures_iter(ms_ll) {
        any = true;
        let p = c.get(1).unwrap().as_str();
        if tids.contains(p) {
            continue;
        }
        match adds.get(p) {
            Some(&(a, b)) if (tids.contains(a) && number(b)) || (tids.contains(b) && number(a)) => {}
            _ => return Ok(Some("primitives not indexed by the thread id".into())),
        }
    }
    if !any {
        return Ok(Some("no EmitIndices".into()));
    }
    Ok(None)
}

/// `%name` tokens of `line` that are in `defined` get `prefix` in front of the name.
fn rename_locals(line: &str, defined: &HashSet<String>, prefix: &str) -> String {
    re!(r"%[\w.$-]+").replace_all(line, |c: &regex::Captures| {
        let tok = &c[0][1..];
        if defined.contains(tok) { format!("%{prefix}{tok}") } else { c[0].to_string() }
    }).into_owned()
}

/// One copy of the body for the corner VS. `first`: the copy that runs as the primitive's thread and keeps
/// only what EmitIndices and SetMeshOutputCounts say; otherwise the copy that runs as the vertex's thread.
fn corner_copy(body: &[String], defined: &HashSet<String>, first: bool, nthreads: i64) -> R<Vec<String>> {
    let prefix = if first { "a." } else { "b." };
    let (tid, dx) = if first { ("%emu.p", "%emu.dxa") } else { ("%emu.t", "%emu.dxb") };
    let call_tid = Regex::new(&format!(r"^\s*(%[\w.]+) = call i32 {THREAD_ID_OPS}\(i32 (\d+)(?:, i32 (\d+))?\)$")).unwrap();
    let left = Regex::new(&format!(r"@dx\.op\.(setMeshOutputCounts|emitIndices|storeVertexOutput)|{THREAD_ID_OPS}")).unwrap();
    let _ = nthreads;
    let (mut out, mut k) = (Vec::new(), 0usize);
    for ln in body {
        if let Some(c) = re!(r"^; <label>:(\d+)").captures(ln) {
            out.push(format!("{prefix}{}:", &c[1]));
            continue;
        }
        if let Some(c) = re!(r"^([\w.$-]+):").captures(ln) {
            out.push(format!("{prefix}{}:", &c[1]));
            continue;
        }
        let code = if ln.contains("@dx.op.") { ln.split(';').next().unwrap().trim_end().to_string() } else { ln.clone() };
        let mut made: Vec<String> = Vec::new();
        if let Some(c) = call_tid.captures(&code) {
            let c_ = c.get(4).map_or(0, |v| v.as_str().parse::<usize>().unwrap());
            let src: &[&str] = match &c[2] {
                "threadIdInGroup" => &[tid, "0", "0"],
                "flattenedThreadIdInGroup" => &[tid],
                "groupId" => if first { &["%emu.gx", "0", "0"] } else { &["%emu.gy", "0", "0"] },
                _ => &[dx, "0", "0"],
            };
            made.push(format!("  {} = add i32 {}, 0", &c[1], src[c_]));
        } else if let Some(c) = re!(r"^\s*call void @dx\.op\.setMeshOutputCounts\(i32 168, i32 ([^,]+), i32 ([^)]+)\)$").captures(&code) {
            if first {
                made.push(format!("  store i32 {}, i32* %emu.pnp, align 4", &c[2]));
            }
        } else if let Some(c) = re!(r"^\s*call void @dx\.op\.emitIndices\(i32 169, i32 ([^,]+), i32 ([^,]+), i32 ([^,]+), i32 ([^)]+)\)$").captures(&code) {
            if first {
                made.push(format!("  %emu.e{k}.c = icmp eq i32 {}, %emu.p", &c[1]));
                for j in 0..3 {
                    made.push(format!("  %emu.e{k}.o{j} = load i32, i32* %emu.pi{j}, align 4"));
                    made.push(format!("  %emu.e{k}.n{j} = select i1 %emu.e{k}.c, i32 {}, i32 %emu.e{k}.o{j}", &c[2 + j]));
                    made.push(format!("  store i32 %emu.e{k}.n{j}, i32* %emu.pi{j}, align 4"));
                }
                k += 1;
            }
        } else if let Some(c) = re!(r"^\s*(%[\w.$]+) = call i32 @dx\.op\.waveReadLaneFirst\.i32\(i32 118, i32 ([^)]+)\)$").captures(&code) {
            made.push(format!("  {} = add i32 {}, 0", &c[1], &c[2]));
        } else if let Some(c) = re!(r"^\s*call void @dx\.op\.storeVertexOutput\.(\w+)\(i32 171, i32 (\d+), i32 ([^,]+), i8 (\d+), (\w+) ([^,]+), i32 ([^)]+)\)$").captures(&code) {
            if !first {
                made.push(format!("  call void @dx.op.storeOutput.{}(i32 5, i32 {}, i32 {}, i8 {}, {} {})",
                                  &c[1], &c[2], &c[3], &c[4], &c[5], &c[6]));
            }
        } else if left.is_match(&code) {
            bail!("unhandled op form in corner mode: {}", code.trim());
        } else if first && re!(r"^\s*ret void\s*$").is_match(&code) {
            made.push("  br label %emu.mid".into());
        } else {
            made.push(ln.clone());
        }
        out.extend(made.iter().map(|l| rename_locals(l, defined, prefix)));
    }
    Ok(out)
}

/// The mesh shader as a vertex shader for one primitive corner (see the section's comment). `short`: its first run
/// cut down to the indices (slice.rs).
///
/// The program has a second way in for indexed draws, whose indices the layer writes itself (DIRECT): an index with its
/// top bit set names the group and the vertex, and only the vertex's thread runs, once for all the triangles that share
/// the vertex.
pub fn convert_ms_to_corner_vs(ms_ll: &str, short: bool) -> R<(String, CornerMeta)> {
    let mut m = Module::new(ms_ll);
    let (_, smaj, smin) = shader_kind(&m);
    let (eid, mut eitems, sig) = entry_info(&m);
    let props = m.items_of(&eitems[4]);
    let (mut new_props, mut ms_state, mut flags) = (vec![], None, 0i64);
    for p in props.chunks(2) {
        match int_val(&p[0]) {
            9 => ms_state = Some(m.items_of(&p[1])),
            0 => flags = int_val(&p[1]),
            _ => new_props.extend([p[0].clone(), p[1].clone()]),
        }
    }
    let Some(ms_state) = ms_state else { bail!("no mesh shader state") };
    let max_prims = int_val(&ms_state[2]);
    let nthreads = int_val(&m.items_of(&ms_state[0])[0]);
    let slots = max_prims.min(nthreads);
    // No wave operation is left (corner_blocker, lone_thread); the rest is as the mesh shader has it, raw buffers
    // (0x10) too: nothing is read here that it does not read.
    let flags = flags & !0x80000;
    let mut np = vec!["i32 0".to_string(), format!("i64 {flags}")];
    np.extend(new_props);
    let new_props = np;

    let outputs = parse_sig_elements(&m, md_ref(&sig[1]));
    let Some(pos) = outputs.iter().find(|e| e.name.eq_ignore_ascii_case("SV_Position")) else { bail!("no SV_Position output") };
    if pos.comp != 9 || pos.cols != 4 {
        bail!("SV_Position is not four floats");
    }
    let pos_id = pos.id;

    let sm_id = md_ref(&m.named_md("dx.shaderModel").unwrap()).unwrap();
    m.set_md(sm_id, &format!("!{{!\"vs\", i32 {smaj}, i32 {smin}}}"))?;
    let mask = m.add_md("!{i32 3, i32 1}");
    let semidx = m.add_md("!{i32 0}");
    let vid = m.add_md(&format!("!{{i32 0, !\"SV_VertexID\", i8 5, i8 1, !{semidx}, i8 0, i32 1, i8 1, i32 0, i8 0, !{mask}}}"));
    let iid = m.add_md(&format!("!{{i32 1, !\"SV_InstanceID\", i8 5, i8 2, !{semidx}, i8 0, i32 1, i8 1, i32 1, i8 0, !{mask}}}"));
    let inputs = m.add_md(&format!("!{{!{vid}, !{iid}}}"));
    let sig_id = m.add_md(&format!("!{{!{inputs}, {}, null}}", sig[1]));
    eitems[2] = format!("!{sig_id}");
    eitems[4] = format!("!{}", m.add_md(&format!("!{{{}}}", new_props.join(", "))));
    m.set_md(eid, &format!("!{{{}}}", eitems.join(", ")))?;
    m.lines.retain(|ln| !ln.starts_with("!dx.viewIdState"));

    let nounwind = attr_group(&mut m, "nounwind");
    let readnone = attr_group(&mut m, "nounwind readnone");
    ensure_decl(&mut m, "dx.op.loadInput.i32", format!("declare i32 @dx.op.loadInput.i32(i32, i32, i32, i8, i32) #{readnone}"));
    let mut tys: BTreeSet<&str> = re!(r"@dx\.op\.storeVertexOutput\.(\w+)\(").captures_iter(ms_ll)
        .map(|c| c.get(1).unwrap().as_str()).collect();
    tys.insert("f32");
    for ty in tys {
        let llty = match ty {
            "f32" => "float",
            "i32" => "i32",
            "f16" => "half",
            "i16" => "i16",
            _ => bail!("storeVertexOutput.{ty} unsupported"),
        };
        ensure_decl(&mut m, &format!("dx.op.storeOutput.{ty}"),
                    format!("declare void @dx.op.storeOutput.{ty}(i32, i32, i32, i8, {llty}) #{nounwind}"));
    }
    let decl_tid = Regex::new(&format!("^declare .*{THREAD_ID_OPS}")).unwrap();
    m.lines.retain(|ln| !(re!(r"^declare .*@dx\.op\.(setMeshOutputCounts|emitIndices|storeVertexOutput|waveReadLaneFirst)").is_match(ln)
                          || decl_tid.is_match(ln)));

    let define = format!("define void @{}()", entry_fn_name(&eitems));
    let Some(start) = m.lines.iter().position(|ln| ln.starts_with(&define)) else { bail!("entry function not found") };
    let Some(len) = m.lines[start..].iter().position(|ln| ln.starts_with('}')) else { bail!("entry function has no end") };
    let end = start + len;
    let mut body: Vec<String> = m.lines[start + 1..end].to_vec();
    while body.first().is_some_and(|l| l.trim().is_empty()) {
        body.remove(0);
    }
    let label = |ln: &str| -> Option<String> {
        re!(r"^; <label>:(\d+)").captures(ln).map(|c| c[1].to_string())
            .or_else(|| re!(r"^([\w.$-]+):").captures(ln).map(|c| c[1].to_string()))
    };
    let mut defined: HashSet<String> = HashSet::new();
    for ln in &body {
        if let Some(c) = re!(r"^\s*%([\w.$-]+) = ").captures(ln) {
            defined.insert(c[1].to_string());
        }
        if let Some(l) = label(ln) {
            defined.insert(l);
        }
    }
    // The body's first block: an entry block of its own has the implicit name %0.
    let entry = match body.first().and_then(|l| label(l)) {
        Some(l) => l,
        None => {
            if defined.contains("0") {
                bail!("the entry block has no label and %0 is a value");
            }
            defined.insert("0".into());
            body.insert(0, "; <label>:0".into());
            "0".into()
        }
    };
    let short = if short { crate::slice::index_half(&body) } else { Err("asked for") };
    let whole = short.as_ref().err().copied();
    let a = corner_copy(short.as_ref().unwrap_or(&body), &defined, true, nthreads)?;
    let b = corner_copy(&body, &defined, false, nthreads)?;

    let half = whole.is_none().then(|| index_program(&m.lines, &a, &entry, nthreads));

    let mut f: Vec<String> = vec![
        m.lines[start].clone(),
        "  %emu.vid = call i32 @dx.op.loadInput.i32(i32 4, i32 0, i32 0, i8 0, i32 undef)".into(),
        "  %emu.gx = call i32 @dx.op.loadInput.i32(i32 4, i32 1, i32 0, i8 0, i32 undef)".into(),
        "  %emu.pi0 = alloca i32, align 4".into(),
        "  %emu.pi1 = alloca i32, align 4".into(),
        "  %emu.pi2 = alloca i32, align 4".into(),
        "  %emu.pnp = alloca i32, align 4".into(),
        "  store i32 0, i32* %emu.pi0, align 4".into(),
        "  store i32 0, i32* %emu.pi1, align 4".into(),
        "  store i32 0, i32* %emu.pi2, align 4".into(),
        "  store i32 0, i32* %emu.pnp, align 4".into(),
        "  %emu.named = icmp slt i32 %emu.vid, 0".into(),
        "  br i1 %emu.named, label %emu.given, label %emu.find".into(),
        // Its group in bits 7-30, its vertex in bits 0-6 (no mesh shader of the title declares more than 128).
        "emu.given:".into(),
        "  %emu.gv = lshr i32 %emu.vid, 7".into(),
        "  %emu.gg = and i32 %emu.gv, 16777215".into(),
        "  %emu.gt = and i32 %emu.vid, 127".into(),
        format!("  %emu.gd0 = mul i32 %emu.gg, {nthreads}"),
        "  %emu.gdx = add i32 %emu.gd0, %emu.gt".into(),
        "  br label %emu.run".into(),
        "emu.find:".into(),
        "  %emu.p = udiv i32 %emu.vid, 3".into(),
        "  %emu.c = urem i32 %emu.vid, 3".into(),
        format!("  %emu.dx0 = mul i32 %emu.gx, {nthreads}"),
        "  %emu.dxa = add i32 %emu.dx0, %emu.p".into(),
        format!("  br label %a.{entry}"),
    ];
    f.extend(a);
    f.extend([
        "emu.mid:".to_string(),
        "  %emu.i0 = load i32, i32* %emu.pi0, align 4".into(),
        "  %emu.i1 = load i32, i32* %emu.pi1, align 4".into(),
        "  %emu.i2 = load i32, i32* %emu.pi2, align 4".into(),
        "  %emu.np = load i32, i32* %emu.pnp, align 4".into(),
        "  %emu.in = icmp ult i32 %emu.p, %emu.np".into(),
        "  %emu.d01 = icmp ne i32 %emu.i0, %emu.i1".into(),
        "  %emu.d12 = icmp ne i32 %emu.i1, %emu.i2".into(),
        "  %emu.d02 = icmp ne i32 %emu.i0, %emu.i2".into(),
        "  %emu.l1 = and i1 %emu.in, %emu.d01".into(),
        "  %emu.l2 = and i1 %emu.l1, %emu.d12".into(),
        "  %emu.live = and i1 %emu.l2, %emu.d02".into(),
        "  br i1 %emu.live, label %emu.sel, label %emu.cull".into(),
        "emu.cull:".into(),
        format!("  call void @dx.op.storeOutput.f32(i32 5, i32 {pos_id}, i32 0, i8 0, float 2.000000e+00)"),
        format!("  call void @dx.op.storeOutput.f32(i32 5, i32 {pos_id}, i32 0, i8 1, float 2.000000e+00)"),
        format!("  call void @dx.op.storeOutput.f32(i32 5, i32 {pos_id}, i32 0, i8 2, float 2.000000e+00)"),
        format!("  call void @dx.op.storeOutput.f32(i32 5, i32 {pos_id}, i32 0, i8 3, float 1.000000e+00)"),
        "  ret void".into(),
        "emu.sel:".into(),
        "  %emu.c0 = icmp eq i32 %emu.c, 0".into(),
        "  %emu.c2 = icmp eq i32 %emu.c, 2".into(),
        "  %emu.t01 = select i1 %emu.c0, i32 %emu.i0, i32 %emu.i1".into(),
        "  %emu.tf = select i1 %emu.c2, i32 %emu.i2, i32 %emu.t01".into(),
        "  %emu.dxf = add i32 %emu.dx0, %emu.tf".into(),
        "  br label %emu.run".into(),
        "emu.run:".into(),
        "  %emu.t = phi i32 [ %emu.gt, %emu.given ], [ %emu.tf, %emu.sel ]".into(),
        "  %emu.gy = phi i32 [ %emu.gg, %emu.given ], [ %emu.gx, %emu.sel ]".into(),
        "  %emu.dxb = phi i32 [ %emu.gdx, %emu.given ], [ %emu.dxf, %emu.sel ]".into(),
        format!("  br label %b.{entry}"),
    ]);
    f.extend(b);
    let mut lines: Vec<String> = m.lines[..start].to_vec();
    lines.extend(f);
    lines.extend(m.lines[end..].iter().cloned());
    m.lines = drop_unused_decls(lines);
    Ok((m.text(), CornerMeta { verts: 3 * slots, threads: nthreads, max_prims, whole, half }))
}

/// See `CornerMeta::half`: the module's constant tables, then the index half `a` between what the corner shader does
/// before and behind it.
fn index_program(module: &[String], a: &[String], entry: &str, nthreads: i64) -> String {
    let mut f: Vec<String> = module.iter().filter(|l| l.starts_with('@')).cloned().collect();
    f.extend([
        "define void @main() {".to_string(),
        "  %emu.vid = call i32 @dx.op.loadInput.i32(i32 4, i32 0, i32 0, i8 0, i32 undef)".into(),
        "  %emu.gx = call i32 @dx.op.loadInput.i32(i32 4, i32 1, i32 0, i8 0, i32 undef)".into(),
        "  %emu.p = udiv i32 %emu.vid, 3".into(),
        format!("  %emu.dx0 = mul i32 %emu.gx, {nthreads}"),
        "  %emu.dxa = add i32 %emu.dx0, %emu.p".into(),
        format!("  br label %a.{entry}"),
    ]);
    f.extend_from_slice(a);
    f.push("emu.mid:".into());
    for (name, own) in [("i0", "pi0"), ("i1", "pi1"), ("i2", "pi2"), ("np", "pnp")] {
        f.push(format!("  %emu.{name} = load i32, i32* %emu.{own}, align 4"));
    }
    f.extend([
        "  %emu.in = icmp ult i32 %emu.p, %emu.np".to_string(),
        "  %emu.d01 = icmp ne i32 %emu.i0, %emu.i1".into(),
        "  %emu.d12 = icmp ne i32 %emu.i1, %emu.i2".into(),
        "  %emu.d02 = icmp ne i32 %emu.i0, %emu.i2".into(),
        "  %emu.l1 = and i1 %emu.in, %emu.d01".into(),
        "  %emu.l2 = and i1 %emu.l1, %emu.d12".into(),
        "  %emu.live = and i1 %emu.l2, %emu.d02".into(),
        "  %emu.drawn = zext i1 %emu.live to i32".into(),
    ]);
    for (n, what) in ["i0", "i1", "i2", "drawn"].iter().enumerate() {
        f.push(format!("  call void @dx.op.storeOutput.i32(i32 5, i32 {n}, i32 0, i8 0, i32 %emu.{what})"));
    }
    // Where slice.rs leaves for an empty slot.
    f.extend(["  ret void", "emu.cull:", "  call void @dx.op.storeOutput.i32(i32 5, i32 3, i32 0, i8 0, i32 0)", "  ret void", "}"].map(String::from));
    f.join("\n")
}

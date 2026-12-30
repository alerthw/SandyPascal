//! meshemu-conv: the patch's shader converter as one self-contained exe (no Python). It needs only
//! dxcompiler.dll next to it (and uses dxil.dll there if present).
//!
//!   meshemu-conv [convert] <dump dir> <cache dir>     convert.py's job: the dumped <ms>_<ps>.pair without outputs
//!   meshemu-conv --lower16 <in.dxil> <out.dxil>        convert.py --lower16
//!   meshemu-conv --opt <in.dxil> <out.dxil>            rewrite what GTX 10-series GPUs run slowly (packed
//!       8-bit dot products of the console's neural-network passes) as plain integer math
//!   meshemu-conv precache <game dir> <out dir> [--lower16] [--jobs N]
//!       converts every mesh shader in the game's pak ahead of time, before the game ever creates its
//!       pipelines. VS-mode outputs do not depend on the pixel shader, so they are stored per mesh shader:
//!       <out>/<ms>.cs12.dxil, <ms>.vs12.dxil (written last), <ms>.meta12. A mesh shader that needs the
//!       per-pair fallback gets <ms>.blocked (the reason) and is left to `convert` once the game uses it.
//!       --lower16 also writes <out>/lower16/<id>.dxil for every other shader that needs native 16-bit
//!       ops. <out>/stamp.txt (pak size and time, converter build) skips the whole scan when unchanged.

mod check;
mod dxc;
mod ir;
mod pak;
mod recipe;
mod slice;

use dxc::Dxc;
use ir::ConvertError;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Instant;

fn exe_dir() -> PathBuf {
    std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)).unwrap_or_else(|| ".".into())
}

fn err<E: std::fmt::Display>(e: E) -> ConvertError {
    ConvertError(e.to_string())
}

fn read(path: &Path) -> ir::R<Vec<u8>> {
    fs::read(path).map_err(|e| ConvertError(format!("{}: {e}", path.display())))
}

fn write(path: &Path, data: impl AsRef<[u8]>) -> ir::R<()> {
    fs::write(path, data).map_err(|e| ConvertError(format!("{}: {e}", path.display())))
}

fn with_ext(p: &Path, ext: &str) -> PathBuf {
    PathBuf::from(format!("{}{ext}", p.display()))
}

fn env_set(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| !v.is_empty())
}

/// Assemble with the error text shaped like dxasm.exe's ("dxasm failed:" + its stderr), as convert.py logs it.
fn assemble(dxc: &Dxc, ll: &str) -> ir::R<Vec<u8>> {
    dxc.assemble(ll).map_err(|e| ConvertError(format!("dxasm failed:\n{e}")))
}

fn disassemble(dxc: &Dxc, container: &[u8]) -> ir::R<String> {
    dxc.disassemble(container).map_err(|e| ConvertError(format!("dxc -dumpbin failed:\n{e}")))
}

/// convert.py's first-line summary of a failed VS-mode attempt.
fn vs_mode_why(e: &ConvertError) -> String {
    let s = e.0.trim();
    if s.contains("validation failed") {
        let errs: Vec<&str> = s.lines().filter(|l| l.contains("error")).map(str::trim).collect();
        return format!("VS validation: {}", errs.join(" | ").chars().take(300).collect::<String>());
    }
    s.lines().next().map_or("VS conversion failed".into(), str::to_string)
}

// ------------------------------------------------------------------------------------------------
// convert: the dumped pairs (convert.py main)
// ------------------------------------------------------------------------------------------------

fn convert_pair(dxc: &Dxc, dump: &Path, cache: &Path, ms: &str, ps: &str) -> ir::R<String> {
    let pair = format!("{ms}_{ps}");
    let vs_out = cache.join(format!("{pair}.vs12.dxil"));
    if vs_out.exists() {
        return Ok(String::new());
    }
    let (ps_inputs, ps_ll) = if ps != "none" {
        // The pixel shader as the proxy will run it: without barycentrics on GPUs that lack them (the inputs
        // read per corner become interpolated ones, so the VS declares them that way too).
        let ll = ir::remove_barycentrics(&disassemble(dxc, &read(&dump.join(format!("{ps}.ps.dxil")))?)?)?;
        (Some(ir::ps_inputs(&ll)), Some(ll))
    } else {
        (None, None)
    };
    let ms_ll = ir::lower_native16(&disassemble(dxc, &read(&dump.join(format!("{ms}.ms.dxil")))?)?)?;
    // MESHEMU_EXACT: multiply-adds as a multiply and an add (ir::unfuse_mad), in every conversion alike. An
    // experiment that did not hold (run 2026-11-29, GTX 1070): with them the title's depth pass and its colour
    // pass, two mesh shaders, no longer agreed on some surfaces (asphalt black) where with FMad they do. A cache
    // holds one kind or the other.
    let ms_ll = if env_set("MESHEMU_EXACT") { ir::unfuse_mad(&ms_ll) } else { ms_ll };
    let tmp = with_ext(&vs_out, ".tmp");

    // VS mode: index-only CS + the mesh shader itself as the VS. Falls back to the v5 scheme when the shader
    // does not qualify or the VS does not link.
    let mut why = if env_set("MESHEMU_NO_VS_MODE") { Some("disabled".to_string()) } else { ir::vs_mode_blocker(&ms_ll)? };
    if why.is_none() {
        let attempt = || -> ir::R<Vec<u8>> {
            let vs_ll = ir::convert_ms_to_vs(&ms_ll)?;
            write(&cache.join(format!("{pair}.vs12.ll")), &vs_ll)?;
            let vs = assemble(dxc, &vs_ll)?;
            if let Some(ps_ll) = &ps_ll {
                let problems = ir::check_linkage(&disassemble(dxc, &vs)?, ps_ll);
                if !problems.is_empty() {
                    return Err(ConvertError(format!("VS/PS linkage mismatch: {}", problems.join("; "))));
                }
            }
            Ok(vs)
        };
        match attempt() {
            Ok(vs) => write(&tmp, vs)?,
            Err(e) => why = Some(vs_mode_why(&e)),
        }
    }
    let vs_mode = why.is_none();
    let taken = vs_mode && !ir::divergent_wave_reads(&ms_ll).is_empty();

    let (cs_ll, meta, outputs) = ir::convert_ms(&ms_ll, ps_inputs.as_deref(), vs_mode)?;
    write(&cache.join(format!("{pair}.cs12.ll")), &cs_ll)?;
    write(&cache.join(format!("{pair}.cs12.dxil")), assemble(dxc, &cs_ll)?)?;

    if !vs_mode {
        let hlsl_path = cache.join(format!("{pair}.vs12.hlsl"));
        let hlsl = ir::gen_vs(&meta, &outputs, ps_inputs.as_deref())?;
        write(&hlsl_path, &hlsl)?;
        let mut vs = dxc.compile(&hlsl, &hlsl_path.to_string_lossy(), "vs_6_6", &["-O3"])
            .map_err(|e| ConvertError(format!("dxc failed:\n{e}")))?;
        if let Some(ps_ll) = &ps_ll {
            let vs_ll = disassemble(dxc, &vs)?;
            if !ir::check_linkage(&vs_ll, ps_ll).is_empty() {
                // DXC packed the outputs its own way: put each where the pixel shader reads it.
                let repacked = ir::repack_vs_outputs(&vs_ll, ps_ll)?;
                write(&cache.join(format!("{pair}.vs12.ll")), &repacked)?;
                vs = assemble(dxc, &repacked)?;
                let problems = ir::check_linkage(&disassemble(dxc, &vs)?, ps_ll);
                if !problems.is_empty() {
                    return Err(ConvertError(format!("VS/PS linkage mismatch after repacking: {}", problems.join("; "))));
                }
            }
        }
        write(&tmp, vs)?;
    }
    write(&cache.join(format!("{pair}.meta12")), meta.file())?;
    fs::rename(&tmp, &vs_out).map_err(err)?; // last: its presence marks the pair as converted
    Ok(if vs_mode {
        format!("  {pair}: VS mode (mesh shader as vertex shader, index-only CS), maxGroups {}{}", meta.max_groups,
                if taken { " [per-thread wave reads taken as uniform]" } else { "" })
    } else {
        format!("  {pair}: fallback ({}): {}B/vertex, maxGroups {}", why.unwrap(), meta.vertex_bytes, meta.max_groups)
    })
}

/// What the cache folder holds, by name: read once, for a folder of ten thousands of files.
struct Made {
    vs: HashSet<String>,
    corner_said: HashSet<String>,
}

impl Made {
    fn read(cache: &Path) -> Result<Made, String> {
        let mut made = Made { vs: HashSet::new(), corner_said: HashSet::new() };
        for e in fs::read_dir(cache).map_err(|e| format!("{}: {e}", cache.display()))?.flatten() {
            let name = e.file_name();
            let Some(name) = name.to_str() else { continue };
            if let Some(pair) = name.strip_suffix(".vs12.dxil") {
                made.vs.insert(pair.into());
            } else if let Some(pair) = name.strip_suffix(".meta11").or_else(|| name.strip_suffix(".cv11.no")) {
                made.corner_said.insert(pair.into());
            }
        }
        Ok(made)
    }
}

/// A dumped pair, and whether the proxy wants its own conversion: another pair's of the same mesh shader did not do
/// (its .pair file says so; it is empty otherwise).
#[derive(Clone, Debug, PartialEq)]
struct Asked {
    pair: String,
    own: bool,
}

fn ms_of(pair: &str) -> &str {
    pair.split('_').next().unwrap_or("")
}

/// The pairs to convert now, in the order given: those without outputs, and of a mesh shader one pair only as long as
/// that one's serves the others. `serves_all`: whether a converted pair's outputs do for every pipeline of its mesh
/// shader. In VS mode nothing in them comes from the pixel shader, which is only read to compare the two interfaces;
/// through scratch the vertices are laid out as the pixel shader reads them.
fn to_convert(asked: &[Asked], made: &Made, corner: bool, serves_all: impl Fn(&str) -> bool) -> Vec<Asked> {
    let open: Vec<&Asked> = asked.iter()
        .filter(|a| !made.vs.contains(&a.pair) || (corner && !made.corner_said.contains(&a.pair)))
        .collect();
    let wanted: HashSet<&str> = open.iter().map(|a| ms_of(&a.pair)).collect();
    // Of the mesh shaders asked for, whether a converted pair serves all (true) or there are only such as do not.
    let mut state: HashMap<&str, bool> = HashMap::new();
    for pair in &made.vs {
        let ms = ms_of(pair);
        if wanted.contains(ms) && state.get(ms) != Some(&true) {
            state.insert(ms, (!corner || made.corner_said.contains(pair)) && serves_all(pair));
        }
    }
    let mut taken = HashSet::new();
    open.into_iter()
        .filter(|a| {
            a.own || made.vs.contains(&a.pair) || match state.get(ms_of(&a.pair)) {
                Some(serves) => !serves,
                None => taken.insert(ms_of(&a.pair)),
            }
        })
        .cloned()
        .collect()
}

/// The dumped pairs, the last asked for first: a game that draws a mesh shader for the first time waits for it now,
/// and what an earlier session left behind is not what it waits for.
fn convert_main(dump: &Path, cache: &Path, jobs: usize) -> Result<(), String> {
    fs::create_dir_all(cache).map_err(|e| e.to_string())?;
    let mut asked: Vec<(std::time::SystemTime, Asked)> = fs::read_dir(dump).map_err(|e| format!("{}: {e}", dump.display()))?
        .filter_map(|e| {
            let e = e.ok()?;
            let pair = e.file_name().to_str()?.strip_suffix(".pair")?.to_string();
            let m = e.metadata().ok()?;
            Some((m.modified().unwrap_or(std::time::UNIX_EPOCH), Asked { pair, own: m.len() > 0 }))
        })
        .collect();
    asked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.pair.cmp(&b.1.pair)));
    let asked: Vec<Asked> = asked.into_iter().map(|(_, a)| a).collect();
    // meshemu\corner.txt (next to tools\): the corner VS of each pair too (ABI v11).
    let corner = exe_dir().join("..").join("corner.txt").exists() || env_set("MESHEMU_CORNER");
    let (ok, fail) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let one = |dxc: &Dxc, pair: &str| {
        let parts: Vec<&str> = pair.split('_').collect();
        if parts.len() > 2 {
            println!("skip {pair}: amplification shader");
            fail.fetch_add(1, Ordering::Relaxed);
            return;
        }
        match guarded(|| convert_pair(dxc, dump, cache, parts[0], parts[1])) {
            Ok(line) => {
                if !line.is_empty() {
                    println!("{line}");
                }
                ok.fetch_add(1, Ordering::Relaxed);
                if corner {
                    match guarded(|| corner_pair(dxc, dump, cache, cache, parts[0], parts[1])) {
                        Ok(line) if line.is_empty() => {}
                        Ok(line) => println!("{line}"),
                        Err(e) => println!("FAIL corner {pair}: {e}"),
                    }
                }
            }
            Err(e) => {
                println!("FAIL {pair}: {e}");
                fail.fetch_add(1, Ordering::Relaxed);
            }
        }
    };
    let serves_all = |pair: &str| {
        fs::read_to_string(cache.join(format!("{pair}.meta12"))).is_ok_and(|m| m.split_whitespace().nth(2) == Some("0"))
    };
    // One pair of each mesh shader first; the others follow where that one does not serve them.
    let mut tried: HashSet<String> = HashSet::new();
    loop {
        let mut todo = to_convert(&asked, &Made::read(cache)?, corner, serves_all);
        todo.retain(|a| !tried.contains(&a.pair));
        if todo.is_empty() {
            break;
        }
        tried.extend(todo.iter().map(|a| a.pair.clone()));
        on_threads(jobs, &todo, |dxc, a| one(dxc, &a.pair))?;
    }
    // Corner outputs of another revision are made again, once: what is made from here on is of this one.
    let mark = cache.join("corner.rev");
    let rev = format!("rev {CORNER_REV}");
    if corner && fs::read_to_string(&mark).map_or(true, |t| t.trim() != rev) {
        let made = Made::read(cache)?;
        let old: Vec<Asked> = asked.iter().filter(|a| made.vs.contains(&a.pair) && !tried.contains(&a.pair)).cloned().collect();
        on_threads(jobs, &old, |dxc, a| one(dxc, &a.pair))?;
        write(&mark, format!("{rev}\n")).map_err(|e| e.0)?;
    }
    println!("{} converted, {} failed", ok.load(Ordering::Relaxed), fail.load(Ordering::Relaxed));
    Ok(())
}

/// `f` on each item in order, on `jobs` threads with a compiler of their own.
fn on_threads<T: Sync>(jobs: usize, items: &[T], f: impl Fn(&Dxc, &T) + Sync) -> Result<(), String> {
    let next = AtomicUsize::new(0);
    let load_err = Mutex::new(None);
    std::thread::scope(|s| {
        for _ in 0..jobs.max(1).min(items.len()) {
            s.spawn(|| match Dxc::load(&exe_dir()) {
                Ok(dxc) => {
                    while let Some(item) = items.get(next.fetch_add(1, Ordering::Relaxed)) {
                        f(&dxc, item);
                    }
                }
                Err(e) => *load_err.lock().unwrap() = Some(e),
            });
        }
    });
    load_err.into_inner().unwrap().map_or(Ok(()), Err)
}

/// Threads for the conversions a running game waits for: a quarter of the processor's.
fn game_jobs() -> usize {
    std::thread::available_parallelism().map_or(2, |n| (n.get() / 4).clamp(1, 4))
}

// ------------------------------------------------------------------------------------------------
// corner (ABI v11): the mesh shader as a vertex shader per primitive corner, beside the v12 outputs
// ------------------------------------------------------------------------------------------------

/// The corner conversion's revision: outputs and refusals of another revision are made again.
// 2: multiply-adds exact (ir::unfuse_mad), an experiment; 3: as the mesh shader has them again; 4: the first run
// cut down to the indices (slice.rs), and programs whose threads only ask whether they are in the same cell too
// (ir::lone_thread); 5: a second way in for indexed draws (ir.rs, DIRECT), and the recipe of the indices (recipe.rs).
const CORNER_REV: u32 = 5;

/// The made-up memories a recipe has to hold in, for a pair converted while a game waits.
const RECIPE_SEEDS: u32 = 96;

/// <pair>.cv11.dxil and <pair>.meta11 (in `out`) for a pair that `cache` holds a VS mode conversion of, or
/// <pair>.cv11.no with the reason. Empty when there was nothing to do.
fn corner_pair(dxc: &Dxc, dump: &Path, cache: &Path, out: &Path, ms: &str, ps: &str) -> ir::R<String> {
    let pair = format!("{ms}_{ps}");
    let cv = out.join(format!("{pair}.cv11.dxil"));
    let no = out.join(format!("{pair}.cv11.no"));
    let meta11 = out.join(format!("{pair}.meta11"));
    let rev = format!("rev {CORNER_REV}");
    let current = |p: &Path| fs::read_to_string(p).is_ok_and(|t| t.trim_end().ends_with(&rev) || t.starts_with(&rev));
    if (cv.exists() && current(&meta11)) || current(&no) {
        return Ok(String::new());
    }
    // Only beside a finished v10 conversion in VS mode (its vertices do not go through scratch).
    let Ok(meta) = fs::read_to_string(cache.join(format!("{pair}.meta12"))) else { return Ok(String::new()) };
    if !cache.join(format!("{pair}.vs12.dxil")).exists() {
        return Ok(String::new());
    }
    let refuse = |why: String| -> ir::R<String> {
        write(&no, format!("{rev}: {why}\n"))?;
        Ok(format!("  {pair}: no corner VS ({})", why.lines().next().unwrap_or("")))
    };
    let ms_ll = ir::lower_native16(&disassemble(dxc, &read(&dump.join(format!("{ms}.ms.dxil")))?)?)?;
    let ms_ll = if meta.split_whitespace().nth(2) == Some("0") { ms_ll } else {
        match ir::lone_thread(&ms_ll) {
            Some(alone) => alone,
            None => return refuse("not a VS mode pair".into()),
        }
    };
    let ms_ll = if env_set("MESHEMU_EXACT") { ir::unfuse_mad(&ms_ll) } else { ms_ll };
    if let Some(why) = ir::corner_blocker(&ms_ll)? {
        return refuse(why);
    }
    let attempt = || -> ir::R<(Vec<u8>, ir::CornerMeta)> {
        let (ll, meta) = ir::convert_ms_to_corner_vs(&ms_ll, true)?;
        if env_set("MESHEMU_CORNER_LL") {
            write(&out.join(format!("{pair}.cv11.ll")), &ll)?;
        }
        let vs = match assemble(dxc, &ll) {
            Ok(vs) => vs,
            Err(e) => {
                // Kept for whoever reads the refusal.
                let _ = write(&out.join(format!("{pair}.cv11.bad.ll")), &ll);
                return Err(e);
            }
        };
        if ps != "none" {
            let ps_ll = ir::remove_barycentrics(&disassemble(dxc, &read(&dump.join(format!("{ps}.ps.dxil")))?)?)?;
            let problems = ir::check_linkage(&disassemble(dxc, &vs)?, &ps_ll);
            if !problems.is_empty() {
                return Err(ConvertError(format!("VS/PS linkage mismatch: {}", problems.join("; "))));
            }
        }
        Ok((vs, meta))
    };
    match attempt() {
        Ok((vs, meta)) => {
            let tmp = with_ext(&cv, ".tmp");
            write(&tmp, vs)?;
            fs::rename(&tmp, &cv).map_err(err)?;
            let recipe = meta.half.as_deref().map_or(Ok(None), |h| recipe::find(h, RECIPE_SEEDS)).unwrap_or(None);
            let ix = recipe.map_or(String::new(), |r| r.text() + " ");
            // Last: the proxy takes the corner VS once its meta is there.
            write(&meta11, format!("{} {} {} {ix}{rev}\n", meta.verts, meta.threads, meta.max_prims))?;
            let half = meta.whole.map_or(String::new(), |why| format!(", whole index half ({why})"));
            let half = if ix.is_empty() { half + ", no recipe" } else { half };
            Ok(format!("  {pair}: corner VS, {} vertices a group{half}", meta.verts))
        }
        Err(e) => {
            let first = vs_mode_why(&e);
            refuse(format!("{first}\n{}", e.0))
        }
    }
}

/// `check`: every `step`th mesh shader of a dump, its corner shader with the whole first run against the short one
/// (check.rs). Fails if a corner of any differs.
fn check_main(dump: &Path, jobs: usize, step: usize, seeds: u32) -> Result<(), String> {
    let t0 = Instant::now();
    let mut names: Vec<String> = fs::read_dir(dump).map_err(|e| format!("{}: {e}", dump.display()))?
        .filter_map(|e| e.ok()?.file_name().to_str()?.strip_suffix(".ms.dxil").map(String::from))
        .collect();
    names.sort();
    let names: Vec<String> = names.into_iter().step_by(step.max(1)).collect();
    let next = AtomicUsize::new(0);
    let all = Mutex::new((check::Tally::default(), std::collections::BTreeMap::<String, usize>::new(), 0usize));
    std::thread::scope(|s| {
        for _ in 0..jobs.max(1).min(names.len().max(1)) {
            s.spawn(|| {
                let Ok(dxc) = Dxc::load(&exe_dir()) else { return };
                while let Some(ms) = names.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let one = guarded(|| {
                        let ll = ir::lower_native16(&disassemble(&dxc, &read(&dump.join(format!("{ms}.ms.dxil")))?)?)?;
                        let ll = ir::lone_thread(&ll).unwrap_or(ll);
                        if let Some(why) = ir::corner_blocker(&ll)? {
                            return Ok((None, format!("no corner form: {why}")));
                        }
                        let (whole, meta) = ir::convert_ms_to_corner_vs(&ll, false)?;
                        let (short, cut) = ir::convert_ms_to_corner_vs(&ll, true)?;
                        let t = check::compare_runs(&check::Program::read(&whole)?, &check::Program::read(&short)?, meta.verts as u32 / 3, seeds);
                        Ok((Some(t), cut.whole.map_or("short".to_string(), |why| format!("whole: {why}"))))
                    });
                    let mut all = all.lock().unwrap();
                    let what = match one {
                        Ok((t, what)) => {
                            if let Some(t) = t {
                                if t.wrong > 0 {
                                    println!("DIFFERS {ms}: {} of {} corners; {}", t.wrong, t.corners, t.first.as_deref().unwrap_or(""));
                                    all.2 += 1;
                                }
                                all.0.add(&t);
                            }
                            what
                        }
                        Err(e) => {
                            let e = e.0.lines().next().unwrap_or("").chars().take(110).collect::<String>();
                            println!("not checked {ms}: {e}");
                            format!("not checked: {e}")
                        }
                    };
                    *all.1.entry(what).or_default() += 1;
                }
            });
        }
    });
    let (t, kinds, differ) = all.into_inner().unwrap();
    for (what, n) in &kinds {
        println!("{n:6}  {what}");
    }
    println!("{} mesh shaders, {} corners compared ({} of a triangle, {} without an end), {} differ in {} shaders, {:.1} s",
             names.len(), t.corners, t.live, t.unfinished, t.wrong, differ, t0.elapsed().as_secs_f64());
    for (k, what) in ["corner of a triangle", "empty slot"].iter().enumerate() {
        let n = if k == 0 { t.live } else { t.corners - t.live - t.unfinished }.max(1) as f64;
        let [[a0, m0], [a1, m1]] = t.cost[k];
        println!("  {what}: {:.0} steps and {:.1} reads before, {:.0} and {:.1} now", a0 as f64 / n, m0 as f64 / n, a1 as f64 / n, m1 as f64 / n);
        let middle = |w: usize| {
            let mut v: Vec<f64> = t.ratios.iter().filter_map(|r| r[2 * k + w]).collect();
            v.sort_by(f64::total_cmp);
            v.get(v.len() / 2).map_or(0.0, |x| 100.0 * x)
        };
        println!("    the middle shader: {:.0} % of the steps, {:.0} % of the reads", middle(0), middle(1));
    }
    if differ > 0 { Err(format!("{differ} shaders differ")) } else { Ok(()) }
}

/// `export`: up to `want` mesh shaders the card test can run (check::simple), each as both corner shaders and a line
/// of list.txt: name, pixel shader or -, vertices a group, seed of the memory, share of corners that draw.
fn export_main(dump: &Path, out: &Path, jobs: usize, want: usize) -> Result<(), String> {
    fs::create_dir_all(out).map_err(|e| e.to_string())?;
    let mut pairs: Vec<String> = fs::read_dir(dump).map_err(|e| format!("{}: {e}", dump.display()))?
        .filter_map(|e| e.ok()?.file_name().to_str()?.strip_suffix(".pair").map(String::from))
        .collect();
    // With a pixel shader first, one pair a mesh shader; spread over all of them.
    pairs.sort_by_key(|p| (p.ends_with("_none"), p.clone()));
    let mut seen = std::collections::HashSet::new();
    pairs.retain(|p| seen.insert(p.split('_').next().unwrap().to_string()));
    pairs.sort_by_key(|p| p.chars().rev().collect::<String>());
    let (next, lines) = (AtomicUsize::new(0), Mutex::new(vec![]));
    std::thread::scope(|s| {
        for _ in 0..jobs.max(1) {
            s.spawn(|| {
                let Ok(dxc) = Dxc::load(&exe_dir()) else { return };
                while let Some(pair) = pairs.get(next.fetch_add(1, Ordering::Relaxed)) {
                    if lines.lock().unwrap().len() >= want {
                        return;
                    }
                    let (ms, ps) = pair.split_once('_').unwrap();
                    let one = guarded(|| {
                        let ll = ir::lower_native16(&disassemble(&dxc, &read(&dump.join(format!("{ms}.ms.dxil")))?)?)?;
                        if ir::corner_blocker(&ll)?.is_some() {
                            return Ok(None);
                        }
                        let (whole, meta) = ir::convert_ms_to_corner_vs(&ll, false)?;
                        let p = check::Program::read(&whole)?;
                        if !check::simple(&whole, &p) {
                            return Ok(None);
                        }
                        let (seed, share) = check::busiest(&p, meta.verts as u32 / 3, 8, 60);
                        if share < 0.05 {
                            return Ok(None);
                        }
                        for (name, short) in [("old", false), ("new", true)] {
                            write(&out.join(format!("{ms}.{name}.dxil")), assemble(&dxc, &ir::convert_ms_to_corner_vs(&ll, short)?.0)?)?;
                        }
                        Ok(Some(format!("{ms} {} {} {seed} {share:.2}", if ps == "none" { "-" } else { ps }, meta.verts)))
                    });
                    if let Ok(Some(line)) = one {
                        lines.lock().unwrap().push(line);
                    }
                }
            });
        }
    });
    let mut lines = lines.into_inner().unwrap();
    lines.sort();
    println!("{} mesh shaders for the card test", lines.len());
    write(&out.join("list.txt"), lines.join("\n") + "\n").map_err(|e| e.0)
}

/// `recipes`: the recipe of every dumped mesh shader's indices (recipe.rs), held against `seeds` made-up memories, and
/// how many programs have each. The index halves of those without one go to `out`.
fn recipes_main(dump: &Path, out: &Path, jobs: usize, seeds: u32, every: usize) -> Result<(), String> {
    let mut names: Vec<String> = fs::read_dir(dump).map_err(|e| format!("{}: {e}", dump.display()))?
        .filter_map(|e| e.ok()?.file_name().to_str()?.strip_suffix(".ms.dxil").map(String::from))
        .collect();
    names.sort();
    let names: Vec<String> = names.into_iter().step_by(every.max(1)).collect();
    let all = Mutex::new(vec![]);
    on_threads(jobs, &names, |dxc, ms| {
        let one = guarded(|| {
            let ll = ir::lower_native16(&disassemble(dxc, &read(&dump.join(format!("{ms}.ms.dxil")))?)?)?;
            let ll = ir::lone_thread(&ll).unwrap_or(ll);
            if let Some(why) = ir::corner_blocker(&ll)? {
                return Ok((format!("no corner form: {}", why.split('(').next().unwrap_or("")), String::new()));
            }
            let (_, meta) = ir::convert_ms_to_corner_vs(&ll, true)?;
            let Some(half) = meta.half else { return Ok((format!("whole index half: {}", meta.whole.unwrap_or("")), String::new())) };
            Ok(match recipe::find(&half, seeds)? {
                Some(r) => (r.text(), String::new()),
                None => ("no recipe".into(), half),
            })
        });
        let one = one.unwrap_or_else(|e| (format!("failed: {}", e.0.lines().next().unwrap_or("")), String::new()));
        all.lock().unwrap().push((ms.clone(), one.0, one.1));
    })?;
    let mut all = all.into_inner().unwrap();
    all.sort();
    let mut kinds: HashMap<&str, usize> = HashMap::new();
    for (_, what, _) in &all {
        *kinds.entry(what).or_default() += 1;
    }
    let mut kinds: Vec<_> = kinds.into_iter().collect();
    kinds.sort_by_key(|k| (std::cmp::Reverse(k.1), k.0));
    for (what, n) in &kinds {
        println!("{n:6}  {what}");
    }
    println!("{} mesh shaders, {} with a recipe", all.len(), all.iter().filter(|a| a.1.starts_with("ix ")).count());
    let without: Vec<String> = all.iter().filter(|a| !a.2.is_empty()).map(|a| format!("=== {}\n{}\n", a.0, a.2)).collect();
    let one: Vec<String> = all.iter().map(|a| format!("{}\t{}\n", a.0, a.1)).collect();
    write(&out.with_extension("tsv"), one.concat()).map_err(|e| e.0)?;
    write(out, without.concat()).map_err(|e| e.0)
}

/// The corner pass over every dumped pair (the first `limit`), on `jobs` threads.
fn corner_main(dump: &Path, cache: &Path, out: &Path, jobs: usize, limit: usize) -> Result<(), String> {
    let t0 = Instant::now();
    fs::create_dir_all(out).map_err(|e| e.to_string())?;
    let mut pairs: Vec<String> = fs::read_dir(dump).map_err(|e| format!("{}: {e}", dump.display()))?
        .filter_map(|e| e.ok()?.file_name().to_str()?.strip_suffix(".pair").map(String::from))
        .filter(|p| p.split('_').count() == 2)
        .collect();
    pairs.sort();
    pairs.truncate(limit);
    let next = AtomicUsize::new(0);
    let (made, refused, failed) = (AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0));
    let load_err = Mutex::new(None);
    std::thread::scope(|s| {
        for _ in 0..jobs.max(1).min(pairs.len().max(1)) {
            s.spawn(|| {
                let dxc = match Dxc::load(&exe_dir()) {
                    Ok(d) => d,
                    Err(e) => {
                        *load_err.lock().unwrap() = Some(e);
                        return;
                    }
                };
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(pair) = pairs.get(i) else { return };
                    let (ms, ps) = pair.split_once('_').unwrap();
                    match guarded(|| corner_pair(&dxc, dump, cache, out, ms, ps)) {
                        Ok(line) if line.is_empty() => {}
                        Ok(line) => {
                            if line.contains(": corner VS") { &made } else { &refused }.fetch_add(1, Ordering::Relaxed);
                            println!("{line}");
                        }
                        Err(e) => {
                            failed.fetch_add(1, Ordering::Relaxed);
                            println!("FAIL corner {pair}: {e}");
                        }
                    }
                }
            });
        }
    });
    if let Some(e) = load_err.lock().unwrap().take() {
        return Err(e);
    }
    println!("corner: {} made, {} refused, {} failed of {} pairs in {:.1} s", made.load(Ordering::Relaxed),
             refused.load(Ordering::Relaxed), failed.load(Ordering::Relaxed), pairs.len(), t0.elapsed().as_secs_f64());
    Ok(())
}

/// `all`: every dumped pair converted into `out` (a new cache directory) on `jobs` threads, the v10
/// conversion and then the corner one beside it. For making a whole cache again, with other settings
/// (MESHEMU_EXACT), while the one in use stays as it is.
fn all_main(dump: &Path, out: &Path, jobs: usize, limit: usize) -> Result<(), String> {
    let t0 = Instant::now();
    fs::create_dir_all(out).map_err(|e| e.to_string())?;
    let mut pairs: Vec<String> = fs::read_dir(dump).map_err(|e| format!("{}: {e}", dump.display()))?
        .filter_map(|e| e.ok()?.file_name().to_str()?.strip_suffix(".pair").map(String::from))
        .filter(|p| p.split('_').count() == 2)
        .collect();
    pairs.sort();
    pairs.truncate(limit);
    let next = AtomicUsize::new(0);
    let (made, corners, failed) = (AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0));
    let load_err = Mutex::new(None);
    std::thread::scope(|s| {
        for _ in 0..jobs.max(1).min(pairs.len().max(1)) {
            s.spawn(|| {
                let dxc = match Dxc::load(&exe_dir()) {
                    Ok(d) => d,
                    Err(e) => {
                        *load_err.lock().unwrap() = Some(e);
                        return;
                    }
                };
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(pair) = pairs.get(i) else { return };
                    let (ms, ps) = pair.split_once('_').unwrap();
                    match guarded(|| convert_pair(&dxc, dump, out, ms, ps)) {
                        Ok(_) => {
                            made.fetch_add(1, Ordering::Relaxed);
                            match guarded(|| corner_pair(&dxc, dump, out, out, ms, ps)) {
                                Ok(line) if line.contains(": corner VS") => {
                                    corners.fetch_add(1, Ordering::Relaxed);
                                }
                                Ok(_) => {}
                                Err(e) => println!("FAIL corner {pair}: {e}"),
                            }
                        }
                        Err(e) => {
                            failed.fetch_add(1, Ordering::Relaxed);
                            println!("FAIL {pair}: {e}");
                        }
                    }
                    let done = made.load(Ordering::Relaxed) + failed.load(Ordering::Relaxed);
                    if done % 500 == 0 {
                        println!("  {done} of {} pairs, {:.0} s", pairs.len(), t0.elapsed().as_secs_f64());
                    }
                }
            });
        }
    });
    if let Some(e) = load_err.lock().unwrap().take() {
        return Err(e);
    }
    println!("all: {} converted ({} with a corner VS), {} failed of {} pairs in {:.1} s{}", made.load(Ordering::Relaxed),
             corners.load(Ordering::Relaxed), failed.load(Ordering::Relaxed), pairs.len(), t0.elapsed().as_secs_f64(),
             if env_set("MESHEMU_EXACT") { ", multiply-adds exact" } else { "" });
    Ok(())
}

// ------------------------------------------------------------------------------------------------
// --lower16 (convert.py --lower16)
// ------------------------------------------------------------------------------------------------

/// --lower16 also removes barycentrics: the proxy sends every shader the GPU rejects for either feature here.
fn lower16(dxc: &Dxc, container: &[u8], dst: &Path) -> ir::R<()> {
    let ll = ir::lower_native16(&ir::remove_barycentrics(&disassemble(dxc, container)?)?)?;
    write(&with_ext(dst, ".ll"), &ll)?;
    let tmp = with_ext(dst, ".tmp");
    write(&tmp, assemble(dxc, &ll)?)?;
    fs::rename(&tmp, dst).map_err(err)
}

/// --opt: the packed 8-bit dot products written out (ir::expand_dot4); bit-exact, much faster on Pascal.
fn opt(dxc: &Dxc, container: &[u8], dst: &Path) -> ir::R<()> {
    let ll = ir::expand_dot4(&disassemble(dxc, container)?)?;
    let tmp = with_ext(dst, ".tmp");
    write(&tmp, assemble(dxc, &ll)?)?;
    fs::rename(&tmp, dst).map_err(err)
}

// ------------------------------------------------------------------------------------------------
// precache: every mesh shader in the game's pak
// ------------------------------------------------------------------------------------------------

fn precache_ms(dxc: &Dxc, container: &[u8], out: &Path, id: &str) -> ir::R<Result<u64, String>> {
    let ms_ll = ir::lower_native16(&disassemble(dxc, container)?)?;
    let ms_ll = if env_set("MESHEMU_EXACT") { ir::unfuse_mad(&ms_ll) } else { ms_ll };
    if let Some(why) = ir::vs_mode_blocker(&ms_ll)? {
        return Ok(Err(why));
    }
    let vs = match ir::convert_ms_to_vs(&ms_ll).and_then(|ll| assemble(dxc, &ll)) {
        Ok(vs) => vs,
        // The whole error on one line: unlike convert.py's log, .blocked is read to find out why.
        Err(e) => {
            let lines: Vec<&str> = e.0.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
            return Ok(Err(lines.join(" | ").chars().take(400).collect()));
        }
    };
    let (cs_ll, meta, _) = ir::convert_ms(&ms_ll, None, true)?;
    write(&out.join(format!("{id}.cs12.dxil")), assemble(dxc, &cs_ll)?)?;
    write(&out.join(format!("{id}.meta12")), meta.file())?;
    let vs_out = out.join(format!("{id}.vs12.dxil"));
    let tmp = with_ext(&vs_out, ".tmp");
    write(&tmp, &vs)?;
    fs::rename(&tmp, &vs_out).map_err(err)?; // last: its presence marks the shader as converted
    Ok(Ok(meta.max_groups as u64))
}

/// Runs f, turning a panic (a converter bug on an unexpected shader) into an error for that shader only.
fn guarded<T>(f: impl FnOnce() -> ir::R<T>) -> ir::R<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or_else(|p| {
        let msg = p.downcast_ref::<&str>().map(|s| s.to_string())
            .or_else(|| p.downcast_ref::<String>().cloned())
            .unwrap_or_default();
        Err(ConvertError(format!("converter panic: {msg}")))
    })
}

fn file_stamp(p: &Path) -> String {
    match fs::metadata(p) {
        Ok(m) => {
            let t = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
            format!("{} {t}", m.len())
        }
        Err(_) => "missing".into(),
    }
}

enum Job {
    Mesh(String, Vec<u8>),
    Lower16(String, Vec<u8>),
}

#[derive(Default)]
struct Stats {
    vs_mode: usize,
    blocked: Vec<(String, String)>,
    failed: Vec<(String, String)>,
    lowered: usize,
}

fn precache_main(game: &Path, out: &Path, want_lower16: bool, jobs: usize) -> Result<(), String> {
    let t0 = Instant::now();
    let root = pak::find_game_root(game).ok_or_else(|| format!("no {} above {}", pak::PAK, game.display()))?;
    fs::create_dir_all(out.join("lower16")).map_err(|e| e.to_string())?;
    let tool = format!("meshemu-conv {} abi10 exe {}", env!("CARGO_PKG_VERSION"),
                       std::env::current_exe().map_or("?".into(), |p| file_stamp(&p)));
    let stamp = format!("{tool}\npak {}\nlower16 {want_lower16}\n", file_stamp(&root.join(pak::PAK)));
    let stamp_path = out.join("stamp.txt");
    let old = fs::read_to_string(&stamp_path).unwrap_or_default();
    if old == stamp {
        println!("precache up to date");
        return Ok(());
    }
    if old.lines().next() != Some(tool.as_str()) {
        // A different converter build: its outputs may differ, so start over.
        let mut removed = 0;
        for dir in [out.to_path_buf(), out.join("lower16")] {
            for e in fs::read_dir(&dir).map_err(|e| e.to_string())?.flatten() {
                if e.path().is_file() && fs::remove_file(e.path()).is_ok() {
                    removed += 1;
                }
            }
        }
        if removed > 0 {
            println!("converter changed: removed {removed} old precache files");
        }
    }

    let shaders = pak::shaders(&root)?;
    let mut seen = std::collections::HashSet::new();
    let (mut todo, mut have, mut mesh) = (Vec::new(), 0, 0);
    for c in shaders {
        let id = pak::shader_id(&c);
        if !seen.insert(id.clone()) {
            continue;
        }
        let (kind, flags) = pak::classify(&c);
        if kind == Some(pak::KIND_MS) {
            mesh += 1;
            if out.join(format!("{id}.vs12.dxil")).exists() || out.join(format!("{id}.blocked")).exists() {
                have += 1;
            } else {
                todo.push(Job::Mesh(id, c));
            }
        } else if want_lower16 && flags & pak::NEEDS_NATIVE16 != 0 {
            if !out.join("lower16").join(format!("{id}.dxil")).exists() {
                todo.push(Job::Lower16(id, c));
            }
        }
    }
    println!("{} unique shaders in the pak, {mesh} mesh shaders ({have} already done), {} to convert",
             seen.len(), todo.len());

    let next = AtomicUsize::new(0);
    let done = AtomicUsize::new(0);
    let stats = Mutex::new(Stats::default());
    let total = todo.len();
    let load_err = Mutex::new(None);
    std::thread::scope(|s| {
        for _ in 0..jobs.max(1).min(total.max(1)) {
            s.spawn(|| {
                let dxc = match Dxc::load(&exe_dir()) {
                    Ok(d) => d,
                    Err(e) => {
                        *load_err.lock().unwrap() = Some(e);
                        return;
                    }
                };
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(job) = todo.get(i) else { break };
                    match job {
                        Job::Mesh(id, c) => {
                            let r = guarded(|| precache_ms(&dxc, c, out, id));
                            let mut st = stats.lock().unwrap();
                            match r {
                                Ok(Ok(_)) => st.vs_mode += 1,
                                Ok(Err(why)) => {
                                    let _ = fs::write(out.join(format!("{id}.blocked")), format!("{why}\n"));
                                    st.blocked.push((id.clone(), why));
                                }
                                Err(e) => {
                                    let _ = fs::write(out.join(format!("{id}.blocked")), format!("FAIL {e}\n"));
                                    st.failed.push((id.clone(), e.0));
                                }
                            }
                        }
                        Job::Lower16(id, c) => {
                            let r = guarded(|| lower16(&dxc, c, &out.join("lower16").join(format!("{id}.dxil"))));
                            let mut st = stats.lock().unwrap();
                            match r {
                                Ok(()) => st.lowered += 1,
                                Err(e) => st.failed.push((format!("lower16 {id}"), e.0)),
                            }
                        }
                    }
                    let d = done.fetch_add(1, Ordering::Relaxed) + 1;
                    if d % 250 == 0 || d == total {
                        println!("{d}/{total} shaders");
                    }
                }
            });
        }
    });
    if let Some(e) = load_err.into_inner().unwrap() {
        return Err(e);
    }
    let st = stats.into_inner().unwrap();
    let mut reasons = std::collections::BTreeMap::new();
    for (_, why) in &st.blocked {
        *reasons.entry(why.as_str()).or_insert(0) += 1;
    }
    for (why, n) in &reasons {
        println!("  {n} mesh shaders need per-pair conversion: {why}");
    }
    for (id, e) in &st.failed {
        println!("FAIL {id}: {}", e.lines().next().unwrap_or(""));
    }
    println!("precache: {} VS mode, {} per-pair, {} lowered 16-bit, {} failed, {:.1} s",
             st.vs_mode, st.blocked.len(), st.lowered, st.failed.len(), t0.elapsed().as_secs_f64());
    // A failed shader may succeed with a later converter, which changes the stamp anyway.
    fs::write(&stamp_path, stamp).map_err(|e| e.to_string())?;
    Ok(())
}

/// `extract <game dir> <out dir> [id...]`: writes the pak's containers (all, or the given ids) as <id>.dxil.
fn extract_main(game: &Path, out: &Path, ids: &[&str]) -> Result<(), String> {
    let root = pak::find_game_root(game).ok_or_else(|| format!("no {} above {}", pak::PAK, game.display()))?;
    fs::create_dir_all(out).map_err(|e| e.to_string())?;
    let mut n = 0;
    for c in pak::shaders(&root)? {
        let id = pak::shader_id(&c);
        if ids.is_empty() || ids.contains(&id.as_str()) {
            fs::write(out.join(format!("{id}.dxil")), &c).map_err(|e| e.to_string())?;
            n += 1;
        }
    }
    println!("{n} containers written");
    Ok(())
}

fn main() {
    // meshemu\wave-reads-all.txt (next to tools\) turns on MESHEMU_WAVE_READS=all (ir::vs_mode_blocker).
    if exe_dir().join("..").join("wave-reads-all.txt").exists() {
        std::env::set_var("MESHEMU_WAVE_READS", "all");
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let usage = "usage: meshemu-conv [convert] <dump> <cache> [--jobs N] | --lower16 <in> <out> | --opt <in> <out> | \
                 precache <game dir> <out dir> [--lower16] [--jobs N] | corner <dump> <cache> [--out <dir>] [--jobs N] [--limit N] | \
                 all <dump> <new cache> [--jobs N] [--limit N] | check <dump> [--jobs N] [--every N] [--seeds N]";
    let r = match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["--opt", src, dst] => {
            let name = Path::new(src).file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned());
            let r = Dxc::load(&exe_dir()).map_err(ConvertError)
                .and_then(|dxc| guarded(|| opt(&dxc, &read(Path::new(src))?, Path::new(dst))));
            match r {
                Ok(()) => {
                    println!("optimized {name}");
                    Ok(())
                }
                Err(e) => {
                    println!("FAIL opt {name}: {e}");
                    std::process::exit(1);
                }
            }
        }
        ["--lower16", src, dst] => {
            let name = Path::new(src).file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned());
            let r = Dxc::load(&exe_dir()).map_err(ConvertError)
                .and_then(|dxc| guarded(|| lower16(&dxc, &read(Path::new(src))?, Path::new(dst))));
            match r {
                Ok(()) => {
                    println!("lowered {name}");
                    Ok(())
                }
                Err(e) => {
                    println!("FAIL lower16 {name}: {e}");
                    std::process::exit(1);
                }
            }
        }
        ["precache", game, out, rest @ ..] => {
            let mut lower16 = false;
            let mut jobs = std::thread::available_parallelism().map_or(4, |n| n.get());
            let mut it = rest.iter();
            let mut bad = false;
            while let Some(a) = it.next() {
                match *a {
                    "--lower16" => lower16 = true,
                    "--jobs" => match it.next().and_then(|n| n.parse().ok()) {
                        Some(n) => jobs = n,
                        None => bad = true,
                    },
                    _ => bad = true,
                }
            }
            if bad { Err(usage.to_string()) } else { precache_main(Path::new(game), Path::new(out), lower16, jobs) }
        }
        ["extract", game, out, ids @ ..] => extract_main(Path::new(game), Path::new(out), ids),
        // Diagnostics: container -> LLVM text, and LLVM text -> validated container.
        ["disasm", src, dst] => Dxc::load(&exe_dir())
            .and_then(|dxc| disassemble(&dxc, &read(Path::new(src)).map_err(|e| e.0)?).map_err(|e| e.0))
            .and_then(|ll| write(Path::new(dst), ll).map_err(|e| e.0)),
        ["asm", src, dst] => Dxc::load(&exe_dir())
            .and_then(|dxc| assemble(&dxc, &String::from_utf8_lossy(&read(Path::new(src)).map_err(|e| e.0)?)).map_err(|e| e.0))
            .and_then(|c| write(Path::new(dst), c).map_err(|e| e.0)),
        ["corner", dump, cache, rest @ ..] => {
            let mut jobs = std::thread::available_parallelism().map_or(4, |n| n.get());
            let (mut limit, mut out, mut bad) = (usize::MAX, PathBuf::from(cache), false);
            let mut it = rest.iter();
            while let Some(a) = it.next() {
                match (*a, it.next()) {
                    ("--jobs", Some(n)) => jobs = n.parse().unwrap_or(jobs),
                    ("--limit", Some(n)) => limit = n.parse().unwrap_or(limit),
                    ("--out", Some(dir)) => out = PathBuf::from(dir),
                    _ => bad = true,
                }
            }
            if bad { Err(usage.to_string()) } else { corner_main(Path::new(dump), Path::new(cache), &out, jobs, limit) }
        }
        ["all", dump, out, rest @ ..] => {
            let mut jobs = std::thread::available_parallelism().map_or(4, |n| n.get());
            let (mut limit, mut bad) = (usize::MAX, false);
            let mut it = rest.iter();
            while let Some(a) = it.next() {
                match (*a, it.next()) {
                    ("--jobs", Some(n)) => jobs = n.parse().unwrap_or(jobs),
                    ("--limit", Some(n)) => limit = n.parse().unwrap_or(limit),
                    _ => bad = true,
                }
            }
            if bad { Err(usage.to_string()) } else { all_main(Path::new(dump), Path::new(out), jobs, limit) }
        }
        ["recipes", dump, out, seeds, every] => {
            recipes_main(Path::new(dump), Path::new(out), 12, seeds.parse().unwrap_or(RECIPE_SEEDS), every.parse().unwrap_or(1))
        }
        ["export", dump, out, want] => export_main(Path::new(dump), Path::new(out), 8, want.parse().unwrap_or(40)),
        ["check", dump, rest @ ..] => {
            let (mut jobs, mut step, mut seeds) = (std::thread::available_parallelism().map_or(4, |n| n.get()), 1usize, 4u32);
            let mut it = rest.iter();
            let mut bad = false;
            while let Some(a) = it.next() {
                match (*a, it.next().and_then(|n| n.parse::<usize>().ok())) {
                    ("--jobs", Some(n)) => jobs = n,
                    ("--every", Some(n)) => step = n,
                    ("--seeds", Some(n)) => seeds = n as u32,
                    _ => bad = true,
                }
            }
            if bad { Err(usage.to_string()) } else { check_main(Path::new(dump), jobs, step, seeds) }
        }
        ["convert", dump, cache] | [dump, cache] => convert_main(Path::new(dump), Path::new(cache), game_jobs()),
        ["convert", dump, cache, "--jobs", n] | [dump, cache, "--jobs", n] => match n.parse() {
            Ok(jobs) => convert_main(Path::new(dump), Path::new(cache), jobs),
            Err(_) => Err(usage.to_string()),
        },
        _ => Err(usage.to_string()),
    };
    if let Err(e) = r {
        eprintln!("{e}");
        std::process::exit(2);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked(pairs: &[(&str, bool)]) -> Vec<Asked> {
        pairs.iter().map(|&(pair, own)| Asked { pair: pair.into(), own }).collect()
    }

    fn made(vs: &[&str], corner_said: &[&str]) -> Made {
        let set = |l: &[&str]| l.iter().map(|s| s.to_string()).collect();
        Made { vs: set(vs), corner_said: set(corner_said) }
    }

    fn names(l: &[Asked]) -> Vec<&str> {
        l.iter().map(|a| a.pair.as_str()).collect()
    }

    #[test]
    fn one_pair_of_a_mesh_shader_is_enough_and_the_last_asked_for_comes_first() {
        let list = asked(&[("b_9", false), ("a_3", false), ("b_2", false), ("a_1", false)]);
        assert_eq!(names(&to_convert(&list, &made(&[], &[]), true, |_| true)), ["b_9", "a_3"]);
        // Converted once, with a pixel shader nobody asks for now: it serves the rest.
        assert_eq!(names(&to_convert(&list, &made(&["b_0"], &["b_0"]), true, |_| true)), ["a_3"]);
        assert!(to_convert(&list, &made(&["b_0", "a_0"], &["b_0", "a_0"]), true, |_| true).is_empty());
    }

    #[test]
    fn a_conversion_through_scratch_serves_only_its_own_pair() {
        let list = asked(&[("a_3", false), ("a_2", false), ("a_1", false)]);
        assert_eq!(names(&to_convert(&list, &made(&["a_1"], &["a_1"]), true, |_| false)), ["a_3", "a_2"]);
        // One that does among several: enough.
        let both = made(&["a_1", "a_0"], &["a_1", "a_0"]);
        assert!(to_convert(&list, &both, true, |p| p == "a_0").is_empty());
    }

    #[test]
    fn a_pair_the_proxy_wants_for_itself_is_made_though_another_serves() {
        let list = asked(&[("a_2", true), ("a_1", false)]);
        assert_eq!(names(&to_convert(&list, &made(&["a_0"], &["a_0"]), true, |_| true)), ["a_2"]);
        assert!(to_convert(&list, &made(&["a_0", "a_2"], &["a_0", "a_2"]), true, |_| true).is_empty());
    }

    #[test]
    fn a_pair_cut_off_before_its_corner_form_is_finished() {
        let list = asked(&[("a_1", false)]);
        assert_eq!(names(&to_convert(&list, &made(&["a_1"], &[]), true, |_| true)), ["a_1"]);
        assert!(to_convert(&list, &made(&["a_1"], &[]), false, |_| true).is_empty());
        // It does not stand for its mesh shader until then.
        let list = asked(&[("a_2", false)]);
        assert_eq!(names(&to_convert(&list, &made(&["a_1"], &[]), true, |_| true)), ["a_2"]);
    }
}

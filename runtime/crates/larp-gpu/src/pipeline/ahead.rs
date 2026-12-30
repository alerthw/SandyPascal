//! What a bind reads of a host pipeline, asked for as soon as the title sets
//! the pipeline (`Live::Translation`).
//!
//! It is some eighty lines of the processor's caches, in blocks found one
//! through the other: the pipeline, its stages, their shaders, plans and
//! lists. The title's lists set seven hundred pipelines a frame, and most of
//! what those are made of has left the caches since the frame before: the
//! bind waited for one block after the other, a twentieth of the time that
//! translating takes. Now they are asked for in the order it reads them, a
//! portion as the pipeline is set and the others while the title sets its
//! tables and in the bind itself (`crate::draw`, `ask_pipeline`).
//!
//! None of it moves or changes while the pipeline lives. And these are hints,
//! which read nothing: one for a place that is gone does no harm.

use std::ops::Range;
use std::slice::from_ref;

use windows::core::Interface;

use super::super::{This, make, pipeline};
use super::{HostPipeline, Stage, StageViews, ViewGroup};

/// The size of a line.
const LINE: usize = 64;
/// The most runs of lines kept of a pipeline.
const RUNS: usize = 64;
/// The most lines asked for of one list: the processor finds those after
/// them by itself.
const MOST: usize = 8;
/// The lines a portion has at least: runs are added to it until it does. No
/// run is longer. A processor has only so many places for lines on their way
/// (22 in a Ryzen 3000) and drops a hint that finds none free: of 16 at once
/// none was lost there, of 32 a third, of 48 half.
const PORTION: usize = 8;
/// Where in a run the count of its lines is, above the number of the first.
const COUNT: u32 = 52;

/// Hints for the first portion of what a bind reads of the pipeline that a list
/// set (`from` 0) or the next. Returns what to go on with, 0 after the last.
#[inline]
pub(crate) fn prefetch(this: This, from: u8) -> u8 {
    if this.is_null() || !crate::live::on(crate::live::Live::Translation) {
        return 0;
    }
    let p = pipeline(this);
    if from == 0 {
        // The host pipeline lies in what it is made from. (And the last of the
        // title's, whose first lines the caller has just read.)
        ask(lines_of(from_ref(&*p.host)));
        ask(lines_of(from_ref(&p.skip)));
        return 1;
    }
    make::peek(&p.host).map_or(0, |host| go_on(host, from))
}

/// Portion `from` (1 and on) of a finished pipeline; the first time only notes
/// where its lines are.
#[inline]
fn go_on(host: &HostPipeline, from: u8) -> u8 {
    let Some(ahead) = host.ahead.get() else {
        let _ = host.ahead.set(Ahead::of(host));
        return 0;
    };
    ahead.portion(&host.stages, from)
}

/// The numbers of the lines that `what` lies in.
#[inline]
fn lines_of<T>(what: &[T]) -> Range<usize> {
    let (at, bytes) = (what.as_ptr() as usize, size_of_val(what));
    at / LINE..(at + bytes).div_ceil(LINE)
}

/// Asks for the lines of these numbers.
#[inline]
fn ask(lines: Range<usize>) {
    #[cfg(target_arch = "x86_64")]
    for line in lines {
        use core::arch::x86_64::{_MM_HINT_T0, _mm_prefetch};
        // SAFETY: a hint, which reads nothing: any address will do.
        unsafe { _mm_prefetch::<_MM_HINT_T0>(std::ptr::without_provenance(line * LINE)) };
    }
    #[cfg(not(target_arch = "x86_64"))]
    let _ = lines;
}

/// Where what a bind reads of a host pipeline lies, but for the pipeline
/// itself and its stages: runs of lines, in the order it comes to them.
pub(super) struct Ahead(Vec<u64>);

impl Ahead {
    fn of(host: &HostPipeline) -> Self {
        let mut all = Self(Vec::with_capacity(RUNS));
        all.whole(&host.view_uses);
        // What the list becomes a user of: where the counts are.
        let counts = 2 * size_of::<usize>();
        let kept = [&host.root_unk, &host.pso_unk].into_iter().flatten().map(Interface::as_raw);
        for object in [host.root.as_raw(), host.pso.as_raw()].into_iter().chain(kept) {
            all.lines(object as usize, counts, 1);
        }
        all.lines(host.name.as_ptr() as usize - counts, counts, 1);
        for (i, stage) in host.stages.iter().enumerate() {
            all.stage(stage, host.view_uses.get(i));
        }
        all.0.shrink_to_fit();
        all
    }

    fn stage(&mut self, stage: &Stage, views: Option<&StageViews>) {
        let (shader, plan, t) = (&stage.shader, &stage.plan, stage.translated());
        self.whole(from_ref(&**plan));
        self.list(from_ref(&shader.compile_started));
        self.list(from_ref(&shader.ambient));
        // (Of the translation, which is long, only these. Its first word says
        // whether there is one.)
        self.lines(std::ptr::from_ref(t) as usize, 1, 1);
        self.list(from_ref(&t.stores));
        self.list(from_ref(&t.replaced));
        self.list(from_ref(&t.host.packed_shifts));
        self.list(from_ref(&t.host.half_views));
        self.list(from_ref(&t.host.user_data));
        if let Some(views) = views {
            use ViewGroup::{BundleSrv, Cbv, Inline, RootSrv, TableSrv};
            [RootSrv, TableSrv, BundleSrv, Cbv, Inline].into_iter().for_each(|group| self.list(views.group(group)));
            self.list(&views.list_sources);
        }
        if plan.lists {
            self.list(&plan.tables);
            for table in &plan.tables {
                self.list(&table.named);
                self.list(&table.named_bits);
                self.list(&table.slot_bits);
                self.list(&table.indexed);
            }
        } else {
            self.list(&plan.samplers);
        }
        self.list(&stage.promoted_srvs);
        self.list(&stage.promoted_table_srvs);
        self.list(&stage.promoted_table_uavs);
        for bundle in [&stage.promoted_bundle, &stage.promoted_uav_bundle].into_iter().flatten() {
            self.list(&bundle.entries);
        }
        self.list(&stage.promoted_samplers);
        self.list(&t.host.user_data);
        self.list(&stage.root_cbvs);
        self.list(&stage.root_srvs);
        self.list(&stage.promoted_cbvs);
        self.list(&stage.root_uavs);
    }

    fn whole<T>(&mut self, what: &[T]) {
        self.lines(what.as_ptr() as usize, size_of_val(what), usize::MAX);
    }

    fn list<T>(&mut self, what: &[T]) {
        self.lines(what.as_ptr() as usize, size_of_val(what), MOST);
    }

    /// Adds the lines that `bytes` bytes at `at` lie in, `most` of them at
    /// most: each once, and none without a place left for it.
    fn lines(&mut self, at: usize, bytes: usize, most: usize) {
        if bytes == 0 {
            return;
        }
        for line in (at / LINE..=(at + bytes - 1) / LINE).take(most) {
            if self.runs().any(|run| run.contains(&line)) {
                continue;
            }
            let next = self.runs().position(|run| run.end == line && run.len() < PORTION);
            if let Some(run) = next {
                self.0[run] += 1 << COUNT;
            } else if self.0.len() < RUNS {
                self.0.push(line as u64 | 1 << COUNT);
            }
        }
    }

    /// The numbers of each run's lines.
    #[inline]
    fn runs(&self) -> impl Iterator<Item = Range<usize>> + '_ {
        self.0.iter().map(|&run| {
            let first = (run & ((1 << COUNT) - 1)) as usize;
            first..first + (run >> COUNT) as usize
        })
    }

    /// Asks for portion `from` of a host pipeline of these stages, from 1 (its
    /// stages, and the list of the others) on. Returns the next, 0 after the last.
    #[inline]
    fn portion(&self, stages: &[Stage], from: u8) -> u8 {
        if from == 1 {
            ask(lines_of(stages));
            ask(lines_of(&self.0));
            return 2;
        }
        self.ask(usize::from(from) - 2).map_or(0, |next| next as u8 + 2)
    }

    /// Asks for the lines from run `from` on until they are a portion. Returns
    /// the run to go on with, if there is one.
    #[inline]
    fn ask(&self, from: usize) -> Option<usize> {
        let mut lines = 0;
        for (i, run) in self.runs().enumerate().skip(from) {
            if lines >= PORTION {
                return Some(i);
            }
            lines += run.len();
            ask(run);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::binding_stage;
    use super::*;

    fn none() -> Ahead {
        Ahead(Vec::new())
    }

    #[test]
    fn each_line_is_asked_for_once_and_in_the_order_it_is_read() {
        let mut all = none();
        assert_eq!(all.runs().count(), 0);
        // Three lines, of the first four bytes and of the last one.
        all.lines(10 * LINE + 60, 4 + LINE + 1, usize::MAX);
        all.lines(11 * LINE + 3, 1, usize::MAX);
        all.lines(5 * LINE, LINE, usize::MAX);
        all.lines(12 * LINE, 3 * LINE, usize::MAX);
        all.lines(77 * LINE, 0, usize::MAX);
        all.lines(100 * LINE, 100 * LINE, 3);
        assert_eq!(all.runs().collect::<Vec<_>>(), [10..15, 5..6, 100..103]);
        // Without room for another run the ones there are still grow.
        (0..100).for_each(|i| all.lines((1000 + 2 * i) * LINE, 1, 1));
        assert_eq!(all.runs().count(), RUNS);
        all.lines(103 * LINE, 1, 1);
        assert_eq!(all.runs().nth(2), Some(100..104));
    }

    #[test]
    fn the_lines_are_asked_for_in_portions_that_end_after_the_last() {
        let portions = |all: &Ahead| {
            let mut from = Some(0);
            std::iter::from_fn(|| {
                from = all.ask(from?);
                from
            })
            .collect::<Vec<_>>()
        };
        let mut all = none();
        assert!(portions(&all).is_empty());
        // Whatever lies there. Blocks side by side are no longer run either.
        for (i, lines) in [5, 7, 3 * PORTION, 1, 1, PORTION - 2, 1].into_iter().enumerate() {
            all.lines((0x7FFF_FFFF_F000 + 100 * i) * LINE, lines * LINE, usize::MAX);
        }
        assert_eq!(all.runs().map(|run| run.len()).collect::<Vec<_>>(), [5, 7, 8, 8, 8, 1, 1, 6, 1]);
        assert_eq!(portions(&all), [2, 3, 4, 5, 8]);
        assert_eq!(all.ask(9), None, "past the end");
        // Counted on from the host pipeline itself (0) and its stages (1).
        let counted = std::iter::successors(Some(1), |&from| Some(all.portion(&[], from)).filter(|&next| next != 0));
        assert_eq!(counted.collect::<Vec<_>>(), [1, 2, 4, 5, 6, 7, 10]);
        assert_eq!(none().portion(&[], 2), 0);
        let some = [0u64; 24];
        assert_eq!(lines_of(&some), lines_of(&some[..1]).start..lines_of(&some[23..]).end);
    }

    #[test]
    fn a_stage_is_asked_for_with_all_that_a_bind_reads_of_it() {
        let mut stage = binding_stage(false);
        stage.root_srvs = vec![(3, 4); 70];
        let mut all = none();
        all.stage(&stage, None);
        let asked: Vec<usize> = all.runs().flatten().collect();
        let held = |at: usize, bytes: usize| {
            assert_ne!(bytes, 0);
            (at / LINE..=(at + bytes - 1) / LINE).take(MOST).all(|line| asked.iter().filter(|&&l| l == line).count() == 1)
        };
        fn of<T>(what: &[T]) -> (usize, usize) {
            (what.as_ptr() as usize, size_of_val(what))
        }
        let (t, bundle) = (stage.translated(), stage.promoted_bundle.as_ref().unwrap());
        let read = [
            of(from_ref(&*stage.plan)), of(from_ref(&t.stores)), of(from_ref(&t.replaced)),
            of(from_ref(&t.host.user_data)), of(from_ref(&t.host.packed_shifts)), of(&stage.root_cbvs),
            of(&stage.root_srvs), of(&stage.root_uavs), of(&stage.promoted_cbvs), of(&stage.promoted_srvs),
            of(&stage.promoted_table_srvs), of(&bundle.entries), of(&stage.promoted_samplers),
            of(&stage.promoted_table_uavs),
        ];
        for (i, (at, bytes)) in read.into_iter().enumerate() {
            assert!(held(at, bytes), "{i}");
        }
        // Far from all of a long list, which is read from its start to its end.
        assert!(size_of_val(&stage.root_srvs[..]) > MOST * LINE && asked.len() < 64, "{}", asked.len());
    }

    #[test]
    fn a_pipeline_that_is_not_made_ends_after_the_first_portion() {
        use super::super::super::*;
        let p = Pipeline {
            object: Object::new(&FUNCTIONS),
            packet: [0; 8],
            shaders: Vec::new(),
            bound: std::sync::atomic::AtomicBool::new(false),
            host: Arc::new(make::Pending::new(Vec::new(), None)),
            quad: OnceLock::new(),
            builder: false,
            skip: KeptSkip::NEW,
        };
        let this: This = std::ptr::from_ref(&p).cast();
        assert_eq!(prefetch(std::ptr::null(), 0), 0);
        assert_eq!(prefetch(this, 0), u8::from(crate::live::on(crate::live::Live::Translation)));
        assert_eq!(prefetch(this, 1), 0);
    }

    /// Stands in for an object of the card that is only held.
    fn object<T: Interface>() -> T {
        type Call = unsafe extern "system" fn(*mut std::ffi::c_void) -> u32;
        unsafe extern "system" fn count(_: *mut std::ffi::c_void) -> u32 {
            1
        }
        static CALLS: [Call; 3] = [count; 3];
        static OBJECT: &[Call; 3] = &CALLS;
        // SAFETY: AddRef and Release are where every interface has them, and
        // nothing else of it is called.
        unsafe { T::from_raw(std::ptr::from_ref(&OBJECT).cast_mut().cast()) }
    }

    #[test]
    fn a_finished_pipeline_is_noted_the_first_time_and_asked_for_whole_after_that() {
        use super::super::*;
        let stages = vec![binding_stage(false), binding_stage(false)];
        let host = HostPipeline {
            indirect: crate::indirect::PipelineFlags::new(&stages),
            built: BuiltPipeline {
                bind_trace: None,
                compute: false,
                mesh: false,
                pso: object(),
                root: object(),
                pso_unk: Some(object()),
                root_unk: None,
                stages,
                slots: 0,
                inputs: Arc::from([]),
                input_ranges: [(0, 0); 32],
                rects: RectMode::None,
                name: "two stages".into(),
                state: String::new(),
                samples: 1,
                sample_mask: u32::MAX,
                quad_stage: false,
                card_name: OnceLock::new(),
                group_base: None,
            },
            ahead: OnceLock::new(),
            raw: None,
            calm: None,
            first_bind: FirstBind::default(),
            corner: OnceLock::new(),
            static_data_params: 0,
            rtas_params: 0,
            view_uses: Box::default(),
            share_inputs: false,
        };
        assert_eq!(go_on(&host, 1), 0);
        let noted: Vec<usize> = host.ahead.get().unwrap().runs().flatten().collect();
        let counts = |at: usize| noted.contains(&(at / LINE));
        assert!(counts(host.root.as_raw() as usize) && counts(host.pso.as_raw() as usize));
        assert!(counts(host.name.as_ptr() as usize - 1));
        assert!(host.stages.iter().all(|s| counts(Arc::as_ptr(&s.plan) as usize)));
        // From then on in portions, up to the last line.
        let steps = std::iter::successors(Some(1), |&from| Some(go_on(&host, from)).filter(|&next| next != 0)).count();
        assert!((3..=1 + noted.len().div_ceil(PORTION)).contains(&steps), "{steps} for {}", noted.len());
        assert_eq!(host.ahead.get().unwrap().runs().flatten().collect::<Vec<_>>(), noted);
    }

    /// What a bind reads of its stages, in its order, each with `work` after
    /// it; `next` where it asks for the next portion.
    fn read(stages: &[Stage], work: usize, mut next: impl FnMut()) -> usize {
        fn all<T>(what: &[T], number: impl Fn(&T) -> usize) -> usize {
            what.iter().map(number).sum()
        }
        let mut sum = 0usize;
        let mut then = |read: usize| {
            let mix = |x: usize, i| x.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ x >> 29 ^ i;
            sum = (0..work).fold(sum.wrapping_add(read), mix);
        };
        next();
        then(0);
        next();
        stages.iter().for_each(|s| then(usize::from(s.plan.lists) + s.promoted_srvs.len() + s.promoted_cbvs.len()));
        for s in stages {
            next();
            let t = s.translated();
            then(usize::from(t.stores));
            then(all(&s.plan.table_used, |u| usize::from(u.slot)) + s.plan.biased[0] as usize);
            next();
            then(all(&s.promoted_srvs, |v| usize::from(v.1)));
            then(all(&s.promoted_table_srvs, |v| usize::from(v.1)));
            then(s.promoted_bundle.as_ref().map_or(0, |b| all(&b.entries, |v| usize::from(v.2))));
            then(all(&s.promoted_samplers, |v| usize::from(v.0)));
            then(all(&t.host.user_data, |u| u.index as usize));
            then(all(&s.root_cbvs, |v| usize::from(v.0)));
            then(all(&s.root_srvs, |v| usize::from(v.0)));
            then(all(&s.promoted_cbvs, |v| usize::from(v.0)));
        }
        sum
    }

    /// What a bind waits for its pipeline's stages, and what of that is left
    /// when they are asked for with the two tables set before it, a fifth of a
    /// microsecond each, and in the bind (the host pipeline itself, asked for
    /// as it is set, is not here): a frame's pipelines, and as much else read
    /// since the frame before that no cache has them.
    #[test]
    #[ignore = "benchmark"]
    fn benchmark_a_pipelines_stages() {
        use larp_shader::RootType;
        use larp_shader::emit::UserData;
        const PIPELINES: usize = 700;
        // More than the processor looks ahead over. (A bind does ten times as
        // much between two of these reads.)
        const WORK: usize = 80;
        let mut n = 0x9E37_79B9_7F4A_7C15u64;
        let mut order: Vec<usize> = (0..2 * PIPELINES).collect();
        let mut mix = |order: &mut [usize]| {
            for i in (1..order.len()).rev() {
                n ^= n << 13;
                n ^= n >> 7;
                n ^= n << 17;
                order.swap(i, (n >> 32) as usize % (i + 1));
            }
        };
        let mut stages: Vec<Stage> = (0..2 * PIPELINES).map(|_| binding_stage(false)).collect();
        // As pipelines made at different times: no block lies by the one a
        // bind reads before it.
        let user = |i: u32| UserData { index: i, slot: i as u8 % 5, root: RootType::Constants, dword: i };
        let blocks: [&dyn Fn(&mut Stage); 8] = [
            &|s| s.root_cbvs = vec![(1, 1); 2],
            &|s| s.root_srvs = vec![(3, 3); 3],
            &|s| s.promoted_srvs = vec![(0, 0, 0, 4, 9); 2],
            &|s| s.promoted_table_srvs = vec![(0, 0, 0, 11, 10); 3],
            &|s| s.promoted_bundle.as_mut().unwrap().entries = (0..7).map(|i| (i, 0xFF, 0, i.into(), 2)).collect(),
            &|s| s.promoted_cbvs = vec![(2, 0, 2); 2],
            &|s| s.promoted_samplers = vec![(0, 0, 1, 15); 2],
            &|s| {
                let shader = std::sync::Arc::get_mut(&mut s.shader).unwrap();
                shader.compile_started.translation = super::super::super::Published::new(true);
                shader.translated.get_mut().unwrap().as_mut().unwrap().host.user_data = (0..6).map(user).collect();
            },
        ];
        for block in blocks {
            mix(&mut order);
            order.iter().for_each(|&i| block(&mut stages[i]));
        }
        mix(&mut order);
        let mut left: Vec<Option<Stage>> = stages.into_iter().map(Some).collect();
        let pipelines: Vec<Vec<Stage>> =
            order.chunks_exact(2).map(|two| two.iter().map(|&i| left[i].take().unwrap()).collect()).collect();
        assert_ne!(pipelines.iter().map(|p| read(p, 0, || ())).sum::<usize>(), 0);
        let ahead: Vec<Ahead> = pipelines
            .iter()
            .map(|p| {
                let mut all = none();
                p.iter().for_each(|stage| all.stage(stage, None));
                all
            })
            .collect();
        let (runs, lines) = ahead.iter().zip(&pipelines).fold((0, 0), |(runs, lines), (a, p)| {
            (runs + a.runs().count(), lines + lines_of(p).len() + a.runs().flatten().count())
        });
        let other = vec![1u64; 6 << 20];
        let (mut x, mut took) = (3u64, [const { Vec::new() }; 3]);
        for round in 0..150 {
            x |= other.iter().step_by(8).sum::<u64>();
            let way = round % 3;
            let start = std::time::Instant::now();
            for (i, ahead) in ahead.iter().enumerate() {
                let mut from = u8::from(way == 2);
                let mut next = || {
                    if from != 0 {
                        from = ahead.portion(&pipelines[i], from);
                    }
                };
                for table in 0..3 {
                    if table != 0 {
                        next();
                    }
                    (0..200).for_each(|_| x = std::hint::black_box(x.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1));
                }
                // (The first way: the same work, and nothing to wait for.)
                std::hint::black_box(read(&pipelines[if way == 0 { 0 } else { i }], WORK, next));
            }
            took[way].push(start.elapsed().as_secs_f64() * 1e9 / PIPELINES as f64);
        }
        let [at_hand, without, with] = took.map(|mut t| {
            t.sort_by(f64::total_cmp);
            t[t.len() / 2]
        });
        eprintln!(
            "a pipeline's two stages, {:.0} lines in {:.0} runs: waited for {:.0} ns, asked for in portions {:.0} ns \
             (its work: {at_hand:.0} ns); a host pipeline is {} bytes, a stage {}, a plan {}",
            lines as f64 / PIPELINES as f64,
            runs as f64 / PIPELINES as f64,
            without - at_hand,
            with - at_hand,
            size_of::<make::Pending>(),
            size_of::<Stage>(),
            size_of::<super::super::Plan>(),
        );
    }
}

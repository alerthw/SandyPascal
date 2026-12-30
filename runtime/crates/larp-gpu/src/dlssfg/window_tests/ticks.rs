//! The title's threads in front of the card, without the title: ticks that
//! build frames, a render thread whose work reaches the card in pieces, and
//! the pictures on the screen. The frames take what they took in the title,
//! long ones and all. Every way of beginning the ticks gets the same ones,
//! one way after the other on the running threads, and printed is what came
//! of them: the speed, how old the pictures are that are seen, how even their
//! steps are, and how long the card stood without work.
//!
//! `LARP_LOG_SCREEN_WAYS=Early,Held,Early,Held` names the ways that take
//! turns, `LARP_LOG_SCREEN_WORK=standing` takes the frames of a place where
//! nothing moves, and `LARP_LOG_SCREEN_ROWS=1` prints all frames' times.

use std::sync::mpsc;

use super::*;

/// What a frame takes in ms: the update thread's own work in its tick, the
/// render thread from the heap flip to the present, and the card.
struct Work {
    update: f64,
    render: f64,
    card: f64,
}

/// Numbers by chance, the same for the same start.
struct Chance(u64);

impl Chance {
    /// From 0 to 1.
    fn part(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }

    fn between(&mut self, from: f64, to: f64) -> f64 {
        from + (to - from) * self.part()
    }

    /// Around 0, two thirds of them within 1 of it.
    fn spread(&mut self) -> f64 {
        (-2.0 * (1.0 - self.part()).ln()).sqrt() * (std::f64::consts::TAU * self.part()).cos()
    }
}

/// The frames of a drive: half of them take the processor 50 ms or more, one
/// in twenty about 80 and one in a hundred over 100.
fn drive(start: u64, frames: usize) -> Vec<Work> {
    let mut chance = Chance(start | 1);
    // The scene: seconds with more and with less to do, for both.
    let mut scene = 0.0;
    let work = |_| {
        scene = scene * 0.97 + chance.spread() * 0.243;
        let render = match chance.part() {
            p if p < 0.01 => chance.between(88.0, 125.0),
            p if p < 0.05 => chance.between(68.0, 88.0),
            _ => 46.5 + scene * 2.0 + chance.spread() * 9.5,
        };
        let more = if chance.part() < 0.03 { chance.between(8.0, 35.0) } else { 0.0 };
        let update = 18.0 + chance.spread() * 4.0 + more;
        let more = if chance.part() < 0.02 { chance.between(12.0, 35.0) } else { 0.0 };
        let card = 43.3 + scene * 4.0 + chance.spread() * 4.2 + more;
        Work { update: update.max(8.0), render: render.max(26.0), card: card.max(26.0) }
    };
    (0..frames).map(work).collect()
}

/// The frames of a place where nothing moves: the card is the limit.
fn standing(start: u64, frames: usize) -> Vec<Work> {
    let mut chance = Chance(start | 1);
    let mut around = |middle: f64, spread: f64, least: f64| (middle + chance.spread() * spread).max(least);
    let work = |_| Work {
        update: around(22.0, 5.0, 10.0),
        render: around(49.5, 7.0, 30.0),
        card: around(46.6, 3.0, 30.0),
    };
    (0..frames).map(work).collect()
}

/// The parts of a frame's work for the card, in the order they are sent: the
/// last one is large.
const PIECES: [f64; 9] = [0.0875, 0.0875, 0.0875, 0.0875, 0.0875, 0.0875, 0.0875, 0.0875, 0.3];
/// The first of them is sent this long after the heap flip, and the render
/// thread is done with a frame this long before the last.
const FIRST_MS: f64 = 3.0;
const AHEAD_MS: f64 = 15.0;
/// What the render thread still does once the card has let it go on.
const AFTER_CARD_MS: f64 = 5.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Way {
    /// No frame generation.
    Plain,
    /// Ticks begin as early as they can (`LARP_SMOOTH_PACING=0`).
    Early,
    /// Ticks are held for as long as they would wait.
    Held,
}

/// A frame's times in ms from the start.
struct Row {
    way: Way,
    /// Which of the turns it is in, and its place there.
    turn: usize,
    nth: usize,
    /// The update thread came to its tick, the tick began, its frame was
    /// built, the heaps flipped.
    came: f64,
    began: f64,
    built: f64,
    flip: f64,
    presented: f64,
    /// The card was done with all that shows it, and how long it stood idle
    /// between the frame before and that.
    ready: f64,
    idle: f64,
    generated: f64,
    shown: f64,
}

/// The frames the render thread has recorded, and the value of the title's
/// fence behind each that was presented.
static GOT: Mutex<(usize, Vec<u64>)> = Mutex::new((0, Vec::new()));
static MOVED: Condvar = Condvar::new();

/// The time from one moment to another in ms.
fn ms(from: Instant, to: Instant) -> f64 {
    match to.checked_duration_since(from) {
        Some(since) => since.as_secs_f64() * 1000.0,
        None => (from - to).as_secs_f64() * -1000.0,
    }
}

fn after(from: Instant, ms: f64) -> Instant {
    from + Duration::from_secs_f64(ms.max(0.0) / 1000.0)
}

fn sleep_until(at: Instant) {
    let left = at.saturating_duration_since(Instant::now());
    if !left.is_zero() {
        std::thread::sleep(left);
    }
}

/// When the card began and ended lists.
struct Stamps {
    heap: ID3D12QueryHeap,
    back: ID3D12Resource,
    read: *const u64,
    lists: usize,
    /// The card's clock at a moment, and its ticks a ms.
    clock: (u64, f64),
    per_ms: f64,
}

const STAMPS: u32 = 1 << 16;

impl Stamps {
    fn new(host: &Host) -> Stamps {
        let readback = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: u64::from(STAMPS) * 8,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let stamps = D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: STAMPS, NodeMask: 0 };
        let (mut heap, mut back, mut read) = (None, None::<ID3D12Resource>, std::ptr::null_mut());
        // SAFETY: plain creation; a read-back buffer may stay mapped.
        unsafe {
            host.device.CreateQueryHeap(&stamps, &mut heap).unwrap();
            let (flags, state) = (D3D12_HEAP_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST);
            host.device.CreateCommittedResource(&readback, flags, &desc, state, None, &mut back).unwrap();
            back.as_ref().unwrap().Map(0, None, Some(&mut read)).unwrap();
        }
        let (heap, back) = (heap.unwrap(), back.unwrap());
        Stamps { heap, back, read: read.cast(), lists: 0, clock: (0, 0.0), per_ms: 1.0 }
    }

    /// Both clocks now.
    fn look(&mut self, host: &Host, start: Instant) {
        let now = ms(start, Instant::now());
        let (card, frequency) = host.queue_clock(crate::queues::GRAPHICS).unwrap();
        (self.clock, self.per_ms) = ((card, now), frequency as f64 / 1000.0);
    }

    /// When list `list` began and ended; it has run.
    fn of(&self, list: usize) -> [f64; 2] {
        [0, 1].map(|end| {
            // SAFETY: inside the mapped buffer, written by a list that has run.
            let at = unsafe { self.read.add(2 * list + end).read_volatile() };
            self.clock.1 + (at as i64 - self.clock.0 as i64) as f64 / self.per_ms
        })
    }
}

/// For the thread that sends the frames: the window's own only looks after
/// its messages until that one is done.
struct Lent<'a>(&'a mut Stage, Stamps);
// SAFETY: free-threaded objects of the host's, used by one thread at a time.
unsafe impl Send for Lent<'_> {}

struct Sent {
    frame: usize,
    work: Work,
    flip: Instant,
}

/// The update thread: ticks for `seconds` of each of `ways`. The first turns
/// of all ways have the same frames, and so have the second ones.
fn update(
    start: Instant,
    ways: &[Way],
    seconds: f64,
    works: &[Work],
    fence: &ID3D12Fence,
    sends: &mpsc::Sender<Sent>,
) -> Vec<Row> {
    let mut rows: Vec<Row> = Vec::new();
    for (turn, &way) in ways.iter().enumerate() {
        let again = ways[..turn].iter().filter(|w| **w == way).count();
        crate::live::set(Live::Generation, way != Way::Plain);
        crate::live::set(Live::Pacing, way == Way::Held);
        let (begun, first) = (Instant::now(), rows.len());
        while begun.elapsed().as_secs_f64() < seconds {
            let (frame, nth) = (rows.len(), rows.len() - first);
            let &Work { update, render, card } = &works[(nth + 263 * again) % works.len()];
            let came = Instant::now();
            crate::reflex::tick_begin();
            let began = Instant::now();
            sleep_until(after(began, update));
            let built = Instant::now();
            crate::reflex::tick_waits();
            // The render thread ends the frame before once the card is done
            // with the one before that.
            let got = MOVED.wait_while(GOT.lock().unwrap(), |got| got.0 < frame).unwrap();
            let end = if frame >= 2 { got.1[frame - 2] } else { 0 };
            drop(got);
            // SAFETY: a live fence; without an event the call waits.
            unsafe {
                if fence.GetCompletedValue() < end {
                    fence.SetEventOnCompletion(end, HANDLE::default()).unwrap();
                    sleep_until(after(Instant::now(), AFTER_CARD_MS));
                }
            }
            let flip = Instant::now();
            crate::reflex::frame_built();
            crate::reflex::frame_posted(0);
            sends.send(Sent { frame, work: Work { update, render, card }, flip }).unwrap();
            crate::reflex::tick_end();
            let [came, began, built, flip] = [came, began, built, flip].map(|at| ms(start, at));
            let [presented, ready, idle, generated, shown] = [f64::NAN; 5];
            rows.push(Row { way, turn, nth, came, began, built, flip, presented, ready, idle, generated, shown });
        }
    }
    rows
}

/// The submit thread: a frame's pieces over the time the render thread takes
/// for them, then its present. For each frame when it was presented, when the
/// card was done with it, and how long the card stood before.
fn submit(start: Instant, stage: &mut Stage, stamps: &mut Stamps, frames: &mpsc::Receiver<Sent>) -> Vec<[f64; 3]> {
    let host = stage.title.host;
    let per_ms = stage.copies as f64 / CARD_MS;
    // Each frame's lists; the last is empty, behind all that shows it.
    let mut sent: Vec<(Vec<usize>, usize, f64)> = Vec::new();
    let mut times: Vec<[f64; 3]> = Vec::new();
    let settle = |sent: &[(Vec<usize>, usize, f64)], stamps: &Stamps, frame: usize| {
        let (pieces, last, presented) = &sent[frame];
        let mut before = frame.checked_sub(1).map(|frame| stamps.of(sent[frame].1)[1]);
        let mut idle = 0.0;
        for &list in pieces {
            let [began, ended] = stamps.of(list);
            let gap = before.map_or(0.0, |before| began - before);
            idle += if gap > 0.1 { gap } else { 0.0 };
            before = Some(ended);
        }
        [*presented, stamps.of(*last)[0], idle]
    };
    while let Ok(Sent { frame, work, flip }) = frames.recv() {
        if frame % 64 == 0 {
            stamps.look(host, start);
        }
        let first = after(flip, FIRST_MS).max(Instant::now());
        sleep_until(first);
        crate::reflex::submit_begin();
        let over = work.render - FIRST_MS;
        let mut recorded = false;
        let mut pieces = Vec::new();
        for (i, part) in PIECES.into_iter().enumerate() {
            let at = over * i as f64 / (PIECES.len() - 1) as f64;
            if !recorded && at >= over - AHEAD_MS {
                sleep_until(after(first, over - AHEAD_MS));
                GOT.lock().unwrap().0 = frame + 1;
                MOVED.notify_all();
                recorded = true;
            }
            sleep_until(after(first, at));
            pieces.push(stage.timed(stamps, (part * work.card * per_ms).round() as usize));
        }
        stage.paint(frame);
        let number = crate::reflex::present_prepare();
        let presented = ms(start, Instant::now());
        stage.show();
        crate::reflex::present_finish(number);
        let last = stage.timed(stamps, 0);
        sent.push((pieces, last, presented));
        GOT.lock().unwrap().1.push(stage.title.sent);
        // (The card is done with the frame before last: the render thread was
        // let into this one for it.)
        if frame >= 2 {
            times.push(settle(&sent, stamps, frame - 2));
        }
    }
    stage.title.wait(stage.title.sent);
    for frame in times.len()..sent.len() {
        times.push(settle(&sent, stamps, frame));
    }
    times
}

impl Stage {
    /// A list of `copies` of the load whose time on the card is taken.
    fn timed(&mut self, stamps: &mut Stamps, copies: usize) -> usize {
        let [from, to] = self.load.clone();
        let list = stamps.lists;
        stamps.lists += 1;
        let first = 2 * list as u32;
        assert!(first + 1 < STAMPS, "too many lists");
        self.title.send(|commands| {
            // SAFETY: live textures in the states of a copy, queries and a
            // buffer of ours.
            unsafe {
                commands.EndQuery(&stamps.heap, D3D12_QUERY_TYPE_TIMESTAMP, first);
                for _ in 0..copies {
                    commands.CopyResource(&to, &from);
                }
                commands.EndQuery(&stamps.heap, D3D12_QUERY_TYPE_TIMESTAMP, first + 1);
                let (queries, at) = (D3D12_QUERY_TYPE_TIMESTAMP, u64::from(first) * 8);
                commands.ResolveQueryData(&stamps.heap, queries, first, 2, &stamps.back, at);
            }
        });
        list
    }
}

/// The value below which `part` of them are.
fn at(part: f64, values: impl IntoIterator<Item = f64>) -> f64 {
    let mut values: Vec<f64> = values.into_iter().filter(|v| v.is_finite()).collect();
    values.sort_by(f64::total_cmp);
    values.get((values.len().saturating_sub(1) as f64 * part).round() as usize).copied().unwrap_or(f64::NAN)
}

fn mean(values: impl IntoIterator<Item = f64>) -> f64 {
    let (sum, n) = values.into_iter().filter(|v| v.is_finite()).fold((0.0, 0.0), |(sum, n), v| (sum + v, n + 1.0));
    sum / n
}

/// Frames at the start of a turn that are not counted: the one before still
/// shows in them. Neither are the last, where the next begins (a generator's
/// first start alone takes half a second).
const SKIPPED: usize = 30;
const LAST: usize = 4;

/// What came of the frames of turn `turn`. The screen's times are missing
/// while it sleeps.
fn say(turn: usize, way: Way, rows: &[Row], pictures: &[(usize, f64)]) {
    let frames = rows.iter().filter(|r| r.turn == turn).count();
    let counts = |r: &&Row| r.turn == turn && r.nth >= SKIPPED && r.nth + LAST < frames;
    let rows: Vec<&Row> = rows.iter().filter(counts).collect();
    let steps = |of: fn(&Row) -> f64| -> Vec<f64> {
        rows.windows(2).map(|w| of(w[1]) - of(w[0])).filter(|step| step.is_finite()).collect()
    };
    // The frames a second of the longest 1 %, and how far the steps are apart.
    let even = |steps: &[f64]| {
        let mut longest = steps.to_vec();
        longest.sort_by(|a, b| b.total_cmp(a));
        longest.truncate(steps.len().div_ceil(100));
        let middle = mean(steps.iter().copied());
        let apart = mean(steps.iter().map(|step| (step - middle).powi(2))).sqrt();
        format!("{:4.1} +-{apart:4.1}", 1000.0 / mean(longest))
    };
    let any = pictures.windows(2).filter(|w| w.iter().all(|p| p.0 == turn)).map(|w| w[1].1 - w[0].1);
    let any: Vec<f64> = any.collect();
    let delay = |of: fn(&Row) -> f64, part| at(part, rows.iter().map(|r| of(r) - r.began));
    println!(
        "{way:?}: {} frames, {:.2} a second; from the tick to the screen {:.0} ms, 95 % {:.0}, to the card's end {:.0}; \
         ticks held {:.1} ms, waited {:.1}, {} late; the card idle {:.1} ms a frame; \
         1 % low and steps at the present {}, at the card's end {}, on the screen {}; \
         any picture stood {:.0} ms, 95 % {:.0}, 99 % {:.0}",
        rows.len(),
        1000.0 / mean(steps(|r| r.ready)),
        delay(|r| r.shown, 0.5),
        delay(|r| r.shown, 0.95),
        delay(|r| r.ready, 0.5),
        mean(rows.iter().map(|r| r.began - r.came)),
        mean(rows.iter().map(|r| r.flip - r.built)),
        rows.iter().filter(|r| r.flip - r.built < 1.0 && r.began - r.came >= 1.0).count(),
        mean(rows.iter().map(|r| r.idle)),
        even(&steps(|r| r.presented)),
        even(&steps(|r| r.ready)),
        even(&steps(|r| r.shown)),
        at(0.5, any.iter().copied()),
        at(0.95, any.iter().copied()),
        at(0.99, any.iter().copied()),
    );
}

#[test]
#[ignore = "opens a small window for a minute; run alone on a hardware adapter with LARP_LOG_SCREEN=1 (and LARP_D3D12_DEBUG=1)"]
fn held_ticks_and_how_their_pictures_reach_the_screen() {
    let host = crate::host::host().expect("a D3D12 host");
    assert!(crate::screen::on(), "set LARP_LOG_SCREEN=1");
    let mut stage = Stage::new(host);
    let _ = OFFERED[Generator::Mvfg.index()].set(Ok(1));
    ask_generator(Some(4));
    assert_eq!(ask(1), 1, "generation is offered");
    crate::live::set(Live::Presents, true);
    let named = |name: &str| match name {
        "Plain" => Way::Plain,
        "Early" => Way::Early,
        "Held" => Way::Held,
        _ => panic!("{name} is no way"),
    };
    let ways = std::env::var("LARP_LOG_SCREEN_WAYS").unwrap_or_else(|_| "Plain,Early,Held".into());
    let mut ways: Vec<Way> = ways.split(',').map(named).collect();
    let start = Instant::now();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap();
    let by_chance = now.as_nanos() as u64;
    let first = (by_chance / 1000) as usize % ways.len();
    ways.rotate_left(first);
    let still = std::env::var("LARP_LOG_SCREEN_WORK").is_ok_and(|v| v == "standing");
    let works = if still { standing(by_chance, 800) } else { drive(by_chance, 800) };
    println!("{} copies in {CARD_MS} ms; frames by {by_chance}; {ways:?}", stage.copies);
    let seconds = 50.0 / ways.len() as f64;
    let (fence, stamps) = (stage.title.fence.clone(), Stamps::new(host));
    let (sends, frames) = mpsc::channel();
    let (mut rows, times) = std::thread::scope(|scope| {
        let (works, ways) = (&works, &ways);
        let update = scope.spawn(move || update(start, ways, seconds, works, &fence, &sends));
        let lent = Lent(&mut stage, stamps);
        let submit = scope.spawn(move || {
            let mut lent = lent;
            let Lent(stage, stamps) = &mut lent;
            submit(start, stage, stamps, &frames)
        });
        while !submit.is_finished() {
            pump();
            std::thread::sleep(Duration::from_millis(4));
        }
        (update.join().unwrap(), submit.join().unwrap())
    });
    // (The screen's log says it of a picture after a while.)
    std::thread::sleep(Duration::from_millis(2100));
    pump();
    for (row, [presented, ready, idle]) in rows.iter_mut().zip(times) {
        (row.presented, row.ready, row.idle) = (presented, ready, idle);
    }
    // The pictures in the order they were handed over: a generated one stands
    // before its frame's own.
    let mut pictures = Vec::new();
    let mut generated = f64::NAN;
    for (picture, shown) in crate::screen::told() {
        let shown = shown.map_or(f64::NAN, |at| ms(start, at));
        if picture.kind == Kind::Generated {
            generated = shown;
            continue;
        }
        let Some(tick) = picture.tick.map(|at| ms(start, at)) else { continue };
        let row = rows.partition_point(|r| r.began < tick);
        let Some(row) = rows.get_mut(row).filter(|r| r.began - tick < 5.0) else { continue };
        (row.generated, row.shown) = (generated, shown);
        if row.nth >= SKIPPED {
            pictures.extend([generated, shown].into_iter().filter(|at| at.is_finite()).map(|at| (row.turn, at)));
        }
        generated = f64::NAN;
    }
    if pictures.is_empty() {
        println!("(the system says nothing of what was seen: is the screen asleep?)");
    }
    for (turn, way) in ways.into_iter().enumerate() {
        say(turn, way, &rows, &pictures);
    }
    if std::env::var_os("LARP_LOG_SCREEN_ROWS").is_some() {
        println!("row,way,turn,nth,came,began,built,flip,presented,ready,idle,generated,shown");
        for r in &rows {
            let times = [r.came, r.began, r.built, r.flip, r.presented, r.ready, r.idle, r.generated, r.shown];
            println!("row,{:?},{},{},{}", r.way, r.turn, r.nth, times.map(|at| format!("{at:.2}")).join(","));
        }
    }
    assert!(GAVE_UP[Generator::Mvfg.index()].get().is_none(), "{:?}", GAVE_UP[Generator::Mvfg.index()].get());
    no_errors(host);
}

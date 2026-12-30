//! Convolution with a long response: every sample of a room's echo is a sum over the last seconds of its sound.
//!
//! Done sample by sample that would be some hundred thousand products each. As the engine has its responses, it is done in blocks: the response is
//! cut into parts of 1,024 samples, each kept as a spectrum, and the sound comes in blocks of as many. The spectrum of a block is made once; the
//! spectrum of the echo is the sum over the last blocks' spectra, each times the part of the response that is as old, and from that comes the
//! block of echo. The transforms are of 2,048 points, for a block's echo reaches into the next one: the second half of what comes back is what is
//! wanted.
//!
//! The sum is most of the work: a response of five seconds is two million floats, and as many are kept of the sound. So both are laid out for it, as
//! [`Tile`]s: the same 32 points of all parts lie one after the other. The sum of those points stays in the processor's registers from the first part to
//! the last, the memory is read from front to back, and points a part has nothing at are passed over.
//!
//! The tiles are from Tequila's `larp-hle/src/modules/dsp.rs` (GPL-3.0-or-later), and there from larp-more-better 0.7.0 (GPL-3.0-or-later).
use std::arch::x86_64::*;
use std::sync::LazyLock;

/// Samples of a block, and the points of a spectrum, which are pairs of floats. (The one point more that there is, the highest, the engine leaves
/// out.)
pub const BLOCK: usize = 1024;
const POINTS: usize = 2 * BLOCK;
/// The floats of one part of a response, and of a block's spectrum.
pub const PART: usize = POINTS;
/// The engine's responses have half the size they should have for what the transforms make of them.
const SCALE: f32 = 2.0 / POINTS as f32;
/// Less than this is nothing: it is far below what can be heard, and the products of such small numbers are slow.
const SILENCE: f32 = 1e-15;

type Spectrum = [f32; PART];
/// The real parts and the imaginary parts of a transform.
type Parts = [[f32; POINTS]; 2];

/// So many points lie together, and so many times that a part has.
const TILE: usize = 32;
const TILES: usize = BLOCK / TILE;

/// Some neighbouring points of one part.
#[repr(C, align(256))]
#[derive(Clone, Copy)]
struct Tile {
    real: [f32; TILE],
    imaginary: [f32; TILE],
}

const NOTHING: Tile = Tile { real: [0.0; TILE], imaginary: [0.0; TILE] };

#[derive(Default)]
pub struct Convolver {
    /// The response: the first tile of every part, then the second of every part, and so on; and which tiles of a part have something in them, a bit for
    /// each.
    response: Vec<Tile>,
    filled: Vec<u32>,
    /// The spectra of the last blocks, one for each part, laid out as the response, and whether there was a sound in each.
    spectra: Vec<Tile>,
    heard: Vec<bool>,
    /// Which of them is the last block's. The one before it comes after it, and so on around: as the parts of the response do.
    newest: usize,
    /// The blocks that count for the next echo: where each is, and the part of the response as old as it.
    pairs: Vec<[usize; 2]>,
    /// Room to work in.
    parts: Option<Box<[Parts; 2]>>,
}

impl Convolver {
    /// Before the first block for a `response`, of which nothing is needed after this: nothing has been heard yet.
    pub fn begin(&mut self, response: &[Spectrum]) {
        let count = response.len();
        // (The memory stays: the next response here has room in it.)
        self.response.clear();
        self.response.resize(count * TILES, NOTHING);
        // (What was heard before is never looked at: nothing of it counts as heard.)
        self.spectra.resize(self.spectra.len().max(count * TILES), NOTHING);
        self.filled.clear();
        for (part, spectrum) in response.iter().enumerate() {
            let mut filled = 0;
            for (at, points) in spectrum.chunks_exact(2 * TILE).enumerate() {
                if points.iter().any(|&x| x != 0.0) {
                    filled |= 1 << at;
                    let tile = &mut self.response[at * count + part];
                    for (point, pair) in points.chunks_exact(2).enumerate() {
                        (tile.real[point], tile.imaginary[point]) = (pair[0], pair[1]);
                    }
                }
            }
            self.filled.push(filled);
        }
        self.heard.clear();
        self.heard.resize(count, false);
        self.newest = 0;
        self.pairs.reserve(count);
    }

    /// The echo of all blocks so far for the time of the block `sound`; from the first sample to the last its strength goes from the first of `gains` to
    /// the second. (At a strength of nothing only the sound is kept, for the echoes to come: the sum is nearly all of the work.)
    pub fn block(&mut self, sound: &[f32; BLOCK], gains: [f32; 2]) -> &[f32; BLOCK] {
        if is_x86_feature_detected!("avx2") && is_x86_feature_detected!("fma") {
            // SAFETY: AVX2 and FMA verified at runtime.
            unsafe { self.block_avx2(sound, gains) }
        } else if is_x86_feature_detected!("avx") {
            // SAFETY: AVX1 verified at runtime (Sandy Bridge / Ivy Bridge native 8-wide path).
            unsafe { self.block_avx(sound, gains) }
        } else {
            self.block_scalar(sound, gains)
        }
    }

    #[target_feature(enable = "avx2,fma")]
    unsafe fn block_avx2(&mut self, sound: &[f32; BLOCK], gains: [f32; 2]) -> &[f32; BLOCK] {
        self.block_with(sound, gains, |parts, spare| unsafe { transform_avx2(parts, spare) }, |s, r, p, f, a| unsafe { add_products_avx2(s, r, p, f, a) })
    }

    #[target_feature(enable = "avx")]
    unsafe fn block_avx(&mut self, sound: &[f32; BLOCK], gains: [f32; 2]) -> &[f32; BLOCK] {
        self.block_with(sound, gains, |parts, spare| unsafe { transform_avx(parts, spare) }, |s, r, p, f, a| unsafe { add_products_avx(s, r, p, f, a) })
    }

    fn block_scalar(&mut self, sound: &[f32; BLOCK], gains: [f32; 2]) -> &[f32; BLOCK] {
        self.block_with(sound, gains, transform_scalar, add_products_scalar)
    }

    #[inline(always)]
    fn block_with(
        &mut self,
        sound: &[f32; BLOCK],
        gains: [f32; 2],
        do_transform: impl Fn(&mut Parts, &mut Parts),
        do_products: impl Fn(&[Tile], &[Tile], &[[usize; 2]], &[u32], usize) -> Tile,
    ) -> &[f32; BLOCK] {
        let Convolver { response, filled, spectra, heard, newest, pairs, parts } = self;
        let [parts, spare] = &mut **parts.get_or_insert_with(|| Box::new([[[0.0; POINTS]; 2]; 2]));
        let count = heard.len();
        *newest = (*newest + count.saturating_sub(1)) % count.max(1);
        let [real, imaginary] = parts;
        imaginary.fill(0.0);
        real[BLOCK..].fill(0.0);
        for (to, &sample) in real.iter_mut().zip(sound) {
            // (What is not a number would stay in the echo for as long as the response is.)
            *to = if sample.is_finite() && sample.abs() > SILENCE { sample } else { 0.0 };
        }
        // The tiles the response has something in at all: the others of the sound are never needed.
        let ever = filled.iter().fold(0, |all, one| all | one);
        if let Some(heard) = heard.get_mut(*newest) {
            *heard = real[..BLOCK].iter().any(|&sample| sample != 0.0);
            if *heard {
                do_transform(parts, spare);
                for at in (0..TILES).filter(|at| ever >> at & 1 != 0) {
                    let tile = &mut spectra[at * count + *newest];
                    tile.real.copy_from_slice(&parts[0][at * TILE..][..TILE]);
                    tile.imaginary.copy_from_slice(&parts[1][at * TILE..][..TILE]);
                }
            }
        }
        if gains == [0.0; 2] && crate::choice::optimized() {
            spare[1].fill(0.0);
            return spare[1].first_chunk().expect("a block is half the points");
        }
        pairs.clear();
        pairs.extend((*newest..count).chain(0..*newest).enumerate().filter(|&(part, at)| heard[at] && filled[part] != 0).map(|(part, at)| [at, part]));
        let now = pairs.iter().fold(0, |all, &[_, part]| all | filled[part]);
        if now == 0 {
            spare[1].fill(0.0);
            return spare[1].first_chunk().expect("a block is half the points");
        }
        // Backwards, with real and imaginary parts in each other's places. The sound is real, so the upper half of its spectrum mirrors the lower.
        let [imaginary, real] = parts;
        for at in 0..TILES {
            let sum = if now >> at & 1 != 0 {
                let of = at * count..(at + 1) * count;
                do_products(&spectra[of.clone()], &response[of], pairs, filled, at)
            } else {
                NOTHING
            };
            real[at * TILE..][..TILE].copy_from_slice(&sum.real);
            imaginary[at * TILE..][..TILE].copy_from_slice(&sum.imaginary);
        }
        (real[BLOCK], imaginary[BLOCK]) = (0.0, 0.0);
        for at in 1..BLOCK {
            (real[POINTS - at], imaginary[POINTS - at]) = (real[at], -imaginary[at]);
        }
        do_transform(parts, spare);
        let echo: &mut [f32; BLOCK] = spare[1].first_chunk_mut().expect("a block is half the points");
        let step = (gains[1] - gains[0]) / BLOCK as f32;
        for (at, (to, &sample)) in echo.iter_mut().zip(&parts[1][BLOCK..]).enumerate() {
            *to = sample * SCALE * (gains[0] + step * at as f32);
        }
        echo
    }
}

/// Active SIMD backend name for diagnostics/startup logs.
pub fn simd_name() -> &'static str {
    if is_x86_feature_detected!("avx2") && is_x86_feature_detected!("fma") {
        "AVX2+FMA"
    } else if is_x86_feature_detected!("avx") {
        "AVX1"
    } else {
        "SSE2"
    }
}

/// The sum of the products of the sound's spectra and the parts of the response as old as they are, at the points of tile `at`. Of both, `sound` and
/// `response` are the tiles of these points.
#[target_feature(enable = "avx2,fma")]
unsafe fn add_products_avx2(sound: &[Tile], response: &[Tile], pairs: &[[usize; 2]], filled: &[u32], at: usize) -> Tile {
    const EIGHTS: usize = TILE / 8;
    let (mut real, mut imaginary) = ([_mm256_setzero_ps(); EIGHTS], [_mm256_setzero_ps(); EIGHTS]);
    for &[then, part] in pairs {
        if filled[part] >> at & 1 == 0 {
            continue;
        }
        let (x, y) = (&sound[then], &response[part]);
        for eight in 0..EIGHTS {
            let of = |from: &[f32; TILE]| {
                // SAFETY: eight floats of the 32.
                unsafe { _mm256_loadu_ps(from.as_ptr().add(8 * eight)) }
            };
            let (xr, xi, yr, yi) = (of(&x.real), of(&x.imaginary), of(&y.real), of(&y.imaginary));
            real[eight] = _mm256_fnmadd_ps(xi, yi, _mm256_fmadd_ps(xr, yr, real[eight]));
            imaginary[eight] = _mm256_fmadd_ps(xi, yr, _mm256_fmadd_ps(xr, yi, imaginary[eight]));
        }
    }
    let mut sum = NOTHING;
    for eight in 0..EIGHTS {
        // SAFETY: as above.
        unsafe {
            _mm256_storeu_ps(sum.real.as_mut_ptr().add(8 * eight), real[eight]);
            _mm256_storeu_ps(sum.imaginary.as_mut_ptr().add(8 * eight), imaginary[eight]);
        }
    }
    sum
}

/// Sandy Bridge / Ivy Bridge native 8-wide AVX1 complex multiply-accumulate (no AVX2/FMA required).
#[target_feature(enable = "avx")]
unsafe fn add_products_avx(sound: &[Tile], response: &[Tile], pairs: &[[usize; 2]], filled: &[u32], at: usize) -> Tile {
    const EIGHTS: usize = TILE / 8;
    let (mut real, mut imaginary) = ([_mm256_setzero_ps(); EIGHTS], [_mm256_setzero_ps(); EIGHTS]);
    for &[then, part] in pairs {
        if filled[part] >> at & 1 == 0 {
            continue;
        }
        let (x, y) = (&sound[then], &response[part]);
        for eight in 0..EIGHTS {
            let of = |from: &[f32; TILE]| {
                // SAFETY: eight floats of the 32.
                unsafe { _mm256_loadu_ps(from.as_ptr().add(8 * eight)) }
            };
            let (xr, xi, yr, yi) = (of(&x.real), of(&x.imaginary), of(&y.real), of(&y.imaginary));
            let re_prod = _mm256_sub_ps(_mm256_mul_ps(xr, yr), _mm256_mul_ps(xi, yi));
            let im_prod = _mm256_add_ps(_mm256_mul_ps(xr, yi), _mm256_mul_ps(xi, yr));
            real[eight] = _mm256_add_ps(real[eight], re_prod);
            imaginary[eight] = _mm256_add_ps(imaginary[eight], im_prod);
        }
    }
    let mut sum = NOTHING;
    for eight in 0..EIGHTS {
        // SAFETY: as above.
        unsafe {
            _mm256_storeu_ps(sum.real.as_mut_ptr().add(8 * eight), real[eight]);
            _mm256_storeu_ps(sum.imaginary.as_mut_ptr().add(8 * eight), imaginary[eight]);
        }
    }
    sum
}

/// Pre-AVX (SSE2) complex multiply-accumulate fallback.
fn add_products_scalar(sound: &[Tile], response: &[Tile], pairs: &[[usize; 2]], filled: &[u32], at: usize) -> Tile {
    let mut sum = NOTHING;
    for &[then, part] in pairs {
        if filled[part] >> at & 1 == 0 {
            continue;
        }
        let (x, y) = (&sound[then], &response[part]);
        for i in 0..TILE {
            let (xr, xi, yr, yi) = (x.real[i], x.imaginary[i], y.real[i], y.imaginary[i]);
            sum.real[i] += xr * yr - xi * yi;
            sum.imaginary[i] += xr * yi + xi * yr;
        }
    }
    sum
}

/// The turns by a whole, 1/2048th at a time: cosine and minus sine.
static TURNS: LazyLock<[[f32; 2]; POINTS]> = LazyLock::new(|| {
    std::array::from_fn(|at| {
        let (sin, cos) = (at as f64 / POINTS as f64 * std::f64::consts::TAU).sin_cos();
        [cos as f32, -sin as f32]
    })
});

/// The Fourier transform of `x`, unscaled; with real and imaginary parts in each other's places before and after, the one backwards. `y` is room to
/// work in. (Stockham's: every pass writes its results where the next one reads them in order, so nothing has to be sorted. One pass by two and five
/// by four make 2,048.)
fn transform(x: &mut Parts, y: &mut Parts) {
    if is_x86_feature_detected!("avx2") && is_x86_feature_detected!("fma") {
        // SAFETY: AVX2 and FMA verified at runtime.
        unsafe { transform_avx2(x, y) }
    } else if is_x86_feature_detected!("avx") {
        // SAFETY: AVX1 verified at runtime.
        unsafe { transform_avx(x, y) }
    } else {
        transform_scalar(x, y)
    }
}

#[target_feature(enable = "avx2,fma")]
unsafe fn transform_avx2(x: &mut Parts, y: &mut Parts) {
    transform_core(x, y)
}

#[target_feature(enable = "avx")]
unsafe fn transform_avx(x: &mut Parts, y: &mut Parts) {
    transform_core(x, y)
}

fn transform_scalar(x: &mut Parts, y: &mut Parts) {
    transform_core(x, y)
}

#[inline(always)]
fn transform_core(x: &mut Parts, y: &mut Parts) {
    let turns = &*TURNS;
    {
        let ([xr, xi], [yr, yi]) = (&*x, &mut *y);
        for at in 0..BLOCK {
            let (ar, ai, br, bi) = (xr[at], xi[at], xr[at + BLOCK], xi[at + BLOCK]);
            let [cos, sin] = turns[at];
            let (dr, di) = (ar - br, ai - bi);
            (yr[2 * at], yi[2 * at]) = (ar + br, ai + bi);
            (yr[2 * at + 1], yi[2 * at + 1]) = (dr * cos - di * sin, dr * sin + di * cos);
        }
    }
    let (mut from, mut to) = (y, x);
    // `points` still to be transformed in each of `side` rows that lie side by side.
    let (mut points, mut side) = (BLOCK, 2);
    while points > 1 {
        pass_core(from, to, points / 4, side, turns);
        (from, to) = (to, from);
        (points, side) = (points / 4, side * 4);
    }
    // Six passes: the result is in `x`, where it began.
}

/// A pass by four: `quarter` times four numbers of each of the `side` rows.
#[inline(always)]
fn pass_core([xr, xi]: &Parts, [yr, yi]: &mut Parts, quarter: usize, side: usize, turns: &[[f32; 2]; POINTS]) {
    let every = POINTS / (4 * quarter);
    for p in 0..quarter {
        let [[c1, s1], [c2, s2], [c3, s3]] = [turns[p * every], turns[2 * p * every], turns[3 * p * every]];
        let row = |of: usize| side * (p + of * quarter);
        let (a, b, c, d) = (row(0), row(1), row(2), row(3));
        let (rows_r, rows_i) = (&mut yr[4 * side * p..][..4 * side], &mut yi[4 * side * p..][..4 * side]);
        for q in 0..side {
            let (ar, ai, br, bi) = (xr[a + q], xi[a + q], xr[b + q], xi[b + q]);
            let (cr, ci, dr, di) = (xr[c + q], xi[c + q], xr[d + q], xi[d + q]);
            let (sum_r, sum_i, less_r, less_i) = (ar + cr, ai + ci, ar - cr, ai - ci);
            let (other_r, other_i, turned_r, turned_i) = (br + dr, bi + di, di - bi, br - dr);
            (rows_r[q], rows_i[q]) = (sum_r + other_r, sum_i + other_i);
            let (r, i) = (less_r - turned_r, less_i - turned_i);
            (rows_r[side + q], rows_i[side + q]) = (r * c1 - i * s1, r * s1 + i * c1);
            let (r, i) = (sum_r - other_r, sum_i - other_i);
            (rows_r[2 * side + q], rows_i[2 * side + q]) = (r * c2 - i * s2, r * s2 + i * c2);
            let (r, i) = (less_r + turned_r, less_i + turned_i);
            (rows_r[3 * side + q], rows_i[3 * side + q]) = (r * c3 - i * s3, r * s3 + i * c3);
        }
    }
}

#[cfg(test)]
pub mod testing {
    use super::*;

    /// The parts of a response as the engine has them: the spectrum of each 2,048 samples that begin 1,024 before the part.
    pub fn spectra(response: &[f32]) -> Vec<Spectrum> {
        let part = |at: usize| {
            let (mut x, mut y) = (Box::new([[0.0; POINTS]; 2]), Box::new([[0.0; POINTS]; 2]));
            for i in 0..POINTS {
                let sample = (at * BLOCK + i).checked_sub(BLOCK).and_then(|i| response.get(i));
                x[0][i] = sample.copied().unwrap_or(0.0);
            }
            transform(&mut x, &mut y);
            std::array::from_fn(|i| x[i % 2][i / 2])
        };
        (0..response.len().div_ceil(BLOCK) + 1).map(part).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::testing::spectra;
    use super::*;
    use crate::xma::testing::Dice;

    fn noise(dice: &mut Dice) -> f32 {
        dice.below(2001) as f32 / 1000.0 - 1.0
    }

    #[test]
    fn the_transform_is_the_sum_it_stands_for_and_goes_back() {
        let mut dice = Dice(3);
        let mut x: Box<Parts> = Box::new([[0.0; POINTS]; 2]);
        x.iter_mut().flatten().for_each(|x| *x = noise(&mut dice));
        let (before, mut y) = (x.clone(), Box::new([[0.0; POINTS]; 2]));
        let mut transform = |x: &mut Parts| transform(x, &mut y);
        transform(&mut x);
        for k in [0, 1, 2, 3, 511, 1023, 1024, 1025, 2047] {
            let (mut real, mut imaginary) = (0.0, 0.0);
            for n in 0..POINTS {
                let (sin, cos) = (-((k * n % POINTS) as f64) / POINTS as f64 * std::f64::consts::TAU).sin_cos();
                let (r, i) = (before[0][n] as f64, before[1][n] as f64);
                (real, imaginary) = (real + r * cos - i * sin, imaginary + r * sin + i * cos);
            }
            assert!((x[0][k] as f64 - real).abs() < 2e-3 && (x[1][k] as f64 - imaginary).abs() < 2e-3, "point {k}");
        }
        let [real, imaginary] = &mut *x;
        std::mem::swap(real, imaginary);
        transform(&mut x);
        for n in 0..POINTS {
            let error = (x[1][n] / POINTS as f32 - before[0][n]).abs().max((x[0][n] / POINTS as f32 - before[1][n]).abs());
            assert!(error < 1e-5, "sample {n}: {error}");
        }
    }

    /// Sample by sample: what the echo is by definition, twice as strong (see [`SCALE`]).
    fn slowly(sound: &[f32], response: &[f32]) -> Vec<f32> {
        let echo = |at: usize| (0..response.len().min(at + 1)).map(|age| sound[at - age] as f64 * response[age] as f64).sum::<f64>();
        (0..sound.len()).map(|at| (2.0 * echo(at)) as f32).collect()
    }
    /// A sound of `blocks` blocks. (Every sample twice, so that nothing is at the highest point of its spectrum, which the engine leaves out.)
    fn sound(dice: &mut Dice, blocks: usize) -> Vec<f32> {
        (0..blocks * BLOCK / 2).flat_map(|_| [noise(dice); 2]).collect()
    }
    fn echo(convolver: &mut Convolver, sound: &[f32], gains: [f32; 2]) -> Vec<f32> {
        let blocks = sound.as_chunks().0.iter();
        blocks.flat_map(|block| *convolver.block(block, gains)).collect()
    }
    fn close(a: &[f32], b: &[f32], most: f32) {
        assert_eq!(a.len(), b.len());
        for (at, (a, b)) in a.iter().zip(b).enumerate() {
            assert!((a - b).abs() < most, "sample {at}: {a} is not {b}");
        }
    }

    #[test]
    fn the_echo_is_the_slow_convolutions() {
        let mut dice = Dice(8);
        // Longer than the response, so that the oldest blocks are written over, and with a length that is no whole number of blocks.
        let (sound, response) =
            (sound(&mut dice, 9), (0..3 * BLOCK + 77).map(|at| noise(&mut dice) * (-(at as f32) / 900.0).exp()).collect::<Vec<_>>());
        let parts = spectra(&response);
        assert_eq!(parts.len(), 5);
        let mut convolver = Convolver::default();
        convolver.begin(&parts);
        let whole = slowly(&sound, &response);
        close(&echo(&mut convolver, &sound, [1.0; 2]), &whole, 2e-3);
        // Used again, for a shorter response: nothing is left of the first.
        let short = spectra(&response[..1500]);
        convolver.begin(&short);
        close(&echo(&mut convolver, &sound, [1.0; 2]), &slowly(&sound, &response[..1500]), 2e-3);
    }

    /// Rooms of the game's have parts without high tones, and parts with nothing at all.
    #[test]
    fn points_with_nothing_in_the_response_are_left_out_and_nothing_else_is() {
        let mut dice = Dice(11);
        let mut parts = spectra(&(0..6 * BLOCK).map(|_| noise(&mut dice)).collect::<Vec<_>>());
        parts[0].fill(0.0);
        parts[3].fill(-0.0);
        parts[2][700..].fill(0.0);
        parts[5][..128].fill(0.0);
        let mut sound = sound(&mut dice, 12);
        // The third block is silent: there is a gap in the pairs too.
        sound[2 * BLOCK..3 * BLOCK].fill(0.0);
        let mut convolver = Convolver::default();
        convolver.begin(&parts);
        assert_eq!((convolver.filled[0], convolver.filled[2], convolver.filled[3], convolver.filled[5]), (0, 0x7FF, 0, !3));
        let echo = echo(&mut convolver, &sound, [1.0; 2]);
        // The same by definition, point by point, from the spectra of the blocks with silence behind them.
        let transform = |x: &mut Parts| transform(x, &mut Box::new([[0.0; POINTS]; 2]));
        let blocks: Vec<Box<Parts>> = (sound.chunks_exact(BLOCK))
            .map(|block| {
                let mut x = Box::new([[0.0; POINTS]; 2]);
                x[0][..BLOCK].copy_from_slice(block);
                transform(&mut x);
                x
            })
            .collect();
        for now in 0..blocks.len() {
            let mut sum = Box::new([[0.0; POINTS]; 2]);
            for (part, x) in parts.iter().zip(blocks[..=now].iter().rev()) {
                for point in 0..BLOCK {
                    let (xr, xi, yr, yi) = (x[0][point], x[1][point], part[2 * point], part[2 * point + 1]);
                    let (real, imaginary) = (xr * yr - xi * yi, xr * yi + xi * yr);
                    // (The places of the two are changed, to go backwards.)
                    for (at, real, imaginary) in [(point, real, imaginary), (POINTS - point, real, -imaginary)].into_iter().take(if point == 0 { 1 } else { 2 }) {
                        sum[1][at] += real;
                        sum[0][at] += imaginary;
                    }
                }
            }
            transform(&mut sum);
            let wanted: Vec<f32> = sum[1][BLOCK..].iter().map(|x| x * SCALE).collect();
            close(&echo[now * BLOCK..][..BLOCK], &wanted, 2e-3);
        }
    }

    #[test]
    fn the_strength_goes_from_one_to_the_other_within_a_block() {
        let mut dice = Dice(9);
        let sound = sound(&mut dice, 1);
        let parts = spectra(&[0.5]);
        let mut convolver = Convolver::default();
        convolver.begin(&parts);
        let wanted: Vec<f32> = sound.iter().enumerate().map(|(at, x)| x * (0.25 + 0.5 * at as f32 / BLOCK as f32)).collect();
        close(&echo(&mut convolver, &sound, [0.25, 0.75]), &wanted, 1e-5);
    }

    /// The echo turned all the way down, and up again in the middle of a sound.
    #[test]
    fn a_mute_block_is_silent_and_is_still_in_the_echoes_after_it() {
        let mut dice = Dice(12);
        let parts = spectra(&(0..3 * BLOCK).map(|_| noise(&mut dice)).collect::<Vec<_>>());
        let sound = sound(&mut dice, 10);
        let (mut heard, mut muted) = (Convolver::default(), Convolver::default());
        heard.begin(&parts);
        muted.begin(&parts);
        for (at, block) in sound.chunks_exact(BLOCK).enumerate() {
            let mute = (2..6).contains(&at);
            let whole = echo(&mut heard, block, [1.0; 2]);
            let ours = echo(&mut muted, block, if mute { [0.0; 2] } else { [1.0; 2] });
            if mute {
                assert!(ours.iter().all(|&x| x == 0.0) && whole.iter().any(|&x| x != 0.0), "block {at}");
            } else {
                assert!(ours.iter().zip(&whole).all(|(a, b)| a.to_bits() == b.to_bits()), "block {at}");
            }
        }
        // Coming from nothing or going there it is no mute block.
        assert!(echo(&mut muted, &sound[..BLOCK], [0.0, 1.0]).iter().any(|&x| x != 0.0));
    }

    #[test]
    fn silence_and_what_is_no_number_leave_nothing_behind() {
        let mut dice = Dice(10);
        let parts = spectra(&(0..2 * BLOCK).map(|_| noise(&mut dice)).collect::<Vec<_>>());
        let mut convolver = Convolver::default();
        convolver.begin(&parts);
        let mut strange = sound(&mut dice, 1);
        strange[7] = f32::NAN;
        strange[8] = f32::INFINITY;
        strange[9] = 1e-30;
        assert!(echo(&mut convolver, &strange, [1.0; 2]).iter().all(|x| x.is_finite()));
        // As long as the response reaches, and then nothing, not even something small.
        let after = echo(&mut convolver, &[0.0; 4 * BLOCK], [1.0; 2]);
        assert!(after[..2 * BLOCK].iter().any(|&x| x != 0.0) && after[2 * BLOCK..].iter().all(|&x| x == 0.0));
        // No response at all is no echo.
        convolver.begin(&[]);
        assert!(echo(&mut convolver, &strange, [1.0; 2]).iter().all(|&x| x == 0.0));
    }

    #[test]
    fn avx1_and_scalar_backends_match_slow_convolution() {
        let mut dice = Dice(42);
        let (sound, response) =
            (sound(&mut dice, 6), (0..2 * BLOCK + 53).map(|at| noise(&mut dice) * (-(at as f32) / 600.0).exp()).collect::<Vec<_>>());
        let parts = spectra(&response);
        let whole = slowly(&sound, &response);
        let mut scalar = Convolver::default();
        scalar.begin(&parts);
        let scalar_out: Vec<f32> = sound.as_chunks().0.iter().flat_map(|b| *scalar.block_scalar(b, [1.0; 2])).collect();
        close(&scalar_out, &whole, 2e-3);
        if is_x86_feature_detected!("avx") {
            let mut avx = Convolver::default();
            avx.begin(&parts);
            // SAFETY: AVX1 feature checked above.
            let avx_out: Vec<f32> = sound.as_chunks().0.iter().flat_map(|b| unsafe { *avx.block_avx(b, [1.0; 2]) }).collect();
            close(&avx_out, &whole, 2e-3);
            close(&avx_out, &scalar_out, 1e-4);
        }
    }
}

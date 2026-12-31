//! Finds out what to put in place of a part of a photo.
//!
//! [`fill`] looks for places nearby that go with what surrounds the hole, and says for each pixel
//! where to copy from. It is PatchMatch (Barnes et al. 2009) in the loop of Wexler et al. (2007):
//! guess, find the most similar patches elsewhere, improve the guess with them, and do that from
//! small copies of the photo to larger ones. Copying whole pixels keeps the grain and the sharpness.
//!
//! [`blend`] then takes away the seams between copied parts and towards the photo, by solving for a
//! smooth correction (Pérez et al. 2003).
//!
//! The same input always gives the same result, so that an export looks like the screen. Spots are worked out
//! again each time, so a better way to do it is another [`Method`], and the old ones never change.

use std::collections::BTreeMap;

use rayon::prelude::*;
use serde::{Deserialize, Serialize};

/// Patches reach this far from their middle.
const REACH: usize = 3;
/// Rows that are searched together. Fixed, because the result depends on it.
const BAND: usize = 16;
/// Holes with more pixels than this are only refined, not searched again.
const LARGE: usize = 60_000;

/// How [`fill`] works. Part of what is saved with a photo, so names and results have to stay.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Method {
    /// Until version 1.3. Files from then don't name any.
    #[default]
    First,
    /// Edges go on straight through large holes, and what looks like nothing next to the hole isn't copied.
    Edges,
}

pub type Pixel = [f32; 4];
/// How far away to copy from, in pixels.
pub type Shift = [i16; 2];

/// A piece of a photo, row by row.
#[derive(Clone, Default)]
pub struct Piece {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<Pixel>,
}

impl Piece {
    fn at(&self, x: usize, y: usize) -> Pixel {
        self.pixels[y * self.width + x]
    }
}

/// One size of the photo.
struct Level {
    piece: Piece,
    hole: Vec<bool>,
    /// Middles of patches that can be copied: inside the piece and without a hole.
    whole: Vec<bool>,
    /// How much to trust each pixel. Less towards the middle of the hole.
    trust: Vec<f32>,
    /// The part where patches touch the hole: left, top, right, bottom.
    area: [usize; 4],
    hole_pixels: usize,
    /// How unlike everything next to the hole each pixel is. Empty if that doesn't matter.
    strange: Vec<f32>,
}

impl Level {
    fn new(piece: Piece, hole: Vec<bool>) -> Self {
        let (w, h) = (piece.width, piece.height);
        let mut area = [w, h, 0, 0];
        for (i, _) in hole.iter().enumerate().filter(|(_, hole)| **hole) {
            let (x, y) = (i % w, i / w);
            area = [area[0].min(x), area[1].min(y), area[2].max(x + 1), area[3].max(y + 1)];
        }
        let area = [
            area[0].saturating_sub(REACH),
            area[1].saturating_sub(REACH),
            (area[2] + REACH).min(w),
            (area[3] + REACH).min(h),
        ];
        // Holes above and to the left of each pixel.
        let mut count = vec![0u32; (w + 1) * (h + 1)];
        for y in 0..h {
            let mut row = 0;
            for x in 0..w {
                row += u32::from(hole[y * w + x]);
                count[(y + 1) * (w + 1) + x + 1] = count[y * (w + 1) + x + 1] + row;
            }
        }
        let whole = (0..w * h).map(|i| {
            let (x, y) = (i % w, i / w);
            let inside = x >= REACH && y >= REACH && x + REACH < w && y + REACH < h;
            let count = |x: usize, y: usize| count[y * (w + 1) + x];
            inside && {
                let (l, t, r, b) = (x - REACH, y - REACH, x + REACH + 1, y + REACH + 1);
                count(r, b) + count(l, t) == count(r, t) + count(l, b)
            }
        });
        let whole = whole.collect();
        let trust = distances(&hole, w).iter().map(|d| 1.3f32.powf(-d.min(20.0))).collect();
        let hole_pixels = hole.iter().filter(|hole| **hole).count();
        Self { piece, hole, whole, trust, area, hole_pixels, strange: Vec::new() }
    }

    fn half(&self) -> Self {
        let (w, h) = (self.piece.width / 2, self.piece.height / 2);
        let four = |i: usize| {
            let first = i / w * 2 * self.piece.width + i % w * 2;
            [first, first + 1, first + self.piece.width, first + self.piece.width + 1]
        };
        let pixels = (0..w * h).map(|i| {
            let all = four(i).map(|i| self.piece.pixels[i]);
            std::array::from_fn(|c| (all[0][c] + all[1][c] + all[2][c] + all[3][c]) / 4.0)
        });
        let pixels = pixels.collect();
        let hole = (0..w * h).map(|i| four(i).iter().any(|i| self.hole[*i])).collect();
        Self::new(Piece { width: w, height: h, pixels }, hole)
    }

    /// Without the edge of [`Level::area`].
    fn hole_area(&self) -> [usize; 4] {
        let w = self.piece.width;
        let all = || (0..self.hole.len()).filter(|i| self.hole[*i]).map(|i| (i % w, i / w));
        all().fold([usize::MAX, usize::MAX, 0, 0], |[l, t, r, b], (x, y)| {
            [l.min(x), t.min(y), r.max(x + 1), b.max(y + 1)]
        })
    }

    /// Whether it still makes sense to go smaller.
    fn is_small(&self) -> bool {
        let [l, t, r, b] = self.area;
        let hole = (r - l).min(b - t).saturating_sub(2 * REACH);
        hole <= 4 || self.piece.width.min(self.piece.height) < 40
    }

    /// `shift` leads from this middle of a patch to one that can be copied.
    fn allows(&self, x: usize, y: usize, shift: Shift) -> bool {
        let (x, y) = (x as i32 + i32::from(shift[0]), y as i32 + i32::from(shift[1]));
        let inside = x >= 0 && y >= 0 && x < self.piece.width as i32 && y < self.piece.height as i32;
        inside && self.whole[y as usize * self.piece.width + x as usize]
    }

    /// How different the patch around a place in `guess` is from the one it would be copied from.
    /// Stops counting at `limit`.
    fn difference(&self, guess: &Piece, x: usize, y: usize, shift: Shift, limit: f32) -> f32 {
        let w = self.piece.width;
        let (left, right) = (x.saturating_sub(REACH), (x + REACH + 1).min(w));
        let (top, bottom) = (y.saturating_sub(REACH), (y + REACH + 1).min(self.piece.height));
        let by = i32::from(shift[1]) as isize * w as isize + i32::from(shift[0]) as isize;
        let mut sum = match self.strange.is_empty() {
            true => 0.0,
            false => self.strange[(y * w + x).wrapping_add_signed(by)],
        };
        for y in top..bottom {
            let (from, to) = (y * w + left, y * w + right);
            let there = from.wrapping_add_signed(by);
            let here = guess.pixels[from..to].iter().zip(&self.trust[from..to]);
            let mut row = [0.0; 4];
            for ((a, trust), b) in here.zip(&self.piece.pixels[there..there + to - from]) {
                for c in 0..4 {
                    row[c] += (a[c] - b[c]) * (a[c] - b[c]) * trust;
                }
            }
            sum += row[0] + row[1] + row[2] + row[3];
            if sum >= limit {
                break;
            }
        }
        sum
    }
}

/// The distance of each pixel in a hole from its edge, in pixels, roughly.
fn distances(hole: &[bool], w: usize) -> Vec<f32> {
    let mut all: Vec<f32> = hole.iter().map(|hole| if *hole { 1e6 } else { 0.0 }).collect();
    let h = all.len() / w;
    let relax = |all: &mut [f32], x: usize, y: usize, by: [[isize; 2]; 4]| {
        let mut least = all[y * w + x];
        if least == 0.0 {
            return;
        }
        for [dx, dy] in by {
            let (nx, ny) = (x.wrapping_add_signed(dx), y.wrapping_add_signed(dy));
            if nx < w && ny < h {
                let step = if dx != 0 && dy != 0 { 1.414 } else { 1.0 };
                least = least.min(all[ny * w + nx] + step);
            }
        }
        all[y * w + x] = least;
    };
    for y in 0..h {
        for x in 0..w {
            relax(&mut all, x, y, [[-1, 0], [0, -1], [-1, -1], [1, -1]]);
        }
    }
    for y in (0..h).rev() {
        for x in (0..w).rev() {
            relax(&mut all, x, y, [[1, 0], [0, 1], [1, 1], [-1, 1]]);
        }
    }
    all
}

/// Where the patches around the hole are most similar to.
struct Matches {
    shifts: Vec<Shift>,
    /// The difference of each. Infinite where there is no match, and 0 where none is needed.
    differences: Vec<f32>,
}

/// Small and always the same for a seed (xorshift).
struct Random(u32);

impl Random {
    fn new(parts: [usize; 4]) -> Self {
        let mix = |sum: u32, part: usize| (sum ^ part as u32).wrapping_mul(0x9E37_79B1).rotate_left(13);
        Self(parts.into_iter().fold(0x1234_5678, mix) | 1)
    }

    /// From `-reach` to `reach`.
    fn within(&mut self, reach: i32) -> i32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        ((u64::from(self.0) * (2 * reach as u64 + 1)) >> 32) as i32 - reach
    }
}

/// Where to copy each pixel of the `hole` from, for all pixels of `piece` (0 outside the hole).
/// `None` if there is nothing to copy. Other `seed`s may find something else. `shown` makes colors of the piece
/// look about as different as they are for people; the first method doesn't ask for it.
pub fn fill(
    mut piece: Piece,
    hole: Vec<bool>,
    seed: u32,
    method: Method,
    shown: impl Fn([f32; 3]) -> [f32; 3] + Sync,
) -> Option<Vec<Shift>> {
    add_roughness(&mut piece, &hole);
    let mut levels = vec![Level::new(piece, hole)];
    if levels[0].hole_pixels == 0 {
        return None;
    }
    while !levels.last()?.is_small() {
        let next = levels.last()?.half();
        // Not where too little is left to choose from.
        if next.whole.iter().filter(|whole| **whole).count() < 200 {
            break;
        }
        levels.push(next);
    }
    if !levels.last()?.whole.contains(&true) {
        return None;
    }
    if method == Method::Edges {
        add_strangeness(&mut levels, shown);
    }

    let mut before: Option<(Matches, usize)> = None;
    for (number, level) in levels.iter().enumerate().rev() {
        let w = level.piece.width;
        let mut matches = level.start(before.as_ref(), seed as usize, number);
        let is_first = before.is_none();
        let mut guess = level.piece.clone();
        let one_place = match is_first {
            true => find_source(&level.piece, &level.hole, level.hole_area(), false),
            false => None,
        };
        // Starting with a real piece of the photo leads to a better end than starting smooth.
        if let Some(shift) = one_place {
            matches.shifts.iter_mut().for_each(|v| *v = shift);
            let mut foreign = vec![false; level.hole.len()];
            for i in (0..level.hole.len()).filter(|i| level.hole[*i]) {
                let at = (i as i32 + i32::from(shift[1]) * w as i32 + i32::from(shift[0])) as usize;
                let at = at.min(level.hole.len() - 1);
                guess.pixels[i] = level.piece.pixels[at];
                foreign[i] = level.strange.get(at).is_some_and(|strange| *strange > 0.0);
            }
            // The search looks for what is in the guess, and would put a foreign thing together from pieces.
            if foreign.contains(&true) {
                across(&mut guess, &foreign);
            }
        } else if is_first {
            match method {
                Method::First => smooth_over(&mut guess, &level.hole),
                Method::Edges => across(&mut guess, &level.hole),
            }
        } else {
            level.vote(&matches, &mut guess);
        }
        let is_large = level.hole_pixels > LARGE;
        let rounds = match is_large {
            true => 1,
            false if is_first => 12,
            false => 5,
        };
        for round in 0..rounds {
            // The guess has changed.
            level.measure(&guess, &mut matches);
            for pass in 0..2 {
                let number = [seed as usize, number, round, pass];
                level.search(&guess, &mut matches, number, is_large);
            }
            level.vote(&matches, &mut guess);
        }
        before = Some((matches, w));
    }
    let (matches, _) = before?;
    let level = &levels[0];
    let shift = |i: usize| if level.hole[i] { matches.shifts[i] } else { [0; 2] };
    Some((0..level.hole.len()).map(shift).collect())
}

/// Puts how rough the surroundings are into the fourth channel. Averages of patches are smooth, so
/// without this they find smooth places in the end, even in the middle of sand or fur. The idea is
/// from Newson et al. (2014).
fn add_roughness(piece: &mut Piece, hole: &[bool]) {
    const AROUND: usize = 6;
    /// Chosen by looking at 50 spots in 8 photos: less made rough ground smooth.
    const WEIGHT: f32 = 15.0;
    let (w, h) = (piece.width, piece.height);
    let gray = |i: usize| piece.pixels[i][..3].iter().sum::<f32>() / 3.0;
    // Sums of all changes above and to the left, and their number.
    let mut sums = vec![[0.0f64; 2]; (w + 1) * (h + 1)];
    for y in 0..h {
        let mut row = [0.0; 2];
        for x in 0..w {
            let i = y * w + x;
            if x + 1 < w && y + 1 < h && !hole[i] && !hole[i + 1] && !hole[i + w] {
                row[0] += f64::from((gray(i) - gray(i + 1)).abs() + (gray(i) - gray(i + w)).abs());
                row[1] += 1.0;
            }
            let above = sums[y * (w + 1) + x + 1];
            sums[(y + 1) * (w + 1) + x + 1] = [above[0] + row[0], above[1] + row[1]];
        }
    }
    for (i, px) in piece.pixels.iter_mut().enumerate() {
        let (x, y) = (i % w, i / w);
        let (l, t) = (x.saturating_sub(AROUND), y.saturating_sub(AROUND));
        let (r, b) = ((x + AROUND + 1).min(w), (y + AROUND + 1).min(h));
        let at = |x: usize, y: usize, c: usize| sums[y * (w + 1) + x][c];
        let [sum, count] = [0, 1].map(|c| at(r, b, c) - at(l, b, c) - at(r, t, c) + at(l, t, c));
        px[3] = (sum / count.max(1.0)) as f32 * WEIGHT;
    }
}

/// Finds what looks like nothing next to the hole. In the middle of a hole hardly anything is known, so a patch
/// that fits at the edge would bring along whatever is beside it, like a chimney. What counts are the colors people
/// see: to a camera, bricks are nearly as gray as slates.
fn add_strangeness(levels: &mut [Level], shown: impl Fn([f32; 3]) -> [f32; 3] + Sync) {
    /// Fine enough to see thin things, small enough to be quick.
    const MOST_PIXELS: usize = 400_000;
    /// Colors that are closer than this count as the same.
    const SAME: f32 = 0.05;
    let middle = levels.iter().position(|level| level.piece.pixels.len() <= MOST_PIXELS).unwrap_or(levels.len() - 1);
    let level = &levels[middle];
    let (w, h) = (level.piece.width, level.piece.height);
    // Without most of the noise.
    let soft = (0..w * h).into_par_iter().map(|i| {
        let (x, y) = (i % w, i / w);
        let (mut sum, mut count) = ([0.0; 3], 0.0);
        for y in y.saturating_sub(1)..(y + 2).min(h) {
            for x in x.saturating_sub(1)..(x + 2).min(w) {
                let px = level.piece.at(x, y);
                (0..3).for_each(|c| sum[c] += px[c]);
                count += 1.0;
            }
        }
        shown(sum.map(|v| v / count))
    });
    let soft: Vec<[f32; 3]> = soft.collect();
    // The colors around the hole, but not of its very edge, where some of what goes away may be left. All that
    // occur twice count: without the rare ones between two others, edges would be strange.
    let outside: Vec<bool> = level.hole.iter().map(|hole| !hole).collect();
    let width = (0.15 * (level.hole_pixels as f32).sqrt()).max(4.0);
    let mut cells: BTreeMap<[i32; 3], ([f32; 3], f32)> = BTreeMap::new();
    for (px, _) in soft.iter().zip(distances(&outside, w)).filter(|(_, away)| *away > 1.5 && *away <= width) {
        let (sum, count) = cells.entry(px.map(|v| (v / SAME).floor() as i32)).or_default();
        (0..3).for_each(|c| sum[c] += px[c]);
        *count += 1.0;
    }
    let colors = cells.values().filter(|(_, count)| *count >= 2.0).map(|(sum, count)| sum.map(|v| v / count));
    let colors: Vec<[f32; 3]> = colors.collect();
    if colors.is_empty() {
        return;
    }
    let strange = soft.par_iter().map(|px| {
        let mut nearest = f32::INFINITY;
        for color in &colors {
            nearest = nearest.min((0..3).map(|c| (px[c] - color[c]) * (px[c] - color[c])).sum());
            if nearest <= SAME * SAME {
                return 0.0; // as for nearly all pixels
            }
        }
        // As if every pixel of a patch were that much off.
        (nearest.sqrt() - SAME).powi(2) * ((2 * REACH + 1) * (2 * REACH + 1)) as f32
    });
    levels[middle].strange = strange.collect();
    // Finer copies: like the pixel each one is a part of.
    for n in (0..middle).rev() {
        let ([.., fine], [coarse, ..]) = levels.split_at_mut(n + 1) else { return };
        let (w, h) = (fine.piece.width, fine.piece.height);
        let (small_w, small_h) = (coarse.piece.width, coarse.piece.height);
        let part_of = |i: usize| (i / w / 2).min(small_h - 1) * small_w + (i % w / 2).min(small_w - 1);
        fine.strange = (0..w * h).map(|i| coarse.strange[part_of(i)]).collect();
    }
    // Smaller copies: the strangest of four, so that thin things stay strange.
    for n in middle + 1..levels.len() {
        let ([.., fine], [coarse, ..]) = levels.split_at_mut(n) else { return };
        let (w, h) = (coarse.piece.width, coarse.piece.height);
        let fine_w = fine.piece.width;
        let most = |i: usize| {
            let first = i / w * 2 * fine_w + i % w * 2;
            [first, first + 1, first + fine_w, first + fine_w + 1].iter().map(|i| fine.strange[*i]).fold(0.0, f32::max)
        };
        coarse.strange = (0..w * h).map(most).collect();
    }
}

/// Fills a hole by going straight through it in eight directions. The directions count most whose two ends look
/// alike: along an edge they do, across it they don't. So edges go on through the hole, where [`smooth_over`]
/// draws new ones in its middle.
fn across(guess: &mut Piece, hole: &[bool]) {
    const WAYS: [[f32; 2]; 8] =
        [[1.0, 0.0], [1.0, 0.5], [1.0, 1.0], [0.5, 1.0], [0.0, 1.0], [-0.5, 1.0], [-1.0, 1.0], [-1.0, 0.5]];
    let (w, h) = (guess.width as i32, guess.height as i32);
    // The first known pixel in a direction, and how far away it is.
    let end = |x: i32, y: i32, by: [f32; 2]| -> Option<(Pixel, f32)> {
        for step in 1.. {
            let step = step as f32;
            let (x, y) = ((x as f32 + by[0] * step).round() as i32, (y as f32 + by[1] * step).round() as i32);
            if x < 0 || y < 0 || x >= w || y >= h {
                break;
            }
            let i = (y * w + x) as usize;
            if !hole[i] {
                return Some((guess.pixels[i], step * by[0].hypot(by[1])));
            }
        }
        None
    };
    let through = |i: usize| -> Option<Pixel> {
        let (x, y) = (i as i32 % w, i as i32 / w);
        let (mut sum, mut total) = ([0.0; 4], 0.0);
        for by in WAYS {
            let (Some((a, to_a)), Some((b, to_b))) = (end(x, y, by), end(x, y, by.map(|v| -v))) else { continue };
            let different: f32 = (0..4).map(|c| (a[c] - b[c]) * (a[c] - b[c])).sum();
            let weight = 1.0 / (different + 1e-4).powi(2) / (to_a + to_b);
            let share = to_a / (to_a + to_b);
            (0..4).for_each(|c| sum[c] += (a[c] + (b[c] - a[c]) * share) * weight);
            total += weight;
        }
        (total > 0.0).then(|| sum.map(|v| v / total))
    };
    let found: Vec<Option<Pixel>> =
        (0..hole.len()).into_par_iter().map(|i| if hole[i] { through(i) } else { None }).collect();
    // Next to the edge of the photo there may be nothing on the other side.
    let left: Vec<bool> = found.iter().zip(hole).map(|(px, hole)| *hole && px.is_none()).collect();
    for (px, new) in guess.pixels.iter_mut().zip(found) {
        *px = new.unwrap_or(*px);
    }
    smooth_over(guess, &left);
}

/// Fills a hole with an average of what is around it.
fn smooth_over(guess: &mut Piece, hole: &[bool]) {
    let w = guess.width;
    let mut open: Vec<usize> = (0..hole.len()).filter(|i| hole[*i]).collect();
    let mut known: Vec<bool> = hole.iter().map(|hole| !hole).collect();
    while !open.is_empty() {
        let around = |i: usize| {
            let (x, y) = (i % w, i / w);
            let near = [(x > 0, -1), (x + 1 < w, 1), (y > 0, -(w as isize)), (y + 1 < guess.height, w as isize)];
            near.into_iter().filter(|(there, _)| *there).map(move |(_, by)| i.wrapping_add_signed(by))
        };
        let ring: Vec<(usize, Pixel)> = open
            .iter()
            .filter_map(|i| {
                let all: Vec<Pixel> = around(*i).filter(|i| known[*i]).map(|i| guess.pixels[i]).collect();
                let mean = |c: usize| all.iter().map(|px| px[c]).sum::<f32>() / all.len() as f32;
                (!all.is_empty()).then(|| (*i, std::array::from_fn(mean)))
            })
            .collect();
        if ring.is_empty() {
            return;
        }
        for (i, px) in ring {
            (guess.pixels[i], known[i]) = (px, true);
        }
        open.retain(|i| !known[*i]);
    }
}

impl Level {
    /// Matches from the smaller copy of the photo, or random ones.
    fn start(&self, smaller: Option<&(Matches, usize)>, seed: usize, number: usize) -> Matches {
        let (w, h) = (self.piece.width, self.piece.height);
        let mut shifts = vec![[0; 2]; w * h];
        let places: Vec<usize> = (0..w * h).filter(|i| self.whole[*i]).collect();
        let mut random = Random::new([seed, number, 77, 0]);
        let [l, t, r, b] = self.area;
        for y in t..b {
            for x in l..r {
                let from_smaller = smaller.map(|(matches, small_w)| {
                    let small_h = matches.shifts.len() / small_w;
                    let i = (y / 2).min(small_h - 1) * small_w + (x / 2).min(small_w - 1);
                    matches.shifts[i].map(|v| v * 2)
                });
                shifts[y * w + x] = match from_smaller.filter(|shift| self.allows(x, y, *shift)) {
                    Some(shift) => shift,
                    None if places.is_empty() => [0; 2],
                    None => {
                        let half = places.len() / 2;
                        let i = (half as i32 + random.within(half as i32)) as usize;
                        let to = places[i.min(places.len() - 1)];
                        [(to % w) as i16 - x as i16, (to / w) as i16 - y as i16]
                    }
                };
            }
        }
        Matches { shifts, differences: vec![f32::INFINITY; w * h] }
    }

    fn measure(&self, guess: &Piece, matches: &mut Matches) {
        let w = self.piece.width;
        let [l, t, r, b] = self.area;
        let Matches { shifts, differences } = matches;
        let rows = differences[t * w..b * w].par_chunks_mut(w).zip(shifts[t * w..b * w].par_chunks(w));
        rows.enumerate().for_each(|(y, (differences, shifts))| {
            for x in l..r {
                let y = y + t;
                differences[x] = match self.allows(x, y, shifts[x]) {
                    true => self.difference(guess, x, y, shifts[x], f32::INFINITY),
                    false => f32::INFINITY,
                };
            }
        });
    }

    /// One pass over all patches: try what the neighbors found, and places at random.
    fn search(&self, guess: &Piece, matches: &mut Matches, number: [usize; 4], only_near: bool) {
        let w = self.piece.width;
        let [l, t, r, b] = self.area;
        let before = matches.shifts.clone();
        let Matches { shifts, differences } = matches;
        let bands = shifts[t * w..b * w]
            .par_chunks_mut(BAND * w)
            .zip(differences[t * w..b * w].par_chunks_mut(BAND * w));
        let backwards = number[3] % 2 == 1;
        let far = w.max(self.piece.height) as i32;
        bands.enumerate().for_each(|(band, (shifts, differences))| {
            let mut random = Random::new([number[0], number[1] * 100 + number[2], number[3], band]);
            let first = t + band * BAND;
            let rows = shifts.len() / w;
            for step in 0..rows * (r - l) {
                let step = if backwards { rows * (r - l) - 1 - step } else { step };
                let (x, row) = (l + step % (r - l), step / (r - l));
                let (i, y) = (row * w + x, first + row);
                let mut best = (shifts[i], differences[i]);
                let consider = |shift: Shift, best: &mut (Shift, f32), better: f32| {
                    if shift != best.0 && self.allows(x, y, shift) {
                        let limit = if best.1.is_finite() { best.1 * better } else { best.1 };
                        let difference = self.difference(guess, x, y, shift, limit);
                        if difference < limit {
                            *best = (shift, difference);
                        }
                    }
                };
                let side = if backwards { x + 1 } else { x.wrapping_sub(1) };
                if (l..r).contains(&side) {
                    consider(shifts[row * w + side], &mut best, 1.0);
                }
                let line = if backwards { y + 1 } else { y.wrapping_sub(1) };
                if (t..b).contains(&line) {
                    // Rows of other bands are as they were before this pass.
                    let own = (first..first + rows).contains(&line);
                    let above = if own { shifts[(line - first) * w + x] } else { before[line * w + x] };
                    consider(above, &mut best, 1.0);
                }
                let mut reach = if only_near { 2 } else { far };
                while reach >= 1 {
                    let near = |v: i16, by: i32| (i32::from(v) + by).clamp(-30_000, 30_000) as i16;
                    let shift = [
                        near(best.0[0], random.within(reach)),
                        near(best.0[1], random.within(reach)),
                    ];
                    // Pieces that stay together look better than ones that fit a little better.
                    consider(shift, &mut best, 0.95);
                    reach /= 2;
                }
                (shifts[i], differences[i]) = best;
            }
        });
    }

    /// Makes a new guess: the average of all patches that cover a pixel.
    fn vote(&self, matches: &Matches, guess: &mut Piece) {
        let (w, h) = (self.piece.width, self.piece.height);
        let [l, t, r, b] = self.area;
        let mut all: Vec<f32> = (t..b)
            .flat_map(|y| (l..r).map(move |x| y * w + x))
            .filter(|i| self.hole[*i])
            .map(|i| matches.differences[i])
            .filter(|d| d.is_finite())
            .collect();
        let usual = match all.len() {
            0 => 1.0,
            n => *all.select_nth_unstable_by(n * 3 / 4, f32::total_cmp).1,
        };
        let sharpness = 1.0 / (2.0 * usual).max(1e-9);
        let weight = |i: usize| match matches.differences[i] {
            d if d.is_finite() => self.trust[i] * (-d * sharpness).exp().max(1e-6),
            _ if all.is_empty() => 1.0, // nothing is measured yet
            _ => 0.0,
        };
        let weights: Vec<f32> = (0..w * h).map(|i| if all_in(i, w, self.area) { weight(i) } else { 0.0 }).collect();
        guess.pixels[t * w..b * w].par_chunks_mut(w).enumerate().for_each(|(row, line)| {
            let y = t + row;
            for (x, px) in line.iter_mut().enumerate().take(r).skip(l) {
                if !self.hole[y * w + x] {
                    continue;
                }
                let (mut sum, mut total) = ([0.0; 4], 0.0);
                for py in y.saturating_sub(REACH).max(t)..(y + REACH + 1).min(b) {
                    for px in x.saturating_sub(REACH).max(l)..(x + REACH + 1).min(r) {
                        let i = py * w + px;
                        let shift = matches.shifts[i];
                        if weights[i] > 0.0 && self.allows(px, py, shift) {
                            let from = self.piece.at(
                                (x as i32 + i32::from(shift[0])) as usize,
                                (y as i32 + i32::from(shift[1])) as usize,
                            );
                            for c in 0..4 {
                                sum[c] += from[c] * weights[i];
                            }
                            total += weights[i];
                        }
                    }
                }
                if total > 0.0 {
                    *px = sum.map(|v| v / total);
                }
            }
        });
    }
}

fn all_in(i: usize, w: usize, [l, t, r, b]: [usize; 4]) -> bool {
    (l..r).contains(&(i % w)) && (t..b).contains(&(i / w))
}

/// The place whose surroundings are most like those of the hole. `target` is the part of the piece
/// with the hole. With `any_light`, only differences besides brightness and color count.
pub fn find_source(piece: &Piece, hole: &[bool], target: [usize; 4], any_light: bool) -> Option<Shift> {
    let [left, top, right, bottom] = target;
    // A rough search on a small copy, then a fine one around the best place.
    let scale = ((right - left).max(bottom - top) / 40).max(1);
    let (w, h) = (piece.width / scale, piece.height / scale);
    let average = |i: usize| {
        let (x, y) = (i % w * scale, i / w * scale);
        let (mut sum, mut is_hole) = ([0.0; 4], false);
        for y in y..y + scale {
            for x in x..x + scale {
                let px = piece.pixels[y * piece.width + x];
                (0..4).for_each(|c| sum[c] += px[c]);
                is_hole |= hole[y * piece.width + x];
            }
        }
        (sum.map(|v| v / (scale * scale) as f32), is_hole)
    };
    let (pixels, small_hole): (Vec<Pixel>, Vec<bool>) = (0..w * h).into_par_iter().map(average).unzip();
    let small = Piece { width: w, height: h, pixels };
    let all = || (-(h as i32)..h as i32).flat_map(|y| (-(w as i32)..w as i32).map(move |x| [x, y]));
    let best = closest(&small, &small_hole, any_light, all().collect())?;
    if scale == 1 {
        return Some(best.map(|v| v as i16));
    }
    let reach = scale as i32;
    // Not every pixel of a large ring is needed for that.
    let step = (scale / 4).max(1);
    let near = (-reach..=reach).step_by(step).flat_map(|y| (-reach..=reach).step_by(step).map(move |x| [x, y]));
    let near = near.map(|[x, y]| [best[0] * reach + x, best[1] * reach + y]).collect();
    let fine = closest(piece, hole, any_light, near);
    Some(fine.unwrap_or(best.map(|v| v * reach)).map(|v| v as i16))
}

fn closest(piece: &Piece, hole: &[bool], any_light: bool, shifts: Vec<[i32; 2]>) -> Option<[i32; 2]> {
    let (w, h) = (piece.width as i32, piece.height as i32);
    let is_hole = |x: i32, y: i32| x >= 0 && y >= 0 && x < w && y < h && hole[(y * w + x) as usize];
    let inside: Vec<[i32; 2]> =
        (0..h).flat_map(|y| (0..w).map(move |x| [x, y])).filter(|[x, y]| is_hole(*x, *y)).collect();
    let size = (inside.len() as f32).sqrt();
    // The hole's own pixels next to its edge, and those around it.
    let width = (size * 0.15).ceil().clamp(2.0, 12.0) as i32;
    let around = |[x, y]: &[i32; 2]| {
        !is_hole(*x, *y)
            && [(width, 0), (-width, 0), (0, width), (0, -width), (width, width), (-width, -width), (width, -width), (-width, width)]
                .iter()
                .any(|(dx, dy)| is_hole(x + dx, y + dy))
    };
    let mut ring: Vec<[i32; 2]> =
        (0..h).flat_map(|y| (0..w).map(move |x| [x, y])).filter(around).collect();
    let thin = ring.len().div_ceil(1500);
    ring = ring.into_iter().step_by(thin.max(1)).collect();
    let sparse: Vec<_> = inside.iter().step_by(inside.len().div_ceil(400).max(1)).collect();
    if ring.is_empty() {
        return None;
    }
    let cost = |[dx, dy]: &[i32; 2]| -> Option<f32> {
        let fits = |[x, y]: &[i32; 2]| {
            let (x, y) = (x + dx, y + dy);
            x >= 0 && y >= 0 && x < w && y < h && !is_hole(x, y)
        };
        if !sparse.iter().all(|at| fits(at)) {
            return None;
        }
        let (mut sum, mut squares, mut count) = ([0.0f32; 4], 0.0, 0.0);
        for at in ring.iter().filter(|at| fits(at)) {
            let here = piece.pixels[(at[1] * w + at[0]) as usize];
            let there = piece.pixels[((at[1] + dy) * w + at[0] + dx) as usize];
            for c in 0..4 {
                let d = here[c] - there[c];
                sum[c] += d;
                squares += d * d;
            }
            count += 1.0;
        }
        if count < ring.len() as f32 * 0.6 {
            return None;
        }
        // Light that is a bit different is fine for healing, but not any light.
        let light = sum.iter().map(|v| v * v).sum::<f32>() / (count * count);
        let different = squares / count - if any_light { light * 0.9 } else { 0.0 };
        let far = (dx * dx + dy * dy) as f32 / (size * size);
        Some((different + 2e-5) * (1.0 + 0.03 * far.sqrt()))
    };
    let costs: Vec<Option<f32>> = shifts.par_iter().map(cost).collect();
    let best = costs.iter().zip(&shifts).filter_map(|(cost, shift)| Some((cost.as_ref()?, shift)));
    best.min_by(|a, b| a.0.total_cmp(b.0)).map(|(_, shift)| *shift)
}

/// Copies pixels into a hole and corrects them so that there are no edges where there were none.
/// `shifts` are from [`fill`], or all the same. `careful` leaves edges that are too strong to be a
/// difference in light. The result covers `area` of the piece (left, top, right, bottom).
pub fn blend(
    piece: &Piece,
    hole: &[bool],
    shift: impl Fn(usize) -> Shift,
    area: [usize; 4],
    careful: bool,
) -> Vec<Pixel> {
    let w = piece.width;
    let [left, top, right, bottom] = area;
    let (width, height) = (right - left, bottom - top);
    let from = |x: usize, y: usize, shift: Shift| -> Option<usize> {
        let (x, y) = (x as i32 + i32::from(shift[0]), y as i32 + i32::from(shift[1]));
        let inside = x >= 0 && y >= 0 && x < w as i32 && y < piece.height as i32;
        inside.then(|| y as usize * w + x as usize)
    };
    // How much the photo differs from what is copied, just outside of the hole. Averaged, because
    // one pixel is mostly noise.
    let step = |x: usize, y: usize, shift: Shift| -> Pixel {
        let (mut sum, mut count) = ([0.0; 4], 0.0);
        for y in y.saturating_sub(2)..(y + 3).min(piece.height) {
            for x in x.saturating_sub(2)..(x + 3).min(w) {
                if let (false, Some(there)) = (hole[y * w + x], from(x, y, shift)) {
                    for c in 0..4 {
                        sum[c] += piece.pixels[y * w + x][c] - piece.pixels[there][c];
                    }
                    count += 1.0;
                }
            }
        }
        let mean = sum.map(|v| v / f32::max(count, 1.0));
        let size = mean.iter().map(|v| v * v).sum::<f32>().sqrt();
        let share = if careful { 1.0 / (1.0 + (size / 0.12).powi(4)) } else { 1.0 };
        mean.map(|v| v * share)
    };
    let mut grid = Grid::new(width, height);
    let mut right_side = vec![[0.0; 4]; width * height];
    for y in top..bottom {
        for x in left..right {
            if !hole[y * w + x] {
                continue;
            }
            let i = (y - top) * width + x - left;
            let own = shift(y * w + x);
            grid.inside[i] = true;
            let near = [(1, 0), (-1, 0), (0, 1), (0, -1)];
            for (dx, dy) in near {
                let (nx, ny) = (x.wrapping_add_signed(dx), y.wrapping_add_signed(dy));
                if nx >= w || ny >= piece.height {
                    continue;
                }
                if !hole[ny * w + nx] {
                    let step = step(nx, ny, own);
                    (0..4).for_each(|c| right_side[i][c] += step[c]);
                    grid.edge[i] += 1.0;
                    continue;
                }
                if dx + dy > 0 {
                    if dx == 1 { grid.across[i] = 1.0 } else { grid.down[i] = 1.0 }
                }
                let other = shift(ny * w + nx);
                if other == own {
                    continue;
                }
                // Between two copied parts, go on like the average of both.
                let ends = [from(x, y, other), from(x, y, own), from(nx, ny, other), from(nx, ny, own)];
                if let [Some(a), Some(b), Some(c), Some(d)] = ends {
                    for i4 in 0..4 {
                        let px = |i: usize| piece.pixels[i][i4];
                        right_side[i][i4] += 0.5 * (px(a) - px(b) + px(c) - px(d));
                    }
                }
            }
        }
    }
    let mut correction = vec![[0.0; 4]; width * height];
    for _ in 0..5 {
        grid.cycle(&mut correction, &right_side);
    }
    let pixel = |i: usize| {
        let (x, y) = (left + i % width, top + i / width);
        let there = if grid.inside[i] { from(x, y, shift(y * w + x)) } else { None };
        let Some(there) = there else { return piece.at(x, y) };
        std::array::from_fn(|c| piece.pixels[there][c] + correction[i][c])
    };
    (0..width * height).map(pixel).collect()
}

/// An equation for each pixel: the differences to its neighbors and to the edge have to add up to a
/// given number. Solved with the multigrid method.
struct Grid {
    width: usize,
    height: usize,
    inside: Vec<bool>,
    /// How strongly a pixel is tied to the next one to the right, below, and to the edge.
    across: Vec<f32>,
    down: Vec<f32>,
    edge: Vec<f32>,
    half: Option<Box<Grid>>,
}

impl Grid {
    fn new(width: usize, height: usize) -> Self {
        let zeros = vec![0.0; width * height];
        Self {
            width,
            height,
            inside: vec![false; width * height],
            across: zeros.clone(),
            down: zeros.clone(),
            edge: zeros,
            half: None,
        }
    }

    fn halved(&self) -> Self {
        let mut half = Self::new(self.width.div_ceil(2), self.height.div_ceil(2));
        for i in (0..self.inside.len()).filter(|i| self.inside[*i]) {
            let (x, y) = (i % self.width, i / self.width);
            let to = y / 2 * half.width + x / 2;
            half.inside[to] = true;
            // Twice as many ties side by side, but each is twice as long.
            if x % 2 == 1 {
                half.across[to] += self.across[i] / 2.0;
            }
            if y % 2 == 1 {
                half.down[to] += self.down[i] / 2.0;
            }
            half.edge[to] += self.edge[i] / 1.5;
        }
        half
    }

    /// The sum of the neighbors, and how strongly a pixel is tied in all.
    fn around(&self, values: &[Pixel], i: usize) -> (Pixel, f32) {
        let (mut sum, mut total) = ([0.0; 4], self.edge[i]);
        let mut add = |tie: f32, other: usize| {
            if tie > 0.0 {
                (0..4).for_each(|c| sum[c] += values[other][c] * tie);
                total += tie;
            }
        };
        let w = self.width;
        add(self.across[i], i + 1);
        add(self.down[i], i + w);
        if !i.is_multiple_of(w) {
            add(self.across[i - 1], i - 1);
        }
        if i >= w {
            add(self.down[i - w], i - w);
        }
        (sum, total)
    }

    fn smooth(&self, values: &mut [Pixel], wanted: &[Pixel], rounds: usize) {
        for round in 0..rounds * 2 {
            for y in 0..self.height {
                for x in ((y + round) % 2..self.width).step_by(2) {
                    let i = y * self.width + x;
                    if self.inside[i] {
                        let (sum, total) = self.around(values, i);
                        if total > 0.0 {
                            values[i] = std::array::from_fn(|c| (sum[c] + wanted[i][c]) / total);
                        }
                    }
                }
            }
        }
    }

    /// Brings `values` closer to the solution.
    fn cycle(&mut self, values: &mut [Pixel], wanted: &[Pixel]) {
        if self.width.max(self.height) <= 4 {
            return self.smooth(values, wanted, 20);
        }
        self.smooth(values, wanted, 2);
        let mut half = self.half.take().unwrap_or_else(|| Box::new(self.halved()));
        let mut rest = vec![[0.0; 4]; half.width * half.height];
        let (width, half_width) = (self.width, half.width);
        let place = |i: usize| i / width / 2 * half_width + i % width / 2;
        for i in (0..values.len()).filter(|i| self.inside[*i]) {
            let (sum, total) = self.around(values, i);
            for c in 0..4 {
                rest[place(i)][c] += wanted[i][c] + sum[c] - values[i][c] * total;
            }
        }
        let mut better = vec![[0.0; 4]; rest.len()];
        half.cycle(&mut better, &rest);
        for i in (0..values.len()).filter(|i| self.inside[*i]) {
            let by = better[place(i)];
            (0..4).for_each(|c| values[i][c] += by[c]);
        }
        self.half = Some(half);
        self.smooth(values, wanted, 2);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn piece(width: usize, height: usize, at: impl Fn(f32, f32) -> f32) -> Piece {
        let px = |i: usize| {
            let v = at((i % width) as f32, (i / width) as f32);
            [v, v * 0.5, 1.0 - v, 0.0]
        };
        Piece { width, height, pixels: (0..width * height).map(px).collect() }
    }

    fn disc(piece: &Piece, [cx, cy]: [f32; 2], radius: f32) -> Vec<bool> {
        let inside = |i: usize| {
            let (x, y) = ((i % piece.width) as f32, (i / piece.width) as f32);
            (x - cx).hypot(y - cy) < radius
        };
        (0..piece.pixels.len()).map(inside).collect()
    }

    /// Fills a hole with nonsense in it, and returns the largest and the average mistake.
    fn repaired(good: &Piece, hole: &[bool], method: Method) -> (f32, f32) {
        let mut broken = good.clone();
        broken.pixels.iter_mut().zip(hole).filter(|(_, hole)| **hole).for_each(|(px, _)| *px = [5.0; 4]);
        let shifts = fill(broken.clone(), hole.to_vec(), 1, method, |px| px).unwrap();
        assert_eq!(shifts, fill(broken.clone(), hole.to_vec(), 1, method, |px| px).unwrap(), "always the same");
        let alone = rayon::ThreadPoolBuilder::new().num_threads(1).build().unwrap();
        let once_more = alone.install(|| fill(broken.clone(), hole.to_vec(), 1, method, |px| px));
        assert_eq!(shifts, once_more.unwrap(), "on any number of threads");
        let all = [0, 0, good.width, good.height];
        let result = blend(&broken, hole, |i| shifts[i], all, true);
        let (mut most, mut sum, mut count) = (0.0f32, 0.0, 0.0);
        for ((a, b), hole) in result.iter().zip(&good.pixels).zip(hole) {
            let mistake = (a[0] - b[0]).abs();
            assert!(*hole || mistake == 0.0, "only the hole changes");
            if *hole {
                (most, sum, count) = (most.max(mistake), sum + mistake, count + 1.0);
            }
        }
        (most, sum / count)
    }

    /// Made only of whole numbers, so that it is the same on every computer. A slanted edge and grain, and
    /// something bright to the right.
    fn made_up(width: usize, height: usize) -> Piece {
        let px = |i: usize| {
            let (x, y) = (i % width, i / width);
            let grain = ((x * 7919 + y * 104_729) ^ (x * y * 31)) % 64;
            let ground = if y * 4 > x + height { 600 } else { 250 };
            let thing = if x > width * 3 / 4 && y % 40 < 12 { 300 } else { 0 };
            [ground + grain + thing, ground + 2 * grain, 900 - ground + grain, 0].map(|v| v as f32 / 1024.0)
        };
        Piece { width, height, pixels: (0..width * height).map(px).collect() }
    }

    /// Spots in files that people have must look the same forever.
    #[test]
    fn the_first_method_never_changes() {
        // Other systems may round `exp` and `powf` differently.
        if !cfg!(all(windows, target_env = "msvc")) {
            return;
        }
        let hash = |shifts: Vec<Shift>| {
            let add = |sum: u64, v: i16| (sum ^ u64::from(v as u16)).wrapping_mul(0x0100_0000_01b3);
            shifts.into_iter().flatten().fold(0xcbf2_9ce4_8422_2325, add)
        };
        // Small, large, and one that is too wide to start with a single copied place.
        let small = made_up(120, 90);
        let large = made_up(420, 300);
        let wide = made_up(300, 140);
        let whole_width = (0..300 * 140).map(|i| (6..294).contains(&(i % 300)) && (50..90).contains(&(i / 300))).collect();
        let all = [
            hash(fill(small.clone(), disc(&small, [50.0, 45.0], 9.0), 0, Method::First, |px| px).unwrap()),
            hash(fill(small.clone(), disc(&small, [50.0, 45.0], 9.0), 3, Method::First, |px| px).unwrap()),
            hash(fill(large.clone(), disc(&large, [200.0, 140.0], 60.0), 0, Method::First, |px| px).unwrap()),
            hash(fill(wide, whole_width, 0, Method::First, |px| px).unwrap()),
        ];
        let expected = [
            8_064_730_789_367_679_821,
            11_448_524_917_337_270_654,
            2_581_576_014_451_420_396,
            4_954_478_664_093_030_071,
        ];
        assert_eq!(all, expected);
    }

    #[test]
    fn patterns_go_on_through_a_hole() {
        // Diagonal stripes, on a photo that gets brighter to the right.
        let good = piece(160, 120, |x, y| 0.3 + 0.002 * x + 0.1 * ((x + y) * 0.45).sin());
        for method in [Method::First, Method::Edges] {
            let (most, mean) = repaired(&good, &disc(&good, [80.0, 60.0], 18.0), method);
            assert!(mean < 0.02 && most < 0.1, "{method:?}: {mean} {most}");
        }
    }

    #[test]
    fn edges_go_on_through_a_hole() {
        let good = piece(200, 160, |x, y| if y > 0.3 * x + 40.0 { 0.7 } else { 0.2 });
        for method in [Method::First, Method::Edges] {
            let (_, mean) = repaired(&good, &disc(&good, [100.0, 72.0], 16.0), method);
            assert!(mean < 0.03, "{method:?}: {mean}");
        }
    }

    #[test]
    fn edges_go_on_straight_where_no_single_place_fits() {
        // A slope with grain, under a hole that is so large that nothing beside it can be moved there.
        let good = piece(400, 300, |x, y| {
            let grain = ((x * 12.9898 + y * 78.233).sin() * 43758.547).fract() * 0.04;
            grain + if y - 150.0 > x - 200.0 { 0.7 } else { 0.2 }
        });
        let hole: Vec<bool> =
            (0..400 * 300).map(|i| (90..310).contains(&(i % 400)) && (60..240).contains(&(i / 400))).collect();
        let [first, edges] = [Method::First, Method::Edges].map(|method| repaired(&good, &hole, method).1);
        assert!(edges < 0.025 && edges < first / 2.0, "{first} {edges}");
    }

    #[test]
    fn the_first_guess_goes_straight_through() {
        // Up to the edge of the photo, too, where there is only one side.
        let good = piece(120, 90, |x, y| if y > 0.5 * x + 15.0 { 0.7 } else { 0.2 });
        for middle in [[60.0, 45.0], [60.0, 88.0]] {
            let hole = disc(&good, middle, 20.0);
            let mut guess = good.clone();
            guess.pixels.iter_mut().zip(&hole).filter(|(_, hole)| **hole).for_each(|(px, _)| *px = [5.0; 4]);
            across(&mut guess, &hole);
            let wrong = guess.pixels.iter().zip(&good.pixels).filter(|(a, b)| (a[0] - b[0]).abs() > 0.1).count();
            let all = hole.iter().filter(|hole| **hole).count();
            assert!(wrong * 20 < all, "{wrong} of {all}");
        }
    }

    #[test]
    fn foreign_things_are_not_copied_into_a_hole() {
        // Fine stripes, and dark things of a color that is nowhere next to the hole.
        let is_thing = |x: usize, y: usize| x % 60 < 14 && y % 50 < 14;
        let mut good = piece(360, 300, |x, y| 0.5 + 0.08 * (x * 0.6).sin() * (y * 0.23).cos());
        let hole = disc(&good, [180.0, 150.0], 50.0);
        let near = disc(&good, [180.0, 150.0], 70.0);
        for i in (0..good.pixels.len()).filter(|i| !near[*i] && is_thing(i % 360, i / 360)) {
            good.pixels[i] = [0.1, 0.6, 0.1, 0.0];
        }
        let copied = |method| {
            let shifts = fill(good.clone(), hole.clone(), 0, method, |px| px).unwrap();
            let from = |i: usize| (i as i32 + i32::from(shifts[i][1]) * 360 + i32::from(shifts[i][0])) as usize;
            (0..hole.len()).filter(|i| hole[*i] && good.pixels[from(*i)] == [0.1, 0.6, 0.1, 0.0]).count()
        };
        let (first, edges) = (copied(Method::First), copied(Method::Edges));
        assert!(first > 0 && edges == 0, "{first} {edges}");
    }

    #[test]
    fn light_is_adapted_to_the_surroundings() {
        let good = piece(100, 80, |x, _| 0.2 + 0.005 * x);
        let hole = disc(&good, [50.0, 40.0], 12.0);
        let area = [30, 20, 70, 60];
        let result = blend(&good, &hole, |_| [-28, 0], area, false);
        for (i, px) in result.iter().enumerate() {
            let expected = good.at(30 + i % 40, 20 + i / 40);
            assert!((px[0] - expected[0]).abs() < 0.004, "{px:?} {expected:?}");
        }
    }

    #[test]
    fn without_anything_to_copy_there_is_no_answer() {
        let good = piece(30, 30, |x, _| x);
        let tiny = piece(5, 4, |x, _| x);
        for method in [Method::First, Method::Edges] {
            assert!(fill(good.clone(), vec![true; 900], 0, method, |px| px).is_none());
            assert!(fill(good.clone(), vec![false; 900], 0, method, |px| px).is_none());
            // Too small for a single patch.
            assert!(fill(tiny.clone(), vec![true; 20], 0, method, |px| px).is_none());
        }
    }
}

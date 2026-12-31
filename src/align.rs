//! Finds out how the camera moved between two photos of the same thing.
//!
//! One photo is moved, turned and tilted until the difference to the other is smallest, first in tiny
//! copies and then in larger ones (after Lucas and Kanade, 1981). It compares logarithms, so that another
//! exposure is only a number that is found at the same time, and it doesn't listen to places that don't
//! fit at all, like people who walked on.

use rayon::prelude::*;

use crate::merge::solve;

/// Pixels of the photo for each one in [`Small`], in both directions.
const STEP: usize = 4;

/// The brightness of a photo in squares of 4 x 4 pixels.
pub struct Small {
    pub size: [usize; 2],
    pub light: Vec<f32>,
    /// Not blown out.
    pub ok: Vec<bool>,
}

impl Small {
    /// `at` is about a pixel of the photo with `size`, counted row by row.
    pub fn new([width, height]: [usize; 2], at: impl Fn(usize) -> (f32, bool) + Sync) -> Self {
        let size = [width / STEP, height / STEP];
        let one = |i: usize| {
            let (x, y) = (i % size[0] * STEP, i / size[0] * STEP);
            let (mut sum, mut ok) = (0.0, true);
            for row in y..y + STEP {
                for column in x..x + STEP {
                    let (light, is_ok) = at(row * width + column);
                    sum += light;
                    ok &= is_ok;
                }
            }
            (sum / (STEP * STEP) as f32, ok)
        };
        let (light, ok) = (0..size[0] * size[1]).into_par_iter().map(one).unzip();
        Self { size, light, ok }
    }

    /// Half as large.
    fn half(&self) -> Self {
        let size = self.size.map(|side| side / 2);
        let one = |i: usize| {
            let (x, y) = (i % size[0] * 2, i / size[0] * 2);
            let places = [0, 1, self.size[0], self.size[0] + 1].map(|d| y * self.size[0] + x + d);
            (places.iter().map(|p| self.light[*p]).sum::<f32>() / 4.0, places.iter().all(|p| self.ok[*p]))
        };
        let (light, ok) = (0..size[0] * size[1]).into_par_iter().map(one).unzip();
        Self { size, light, ok }
    }

    /// From a place in this copy to one in the photo, and back.
    pub fn full(at: [usize; 2]) -> [f32; 2] {
        at.map(|v| (v as f32 + 0.5) * STEP as f32 - 0.5)
    }

    pub fn own(at: [f32; 2]) -> [f32; 2] {
        at.map(|v| (v + 0.5) / STEP as f32 - 0.5)
    }

    /// Between the four next to it. `None` outside, and next to something blown out.
    pub fn light(&self, at: [f32; 2]) -> Option<f32> {
        between(&self.light, &self.ok, self.size, at)
    }

    /// The same everywhere inside, and whether it is sure. If not, the light was at least that.
    pub fn at_least(&self, at: [f32; 2]) -> Option<(f32, bool)> {
        let light = read(&self.light, self.size, at)?;
        Some((light, self.light(at).is_some()))
    }
}

/// `None` unless all four places next to it are `ok`.
fn between(list: &[f32], ok: &[bool], size: [usize; 2], at: [f32; 2]) -> Option<f32> {
    let all_ok = || {
        let corner = at[1] as usize * size[0] + at[0] as usize;
        [0, 1, size[0], size[0] + 1].iter().all(|d| ok[corner + d])
    };
    read(list, size, at).filter(|_| all_ok())
}

fn read(list: &[f32], [width, height]: [usize; 2], [x, y]: [f32; 2]) -> Option<f32> {
    if !(x >= 0.0 && y >= 0.0 && x < (width - 1) as f32 && y < (height - 1) as f32) {
        return None;
    }
    let (left, top) = (x as usize, y as usize);
    let (a, b) = (x - left as f32, y - top as f32);
    let [p, q, r, s] = [0, 1, width, width + 1].map(|d| list[top * width + left + d]);
    let (above, below) = (p + (q - p) * a, r + (s - r) * a);
    Some(above + (below - above) * b)
}

/// Where each place of the first photo is in the other one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Place {
    /// Three rows of three, the last number being 1. For places that are counted from the middle, in
    /// units of half the diagonal.
    h: [f64; 8],
    size: [f64; 2],
}

impl Place {
    pub fn same(size: [usize; 2]) -> Self {
        Self { h: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0], size: size.map(|side| side as f64) }
    }

    fn radius(&self) -> f64 {
        self.size[0].hypot(self.size[1]) / 2.0
    }

    fn unit(&self, at: [f64; 2]) -> [f64; 2] {
        std::array::from_fn(|i| (at[i] + 0.5 - self.size[i] / 2.0) / self.radius())
    }

    /// The place in units, and the number to divide by.
    fn moved(&self, [u, v]: [f64; 2]) -> ([f64; 2], f64) {
        let h = &self.h;
        let d = h[6] * u + h[7] * v + 1.0;
        ([(h[0] * u + h[1] * v + h[2]) / d, (h[3] * u + h[4] * v + h[5]) / d], d)
    }

    /// In pixels of the photo, as are the results. Whole numbers are the middles of pixels.
    pub fn of(&self, at: [f32; 2]) -> [f32; 2] {
        let (to, _) = self.moved(self.unit(at.map(f64::from)));
        std::array::from_fn(|i| (to[i] * self.radius() + self.size[i] / 2.0 - 0.5) as f32)
    }

    /// The furthest that a corner moves, in pixels.
    fn most(&self, other: &Self) -> f64 {
        let [w, h] = self.size.map(|side| side as f32);
        let far = |at: [f32; 2]| {
            let (a, b) = (self.of(at), other.of(at));
            f64::from((a[0] - b[0]).hypot(a[1] - b[1]))
        };
        [[0.0, 0.0], [w, 0.0], [0.0, h], [w, h], [w / 2.0, h / 2.0]].map(far).into_iter().fold(0.0, f64::max)
    }

    /// So little that it is better to leave the pixels as they are, like with a tripod.
    pub fn is_still(&self) -> bool {
        self.most(&Self::same(self.size.map(|side| side as usize))) < 0.15
    }
}

/// One size of both photos, as logarithms.
struct Level {
    size: [usize; 2],
    /// Pixels of the photo for each one here.
    step: f64,
    mine: Vec<f32>,
    theirs: Vec<f32>,
    /// From here on both are blown out.
    top: f32,
}

/// Both in the same units, and with the light above `top` cut off: it is blown out in one of them, and then the
/// edges of that look the same in both. Below `dark` there is only noise.
pub fn find(mine: &Small, theirs: &Small, top: f32, dark: f32) -> Option<Place> {
    let level = |mine: &Small, theirs: &Small, step: usize| Level {
        size: mine.size,
        step: step as f64,
        mine: mine.light.iter().map(|v| (v.max(0.0) + dark).ln()).collect(),
        theirs: theirs.light.iter().map(|v| (v.max(0.0) + dark).ln()).collect(),
        top: (top * 0.98 + dark).ln(),
    };
    let mut levels = vec![level(mine, theirs, STEP)];
    let (mut a, mut b, mut step) = (mine.half(), theirs.half(), STEP * 2);
    while a.size[0].min(a.size[1]) >= 40 {
        levels.push(level(&a, &b, step));
        (a, b, step) = (a.half(), b.half(), step * 2);
    }

    let last = levels.last()?;
    let mut place = Place::same(mine.size.map(|side| side * STEP));
    let start = last.shift()?;
    (place.h[2], place.h[5]) = (start[0] * last.step / place.radius(), start[1] * last.step / place.radius());
    let mut offset = 0.0;
    let count = levels.len();
    let mut fits = 0.0;
    for (i, level) in levels.iter().rev().enumerate() {
        // Tiny copies don't show how it was tilted.
        let kind = if i == 0 && count > 1 { 0 } else if i + 2 < count { 1 } else { 2 };
        fits = level.fit(&mut place, &mut offset, kind)?;
    }
    (fits > 0.5).then_some(place)
}

impl Level {
    /// The best place without turning, in pixels of this size. Tries all.
    fn shift(&self) -> Option<[f64; 2]> {
        let [width, height] = self.size.map(|side| side as i32);
        let reach = [width / 5, height / 5];
        let all: Vec<[i32; 2]> =
            (-reach[1]..=reach[1]).flat_map(|dy| (-reach[0]..=reach[0]).map(move |dx| [dx, dy])).collect();
        let alike = |[dx, dy]: [i32; 2]| {
            let (mut n, mut a, mut b, mut aa, mut bb, mut ab) = (0.0f64, 0.0, 0.0, 0.0, 0.0, 0.0);
            for y in 0.max(-dy)..height.min(height - dy) {
                for x in 0.max(-dx)..width.min(width - dx) {
                    let (i, j) = ((y * width + x) as usize, ((y + dy) * width + x + dx) as usize);
                    if self.mine[i].min(self.theirs[j]) < self.top {
                        let (p, q) = (f64::from(self.mine[i]), f64::from(self.theirs[j]));
                        (n, a, b, aa, bb, ab) = (n + 1.0, a + p, b + q, aa + p * p, bb + q * q, ab + p * q);
                    }
                }
            }
            let spread = ((aa - a * a / n) * (bb - b * b / n)).sqrt();
            if n < 0.03 * self.mine.len() as f64 || !(spread > 1e-6 * n) {
                return f64::NEG_INFINITY;
            }
            (ab - a * b / n) / spread
        };
        let scores: Vec<f64> = all.par_iter().map(|shift| alike(*shift)).collect();
        let best = (0..all.len()).max_by(|i, j| scores[*i].total_cmp(&scores[*j]))?;
        (scores[best] > 0.3).then(|| all[best].map(f64::from))
    }

    /// Improves `place`, and `offset`, by which the other photo is brighter than it says. `kind` is what may
    /// change: 0 only moves, 1 also turns and stretches, 2 also tilts. Returns the share that fits.
    fn fit(&self, place: &mut Place, offset: &mut f64, kind: usize) -> Option<f64> {
        let [width, height] = self.size;
        let stride = ((width * height) as f64 / 300_000.0).sqrt().ceil() as usize;
        let own = |v: f64| (v + 0.5) / self.step - 0.5;
        let radius = place.radius();
        let is_used = |i: usize| match i {
            2 | 5 | 8 => true,
            6 | 7 => kind == 2,
            _ => kind >= 1,
        };
        // For one place: what is different, and how that changes with each number.
        let one = |place: &Place, x: usize, y: usize| -> Option<(f64, [f64; 8])> {
            let mine = self.mine[y * width + x];
            let at @ [u, v] = place.unit([x, y].map(|v| (v as f64 + 0.5) * self.step - 0.5));
            let (to, d) = place.moved(at);
            let there: [f32; 2] =
                std::array::from_fn(|i| own(to[i] * radius + place.size[i] / 2.0 - 0.5) as f32);
            let near = |dx: f32, dy: f32| {
                read(&self.theirs, self.size, [there[0] + dx, there[1] + dy]).map(f64::from)
            };
            let here = near(0.0, 0.0).filter(|here| mine.min(*here as f32) < self.top)?;
            let across = (near(0.5, 0.0)? - near(-0.5, 0.0)?) * radius / self.step;
            let down = (near(0.0, 0.5)? - near(0.0, -0.5)?) * radius / self.step;
            let tilt = -(across * to[0] + down * to[1]);
            let by = [across * u, across * v, across, down * u, down * v, down, tilt * u, tilt * v].map(|v| v / d);
            Some((here - f64::from(mine), by))
        };
        let places: Vec<(usize, usize)> =
            (0..height).step_by(stride).flat_map(|y| (0..width).step_by(stride).map(move |x| (x, y))).collect();
        let mut fits = 0.0;
        for _ in 0..20 {
            let all: Vec<(f64, [f64; 8])> = places.par_iter().filter_map(|(x, y)| one(place, *x, *y)).collect();
            if all.len() * 50 < places.len() {
                return None;
            }
            let mut apart: Vec<f32> = all.iter().map(|(r, _)| (r - *offset).abs() as f32).collect();
            let limit = (f64::from(median(&mut apart)?) * 1.48 * 3.0).clamp(0.03, 1.0);
            fits = all.iter().filter(|(r, _)| (r - *offset).abs() < limit.min(0.4)).count() as f64 / all.len() as f64;
            let mut sums = [[0.0; 9]; 9];
            let mut right = [0.0; 9];
            for (r, by) in &all {
                let r = r - *offset;
                if r.abs() >= limit {
                    continue;
                }
                let weight = (1.0 - (r / limit).powi(2)).powi(2);
                let by: [f64; 9] = std::array::from_fn(|i| if i == 8 { -1.0 } else { by[i] });
                for i in 0..9 {
                    (i..9).for_each(|j| sums[i][j] += weight * by[i] * by[j]);
                    right[i] -= weight * by[i] * r;
                }
            }
            for i in 0..9 {
                (0..i).for_each(|j| sums[i][j] = sums[j][i]);
            }
            for i in 0..9 {
                if is_used(i) {
                    sums[i][i] *= 1.0 + 1e-6;
                } else {
                    (0..9).for_each(|j| (sums[i][j], sums[j][i]) = (0.0, 0.0));
                    (sums[i][i], right[i]) = (1.0, 0.0);
                }
            }
            let change = solve(sums, right)?;
            let before = *place;
            (0..8).for_each(|i| place.h[i] += change[i]);
            *offset += change[8];
            if place.most(&before) < 0.005 * self.step {
                break;
            }
        }
        Some(fits)
    }
}

/// How much brighter `theirs` really is, where both can tell.
pub fn ratio(mine: &Small, theirs: &Small, place: &Place) -> Option<f32> {
    let [width, height] = mine.size;
    let mut all: Vec<f32> = (0..width * height)
        .into_par_iter()
        .filter(|i| mine.ok[*i] && mine.light[*i] > 0.01)
        .filter_map(|i| {
            let there = theirs.light(Small::own(place.of(Small::full([i % width, i / width]))))?;
            (0.02..0.7).contains(&there).then(|| there / mine.light[i])
        })
        .collect();
    if all.len() > 500 { median(&mut all) } else { None }
}

pub fn median(list: &mut [f32]) -> Option<f32> {
    if list.is_empty() {
        return None;
    }
    let middle = list.len() / 2;
    Some(*list.select_nth_unstable_by(middle, f32::total_cmp).1)
}

//! Finds out where the camera looked in each photo of a panorama, and where everything goes in the new one.
//!
//! The camera is taken to only turn, never to move. Then where it looked is three angles for each photo, and all
//! of them share one focal length. Two photos give a first idea (from two things that are in both, tried many
//! times, the one that most others agree with), and then all of it is improved together (after Brown and Lowe,
//! 2007). It only knows places and directions, no pixels.
//!
//! *Places* are in the upright photo without the faults of its lens, from its middle, in units of half the
//! diagonal. *Directions* have x to the right, y down and z away from the camera, and are 1 long.

use anyhow::{Result, ensure};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

pub type Way = [f64; 3];
/// Takes a direction of one photo to one of the panorama. Three rows.
pub type Turn = [[f64; 3]; 3];

pub const SAME: Turn = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

fn dot(a: Way, b: Way) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: Way, b: Way) -> Way {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

/// `None` if it goes nowhere.
fn unit(a: Way) -> Option<Way> {
    let length = dot(a, a).sqrt();
    (length > 1e-9).then(|| a.map(|v| v / length))
}

pub fn turned(turn: &Turn, way: Way) -> Way {
    turn.map(|row| dot(row, way))
}

pub fn back(turn: &Turn) -> Turn {
    std::array::from_fn(|i| std::array::from_fn(|j| turn[j][i]))
}

/// First `b`, then `a`.
pub fn then(a: &Turn, b: &Turn) -> Turn {
    let b = back(b);
    std::array::from_fn(|i| std::array::from_fn(|j| dot(a[i], b[j])))
}

/// Around this axis, by its length in radians.
pub fn around(axis: Way) -> Turn {
    let angle = dot(axis, axis).sqrt();
    let Some([x, y, z]) = unit(axis) else { return SAME };
    let (sin, cos) = angle.sin_cos();
    let rest = 1.0 - cos;
    [
        [cos + x * x * rest, x * y * rest - z * sin, x * z * rest + y * sin],
        [y * x * rest + z * sin, cos + y * y * rest, y * z * rest - x * sin],
        [z * x * rest - y * sin, z * y * rest + x * sin, cos + z * z * rest],
    ]
}

/// What all photos have in common.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Eye {
    /// In units of half the diagonal.
    pub focal: f64,
    /// What the lens still bends, by the square of the distance from the middle.
    pub bulge: f64,
}

impl Eye {
    fn flat(&self, [x, y]: [f64; 2]) -> [f64; 2] {
        let by = 1.0 + self.bulge * (x * x + y * y);
        [x * by, y * by]
    }

    pub fn way(&self, place: [f64; 2]) -> Way {
        let [x, y] = self.flat(place);
        let length = (x * x + y * y + self.focal * self.focal).sqrt();
        [x / length, y / length, self.focal / length]
    }

    /// `None` if it is behind the camera or far outside the photo. There the numbers of the lens would lead back into it.
    pub fn place(&self, [x, y, z]: Way) -> Option<[f64; 2]> {
        /// A bit more than the corner, which is at 1.
        const FAR: f64 = 1.15;
        if z < 0.05 {
            return None;
        }
        let flat = [x / z * self.focal, y / z * self.focal];
        let goal = flat[0].hypot(flat[1]);
        if goal > FAR * (1.0 + self.bulge * FAR * FAR) {
            return None;
        }
        let mut r = goal;
        for _ in 0..5 {
            r -= (r * (1.0 + self.bulge * r * r) - goal) / (1.0 + 3.0 * self.bulge * r * r);
        }
        Some(flat.map(|v| if goal > 0.0 { v * r / goal } else { v }))
    }
}

/// Two photos, and where the same things are in them. Some of that is wrong.
#[derive(Clone, Debug)]
pub struct Pair {
    pub photos: [usize; 2],
    pub places: Vec<[[f64; 2]; 2]>,
}

/// Two places are the same thing if they are this close, before everything is improved.
const NEAR: f64 = 0.005;
/// How exactly things are found.
const EXACT: f64 = 0.001;

pub struct Found {
    pub eye: Eye,
    /// `None` for those that don't belong to the others.
    pub turns: Vec<Option<Turn>>,
    /// How far apart the same things are now, usually.
    pub apart: f64,
}

/// Always the same, so a photo doesn't come out differently the next time.
struct Random(u64);

impl Random {
    fn below(&mut self, end: usize) -> usize {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((self.0 >> 33) % end as u64) as usize
    }
}

/// The turn that takes the directions `a` to `b`, by two of them.
fn turn_of(a: [Way; 2], b: [Way; 2]) -> Option<Turn> {
    let axes = |[p, q]: [Way; 2]| {
        let up = unit(cross(p, q))?;
        Some([p, up, cross(p, up)])
    };
    // Rows are axes, so the first one goes to them and the second back from them.
    Some(then(&back(&axes(b)?), &axes(a)?))
}

/// The best turn from the first photo of a pair to the second, and how well it fits.
fn guess(pair: &Pair, focal: f64) -> Option<(Turn, f64)> {
    let eye = Eye { focal, bulge: 0.0 };
    let ways: Vec<[Way; 2]> = pair.places.iter().map(|both| both.map(|place| eye.way(place))).collect();
    if ways.len() < 6 {
        return None;
    }
    let near = NEAR / focal;
    let fits = |turn: &Turn| -> f64 {
        let one = |[a, b]: &[Way; 2]| {
            let there = turned(turn, *a);
            let apart: f64 = (0..3).map(|i| (there[i] - b[i]).powi(2)).sum();
            (1.0 - apart / (near * near)).max(0.0)
        };
        ways.iter().map(one).sum()
    };
    let mut random = Random(ways.len() as u64);
    let mut best: Option<(Turn, f64)> = None;
    for _ in 0..600 {
        let [i, j] = [ways[random.below(ways.len())], ways[random.below(ways.len())]];
        // Things next to each other say little about how it was turned.
        if dot(i[0], j[0]) > 1.0 - (0.1 / focal).powi(2) / 2.0 {
            continue;
        }
        let Some(turn) = turn_of([i[0], j[0]], [i[1], j[1]]) else { continue };
        let score = fits(&turn);
        if best.is_none_or(|(_, most)| score > most) {
            best = Some((turn, score));
        }
    }
    best
}

/// `focal` is what the camera says, if it does. It is wrong if someone forgot to tell the camera about an old lens, so
/// without an answer for all photos others are tried as well.
pub fn find(count: usize, pairs: &[Pair], focal: Option<f64>) -> Option<Found> {
    let known = |found: &Option<Found>| found.as_ref().map_or(0, |found| found.turns.iter().flatten().count());
    let first = find_with(count, pairs, focal);
    if focal.is_none() || known(&first) == count {
        return first;
    }
    let second = find_with(count, pairs, None);
    if known(&second) > known(&first) { second } else { first }
}

fn find_with(count: usize, pairs: &[Pair], focal: Option<f64>) -> Option<Found> {
    let tries: Vec<f64> = match focal {
        Some(focal) => [0.88, 0.94, 1.0, 1.06, 1.12].map(|by| focal * by).into(),
        None => (0..18).map(|i| 0.6 * 1.18f64.powi(i)).collect(),
    };
    let all: Vec<(f64, Vec<Option<(Turn, f64)>>)> = tries
        .par_iter()
        .map(|focal| (*focal, pairs.par_iter().map(|pair| guess(pair, *focal)).collect::<Vec<_>>()))
        .collect();
    let total = |found: &[Option<(Turn, f64)>]| found.iter().flatten().map(|(_, score)| score).sum::<f64>();
    let (first, turns) = all.into_iter().max_by(|a, b| total(&a.1).total_cmp(&total(&b.1)))?;

    // By chance a few always agree.
    let mut good: Vec<(usize, Turn, f64)> = Vec::new();
    for (i, found) in turns.iter().enumerate() {
        if let Some((turn, score)) = found
            && *score > 7.0 + 0.12 * pairs[i].places.len() as f64
        {
            good.push((i, *turn, *score));
        }
    }
    good.sort_by(|a, b| b.2.total_cmp(&a.2));

    // From the photo that fits to the others best, always on to the one that is surest.
    let mut sums = vec![0.0; count];
    good.iter().for_each(|(i, _, score)| pairs[*i].photos.iter().for_each(|photo| sums[*photo] += score));
    let start = (0..count).max_by(|a, b| sums[*a].total_cmp(&sums[*b]))?;
    let mut turns = vec![None; count];
    turns[start] = Some(SAME);
    while let Some((a, b, turn)) = good.iter().find_map(|(i, turn, _)| {
        let [a, b] = pairs[*i].photos;
        (turns[a].is_some() != turns[b].is_some()).then_some((a, b, turn))
    }) {
        match (turns[a], turns[b]) {
            (Some(known), _) => turns[b] = Some(then(&known, &back(turn))),
            (_, Some(known)) => turns[a] = Some(then(&known, turn)),
            _ => unreachable!("one of them is known"),
        }
    }
    if turns.iter().flatten().count() < 2 {
        return None;
    }

    let used: Vec<&Pair> = good.iter().map(|(i, ..)| &pairs[*i]).filter(|pair| turns[pair.photos[0]].is_some()).collect();
    let mut all = All { eye: Eye { focal: first, bulge: 0.0 }, turns, start, expected: focal };
    let mut apart = 0.0;
    let mut limit = NEAR * 4.0;
    for _ in 0..5 {
        let near = all.near(&used, limit);
        if near.is_empty() {
            return None;
        }
        apart = all.improve(&near);
        limit = (apart * 4.0).clamp(EXACT, NEAR);
    }
    Some(Found { eye: all.eye, turns: all.turns, apart })
}

/// Everything that is improved together.
#[derive(Clone)]
struct All {
    eye: Eye,
    turns: Vec<Option<Turn>>,
    /// This one stays as it is.
    start: usize,
    expected: Option<f64>,
}

/// A thing in two photos.
type Thing = ([usize; 2], [[f64; 2]; 2]);

impl All {
    fn near(&self, pairs: &[&Pair], limit: f64) -> Vec<Thing> {
        let things = pairs.iter().flat_map(|pair| pair.places.iter().map(|places| (pair.photos, *places)));
        things.filter(|thing| self.off(thing).is_some_and(|off| length(&off) < limit)).collect()
    }

    /// How far each photo has it from where the other one says.
    fn off(&self, (photos, places): &Thing) -> Option<[f64; 4]> {
        let [a, b] = [self.turns[photos[0]]?, self.turns[photos[1]]?];
        off(&self.eye, &a, &b, places)
    }

    /// Returns how far things are apart after that.
    fn improve(&mut self, things: &[Thing]) -> f64 {
        // Three angles for each photo but one, then what they have in common.
        let mut column = vec![usize::MAX; self.turns.len()];
        let mut size = 0;
        for (i, turn) in self.turns.iter().enumerate() {
            if turn.is_some() && i != self.start {
                (column[i], size) = (size, size + 3);
            }
        }
        let common = size;
        size += 2;
        let start = self.eye.focal;
        // Files round the focal length, and lenses change it with the distance.
        let strength = things.len() as f64 * EXACT * EXACT;
        let sure = if self.expected.is_some() { strength / 0.1f64.powi(2) } else { strength / 1.0 };
        let expected = self.expected.unwrap_or(start);
        let straight = strength / 0.03f64.powi(2);
        let weight = |off: &[f64; 4]| 1.0 / (length(off) / EXACT).max(1.0);
        let cost = |all: &Self| {
            let one = |thing: &Thing| {
                let far = all.off(thing).map_or(1.0, |off| length(&off));
                if far < EXACT { far * far } else { (2.0 * far - EXACT) * EXACT }
            };
            things.iter().map(one).sum::<f64>()
                + sure * (all.eye.focal / expected).ln().powi(2)
                + straight * all.eye.bulge.powi(2)
        };
        let mut now = cost(self);
        let mut damping = 1e-3;
        for _ in 0..25 {
            let mut sums = vec![vec![0.0; size]; size];
            let mut right = vec![0.0; size];
            for thing @ (photos, places) in things {
                let (Some(a), Some(b)) = (self.turns[photos[0]], self.turns[photos[1]]) else { continue };
                let Some(here) = off(&self.eye, &a, &b, places) else { continue };
                let weight = weight(&here);
                // How it changes with each number, by trying.
                const STEP: f64 = 1e-6;
                let mut by: Vec<(usize, [f64; 4])> = Vec::with_capacity(8);
                let mut push = |at: usize, new: Option<[f64; 4]>| {
                    if let Some(new) = new {
                        by.push((at, std::array::from_fn(|i| (new[i] - here[i]) / STEP)));
                    }
                };
                for axis in 0..3 {
                    let little = around(std::array::from_fn(|i| if i == axis { STEP } else { 0.0 }));
                    if photos[0] != self.start {
                        push(column[photos[0]] + axis, off(&self.eye, &then(&a, &little), &b, places));
                    }
                    if photos[1] != self.start {
                        push(column[photos[1]] + axis, off(&self.eye, &a, &then(&b, &little), places));
                    }
                }
                let longer = Eye { focal: self.eye.focal * STEP.exp(), ..self.eye };
                push(common, off(&longer, &a, &b, places));
                let bent = Eye { bulge: self.eye.bulge + STEP, ..self.eye };
                push(common + 1, off(&bent, &a, &b, places));
                debug_assert!(self.off(thing).is_some());
                for (i, p) in &by {
                    for (j, q) in &by {
                        sums[*i][*j] += weight * (0..4).map(|k| p[k] * q[k]).sum::<f64>();
                    }
                    right[*i] -= weight * (0..4).map(|k| p[k] * here[k]).sum::<f64>();
                }
            }
            sums[common][common] += sure;
            right[common] -= sure * (self.eye.focal / expected).ln();
            sums[common + 1][common + 1] += straight;
            right[common + 1] -= straight * self.eye.bulge;

            let mut is_done = true;
            while damping < 1e6 {
                let mut damped = sums.clone();
                (0..size).for_each(|i| damped[i][i] = damped[i][i] * (1.0 + damping) + 1e-15);
                let next = solve(damped, right.clone()).map(|change| {
                    let mut next = self.clone();
                    for (i, turn) in next.turns.iter_mut().enumerate() {
                        if let (Some(turn), true) = (turn.as_mut(), column[i] != usize::MAX) {
                            *turn = then(turn, &around(std::array::from_fn(|axis| change[column[i] + axis])));
                        }
                    }
                    next.eye.focal *= change[common].clamp(-0.2, 0.2).exp();
                    next.eye.bulge = (next.eye.bulge + change[common + 1]).clamp(-0.1, 0.1);
                    next
                });
                if let Some(next) = next {
                    let better = cost(&next);
                    if better < now {
                        is_done = now - better < 1e-6 * now;
                        (*self, now) = (next, better);
                        damping = (damping * 0.2).max(1e-9);
                        break;
                    }
                }
                damping *= 8.0;
            }
            if is_done {
                break;
            }
        }
        let mut far: Vec<f64> = things.iter().filter_map(|thing| self.off(thing)).map(|off| length(&off)).collect();
        far.sort_by(f64::total_cmp);
        far.get(far.len() / 2).copied().unwrap_or(1.0)
    }
}

fn length(off: &[f64; 4]) -> f64 {
    // Both say about the same.
    (off.iter().map(|v| v * v).sum::<f64>() / 2.0).sqrt()
}

fn off(eye: &Eye, a: &Turn, b: &Turn, [p, q]: &[[f64; 2]; 2]) -> Option<[f64; 4]> {
    let one = |from: &Turn, to: &Turn, p: [f64; 2], q: [f64; 2]| {
        let [x, y, z] = turned(&back(to), turned(from, eye.way(p)));
        let flat = eye.flat(q);
        (z > 0.05).then(|| [x / z * eye.focal - flat[0], y / z * eye.focal - flat[1]])
    };
    let ([r, s], [t, u]) = (one(a, b, *p, *q)?, one(b, a, *q, *p)?);
    Some([r, s, t, u])
}

/// Like [`crate::merge::solve`] for any number, where `a` is the same on both sides of its diagonal.
pub fn solve(mut a: Vec<Vec<f64>>, mut b: Vec<f64>) -> Option<Vec<f64>> {
    let size = b.len();
    for i in 0..size {
        if !(a[i][i] > 1e-18) {
            return None;
        }
        for row in i + 1..size {
            let factor = a[row][i] / a[i][i];
            if factor != 0.0 {
                let (above, below) = a.split_at_mut(row);
                (i..size).for_each(|column| below[0][column] -= factor * above[i][column]);
                b[row] -= factor * b[i];
            }
        }
    }
    for i in (0..size).rev() {
        let known: f64 = (i + 1..size).map(|j| a[i][j] * b[j]).sum();
        b[i] = (b[i] - known) / a[i][i];
    }
    b.iter().all(|v| v.is_finite()).then_some(b)
}

/// Turns all of them together so that the horizon is level and the panorama looks straight ahead.
///
/// People hold cameras level but point them up and down, so what is on the right of the camera is on the horizon in
/// each photo. If the camera hardly turned to the side, that says nothing, and the photos count as upright.
pub fn level(turns: &mut [Turn]) {
    const DOUBT: f64 = 0.03;
    let count = turns.len() as f64;
    let mean = |axis: usize| -> Way { std::array::from_fn(|i| turns.iter().map(|turn| turn[i][axis]).sum::<f64>() / count) };
    let Some(down) = unit(mean(1)) else { return };
    let mut sums: [[f64; 3]; 3] = std::array::from_fn(|i| {
        std::array::from_fn(|j| {
            let sides: f64 = turns.iter().map(|turn| turn[i][0] * turn[j][0]).sum();
            sides / count + DOUBT * (SAME[i][j] - down[i] * down[j])
        })
    });
    (0..3).for_each(|i| sums[i][i] += 1e-6);
    // The direction that has least of that.
    let mut best = down;
    for _ in 0..50 {
        let Some(next) = crate::merge::solve(sums, best).and_then(unit) else { return };
        best = next;
    }
    if dot(best, down) < 0.0 {
        best = best.map(|v| -v);
    }
    let without = |way: Way| {
        let along = dot(way, best);
        std::array::from_fn(|i| way[i] - best[i] * along)
    };
    let ahead: Way = without(mean(2));
    // Straight up there is no ahead, but there still is a right side.
    let ahead = if dot(ahead, ahead) > 0.01 { unit(ahead) } else { unit(cross(without(mean(0)), best)) };
    let Some(ahead) = ahead else { return };
    let new = [cross(best, ahead), best, ahead];
    turns.iter_mut().for_each(|turn| *turn = then(&new, turn));
}

/// How the world gets flat.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Shape {
    /// Like one photo with a wide lens: what is straight stays it, but the sides get large.
    Flat,
    /// Upright lines stay straight, for one row of photos.
    Cylinder,
    /// Everything keeps its size, for several rows.
    Sphere,
}

/// The longest side that every graphics card can show.
pub const MOST_SIDE: usize = 16_384;
/// More would need too much memory on small computers.
pub const MOST_PIXELS: usize = 50_000_000;

/// Where a pixel of the panorama looks.
#[derive(Clone, Copy, Debug)]
pub struct View {
    pub shape: Shape,
    /// Pixels for one radian in the middle.
    pub scale: f64,
    /// What is at the left and top, in radians or their tangents.
    from: [f64; 2],
    pub size: [usize; 2],
}

impl View {
    /// `at` in pixels, whole numbers are their middles.
    pub fn way(&self, at: [f64; 2]) -> Way {
        let [x, y] = [0, 1].map(|i| self.from[i] + (at[i] + 0.5) / self.scale);
        match self.shape {
            Shape::Flat => {
                let length = (x * x + y * y + 1.0).sqrt();
                [x / length, y / length, 1.0 / length]
            }
            Shape::Cylinder => {
                let length = (1.0 + y * y).sqrt();
                [x.sin() / length, y / length, x.cos() / length]
            }
            Shape::Sphere => [x.sin() * y.cos(), y.sin(), x.cos() * y.cos()],
        }
    }

    /// The same with fewer pixels, `step` for each one in both directions.
    pub fn smaller(&self, step: usize) -> Self {
        Self { scale: self.scale / step as f64, size: self.size.map(|side| side / step), ..*self }
    }

    /// Chooses what is shown. `half` is where the corner of a photo is, `pixels` how many half a diagonal has.
    /// Turns the photos so that the middle of them is in the middle.
    pub fn around(eye: &Eye, turns: &mut [Turn], half: [f64; 2], pixels: f64, shape: Option<Shape>) -> Result<Self> {
        const ACROSS: usize = 720;
        const POINTS: usize = 160;
        let grid = || {
            let along = |i: usize| i as f64 / POINTS as f64 * 2.0 - 1.0;
            (0..=POINTS).flat_map(move |y| (0..=POINTS).map(move |x| [along(x) * half[0], along(y) * half[1]]))
        };
        let mut seen = vec![false; ACROSS];
        for turn in turns.iter() {
            for place in grid() {
                let [x, _, z] = turned(turn, eye.way(place));
                let angle = x.atan2(z) / std::f64::consts::TAU + 0.5;
                seen[(angle * ACROSS as f64) as usize % ACROSS] = true;
            }
        }
        // The largest part that is in no photo is behind the viewer.
        let (mut most, mut run) = ((0, 0), 0);
        for i in 0..ACROSS * 2 {
            run = if seen[i % ACROSS] { 0 } else { run + 1 };
            if run > most.0 {
                most = (run, i);
            }
        }
        let all_around = most.0 == 0;
        if !all_around {
            let behind = (most.1 as f64 + 0.5 - (most.0 - 1) as f64 / 2.0) / ACROSS as f64 * std::f64::consts::TAU;
            // 0 was behind already.
            turns.iter_mut().for_each(|turn| *turn = then(&around([0.0, -behind, 0.0]), turn));
        }

        let ways: Vec<Way> = turns.iter().flat_map(|turn| grid().map(|place| turned(turn, eye.way(place)))).collect();
        let most = |of: &dyn Fn(&Way) -> f64| ways.iter().map(|way| of(way).abs()).fold(0.0, f64::max);
        let aside = if all_around { std::f64::consts::PI } else { most(&|[x, _, z]| x.atan2(*z)) };
        let above = most(&|[_, y, _]| y.asin());
        let shape = shape.unwrap_or(match (aside.to_degrees(), above.to_degrees()) {
            (..=42.0, ..=40.0) => Shape::Flat,
            (_, ..=45.0) => Shape::Cylinder,
            _ => Shape::Sphere,
        });
        if shape == Shape::Flat {
            ensure!(aside.max(above).to_degrees() < 70.0, "This panorama is too wide for straight lines. Choose another shape");
        }
        ensure!(shape != Shape::Cylinder || above.to_degrees() < 75.0, "This panorama is too tall for a cylinder. Choose the sphere");

        let place = |[x, y, z]: &Way| match shape {
            Shape::Flat => [x / z, y / z],
            Shape::Cylinder => [x.atan2(*z), y / x.hypot(*z)],
            Shape::Sphere => [x.atan2(*z), y.asin()],
        };
        let (mut from, mut to) = ([f64::INFINITY; 2], [f64::NEG_INFINITY; 2]);
        for way in &ways {
            let at = place(way);
            (from, to) = ([0, 1].map(|i| from[i].min(at[i])), [0, 1].map(|i| to[i].max(at[i])));
        }
        if all_around {
            (from[0], to[0]) = (-std::f64::consts::PI, std::f64::consts::PI);
        }
        let [wide, high] = [to[0] - from[0], to[1] - from[1]];
        let scale = (eye.focal * pixels)
            .min(MOST_SIDE as f64 / wide.max(high))
            .min((MOST_PIXELS as f64 / (wide * high)).sqrt());
        let size = [wide, high].map(|side| (side * scale) as usize);
        ensure!(size[0] >= 64 && size[1] >= 64, "These photos are too small");
        Ok(Self { shape, scale, from, size })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn close(a: &Turn, b: &Turn) -> f64 {
        // The angle between them.
        let both = then(&back(a), b);
        ((both[0][0] + both[1][1] + both[2][2] - 1.0) / 2.0).clamp(-1.0, 1.0).acos().to_degrees()
    }

    /// To the right, up and clockwise, in degrees.
    pub(crate) fn looking(aside: f64, up: f64, roll: f64) -> Turn {
        let [aside, up, roll] = [aside, up, roll].map(f64::to_radians);
        then(&then(&around([0.0, aside, 0.0]), &around([up, 0.0, 0.0])), &around([0.0, 0.0, roll]))
    }

    /// Photos that see the same things, with a fifth of them wrong.
    fn pairs(eye: &Eye, turns: &[Turn], half: [f64; 2]) -> Vec<Pair> {
        let mut random = Random(5);
        let mut some = |size: f64| (random.below(20_001) as f64 / 10_000.0 - 1.0) * size;
        let mut pairs = Vec::new();
        for a in 0..turns.len() {
            for b in a + 1..turns.len() {
                let mut places = Vec::new();
                for i in 0..400 {
                    let p = [some(half[0]), some(half[1])];
                    let there = turned(&back(&turns[b]), turned(&turns[a], eye.way(p)));
                    let Some(q) = eye.place(there).filter(|q| q[0].abs() < half[0] && q[1].abs() < half[1]) else { continue };
                    let q = if i % 5 == 0 { [some(half[0]), some(half[1])] } else { [q[0] + some(4e-4), q[1] + some(4e-4)] };
                    places.push([p, q]);
                }
                pairs.push(Pair { photos: [a, b], places });
            }
        }
        pairs
    }

    #[test]
    fn turns_go_there_and_back() {
        let turn = looking(20.0, -10.0, 3.0);
        assert!(close(&then(&turn, &back(&turn)), &SAME) < 1e-5);
        // To the right is to the right.
        let way = turned(&looking(90.0, 0.0, 0.0), [0.0, 0.0, 1.0]);
        assert!((way[0] - 1.0).abs() < 1e-9, "{way:?}");
        let way = turned(&looking(0.0, 90.0, 0.0), [0.0, 0.0, 1.0]);
        assert!((way[1] + 1.0).abs() < 1e-9, "{way:?}");
        let eye = Eye { focal: 1.3, bulge: -0.04 };
        let place = eye.place(eye.way([0.7, -0.5])).unwrap();
        assert!((place[0] - 0.7).abs() < 1e-5 && (place[1] + 0.5).abs() < 1e-5, "{place:?}");
        assert!(eye.place([0.0, 0.0, -1.0]).is_none());
        // What is outside stays there, however far.
        for bulge in [-0.1, -0.02, 0.0, 0.1] {
            let eye = Eye { focal: 1.3, bulge };
            for i in 0..90 {
                let (sin, cos) = f64::from(i).to_radians().sin_cos();
                let r = eye.place([sin, 0.0, cos]).map_or(9.0, |[x, _]| x);
                let is = sin / cos * 1.3;
                assert!(if is < 0.8 { (r * (1.0 + bulge * r * r) - is).abs() < 1e-9 } else { r > 0.75 }, "{bulge} {i}: {r}");
            }
        }
    }

    #[test]
    fn the_camera_is_found() {
        let half = [0.83, 0.555];
        for (eye, known) in [
            (Eye { focal: 1.7, bulge: 0.0 }, Some(1.62)),
            (Eye { focal: 1.7, bulge: 0.01 }, None),
            (Eye { focal: 5.0, bulge: 0.0 }, Some(5.2)),
            // The camera believes that it has another lens.
            (Eye { focal: 1.7, bulge: 0.0 }, Some(4.0)),
        ] {
            let step = 30.0 / eye.focal;
            let turns: Vec<Turn> = (0..5).map(|i| looking(i as f64 * step, (i % 2) as f64 * 3.0, i as f64 - 2.0)).collect();
            let mut pairs = pairs(&eye, &turns, half);
            // One that has nothing to do with the others.
            pairs.push(Pair { photos: [2, 5], places: (0..60).map(|i| [[(i * 7 % 60) as f64 / 90.0, 0.1], [(i * 13 % 50) as f64 / 80.0, 0.3]]).collect() });
            let found = find(6, &pairs, known).unwrap();
            assert!(found.turns[5].is_none());
            // Through a long lens a little more or less turning looks the same.
            let sure = if eye.focal > 3.0 { 0.04 } else { 0.01 };
            assert!((found.eye.focal / eye.focal - 1.0).abs() < sure, "{:?} {eye:?}", found.eye);
            assert!(found.apart < 5e-4, "{}", found.apart);
            for i in 1..5 {
                let is = then(&back(&found.turns[0].unwrap()), &found.turns[i].unwrap());
                let was = then(&back(&turns[0]), &turns[i]);
                assert!(close(&is, &was) < 0.1 + sure * step * i as f64, "{i}: {}", close(&is, &was));
            }
        }
        assert!(find(3, &[], None).is_none());
    }

    #[test]
    fn the_horizon_is_level() {
        // Held a little differently each time, and turned as a whole.
        let all = looking(40.0, 20.0, 15.0);
        let mut turns: Vec<Turn> = [(0.0, 5.0, 0.4), (30.0, -4.0, -0.5), (60.0, 6.0, 0.3), (90.0, 0.0, -0.2)]
            .map(|(aside, up, roll)| then(&all, &looking(aside, up, roll)))
            .into();
        level(&mut turns);
        for (turn, up) in turns.iter().zip([5.0, -4.0, 6.0, 0.0]) {
            let [_, y, _] = turned(turn, [0.0, 0.0, 1.0]);
            assert!((-y.asin().to_degrees() - up).abs() < 1.0, "{up}");
            assert!(turn[1][0].abs() < 0.02);
        }
        // One above the other: the photos are upright.
        let mut turns: Vec<Turn> = [0.0, 25.0, 50.0].map(|up| looking(0.0, up, 0.0)).into();
        level(&mut turns);
        assert!(turns.iter().all(|turn| turn[1][0].abs() < 1e-3 && turn[1][1] > 0.6), "{turns:?}");
    }

    #[test]
    fn the_shape_fits_what_is_in_it() {
        let eye = Eye { focal: 1.7, bulge: 0.0 };
        let half = [0.83, 0.555];
        let view = |sides: &[f64], ups: &[f64], shape| {
            let mut turns: Vec<Turn> = ups.iter().flat_map(|up| sides.iter().map(|side| looking(100.0 + side, *up, 0.0))).collect();
            let view = View::around(&eye, &mut turns, half, 3600.0, shape);
            (view, turns)
        };
        let (flat, turns) = view(&[0.0, 20.0], &[0.0], None);
        let flat = flat.unwrap();
        assert_eq!(flat.shape, Shape::Flat);
        // The middle is in the middle.
        let middle = flat.way([flat.size[0] as f64 / 2.0, flat.size[1] as f64 / 2.0]);
        assert!(middle[2] > 0.9999, "{middle:?}");
        let there = [0, 1].map(|i| eye.place(turned(&back(&turns[i]), middle)).unwrap()[0]);
        assert!((there[0] + there[1]).abs() < 1e-2, "{there:?}");

        let row = [0.0, 30.0, 60.0, 90.0, 120.0];
        assert_eq!(view(&row, &[0.0], None).0.unwrap().shape, Shape::Cylinder);
        assert!(view(&row, &[0.0], Some(Shape::Flat)).0.is_err());
        assert_eq!(view(&row, &[-30.0, 0.0, 40.0], None).0.unwrap().shape, Shape::Sphere);
        let round: Vec<f64> = (0..12).map(|i| f64::from(i) * 30.0).collect();
        let all = view(&round, &[0.0], None).0.unwrap();
        assert!(all.size[0] <= MOST_SIDE && all.size[0] * all.size[1] <= MOST_PIXELS && all.size[0] > MOST_SIDE - 3, "{all:?}");
        for shape in [Shape::Flat, Shape::Cylinder, Shape::Sphere] {
            let view = view(&[0.0, 20.0], &[0.0], Some(shape)).0.unwrap();
            let way = view.way([100.0, 50.0]);
            assert!((dot(way, way) - 1.0).abs() < 1e-9 && way[0] < 0.0 && way[1] < 0.0 && way[2] > 0.0);
        }
    }
}

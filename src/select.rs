//! Selects the sky or an object without AI, and makes selections follow the edges in a photo.
//!
//! Objects are found by GrabCut (Rother et al. 2004): two mixtures of colors, one for what is
//! selected and one for the rest, and the cheapest border between them, found as the minimum cut of
//! a graph. The sky works the same way, but starts from several guesses, and a formula picks one of
//! them or none. All of that happens on a small copy. [`refine`] then brings the edges back from the
//! large photo. The numbers in here were chosen on about 500 photos, see SPEC.md.

use std::collections::VecDeque;

use image::{RgbImage, imageops};
use rayon::prelude::*;

use crate::look::smoothstep;

/// The longer side of the copy that borders are searched on.
const EDGE: u32 = 480;
/// How much a border costs where neighbors have the same color.
const SMOOTH: f32 = 50.0;

/// What the user means by a box around it, strokes over it, or both.
#[derive(Clone, Debug, Default)]
pub struct Hint {
    /// Left, top, right, bottom in units of the photo.
    pub area: Option<[f32; 4]>,
    /// Points painted or clicked on it, in units of the photo.
    pub inside: Vec<[f32; 2]>,
    /// Points on what doesn't belong to it.
    pub outside: Vec<[f32; 2]>,
    /// Of those points, in units of the longer side.
    pub radius: f32,
}

type Color = [f32; 3];

/// A small copy, encoded like for a screen, from 0 to 1.
struct Small {
    w: usize,
    h: usize,
    colors: Vec<Color>,
}

impl Small {
    fn new(photo: &RgbImage, edge: u32) -> Self {
        let long = photo.width().max(photo.height());
        let size = |v: u32| ((v as f32 * edge as f32 / long as f32).round() as u32).clamp(1, v);
        let (w, h) = (size(photo.width()), size(photo.height()));
        let small = imageops::thumbnail(photo, w, h);
        let colors = small
            .pixels()
            .map(|p| p.0.map(|v| f32::from(v) / 255.0))
            .collect();
        Self {
            w: w as usize,
            h: h as usize,
            colors,
        }
    }
}

fn light(c: Color) -> f32 {
    0.3 * c[0] + 0.59 * c[1] + 0.11 * c[2]
}

fn away(a: Color, b: Color) -> f32 {
    (0..3).map(|i| (a[i] - b[i]).powi(2)).sum()
}

// ---------------------------------------------------------------------------------------------
// The cheapest border

/// To the eight neighbors. Each direction is next to its opposite.
const NEIGHBORS: [[i32; 2]; 8] = [
    [1, 0],
    [-1, 0],
    [0, 1],
    [0, -1],
    [1, 1],
    [-1, -1],
    [-1, 1],
    [1, -1],
];
/// `Graph::parent` of nodes that touch their terminal, and of those that lost their parent.
const TERMINAL: u8 = 8;
const ORPHAN: u8 = 9;

/// The algorithm of Boykov and Kolmogorov (2004), for a grid: two trees grow from both sides until
/// they touch, and what fits through that path is sent along it.
struct Graph {
    w: usize,
    steps: [isize; 8],
    /// What still fits through to each neighbor.
    room: Vec<[i32; 8]>,
    /// What still fits from the selected side, or below zero to the other side.
    supply: Vec<i32>,
    /// 0: neither, 1: selected, 2: not.
    side: Vec<u8>,
    parent: Vec<u8>,
    /// How far from the terminal, and when that was found out.
    far: Vec<u32>,
    seen: Vec<u32>,
    now: u32,
    active: VecDeque<u32>,
    orphans: VecDeque<u32>,
}

impl Graph {
    /// `wish` is above zero for pixels that should be selected. `cost` is what it costs to have
    /// pixel `i` on another side than its neighbor in a direction.
    fn new(w: usize, h: usize, wish: &[f32], cost: impl Fn(usize, usize) -> f32) -> Self {
        // A frame of pixels that nothing flows through saves all checks for the edge.
        let across = w + 2;
        let count = across * (h + 2);
        let whole = |v: f32| (v * 16.0).clamp(-1e7, 1e7) as i32;
        let mut graph = Self {
            w: across,
            steps: NEIGHBORS.map(|[x, y]| x as isize + y as isize * across as isize),
            room: vec![[0; 8]; count],
            supply: vec![0; count],
            side: vec![0; count],
            parent: vec![ORPHAN; count],
            far: vec![0; count],
            seen: vec![0; count],
            now: 0,
            active: VecDeque::new(),
            orphans: VecDeque::new(),
        };
        for y in 0..h {
            for x in 0..w {
                let (from, at) = (y * w + x, (y + 1) * across + x + 1);
                graph.supply[at] = whole(wish[from]);
                for (d, [dx, dy]) in NEIGHBORS.iter().enumerate().step_by(2) {
                    let (nx, ny) = (x as i32 + dx, y as i32 + dy);
                    if nx >= 0 && nx < w as i32 && ny < h as i32 {
                        let room = whole(cost(from, d)).max(0);
                        graph.room[at][d] = room;
                        graph.room[(at as isize + graph.steps[d]) as usize][d + 1] = room;
                    }
                }
                if graph.supply[at] != 0 {
                    graph.side[at] = if graph.supply[at] > 0 { 1 } else { 2 };
                    graph.parent[at] = TERMINAL;
                    graph.far[at] = 1;
                    graph.active.push_back(at as u32);
                }
            }
        }
        graph
    }

    fn step(&self, from: usize, d: u8) -> usize {
        (from as isize + self.steps[d as usize]) as usize
    }

    /// What fits from the parent at `parent` to its child in direction `d`, or the other way round
    /// in the tree that isn't selected.
    fn fits(&self, parent: usize, d: usize, side: u8) -> i32 {
        if side == 1 {
            self.room[parent][d]
        } else {
            self.room[self.step(parent, d as u8)][d ^ 1]
        }
    }

    /// Which pixels are selected.
    fn solve(mut self) -> Vec<bool> {
        while let Some(&at) = self.active.front() {
            let at = at as usize;
            match self.grow(at) {
                Some((from, d)) => {
                    self.now += 1;
                    self.send(from, d);
                    while let Some(orphan) = self.orphans.pop_front() {
                        self.adopt(orphan as usize);
                    }
                }
                None => {
                    self.active.pop_front();
                }
            }
        }
        let rows = self.side.chunks_exact(self.w);
        let inner = rows.skip(1).take(self.side.len() / self.w - 2);
        inner
            .flat_map(|row| row[1..self.w - 1].iter().map(|side| *side == 1))
            .collect()
    }

    /// Returns where the tree at `at` touches the other one: a selected pixel and a direction.
    fn grow(&mut self, at: usize) -> Option<(usize, usize)> {
        let side = self.side[at];
        if side == 0 {
            return None;
        }
        for d in 0..8 {
            if self.fits(at, d, side) == 0 {
                continue;
            }
            let next = self.step(at, d as u8);
            if self.side[next] == 0 {
                self.side[next] = side;
                self.parent[next] = d as u8 ^ 1;
                self.far[next] = self.far[at] + 1;
                self.seen[next] = self.seen[at];
                self.active.push_back(next as u32);
            } else if self.side[next] != side {
                return Some(if side == 1 { (at, d) } else { (next, d ^ 1) });
            } else if self.seen[next] <= self.seen[at] && self.far[next] > self.far[at] + 1 {
                // A shorter way.
                self.parent[next] = d as u8 ^ 1;
                self.far[next] = self.far[at] + 1;
                self.seen[next] = self.seen[at];
            }
        }
        None
    }

    /// Sends as much as fits through the trees and from `from` in direction `d`.
    fn send(&mut self, from: usize, d: usize) {
        let start = [from, self.step(from, d as u8)];
        let mut most = self.room[from][d];
        for (side, mut at) in [(1, start[0]), (2, start[1])] {
            while self.parent[at] != TERMINAL {
                let up = self.parent[at];
                let parent = self.step(at, up);
                most = most.min(self.fits(parent, up as usize ^ 1, side));
                at = parent;
            }
            most = most.min(self.supply[at].abs());
        }
        self.room[from][d] -= most;
        self.room[start[1]][d ^ 1] += most;
        for (side, mut at) in [(1, start[0]), (2, start[1])] {
            while self.parent[at] != TERMINAL {
                let up = self.parent[at] as usize;
                let parent = self.step(at, up as u8);
                let (a, down, b, back) = if side == 1 {
                    (parent, up ^ 1, at, up)
                } else {
                    (at, up, parent, up ^ 1)
                };
                self.room[a][down] -= most;
                self.room[b][back] += most;
                if self.room[a][down] == 0 {
                    self.parent[at] = ORPHAN;
                    self.orphans.push_front(at as u32);
                }
                at = parent;
            }
            self.supply[at] -= if side == 1 { most } else { -most };
            if self.supply[at] == 0 {
                self.parent[at] = ORPHAN;
                self.orphans.push_front(at as u32);
            }
        }
    }

    /// Finds a new parent for a pixel, or takes it out of its tree.
    fn adopt(&mut self, at: usize) {
        let side = self.side[at];
        let mut best = (u32::MAX, ORPHAN);
        for d in 0..8u8 {
            let next = self.step(at, d);
            if self.side[next] != side || self.fits(next, d as usize ^ 1, side) == 0 {
                continue;
            }
            // Does it still lead to the terminal?
            let (mut far, mut up) = (0, next);
            let reaches = loop {
                if self.seen[up] == self.now {
                    far += self.far[up];
                    break true;
                }
                far += 1;
                match self.parent[up] {
                    TERMINAL => {
                        self.seen[up] = self.now;
                        self.far[up] = 1;
                        break true;
                    }
                    ORPHAN => break false,
                    d => up = self.step(up, d),
                }
            };
            if !reaches {
                continue;
            }
            if far < best.0 {
                best = (far, d);
            }
            // Remember it for the others.
            let mut up = next;
            while self.seen[up] != self.now {
                self.seen[up] = self.now;
                self.far[up] = far;
                far -= 1;
                up = self.step(up, self.parent[up]);
            }
        }
        if best.1 != ORPHAN {
            self.parent[at] = best.1;
            self.seen[at] = self.now;
            self.far[at] = best.0 + 1;
            return;
        }
        for d in 0..8u8 {
            let next = self.step(at, d);
            if self.side[next] != side {
                continue;
            }
            if self.fits(next, d as usize ^ 1, side) != 0 {
                self.active.push_back(next as u32);
            }
            let up = self.parent[next];
            if up < TERMINAL && self.step(next, up) == at {
                self.parent[next] = ORPHAN;
                self.orphans.push_back(next as u32);
            }
        }
        self.side[at] = 0;
    }
}

/// Selects what `wish` is above zero for, with a border that is short and follows edges.
fn cut(small: &Small, wish: &[f32], smooth: f32) -> Vec<bool> {
    let (w, h, colors) = (small.w, small.h, &small.colors);
    let steps = NEIGHBORS.map(|[x, y]| x as isize + y as isize * w as isize);
    let (mut sum, mut count) = (0.0, 0.0);
    for i in 0..w * h {
        if i % w + 1 < w {
            sum += away(colors[i], colors[i + 1]);
            count += 1.0;
        }
        if i + w < w * h {
            sum += away(colors[i], colors[i + w]);
            count += 1.0;
        }
    }
    // Relative to how much neighbors differ in this photo, but noise is no edge.
    let scale = 1.0 / (2.0 * sum / f32::max(count, 1.0)).max(2e-4);
    let cost = |i: usize, d: usize| {
        let far = if d < 4 {
            1.0
        } else {
            std::f32::consts::FRAC_1_SQRT_2
        };
        let other = colors[(i as isize + steps[d]) as usize];
        smooth * far * (-scale * away(colors[i], other)).exp()
    };
    Graph::new(w, h, wish, cost).solve()
}

// ---------------------------------------------------------------------------------------------
// Which colors belong to it

/// Several normal distributions of colors.
struct Mixture(Vec<Normal>);

#[derive(Clone, Copy)]
struct Normal {
    mean: Color,
    /// The inverse of the covariance: xx, xy, xz, yy, yz, zz.
    inverse: [f32; 6],
    /// Logarithm of the share, with everything else that doesn't depend on the color.
    log: f32,
}

/// The inverse of a symmetric matrix, and its determinant.
fn invert([a, b, c, d, e, f]: [f32; 6]) -> ([f32; 6], f32) {
    let (x, y, z) = (d * f - e * e, c * e - b * f, b * e - c * d);
    let det = a * x + b * y + c * z;
    let all = [x, y, z, a * f - c * c, b * c - a * e, a * d - b * b];
    (all.map(|v| v / det), det)
}

impl Normal {
    fn log_of(&self, color: Color) -> f32 {
        let [x, y, z] = [0, 1, 2].map(|i| color[i] - self.mean[i]);
        let [a, b, c, d, e, f] = self.inverse;
        let square = x * (a * x + 2.0 * (b * y + c * z)) + y * (d * y + 2.0 * e * z) + f * z * z;
        self.log - 0.5 * square
    }
}

impl Mixture {
    const PARTS: usize = 5;

    fn new(colors: impl Iterator<Item = Color>) -> Option<Self> {
        let mut colors: Vec<Color> = colors.collect();
        if colors.is_empty() {
            return None;
        }
        // A few thousand say the same as all of them.
        let step = colors.len().div_ceil(6000);
        colors = colors.into_iter().step_by(step).collect();
        // Start with colors that are far from each other, but not with the few odd ones.
        let mean = |of: &mut dyn Iterator<Item = &Color>| {
            let (mut sum, mut count) = ([0.0f32; 3], 0.0);
            for color in of {
                (0..3).for_each(|i| sum[i] += color[i]);
                count += 1.0;
            }
            (count > 0.0).then(|| sum.map(|v| v / count))
        };
        let mut centers = vec![mean(&mut colors.iter())?];
        let nearest = |centers: &[Color], color: Color| {
            let far = centers
                .iter()
                .map(|center| away(*center, color))
                .enumerate();
            far.min_by(|a, b| a.1.total_cmp(&b.1)).unwrap_or((0, 0.0))
        };
        while centers.len() < Self::PARTS {
            let mut far: Vec<(f32, Color)> = colors
                .iter()
                .map(|c| (nearest(&centers, *c).1, *c))
                .collect();
            let at = far.len() * 97 / 100;
            let (_, next, _) = far.select_nth_unstable_by(at, |a, b| a.0.total_cmp(&b.0));
            if next.0 < 1e-5 {
                break;
            }
            centers.push(next.1);
        }
        let mut of = vec![0usize; colors.len()];
        for _ in 0..6 {
            for (of, color) in of.iter_mut().zip(&colors) {
                *of = nearest(&centers, *color).0;
            }
            for (i, center) in centers.iter_mut().enumerate() {
                let own = of.iter().zip(&colors).filter(|(of, _)| **of == i);
                if let Some(mean) = mean(&mut own.map(|(_, color)| color)) {
                    *center = mean;
                }
            }
        }
        let mut shares = vec![[0.0f32; Self::PARTS]; colors.len()];
        for (share, of) in shares.iter_mut().zip(&of) {
            share[*of] = 1.0;
        }
        let mut mixture = Self::from_shares(&colors, &shares, centers.len());
        for _ in 0..3 {
            for (share, color) in shares.iter_mut().zip(&colors) {
                let mut logs = [f32::MIN; Self::PARTS];
                for (log, normal) in logs.iter_mut().zip(&mixture.0) {
                    *log = normal.log_of(*color);
                }
                let most = logs.iter().copied().fold(f32::MIN, f32::max);
                let parts = logs.map(|log| (log - most).exp());
                let sum: f32 = parts.iter().sum();
                *share = parts.map(|v| v / sum);
            }
            mixture = Self::from_shares(&colors, &shares, mixture.0.len());
        }
        Some(mixture)
    }

    fn from_shares(colors: &[Color], shares: &[[f32; Self::PARTS]], parts: usize) -> Self {
        let normal = |i: usize| {
            let (mut sum, mut mean) = (1e-6, [0.0f32; 3]);
            for (color, share) in colors.iter().zip(shares) {
                sum += share[i];
                (0..3).for_each(|c| mean[c] += share[i] * color[c]);
            }
            mean = mean.map(|v| v / sum);
            let mut spread = [0.0f32; 6];
            for (color, share) in colors.iter().zip(shares) {
                let [x, y, z] = [0, 1, 2].map(|c| color[c] - mean[c]);
                let all = [x * x, x * y, x * z, y * y, y * z, z * z];
                (0..6).for_each(|c| spread[c] += share[i] * all[c]);
            }
            spread = spread.map(|v| v / sum);
            // No color is that exact.
            [0, 3, 5].into_iter().for_each(|i| spread[i] += 3e-4);
            let (inverse, det) = invert(spread);
            let log = (sum / colors.len() as f32).ln() - 0.5 * det.max(1e-15).ln();
            (sum > 1.0).then_some(Normal { mean, inverse, log })
        };
        Self((0..parts).filter_map(normal).collect())
    }

    /// Logarithm of how likely a color is.
    fn log_of(&self, color: Color) -> f32 {
        let mut logs = [f32::MIN; Self::PARTS];
        for (log, normal) in logs.iter_mut().zip(&self.0) {
            *log = normal.log_of(color);
        }
        let most = logs.iter().copied().fold(f32::MIN, f32::max);
        most + logs.iter().map(|log| (log - most).exp()).sum::<f32>().ln()
    }
}

// ---------------------------------------------------------------------------------------------
// Objects

/// What is already known about a pixel.
#[derive(Clone, Copy, PartialEq)]
enum Known {
    Inside,
    Outside,
    Open,
    /// Belongs to something else that is selected already, so it says nothing.
    Taken,
}

/// More than all borders of a pixel together.
const CERTAIN: f32 = 1e4;
/// A box that covers more than this in both directions is none: find what the photo is about.
const WHOLE: f32 = 0.9;

/// What `hint` is about, as large as `photo`. None if there is nothing to go by.
///
/// The box alone comes first. After that, points only add or take away what is connected to them,
/// so that another click never loses what was selected before.
pub fn object(photo: &RgbImage, hint: &Hint) -> Option<Vec<u8>> {
    let (w, h) = (photo.width() as f32, photo.height() as f32);
    let on_photo = |p: &&[f32; 2]| p.iter().all(|v| (0.0..=1.0).contains(v));
    let inside: Vec<[f32; 2]> = hint.inside.iter().filter(on_photo).copied().collect();
    let outside: Vec<[f32; 2]> = hint.outside.iter().filter(on_photo).copied().collect();
    let area = hint
        .area
        .filter(|a| a.iter().all(|v| v.is_finite()))
        .map(|[l, t, r, b]| [l.min(r), t.min(b), l.max(r), t.max(b)].map(|v| v.clamp(0.0, 1.0)));
    let area = area.filter(|[l, t, r, b]| (r - l) * w >= 2.0 && (b - t) * h >= 2.0);
    if area.is_none() && inside.is_empty() || w < 1.0 || h < 1.0 {
        return None;
    }
    // If only what is around the box matters, look at that alone. It is sharper that way.
    let mut place = [0, 0, photo.width(), photo.height()];
    if let Some([l, t, r, b]) = area
        && inside
            .iter()
            .all(|[x, y]| (l..=r).contains(x) && (t..=b).contains(y))
    {
        let margin = 0.3 * ((r - l) * w).max((b - t) * h) + 8.0;
        place = [
            (l * w - margin).max(0.0) as u32,
            (t * h - margin).max(0.0) as u32,
            ((r * w + margin) as u32).clamp(1, photo.width()),
            ((b * h + margin) as u32).clamp(1, photo.height()),
        ];
    }
    let [left, top] = [place[0], place[1]];
    let (across, down) = (place[2] - left, place[3] - top);
    let part = imageops::crop_imm(photo, left, top, across, down).to_image();
    let radius = if hint.radius.is_finite() {
        hint.radius.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let radius = radius * w.max(h) / across as f32;
    let local = |[x, y]: [f32; 2]| {
        [
            (x * w - left as f32) / across as f32,
            (y * h - top as f32) / down as f32,
        ]
    };
    let inside: Vec<[f32; 2]> = inside.into_iter().map(local).collect();
    let outside: Vec<[f32; 2]> = outside.into_iter().map(local).collect();
    let area = area.map(|[l, t, r, b]| {
        let ([l, t], [r, b]) = (local([l, t]), local([r, b]));
        [l, t, r, b]
    });
    let is_out = |small: &Small, i: usize| {
        let x = ((i % small.w) as f32 + 0.5) / small.w as f32;
        let y = ((i / small.w) as f32 + 0.5) / small.h as f32;
        area.is_some_and(|[l, t, r, b]| x < l || x > r || y < t || y > b)
    };

    // Most of the work on a very small copy.
    let small = Small::new(&part, EDGE / 2);
    let count = small.colors.len();
    let mut selected = vec![false; count];
    if let Some([l, t, r, b]) = area {
        let is_whole = (r - l) * across as f32 > WHOLE * w && (b - t) * down as f32 > WHOLE * h;
        let found = if is_whole {
            subject(&small)
        } else {
            let marks: Vec<Known> = (0..count)
                .map(|i| {
                    if is_out(&small, i) {
                        Known::Outside
                    } else {
                        Known::Open
                    }
                })
                .collect();
            let start = marks.iter().map(|known| *known == Known::Open).collect();
            grab(&small, &marks, start)
        };
        if let Some(found) = found {
            selected = found;
            clean(&mut selected, small.w, small.h);
        }
    }
    let wanted = small.discs(&inside, radius);
    let unwanted = small.discs(&outside, radius);
    if (0..count).any(|i| wanted[i] && !selected[i]) {
        let known = |i: usize| match () {
            _ if wanted[i] && !selected[i] => Known::Inside,
            _ if selected[i] => Known::Taken,
            _ if unwanted[i] => Known::Outside,
            _ => Known::Open,
        };
        let marks: Vec<Known> = (0..count).map(known).collect();
        let found = grab(&small, &marks, nearer(&small, &marks)).unwrap_or(wanted.clone());
        let added: Vec<bool> = (0..count).map(|i| found[i] && !selected[i]).collect();
        let added = touched(&added, &wanted, small.w, small.h);
        (0..count).for_each(|i| selected[i] |= added[i] || wanted[i]);
    }
    if (0..count).any(|i| unwanted[i] && selected[i]) {
        // The same the other way round: find the thing to take away, within the selection.
        let known = |i: usize| match () {
            _ if !selected[i] => Known::Taken,
            _ if unwanted[i] => Known::Inside,
            _ if wanted[i] => Known::Outside,
            _ => Known::Open,
        };
        let marks: Vec<Known> = (0..count).map(known).collect();
        let found = grab(&small, &marks, nearer(&small, &marks)).unwrap_or(unwanted.clone());
        let lost: Vec<bool> = (0..count).map(|i| found[i] && selected[i]).collect();
        let lost = touched(&lost, &unwanted, small.w, small.h);
        (0..count).for_each(|i| selected[i] &= !lost[i] && !unwanted[i]);
    }
    // Then only the border on a larger one.
    let models = Mixtures::new(&small, &selected, |_| true)?;
    let large = Small::new(&part, EDGE);
    let nearby = spread(&selected, small.w, small.h, 3);
    let wanted = large.discs(&inside, radius);
    let unwanted = large.discs(&outside, radius);
    let mut wish = models.wish(&large, |_| Known::Open);
    for (i, wish) in wish.iter_mut().enumerate() {
        let at = small.place(&large, i);
        *wish = match nearby[at] {
            _ if unwanted[i] => -CERTAIN,
            _ if wanted[i] => CERTAIN,
            Some(true) => CERTAIN,
            Some(false) => -CERTAIN,
            None if is_out(&large, i) && !selected[at] => -CERTAIN,
            None => *wish,
        };
    }
    let selected = cut(&large, &wish, SMOOTH);
    if !selected.contains(&true) {
        return None;
    }
    let rough: Vec<u8> = selected.iter().map(|v| if *v { 255 } else { 0 }).collect();
    let fine = refine(&part, &rough, [large.w as u32, large.h as u32]);
    let mut weights = vec![0; photo.width() as usize * photo.height() as usize];
    let rows = weights
        .chunks_exact_mut(photo.width() as usize)
        .skip(top as usize);
    for (to, from) in rows.zip(fine.chunks_exact(across as usize)) {
        to[left as usize..][..across as usize].copy_from_slice(from);
    }
    Some(weights)
}

impl Small {
    /// The pixels within `radius` of `points`, in units of the picture and of its width.
    fn discs(&self, points: &[[f32; 2]], radius: f32) -> Vec<bool> {
        let mut all = vec![false; self.w * self.h];
        let radius = (radius * self.w as f32).max(1.0);
        for [x, y] in points
            .iter()
            .map(|[x, y]| [x * self.w as f32, y * self.h as f32])
        {
            let range = |v: f32, end: usize| {
                ((v - radius).max(0.0) as usize).min(end)..((v + radius + 1.0) as usize).min(end)
            };
            for py in range(y, self.h) {
                for px in range(x, self.w) {
                    let far = (px as f32 + 0.5 - x).hypot(py as f32 + 0.5 - y);
                    all[py * self.w + px] |= far <= radius;
                }
            }
        }
        all
    }

    /// Where pixel `i` of a larger copy is on this one.
    fn place(&self, large: &Small, i: usize) -> usize {
        i / large.w * self.h / large.h * self.w + i % large.w * self.w / large.w
    }
}

struct Mixtures {
    inside: Mixture,
    outside: Mixture,
}

impl Mixtures {
    fn new(
        small: &Small,
        selected: &[bool],
        counts: impl Fn(usize) -> bool + Sync,
    ) -> Option<Self> {
        let of = |wanted: bool| {
            let own = (0..selected.len()).filter(|i| selected[*i] == wanted && counts(*i));
            Mixture::new(own.map(|i| small.colors[i]))
        };
        let (inside, outside) = rayon::join(|| of(true), || of(false));
        Some(Self {
            inside: inside?,
            outside: outside?,
        })
    }

    fn wish(&self, small: &Small, known: impl Fn(usize) -> Known + Sync) -> Vec<f32> {
        let pixels = small.colors.par_iter().enumerate().with_min_len(4096);
        let wish = pixels.map(|(i, color)| match known(i) {
            Known::Inside => CERTAIN,
            Known::Outside => -CERTAIN,
            Known::Open => self.inside.log_of(*color) - self.outside.log_of(*color),
            Known::Taken => 0.0,
        });
        wish.collect()
    }
}

/// GrabCut: learns the colors of what is selected and of the rest, moves the border, and repeats.
fn grab(small: &Small, marks: &[Known], start: Vec<bool>) -> Option<Vec<bool>> {
    let mut selected = start;
    for _ in 0..6 {
        let models = Mixtures::new(small, &selected, |i| marks[i] != Known::Taken)?;
        let new = cut(small, &models.wish(small, |i| marks[i]), SMOOTH);
        let changed = new.iter().zip(&selected).filter(|(a, b)| a != b).count();
        selected = new;
        if changed * 1000 < selected.len() {
            break;
        }
    }
    Some(selected)
}

/// The first guess without a box: everything that is closer to what was painted than to what is
/// known to be something else, or to the edge of the photo. A way is longer if the color changes.
fn nearer(small: &Small, marks: &[Known]) -> Vec<bool> {
    let (w, h) = (small.w, small.h);
    let from_inside = ways(small, |i| marks[i] == Known::Inside);
    let from_outside = ways(small, |i| {
        let (x, y) = (i % w, i / w);
        let at_edge = x == 0 || y == 0 || x + 1 == w || y + 1 == h;
        matches!(marks[i], Known::Outside | Known::Taken) || at_edge && marks[i] != Known::Inside
    });
    from_inside
        .iter()
        .zip(&from_outside)
        .map(|(a, b)| a < b)
        .collect()
}

/// What the photo is about: something towards the middle with other colors than its edges.
fn subject(small: &Small) -> Option<Vec<bool>> {
    // What it stands on usually goes on to the lower edge. But some subjects do, too.
    subject_with(small, 0.05).or_else(|| subject_with(small, 0.0))
}

fn subject_with(small: &Small, lower_rim: f32) -> Option<Vec<bool>> {
    let (w, h) = (small.w, small.h);
    let count = w * h;
    let at = |i: usize| {
        [
            ((i % w) as f32 + 0.5) / w as f32,
            ((i / w) as f32 + 0.5) / h as f32,
        ]
    };
    let is_rim = |i: usize| {
        let [x, y] = at(i);
        !(0.05..=0.95).contains(&x) || !(0.05..=1.0 - lower_rim).contains(&y)
    };
    let rim = Mixture::new((0..count).filter(|i| is_rim(*i)).map(|i| small.colors[i]))?;
    let odd: Vec<f32> = small.colors.par_iter().map(|c| -rim.log_of(*c)).collect();
    let mut usual: Vec<f32> = (0..count).filter(|i| is_rim(*i)).map(|i| odd[i]).collect();
    usual.sort_unstable_by(f32::total_cmp);
    let (middle, most) = (usual[usual.len() / 2], usual[usual.len() * 9 / 10]);
    let central = |i: usize| {
        let [x, y] = at(i);
        1.0 - 1.6 * ((x - 0.5) / 0.4).powi(2) - 1.2 * ((y - 0.55) / 0.45).powi(2)
    };
    let wish = |i: usize| {
        let odd = ((odd[i] - middle) / (most - middle + 1.0) - 1.0).clamp(-1.0, 2.0);
        3.0 * odd + 3.0 * central(i).max(-2.0)
    };
    let wish: Vec<f32> = (0..count).map(wish).collect();
    let mut selected = cut(small, &wish, 8.0);
    let mut clear = 0.0;
    for _ in 0..4 {
        let models = Mixtures::new(small, &selected, |_| true)?;
        let mut wish = models.wish(small, |_| Known::Open);
        for (i, wish) in wish.iter_mut().enumerate() {
            *wish = wish.clamp(-8.0, 8.0) + 2.0 * central(i).max(-3.0);
        }
        selected = cut(small, &wish, 30.0);
        clear = mean(|i| wish[i].clamp(-8.0, 8.0), count, |i| selected[i])?;
    }
    clean(&mut selected, w, h);
    // Without a clear answer it is better to say so.
    let share = |over: &dyn Fn(usize) -> bool| {
        mean(|i| if selected[i] { 1.0 } else { 0.0 }, count, over).unwrap_or(0.0)
    };
    let fits = (0.03..0.7).contains(&share(&|_| true)) && share(&is_rim) < 0.25;
    (fits && clear > 2.0).then_some(selected)
}

/// The average of `of` over some of the first `count` numbers.
fn mean(of: impl Fn(usize) -> f32, count: usize, over: impl Fn(usize) -> bool) -> Option<f32> {
    let (mut sum, mut n) = (0.0, 0.0);
    for i in (0..count).filter(|i| over(*i)) {
        sum += of(i);
        n += 1.0;
    }
    (n > 0.0).then(|| sum / n)
}

/// The shortest way to each pixel from those that are `from`.
fn ways(small: &Small, from: impl Fn(usize) -> bool) -> Vec<f32> {
    let (w, h) = (small.w, small.h);
    let mut ways: Vec<f32> = (0..w * h)
        .map(|i| if from(i) { 0.0 } else { 1e9 })
        .collect();
    let step = 0.3 / w.max(h) as f32;
    // Forwards and backwards over all pixels, a few times.
    for round in 0..6 {
        for n in 0..w * h {
            let i = if round % 2 == 0 { n } else { w * h - 1 - n };
            let (x, y) = ((i % w) as i32, (i / w) as i32);
            for [dx, dy] in NEIGHBORS {
                let (nx, ny) = (x + dx, y + dy);
                if nx < 0 || ny < 0 || nx >= w as i32 || ny >= h as i32 {
                    continue;
                }
                let other = ny as usize * w + nx as usize;
                let way = ways[other] + step + away(small.colors[i], small.colors[other]).sqrt();
                ways[i] = ways[i].min(way);
            }
        }
    }
    ways
}

/// What a pixel is, if it is the same everywhere within `radius` around it.
fn spread(selected: &[bool], w: usize, h: usize, radius: usize) -> Vec<Option<bool>> {
    let mut sums: Vec<f32> = selected
        .iter()
        .map(|v| if *v { 1.0 } else { 0.0 })
        .collect();
    let mut counts = vec![1.0; w * h];
    blur(&mut sums, w, radius);
    blur(&mut counts, w, radius);
    let what = |(sum, count): (&f32, &f32)| match sum {
        v if *v < 0.5 => Some(false),
        v if *v > count - 0.5 => Some(true),
        _ => None,
    };
    sums.iter().zip(&counts).map(what).collect()
}

/// Numbers the connected areas of equal value. Returns the number of each pixel and the sizes.
fn areas(selected: &[bool], w: usize, h: usize) -> (Vec<u32>, Vec<usize>) {
    let mut of = vec![u32::MAX; w * h];
    let (mut sizes, mut open) = (Vec::new(), Vec::new());
    for start in 0..w * h {
        if of[start] != u32::MAX {
            continue;
        }
        let number = sizes.len() as u32;
        let mut size = 0;
        of[start] = number;
        open.push(start);
        while let Some(i) = open.pop() {
            size += 1;
            let (x, y) = (i % w, i / w);
            let near = [
                (x > 0).then(|| i - 1),
                (x + 1 < w).then(|| i + 1),
                (y > 0).then(|| i - w),
                (y + 1 < h).then(|| i + w),
            ];
            for next in near.into_iter().flatten() {
                if of[next] == u32::MAX && selected[next] == selected[start] {
                    of[next] = number;
                    open.push(next);
                }
            }
        }
        sizes.push(size);
    }
    (of, sizes)
}

/// Drops small pieces and closes small holes.
fn clean(selected: &mut [bool], w: usize, h: usize) {
    let (of, sizes) = areas(selected, w, h);
    let pieces = selected.iter().zip(&of).filter(|(selected, _)| **selected);
    let largest = pieces.map(|(_, of)| sizes[*of as usize]).max().unwrap_or(0);
    for (selected, of) in selected.iter_mut().zip(&of) {
        let size = sizes[*of as usize];
        *selected = if *selected {
            size * 12 >= largest
        } else {
            size * 400 < largest
        };
    }
}

/// The connected pieces of `selected` that `points` lie in.
fn touched(selected: &[bool], points: &[bool], w: usize, h: usize) -> Vec<bool> {
    let (of, sizes) = areas(selected, w, h);
    let mut hit = vec![false; sizes.len()];
    for i in 0..w * h {
        hit[of[i] as usize] |= points[i];
    }
    (0..w * h)
        .map(|i| selected[i] && hit[of[i] as usize])
        .collect()
}

// ---------------------------------------------------------------------------------------------
// Edges

/// Replaces each value of a picture that is `w` wide by the sum of those up to `radius` away.
fn blur(values: &mut [f32], w: usize, radius: usize) {
    let h = values.len() / w;
    let mut line = vec![0.0f32; w.max(h)];
    for row in values.chunks_exact_mut(w) {
        line[..w].copy_from_slice(row);
        let mut sum: f32 = line[..radius.min(w)].iter().sum();
        for x in 0..w {
            if x + radius < w {
                sum += line[x + radius];
            }
            if x > radius {
                sum -= line[x - radius - 1];
            }
            row[x] = sum;
        }
    }
    // Whole rows at once, because walking down columns is slow.
    let before = values.to_vec();
    let row = |y: usize| &before[y * w..(y + 1) * w];
    let sums = &mut line[..w];
    sums.fill(0.0);
    let add = |sums: &mut [f32], y: usize, sign: f32| {
        sums.iter_mut()
            .zip(row(y))
            .for_each(|(sum, v)| *sum += sign * v);
    };
    (0..radius.min(h)).for_each(|y| add(sums, y, 1.0));
    for y in 0..h {
        if y + radius < h {
            add(sums, y + radius, 1.0);
        }
        if y > radius {
            add(sums, y - radius - 1, -1.0);
        }
        values[y * w..(y + 1) * w].copy_from_slice(sums);
    }
}

/// Between the four values around a place. `at` is in pixels, with whole numbers in their middle.
struct Between {
    at: [usize; 2],
    share: f32,
}

impl Between {
    fn new(i: usize, count: usize, of: usize) -> Self {
        let at = ((i as f32 + 0.5) * count as f32 / of as f32 - 0.5).clamp(0.0, (count - 1) as f32);
        let low = at as usize;
        Self {
            at: [low, (low + 1).min(count - 1)],
            share: at - low as f32,
        }
    }

    fn of(&self, get: impl Fn(usize) -> f32) -> f32 {
        let (a, b) = (get(self.at[0]), get(self.at[1]));
        a + (b - a) * self.share
    }
}

/// Changes the size of a picture with one value per pixel.
fn resize(values: &[u8], [w, h]: [usize; 2], [to_w, to_h]: [usize; 2]) -> Vec<f32> {
    let columns: Vec<Between> = (0..to_w).map(|x| Between::new(x, w, to_w)).collect();
    let mut out = vec![0.0; to_w * to_h];
    out.par_chunks_mut(to_w).enumerate().for_each(|(y, out)| {
        let down = Between::new(y, h, to_h);
        for (out, across) in out.iter_mut().zip(&columns) {
            *out = down.of(|y| across.of(|x| f32::from(values[y * w + x]))) / 255.0;
        }
    });
    out
}

/// How far around the border `refine` may change something, in pixels of `rough`.
const BAND: f32 = 2.0;

/// Makes a rough selection follow the edges in the photo. `rough` has the size `rough_size` and
/// covers the same area as `photo`. The result is as large as `photo`.
///
/// Around each pixel near the border it looks for the mix of red, green and blue that tells best
/// what is selected and what isn't, as a guided filter does (He et al. 2010). Other than there,
/// pixels count more the further they are from the border, because there the selection is right.
pub fn refine(photo: &RgbImage, rough: &[u8], rough_size: [u32; 2]) -> Vec<u8> {
    let [w, h] = [photo.width() as usize, photo.height() as usize];
    let from = rough_size.map(|v| v as usize);
    if w * h == 0 || rough.is_empty() || Some(rough.len()) != from[0].checked_mul(from[1]) {
        return vec![0; w * h];
    }
    // The mixes change slowly, so a small copy is enough to find them.
    let small = Small::new(photo, 640);
    let (sw, sh) = (small.w, small.h);
    let guess = resize(rough, from, [sw, sh]);
    let band = (BAND * sw as f32 / from[0] as f32)
        .max(1.6 * sw as f32 / w as f32)
        .ceil() as usize;
    let band = band.clamp(1, 24);

    let mut open: Vec<f32> = guess
        .iter()
        .map(|v| if (0.02..0.98).contains(v) { 1.0 } else { 0.0 })
        .collect();
    // A hard step between two pixels leaves none in between.
    for i in 0..sw * sh {
        let differs = |j: usize| (guess[i] - guess[j]).abs() > 0.5;
        if i % sw + 1 < sw && differs(i + 1) || i + sw < sw * sh && differs(i + sw) {
            open[i] = 1.0;
        }
    }
    blur(&mut open, sw, band);
    open.iter_mut()
        .for_each(|v| *v = if *v > 0.5 { 1.0 } else { 0.0 });

    // Sums over a window: weight, colors, their products, selection, and that times the colors.
    let radius = band * 3 / 2 + 2;
    let sums: Vec<Vec<f32>> = (0..15)
        .into_par_iter()
        .map(|which| {
            let value = |i: usize| {
                let c = small.colors[i].map(|v| v - 0.5);
                let weight = if open[i] > 0.0 { 0.1 } else { 1.0 };
                weight
                    * match which {
                        0 => 1.0,
                        1..=3 => c[which - 1],
                        4..=6 => c[0] * c[which - 4],
                        7..=8 => c[1] * c[which - 6],
                        9 => c[2] * c[2],
                        10 => guess[i],
                        11..=13 => guess[i] * c[which - 11],
                        _ => guess[i] * guess[i],
                    }
            };
            let mut plane: Vec<f32> = (0..sw * sh).map(value).collect();
            blur(&mut plane, sw, radius);
            plane
        })
        .collect();
    // For each pixel: three factors, what to add, and how well that explains the selection.
    let solve = |i: usize| -> [f32; 5] {
        let near = open[i.saturating_sub(1)] + open[i] + open[(i + 1).min(sw * sh - 1)];
        if near == 0.0 && open[i.saturating_sub(sw)] + open[(i + sw).min(sw * sh - 1)] == 0.0 {
            return [0.0, 0.0, 0.0, guess[i], 0.0];
        }
        let get = |which: usize| sums[which][i] / sums[0][i];
        let mean = [get(1), get(2), get(3)];
        let v = get(10);
        let spread = [
            get(4) - mean[0] * mean[0] + 2e-4,
            get(5) - mean[0] * mean[1],
            get(6) - mean[0] * mean[2],
            get(7) - mean[1] * mean[1] + 2e-4,
            get(8) - mean[1] * mean[2],
            get(9) - mean[2] * mean[2] + 2e-4,
        ];
        let along = [0, 1, 2].map(|c| get(11 + c) - v * mean[c]);
        let ([a, b, c, d, e, f], _) = invert(spread);
        let [x, y, z] = along;
        let mix = [
            a * x + b * y + c * z,
            b * x + d * y + e * z,
            c * x + e * y + f * z,
        ];
        let explained = (0..3).map(|c| mix[c] * along[c]).sum::<f32>();
        let explained = explained / (get(14) - v * v).max(1e-3);
        let add = v - (0..3).map(|c| mix[c] * mean[c]).sum::<f32>();
        [mix[0], mix[1], mix[2], add, explained.clamp(0.0, 1.0)]
    };
    let mixes: Vec<[f32; 5]> = (0..sw * sh)
        .into_par_iter()
        .with_min_len(4096)
        .map(solve)
        .collect();
    // From nothing at its edge to everything in the middle.
    let mut inner = open.clone();
    blur(&mut inner, sw, 1);
    inner.iter_mut().for_each(|v| *v = (*v / 9.0).min(1.0));

    let columns: Vec<Between> = (0..w).map(|x| Between::new(x, sw, w)).collect();
    let rough_columns: Vec<Between> = (0..w).map(|x| Between::new(x, from[0], w)).collect();
    let mut out = vec![0u8; w * h];
    let pixels = photo.as_raw().par_chunks_exact(w * 3);
    out.par_chunks_mut(w)
        .zip(pixels)
        .enumerate()
        .for_each(|(y, (out, pixels))| {
            let down = Between::new(y, sh, h);
            let rough_down = Between::new(y, from[1], h);
            for (x, (out, pixel)) in out.iter_mut().zip(pixels.chunks_exact(3)).enumerate() {
                let across = &columns[x];
                let place = &rough_columns[x];
                let before =
                    rough_down.of(|y| place.of(|x| f32::from(rough[y * from[0] + x]))) / 255.0;
                let strength = down.of(|y| across.of(|x| inner[y * sw + x]));
                let mut value = before;
                if strength > 0.0 {
                    let mix = |which: usize| down.of(|y| across.of(|x| mixes[y * sw + x][which]));
                    let color: f32 = (0..3)
                        .map(|c| mix(c) * (f32::from(pixel[c]) / 255.0 - 0.5))
                        .sum();
                    // Mixes stay a little away from 0 and 1.
                    let found = color + mix(3);
                    // Without a clear difference in color, the rough selection has more to say.
                    let found = (found + 0.9 * (before - 0.5)).clamp(0.0, 1.0);
                    let trust = strength * smoothstep(0.35, 0.9, mix(4));
                    value += (found - value) * trust;
                }
                *out = (value * 255.0 + 0.5) as u8;
            }
        });
    out
}

// ---------------------------------------------------------------------------------------------
// The sky

/// The longer side of the copy that is judged pixel by pixel.
const SKY_EDGE: u32 = 256;
/// How many things are known about a pixel.
const TRAITS: usize = 14;

/// What tells sky from everything else, for each pixel.
fn traits(small: &Small) -> Vec<[f32; TRAITS]> {
    let (w, h) = (small.w, small.h);
    let light: Vec<f32> = small.colors.iter().map(|c| light(*c)).collect();
    let mut sorted = light.clone();
    let at = |sorted: &mut Vec<f32>, share: f32| {
        let i = ((sorted.len() - 1) as f32 * share) as usize;
        *sorted.select_nth_unstable_by(i, f32::total_cmp).1
    };
    let bright = at(&mut sorted, 0.98).max(0.05);
    let middle = at(&mut sorted, 0.5);
    let rough = |radius: usize| {
        let mut sums = light.clone();
        let mut squares: Vec<f32> = light.iter().map(|v| v * v).collect();
        let mut counts = vec![1.0; w * h];
        for plane in [&mut sums, &mut squares, &mut counts] {
            blur(plane, w, radius);
        }
        let of = |i: usize| {
            let mean = sums[i] / counts[i];
            (0.004 + (squares[i] / counts[i] - mean * mean).max(0.0).sqrt()).ln()
        };
        (0..w * h).map(of).collect::<Vec<f32>>()
    };
    let (fine, coarse) = rayon::join(|| rough(1), || rough(6));
    let of = |i: usize| {
        let [r, g, b] = small.colors[i];
        let v = light[i];
        let y = (i / w) as f32 / h as f32;
        let blue = b - r;
        [
            1.0,
            v,
            v * v,
            v / bright,
            v - middle,
            blue,
            blue * blue,
            g - (r + b) / 2.0,
            (g - (r + b) / 2.0).max(0.0),
            fine[i],
            coarse[i],
            y,
            y * y,
            r.max(g).max(b) - r.min(g).min(b),
        ]
    };
    (0..w * h).map(of).collect()
}

/// How much each trait speaks for sky.
const FOR_SKY: [f32; TRAITS] = [
    -5.009, 2.946, 0.911, -0.589, 2.055, 7.022, -5.266, 2.109, -9.931, -0.265, -0.361, -0.941,
    -2.008, 2.162,
];
/// How many things are known about what may be the sky.
const SIGNS: usize = 28;
/// Which of them are how much of the bottom of the photo it covers, and how blue it is.
const AT_BOTTOM: usize = 4;
const BLUE: usize = 8;
/// How sure it has to be. A wrong sky is worse than none.
const LEAST: f32 = 0.2;
/// How much each of them speaks for sky.
const FOR_CHOICE: [f32; SIGNS] = [
    -4.546, 0.316, 5.709, 1.111, 2.563, -1.135, 0.967, 3.407, 6.691, -0.549, 4.970, -1.808, 0.934,
    2.770, 4.489, -0.330, -1.267, -12.731, 4.844, -0.718, 0.904, 0.363, -4.667, -2.877, -5.869,
    0.109, -0.296, -1.314,
];

/// The sky, or None if there doesn't seem to be any. Weights from 0 to 255, as large as `photo`.
pub fn sky(photo: &RgbImage) -> Option<Vec<u8>> {
    if photo.width() < 16 || photo.height() < 16 {
        return None;
    }
    let small = Small::new(photo, SKY_EDGE);
    let score = |found: &Found| {
        (0..SIGNS)
            .map(|i| found.signs[i] * FOR_CHOICE[i])
            .sum::<f32>()
    };
    let all = candidates(&small)
        .into_iter()
        .map(|found| (score(&found), found));
    let (sure, best) = all.max_by(|a, b| a.0.total_cmp(&b.0))?;
    // Where the colors go on below it, it is just a part of something, and gray that goes on to the
    // bottom of the photo is a wall.
    let is_part = best.goes_on(&small) > 0.4;
    let is_wall = best.signs[AT_BOTTOM] > 0.3 && best.signs[BLUE] < 0.05;
    if sure < LEAST || is_part || is_wall {
        return None;
    }
    // Branches need a sharper look.
    let large = Small::new(photo, EDGE);
    let selected = best.sharpen(&small, &large);
    let rough: Vec<u8> = selected.iter().map(|v| if *v { 255 } else { 0 }).collect();
    let mut weights = refine(photo, &rough, [large.w as u32, large.h as u32]);
    without_branches(photo, &large, &selected, &mut weights);
    Some(weights)
}

/// Takes out wires and twigs, which are too thin for the small copy: what is much darker than the
/// sky around it.
fn without_branches(photo: &RgbImage, small: &Small, selected: &[bool], weights: &mut [u8]) {
    let (w, h) = (small.w, small.h);
    let sum = |of: &(dyn Fn(f32) -> f32 + Sync)| {
        let pixels = small.colors.iter().zip(selected);
        let mut plane: Vec<f32> = pixels
            .map(|(c, selected)| if *selected { of(light(*c)) } else { 0.0 })
            .collect();
        blur(&mut plane, w, w.max(h) / 40 + 1);
        plane
    };
    let (counts, (sums, squares)) = rayon::join(
        || sum(&|_| 1.0),
        || rayon::join(|| sum(&|v| v), || sum(&|v| v * v)),
    );
    // How dark a pixel has to be to count as something else.
    let limits: Vec<f32> = (0..w * h)
        .map(|i| {
            let count = counts[i].max(1.0);
            let mean = sums[i] / count;
            mean - 0.07 - 1.5 * (squares[i] / count - mean * mean).max(0.0).sqrt()
        })
        .collect();
    let across = photo.width() as usize;
    let down = photo.height() as usize;
    let columns: Vec<Between> = (0..across).map(|x| Between::new(x, w, across)).collect();
    let pixels = photo.as_raw().par_chunks_exact(across * 3);
    weights
        .par_chunks_mut(across)
        .zip(pixels)
        .enumerate()
        .for_each(|(y, (weights, pixels))| {
            let row = Between::new(y, h, down);
            for (x, (weight, p)) in weights.iter_mut().zip(pixels.chunks_exact(3)).enumerate() {
                if *weight > 0 {
                    let limit = row.of(|y| columns[x].of(|x| limits[y * w + x]));
                    let dark = limit - light([p[0], p[1], p[2]].map(|v| f32::from(v) / 255.0));
                    *weight =
                        (f32::from(*weight) * (1.0 - smoothstep(0.0, 0.12, dark)) + 0.5) as u8;
                }
            }
        });
}

/// What may be the sky.
struct Found {
    selected: Vec<bool>,
    models: Mixtures,
    /// How much each pixel looks like sky by itself, and how much that counts.
    likely: Vec<f32>,
    usual: f32,
    signs: [f32; SIGNS],
}

/// Several guesses, from different starts.
fn candidates(small: &Small) -> Vec<Found> {
    let all = traits(small);
    let likely: Vec<f32> = all
        .iter()
        .map(|t| (0..TRAITS).map(|i| t[i] * FOR_SKY[i]).sum::<f32>())
        .collect();
    let (w, h) = (small.w, small.h);
    let least = w * h / 200;
    let guess = |which: usize| {
        let (mut selected, base, usual) = match which {
            // What looks like sky, strictly and less so.
            0 | 1 => {
                let base = [0.0, 2.0][which];
                let wish: Vec<f32> = likely.iter().map(|v| (v + base).clamp(-6.0, 6.0)).collect();
                (cut(small, &wish, 3.0), base, 1.0)
            }
            // What is closer to the top than to the bottom, whatever it looks like.
            _ => {
                let (from_top, from_bottom) = rayon::join(
                    || ways(small, |i| i < w),
                    || ways(small, |i| i >= w * (h - 1)),
                );
                let nearer = from_top.iter().zip(&from_bottom).map(|(a, b)| a < b);
                (nearer.collect(), 2.0, 0.3)
            }
        };
        let likely: Vec<f32> = likely.iter().map(|v| (v + base).clamp(-8.0, 8.0)).collect();
        let mut models = None;
        for _ in 0..3 {
            if selected.iter().filter(|v| **v).count() < least {
                return None;
            }
            let next = Mixtures::new(small, &selected, |_| true)?;
            let wish = next.sky_wish(small, |i| likely[i] * usual);
            selected = hanging_together(cut(small, &wish, SKY_SMOOTH), w, h);
            models = Some(next);
        }
        let signs = signs(small, &selected, &all, &likely)?;
        Some(Found {
            selected,
            models: models?,
            likely,
            usual,
            signs,
        })
    };
    (0..3).into_par_iter().filter_map(guess).collect()
}

/// Sky may have many small parts between branches, so borders cost less.
const SKY_SMOOTH: f32 = 12.0;

impl Mixtures {
    fn sky_wish(&self, small: &Small, usual: impl Fn(usize) -> f32) -> Vec<f32> {
        let colors = self.wish(small, |_| Known::Open);
        colors
            .into_iter()
            .enumerate()
            .map(|(i, v)| v.clamp(-10.0, 10.0) + usual(i))
            .collect()
    }
}

/// Without parts that are far from the rest. Between branches there may be gaps.
fn hanging_together(selected: Vec<bool>, w: usize, h: usize) -> Vec<bool> {
    let wide = spread(&selected, w, h, w.max(h) / 60 + 1);
    let wide: Vec<bool> = wide.into_iter().map(|near| near != Some(false)).collect();
    let (of, sizes) = areas(&wide, w, h);
    let mut own = vec![0; sizes.len()];
    let mut at_top = vec![false; sizes.len()];
    for i in (0..w * h).filter(|i| selected[*i]) {
        own[of[i] as usize] += 1;
        at_top[of[i] as usize] |= i < w;
    }
    let most = own.iter().copied().max().unwrap_or(0);
    let keep = |of: u32| at_top[of as usize] || own[of as usize] == most;
    (0..w * h).map(|i| selected[i] && keep(of[i])).collect()
}

impl Found {
    /// How much of its lower edge has the same color on both sides. Wires, with more sky below them,
    /// don't count.
    fn goes_on(&self, small: &Small) -> f32 {
        let w = small.w;
        let (mut same, mut all) = (0.0, 0.0);
        for i in w..self.selected.len().saturating_sub(3 * w) {
            let below = [1, 2, 3].map(|rows| self.selected[i + rows * w]);
            if self.selected[i] && below == [false; 3] {
                let change = away(small.colors[i - w], small.colors[i + 2 * w]).sqrt();
                same += if change < 0.05 { 1.0 } else { 0.0 };
                all += 1.0;
            }
        }
        same / f32::max(all, 1.0)
    }

    /// The same on a larger copy.
    fn sharpen(&self, small: &Small, large: &Small) -> Vec<bool> {
        let place = |i: usize| small.place(large, i);
        let mut wish = self
            .models
            .sky_wish(large, |i| self.likely[place(i)] * self.usual);
        let nearby = spread(&self.selected, small.w, small.h, 3);
        for (i, wish) in wish.iter_mut().enumerate() {
            match nearby[place(i)] {
                Some(true) => *wish = wish.max(3.0),
                Some(false) => *wish = -CERTAIN,
                None => {}
            }
        }
        cut(large, &wish, SKY_SMOOTH)
    }
}

/// What speaks for and against a guess.
fn signs(
    small: &Small,
    selected: &[bool],
    all: &[[f32; TRAITS]],
    likely: &[f32],
) -> Option<[f32; SIGNS]> {
    let (w, h) = (small.w, small.h);
    let mean = |of: &dyn Fn(usize) -> f32, over: &dyn Fn(usize) -> bool| mean(of, w * h, over);
    let deviation = |of: &dyn Fn(usize) -> f32, over: &dyn Fn(usize) -> bool| {
        let middle = mean(of, over).unwrap_or(0.0);
        mean(&|i| (of(i) - middle).powi(2), over)
            .unwrap_or(0.0)
            .sqrt()
    };
    let inside = |i: usize| selected[i];
    let outside = |i: usize| !selected[i];
    let share = |over: &dyn Fn(usize) -> bool| {
        mean(&|i| if selected[i] { 1.0 } else { 0.0 }, over).unwrap_or(0.0)
    };
    let light = |i: usize| all[i][1];
    // How much the colors change across the lower border.
    let at_border = |i: usize| i + w < w * h && selected[i] && !selected[i + w];
    let border = |i: usize| [i.saturating_sub(w), (i + 2 * w).min(i % w + (h - 1) * w)];
    let across = |i: usize| {
        let [a, b] = border(i);
        away(small.colors[a], small.colors[b]).sqrt()
    };
    // Sky gets brighter towards the horizon.
    let downwards = |i: usize| {
        let [a, _] = border(i);
        light(a) - light(i % w)
    };
    let light_in = mean(&light, &inside)?;
    let light_out = mean(&light, &outside).unwrap_or(light_in);
    // A long border for its size is an odd shape, or one with branches in front.
    let changes = (0..w * h).filter(|i| at_border(*i)).count() as f32 / w as f32;
    Some([
        1.0,
        mean(&|i| likely[i], &inside)?,
        share(&|_| true),
        share(&|i| i < 2 * w),
        share(&|i| i >= (h - 2) * w),
        share(&|i| i % w < 2 || i % w + 2 >= w),
        mean(&across, &at_border).unwrap_or(0.0),
        light_in - light_out,
        mean(&|i| all[i][5], &inside)?,
        mean(&|i| all[i][10], &inside)?,
        mean(&|i| all[i][9], &outside).unwrap_or(-5.0),
        mean(&|i| all[i][5], &outside).unwrap_or(0.0),
        light_in,
        mean(&downwards, &at_border).unwrap_or(0.0),
        mean(&|i| all[i][8], &outside).unwrap_or(0.0),
        changes.min(4.0),
        mean(&|i| all[i][13], &inside)?,
        mean(&|i| (i / w) as f32 / h as f32, &inside)?,
        deviation(&|i| all[i][5], &inside),
        mean(&|i| all[i][9], &inside)?,
        deviation(&|i| (i / w) as f32 / h as f32, &at_border),
        (0..w)
            .filter(|x| (0..h).any(|y| at_border(y * w + x)))
            .count() as f32
            / w as f32,
        mean(&|i| all[i][10], &outside).unwrap_or(-5.0),
        mean(&|i| all[i][13], &outside).unwrap_or(0.0),
        deviation(&light, &inside),
        mean(&|i| if light(i) < 0.15 { 1.0 } else { 0.0 }, &outside).unwrap_or(0.0),
        mean(&|i| all[i][9], &|i| i / w * 3 > h * 2).unwrap_or(-5.0),
        mean(&|i| all[i][8], &inside)?,
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: [u32; 2] = [600, 400];

    /// -1 to 1, always the same for the same place.
    fn noise(x: u32, y: u32) -> f32 {
        let mut v = x
            .wrapping_mul(374_761_393)
            .wrapping_add(y.wrapping_mul(668_265_263));
        v = (v ^ (v >> 13)).wrapping_mul(1_274_126_177);
        ((v ^ (v >> 16)) & 0xffff) as f32 / 32768.0 - 1.0
    }

    /// A photo with a color for each place, and some noise.
    fn picture(rough: f32, color: impl Fn(f32, f32) -> [f32; 3]) -> RgbImage {
        RgbImage::from_fn(SIZE[0], SIZE[1], |x, y| {
            let color = color(x as f32 + 0.5, y as f32 + 0.5);
            image::Rgb(color.map(|v| (v + rough * noise(x, y)).clamp(0.0, 255.0) as u8))
        })
    }

    fn at(weights: &[u8], x: usize, y: usize) -> u8 {
        weights[y * SIZE[0] as usize + x]
    }

    const RED: [f32; 3] = [200.0, 50.0, 40.0];
    const BLUE: [f32; 3] = [40.0, 60.0, 200.0];
    const GRAY: [f32; 3] = [120.0, 121.0, 122.0];

    /// A red ring and a blue disc on gray.
    fn things() -> RgbImage {
        picture(6.0, |x, y| {
            let ring = (x - 170.0).hypot(y - 200.0);
            match () {
                _ if (30.0..90.0).contains(&ring) => RED,
                _ if (x - 450.0).hypot(y - 200.0) < 70.0 => BLUE,
                _ => GRAY,
            }
        })
    }

    fn box_around(l: f32, t: f32, r: f32, b: f32) -> Option<[f32; 4]> {
        Some([l / 600.0, t / 400.0, r / 600.0, b / 400.0])
    }

    /// In the ring, in its hole, in the disc, and beside them.
    fn seen(weights: &[u8]) -> [u8; 4] {
        [(110, 200), (170, 200), (450, 200), (310, 200)].map(|(x, y)| at(weights, x, y))
    }

    #[test]
    fn the_border_is_the_cheapest_one() {
        // All possible borders on tiny pictures.
        const W: usize = 4;
        const H: usize = 3;
        for seed in 0..200 {
            let whole = |v: f32| (v * 16.0) as i32 as f32 / 16.0;
            let wish: Vec<f32> = (0..W * H)
                .map(|i| whole(9.0 * noise(i as u32, seed)))
                .collect();
            let cost =
                |i: usize, d: usize| whole(2.0 + 2.0 * noise((i * 8 + d) as u32, seed + 999));
            let price = |selected: &dyn Fn(usize) -> bool| {
                let mut sum = 0.0;
                for (i, wish) in wish.iter().enumerate() {
                    if (*wish > 0.0) != selected(i) {
                        sum += wish.abs();
                    }
                    for (d, [dx, dy]) in NEIGHBORS.iter().enumerate().step_by(2) {
                        let (x, y) = ((i % W) as i32 + dx, (i / W) as i32 + dy);
                        if (0..W as i32).contains(&x) && (0..H as i32).contains(&y) {
                            let other = y as usize * W + x as usize;
                            sum += if selected(i) != selected(other) {
                                cost(i, d)
                            } else {
                                0.0
                            };
                        }
                    }
                }
                sum
            };
            let best = (0..1 << (W * H))
                .map(|all: usize| price(&|i| all >> i & 1 == 1))
                .fold(f32::MAX, f32::min);
            let found = Graph::new(W, H, &wish, cost).solve();
            assert!((price(&|i| found[i]) - best).abs() < 1e-3, "{seed}");
        }
    }

    #[test]
    fn a_box_selects_what_is_in_it() {
        let hint = Hint {
            area: box_around(70.0, 100.0, 270.0, 300.0),
            ..Default::default()
        };
        assert_eq!(seen(&object(&things(), &hint).unwrap()), [255, 0, 0, 0]);
        // Whichever corner it was drawn from.
        let hint = Hint {
            area: box_around(270.0, 300.0, 70.0, 100.0),
            ..Default::default()
        };
        assert_eq!(seen(&object(&things(), &hint).unwrap()), [255, 0, 0, 0]);
    }

    #[test]
    fn points_add_and_take_away_and_nothing_else_is_lost() {
        let photo = things();
        let (ring, disc) = ([110.0 / 600.0, 0.5], [0.75, 0.5]);
        let mut hint = Hint {
            inside: vec![disc],
            radius: 0.01,
            ..Default::default()
        };
        assert_eq!(seen(&object(&photo, &hint).unwrap()), [0, 0, 255, 0]);
        hint.area = box_around(70.0, 100.0, 270.0, 300.0);
        assert_eq!(seen(&object(&photo, &hint).unwrap()), [255, 0, 255, 0]);
        hint.outside = vec![[0.75, 0.55]];
        hint.inside = vec![ring];
        assert_eq!(seen(&object(&photo, &hint).unwrap()), [255, 0, 0, 0]);
        hint.area = box_around(70.0, 100.0, 540.0, 300.0);
        assert_eq!(seen(&object(&photo, &hint).unwrap()), [255, 0, 0, 0]);
    }

    #[test]
    fn the_subject_is_found_without_a_box() {
        let whole = Hint {
            area: Some([0.02, 0.02, 0.98, 0.98]),
            ..Default::default()
        };
        let photo = picture(6.0, |x, y| match () {
            _ if (x - 300.0).hypot(y - 190.0) < 80.0 => RED,
            _ if y > 270.0 => [70.0, 50.0, 30.0],
            _ => GRAY,
        });
        let weights = object(&photo, &whole).unwrap();
        let seen = [(300, 190), (300, 350), (60, 60)].map(|(x, y)| at(&weights, x, y));
        assert_eq!(seen, [255, 0, 0]);
        assert!(object(&picture(4.0, |_, _| GRAY), &whole).is_none());
    }

    #[test]
    fn a_rough_selection_gets_sharp_edges() {
        // A disc with hairs, and a selection of it that is 20 times smaller and has none.
        let is_in = |x: f32, y: f32| {
            let (dx, dy) = (x - 300.0, y - 200.0);
            dx.hypot(dy) < 100.0 || dx.hypot(dy) < 112.0 && dy.atan2(dx).rem_euclid(0.2) < 0.06
        };
        let photo = picture(4.0, |x, y| if is_in(x, y) { RED } else { GRAY });
        let rough: Vec<u8> = (0..30 * 20)
            .map(|i| {
                let (x, y) = ((i % 30) as f32 * 20.0 + 10.0, (i / 30) as f32 * 20.0 + 10.0);
                ((105.0 - (x - 300.0).hypot(y - 200.0)) * 12.0 + 128.0).clamp(0.0, 255.0) as u8
            })
            .collect();
        let weights = refine(&photo, &rough, [30, 20]);
        let mut wrong = 0;
        for (i, weight) in weights.iter().enumerate() {
            let (x, y) = ((i % 600) as f32 + 0.5, (i / 600) as f32 + 0.5);
            wrong += u32::from((*weight > 127) != is_in(x, y));
            let far = (x - 300.0).hypot(y - 200.0);
            if far < 40.0 {
                assert_eq!(*weight, 255);
            } else if far > 180.0 {
                assert_eq!(*weight, 0);
            }
        }
        assert!(wrong < 700, "{wrong} of about 38000 pixels");
        // Without edges in the photo, nothing moves.
        let flat = refine(&picture(0.0, |_, _| GRAY), &rough, [30, 20]);
        let plain = resize(&rough, [30, 20], [600, 400]);
        let most = flat
            .iter()
            .zip(&plain)
            .map(|(a, b)| (f32::from(*a) / 255.0 - b).abs());
        assert!(most.fold(0.0, f32::max) < 0.02);
    }

    /// Hills with trees below `sky`, and a thin wire across it.
    fn landscape(sky: impl Fn(f32) -> [f32; 3]) -> RgbImage {
        picture(3.0, |x, y| {
            let hill = 230.0 + 30.0 * (x / 90.0).sin();
            let leaves = 28.0 * noise((x / 5.0) as u32, (y / 5.0) as u32);
            match () {
                _ if y > hill => [70.0 + leaves, 95.0 + leaves, 45.0 + leaves],
                _ if (y - 100.0).abs() < 1.5 => [30.0, 30.0, 30.0],
                _ => sky(y / hill),
            }
        })
    }

    #[test]
    fn the_sky_is_found_but_not_the_wires_in_front() {
        let blue = |y: f32| [90.0 + 90.0 * y, 140.0 + 60.0 * y, 215.0 + 20.0 * y];
        let bright = |y: f32| [205.0 + 30.0 * y, 212.0 + 26.0 * y, 222.0 + 20.0 * y];
        for photo in [landscape(blue), landscape(bright)] {
            let weights = sky(&photo).unwrap();
            let seen = [(300, 40), (100, 180), (300, 100), (300, 330)];
            assert_eq!(seen.map(|(x, y)| at(&weights, x, y)), [255, 255, 0, 0]);
        }
    }

    #[test]
    fn rooms_have_no_sky() {
        let wall = |c: [f32; 3]| {
            picture(3.0, move |x, y| match () {
                _ if (x - 280.0).abs() < 60.0 && (y - 230.0).abs() < 90.0 => RED,
                _ if y > 300.0 => [80.0, 55.0, 35.0],
                _ => c.map(|v| v * (1.0 - 0.25 * (x / 600.0))),
            })
        };
        for (i, photo) in [
            wall([205.0, 190.0, 170.0]),
            wall([150.0, 140.0, 135.0]),
            picture(3.0, |_, _| [128.0; 3]),
            picture(120.0, |_, _| [128.0; 3]),
            things(),
            picture(0.0, |_, _| [0.0; 3]),
        ]
        .iter()
        .enumerate()
        {
            assert!(sky(photo).is_none(), "{i}");
        }
    }

    #[test]
    fn odd_input_is_no_problem() {
        let odd = [f32::NAN, f32::INFINITY, -3.0, 0.0, 0.5, 1.0, 7.0];
        for (w, h) in [
            (0, 0),
            (1, 1),
            (2, 1),
            (1, 300),
            (300, 1),
            (16, 16),
            (17, 900),
        ] {
            let photo =
                RgbImage::from_fn(w, h, |x, y| image::Rgb([(x * 7) as u8, (y * 5) as u8, 9]));
            let count = (w * h) as usize;
            assert!(sky(&photo).is_none_or(|weights| weights.len() == count));
            for (i, a) in odd.iter().enumerate() {
                let (b, c) = (odd[(i + 3) % 7], odd[(i + 5) % 7]);
                for area in [None, Some([*a, b, c, 0.4]), Some([0.0, 0.0, 1.0, 1.0])] {
                    let (inside, outside) = (vec![[*a, b], [0.5, 0.5]], vec![[c, *a]]);
                    let hint = Hint {
                        area,
                        inside,
                        outside,
                        radius: c,
                    };
                    assert!(object(&photo, &hint).is_none_or(|weights| weights.len() == count));
                    let hint = Hint {
                        area,
                        radius: b,
                        ..Default::default()
                    };
                    assert!(object(&photo, &hint).is_none_or(|weights| weights.len() == count));
                }
            }
            for size in [[0, 0], [1, 1], [3, 2], [500, 1], [u32::MAX, u32::MAX]] {
                assert_eq!(refine(&photo, &[255; 6], size).len(), count);
                let rough = vec![255; (size[0] as usize).min(500) * (size[1] as usize).min(500)];
                let weights = refine(&photo, &rough, size);
                assert_eq!(weights.len(), count);
                assert!(size[0] % 500 > 3 || size[0] == 0 || weights.iter().all(|v| *v == 255));
            }
        }
    }
}

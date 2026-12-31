//! Decides which photo is seen where in a panorama, and hides where one ends and the next begins.
//!
//! Everything works on small copies that are laid over each other already. The seams go around things that are
//! only in one of the photos, and the brightness changes slowly over large areas and quickly for small things
//! (after Burt and Adelson, 1983).

use std::{cmp::Reverse, collections::BinaryHeap};

use half::f16;
use rayon::prelude::*;

/// For places that are in none.
pub const NOBODY: u8 = u8::MAX;

/// A photo where it is in the panorama.
pub struct Layer {
    /// Logarithms to base 2, only where `inside` is more than 0.
    pub light: Vec<[f16; 3]>,
    /// How far it is to the border of the photo. 0 where it doesn't have anything.
    pub inside: Vec<f32>,
}

fn gray(light: [f16; 3]) -> f32 {
    let [r, g, b] = light.map(f16::to_f32);
    0.25 * r + 0.5 * g + 0.25 * b
}

/// The number of the photo for each place.
///
/// Every photo starts from where only it is, or where it is by far the best. From there all of them grow at the
/// same time, and always first to where the photos differ most. So things that are in one of them belong to it
/// completely, and photos meet where they look the same.
pub fn owners(layers: &[Layer], [width, height]: [usize; 2]) -> Vec<u8> {
    /// So much better than the next one that there is no question.
    const SURE: f32 = 4.0;
    /// The difference in stops that is worth as much as being in the middle instead of at the border.
    const MIDDLE: f32 = 0.15;
    let count = width * height;
    let best = |i: usize| {
        let (mut first, mut second, mut who) = (0.0f32, 0.0f32, NOBODY);
        let (mut low, mut high) = (f32::INFINITY, f32::NEG_INFINITY);
        for (n, layer) in layers.iter().enumerate() {
            let inside = layer.inside[i];
            if inside > 0.0 {
                let light = gray(layer.light[i]);
                (low, high) = (low.min(light), high.max(light));
                if inside > first {
                    (first, second, who) = (inside, first, n as u8);
                } else {
                    second = second.max(inside);
                }
            }
        }
        (who, first, if first > second * SURE { who } else { NOBODY }, (high - low).max(0.0))
    };
    let known: Vec<(u8, f32, u8, f32)> = (0..count).into_par_iter().map(best).collect();
    // Single pixels are noise, and edges may be off by a little.
    let differences: Vec<f32> = (0..count)
        .into_par_iter()
        .map(|i| {
            let (x, y) = (i % width, i / width);
            let (mut sum, mut n) = (0.0, 0.0);
            for v in y.saturating_sub(1)..(y + 2).min(height) {
                for u in x.saturating_sub(1)..(x + 2).min(width) {
                    (sum, n) = (sum + known[v * width + u].3, n + 1.0);
                }
            }
            (sum / n).min(4.0)
        })
        .collect();

    let mut owners: Vec<u8> = known.iter().map(|(_, _, sure, _)| *sure).collect();
    let mut open: BinaryHeap<(i32, Reverse<u32>, u8)> = BinaryHeap::new();
    let push = |open: &mut BinaryHeap<_>, owners: &[u8], i: usize, who: u8| {
        let (x, y) = (i % width, i / width);
        let near = [(x > 0, i.wrapping_sub(1)), (x + 1 < width, i + 1), (y > 0, i.wrapping_sub(width)), (y + 1 < height, i + width)];
        for (_, to) in near.into_iter().filter(|(is, _)| *is) {
            let inside = layers[usize::from(who)].inside[to];
            if owners[to] == NOBODY && inside > 0.0 {
                let worth = differences[to] - MIDDLE * (1.0 - inside / known[to].1);
                open.push(((worth * 10_000.0) as i32, Reverse(to as u32), who));
            }
        }
    };
    for i in 0..count {
        if owners[i] != NOBODY {
            push(&mut open, &owners, i, owners[i]);
        }
    }
    while let Some((_, Reverse(at), who)) = open.pop() {
        let i = at as usize;
        if owners[i] == NOBODY {
            owners[i] = who;
            push(&mut open, &owners, i, who);
        }
    }
    // Where nobody grew to.
    owners.iter_mut().zip(&known).filter(|(owner, _)| **owner == NOBODY).for_each(|(owner, known)| *owner = known.0);
    owners
}

/// Values in several sizes, each half as large as the one before.
type Sizes = Vec<([usize; 2], Vec<[f32; 4]>)>;

/// Each place of a copy of half the size is a mix of 4 x 4, by 1, 3, 3, 1.
fn smaller(from: &[[f32; 4]], [width, height]: [usize; 2]) -> ([usize; 2], Vec<[f32; 4]>) {
    let size = [width.div_ceil(2), height.div_ceil(2)];
    const BY: [f32; 4] = [0.125, 0.375, 0.375, 0.125];
    let clamped = |v: usize, d: usize, end: usize| (v * 2 + d).saturating_sub(1).min(end - 1);
    let one = |i: usize| {
        let (x, y) = (i % size[0], i / size[0]);
        let mut sum = [0.0; 4];
        for (dy, a) in BY.iter().enumerate() {
            let row = clamped(y, dy, height) * width;
            for (dx, b) in BY.iter().enumerate() {
                let value = from[row + clamped(x, dx, width)];
                (0..4).for_each(|c| sum[c] += value[c] * a * b);
            }
        }
        sum
    };
    (size, (0..size[0] * size[1]).into_par_iter().map(one).collect())
}

/// What a copy of half the size says about a place in the larger one.
fn larger(from: &[[f32; 4]], size: [usize; 2], x: usize, y: usize) -> [f32; 4] {
    between(from, size, [x as f32 / 2.0 - 0.25, y as f32 / 2.0 - 0.25])
}

/// Between the four values around a place. Goes on past the border.
pub fn between<const N: usize>(from: &[[f32; N]], [width, height]: [usize; 2], [x, y]: [f32; 2]) -> [f32; N] {
    let (x, y) = (x.clamp(0.0, (width - 1) as f32), y.clamp(0.0, (height - 1) as f32));
    let (left, top) = (x as usize, y as usize);
    let (right, bottom) = ((left + 1).min(width - 1), (top + 1).min(height - 1));
    let (a, b) = (x - left as f32, y - top as f32);
    let [p, q, r, s] = [(left, top), (right, top), (left, bottom), (right, bottom)].map(|(x, y)| from[y * width + x]);
    std::array::from_fn(|c| {
        let (above, below) = (p[c] + (q[c] - p[c]) * a, r[c] + (s[c] - r[c]) * a);
        above + (below - above) * b
    })
}

fn sizes(first: Vec<[f32; 4]>, size: [usize; 2], count: usize) -> Sizes {
    let mut all = vec![(size, first)];
    while all.len() < count {
        let (size, last) = &all[all.len() - 1];
        let next = smaller(last, *size);
        all.push(next);
    }
    all
}

/// Goes on with something soft where a layer has nothing. The fourth value says if it has.
fn filled(layer: &Layer, size: [usize; 2], count: usize) -> Vec<[f32; 4]> {
    let first = (0..layer.light.len()).into_par_iter().map(|i| {
        if layer.inside[i] > 0.0 {
            let [r, g, b] = layer.light[i].map(f16::to_f32);
            [r, g, b, 1.0]
        } else {
            [0.0; 4]
        }
    });
    let mut all = sizes(first.collect(), size, count);
    // The smallest knows the average of everything near.
    let last = all.last_mut().expect("there is always one");
    let sum = last.1.iter().fold([0.0; 4], |a, b| std::array::from_fn(|c| a[c] + b[c]));
    let mean = sum.map(|v| v / sum[3].max(1e-9));
    last.1.iter_mut().for_each(|v| *v = std::array::from_fn(|c| v[c] + mean[c] * (1.0 - v[3])));
    while all.len() > 1 {
        let (small, from) = all.pop().expect("there are two");
        let (size, to) = all.last_mut().expect("there are two");
        let width = size[0];
        to.par_iter_mut().enumerate().for_each(|(i, v)| {
            if v[3] < 1.0 {
                let soft = larger(&from, small, i % width, i / width);
                *v = std::array::from_fn(|c| v[c] + soft[c] * (1.0 - v[3]));
            }
        });
    }
    all.pop().expect("one is left").1
}

/// All layers as one without seams, as logarithms.
pub fn blended(layers: &[Layer], owners: &[u8], size: [usize; 2]) -> Vec<[f32; 3]> {
    // Until one step is about an eighth of the panorama.
    let count = (1..9).take_while(|i| size[0].min(size[1]) >> i >= 6).count() + 1;
    let mut sums: Sizes = Vec::new();
    for (n, layer) in layers.iter().enumerate() {
        let mine = |i: usize| f32::from(u8::from(usize::from(owners[i]) == n));
        if !owners.contains(&(n as u8)) {
            continue;
        }
        let shares = sizes((0..owners.len()).into_par_iter().map(|i| [mine(i), 0.0, 0.0, 0.0]).collect(), size, count);
        let lights = sizes(filled(layer, size, count), size, count);
        for level in 0..count {
            let (size, light) = &lights[level];
            if sums.len() == level {
                sums.push((*size, vec![[0.0; 4]; light.len()]));
            }
            let next = lights.get(level + 1);
            sums[level].1.par_iter_mut().enumerate().for_each(|(i, sum)| {
                let share = shares[level].1[i][0];
                if share > 0.0 {
                    // Only what the next smaller one doesn't have.
                    let soft = next.map_or([0.0; 4], |(small, next)| larger(next, *small, i % size[0], i / size[0]));
                    (0..3).for_each(|c| sum[c] += (light[i][c] - soft[c]) * share);
                    sum[3] += share;
                }
            });
        }
    }
    let mut result: Option<([usize; 2], Vec<[f32; 4]>)> = None;
    for (size, mut sum) in sums.into_iter().rev() {
        sum.par_iter_mut().enumerate().for_each(|(i, v)| {
            let by = 1.0 / v[3].max(1e-6);
            let soft = result.as_ref().map_or([0.0; 4], |(small, last)| larger(last, *small, i % size[0], i / size[0]));
            *v = std::array::from_fn(|c| if c < 3 { v[c] * by + soft[c] } else { 0.0 });
        });
        result = Some((size, sum));
    }
    result.map_or_else(Vec::new, |(_, light)| light.into_iter().map(|[r, g, b, _]| [r, g, b]).collect())
}

/// Left, top, right and bottom of the largest part that is `full`, in whole places, the last two not included.
pub fn largest(full: impl Fn(usize, usize) -> bool, [width, height]: [usize; 2]) -> [usize; 4] {
    // For each row: how far up each column is full, and the largest part that stands on this row.
    let mut heights = vec![0usize; width + 1];
    let (mut best, mut most) = ([0; 4], 0);
    for y in 0..height {
        (0..width).for_each(|x| heights[x] = if full(x, y) { heights[x] + 1 } else { 0 });
        let mut open: Vec<usize> = Vec::new();
        for x in 0..=width {
            while let Some(&last) = open.last().filter(|last| heights[**last] >= heights[x]) {
                open.pop();
                let left = open.last().map_or(0, |before| before + 1);
                let area = heights[last] * (x - left);
                if area > most {
                    (best, most) = ([left, y + 1 - heights[last], x, y + 1], area);
                }
            }
            open.push(x);
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: [usize; 2] = [160, 60];

    /// From column `from` to before `to`.
    fn layer(from: usize, to: usize, light: impl Fn(usize, usize) -> f32) -> Layer {
        let places = || (0..SIZE[0] * SIZE[1]).map(|i| (i % SIZE[0], i / SIZE[0]));
        let inside = |(x, y): (usize, usize)| {
            if (from..to).contains(&x) { (x + 1 - from).min(to - x).min(y + 1).min(SIZE[1] - y) as f32 } else { 0.0 }
        };
        Layer {
            light: places().map(|(x, y)| [f16::from_f32(if (from..to).contains(&x) { light(x, y) } else { 99.0 }); 3]).collect(),
            inside: places().map(inside).collect(),
        }
    }

    #[test]
    fn seams_go_around_people() {
        // Somebody stands in the middle of the overlap, but only in one of them.
        let is_person = |x: usize, y: usize| (70..86).contains(&x) && (15..60).contains(&y);
        for person in [0, 1] {
            let light = |n: usize| move |x: usize, y: usize| if n == person && is_person(x, y) { -5.0 } else { -2.0 };
            let layers = [layer(0, 100, light(0)), layer(60, 160, light(1))];
            let owners = owners(&layers, SIZE);
            let all = || (0..owners.len()).filter(|i| is_person(i % SIZE[0], i / SIZE[0]));
            let first = owners[30 * SIZE[0] + 78];
            assert!(all().all(|i| owners[i] == first), "a part of somebody");
            assert_eq!((owners[30 * SIZE[0] + 20], owners[30 * SIZE[0] + 140]), (0, 1));
        }
        // Without anybody it is in the middle.
        let layers = [layer(0, 100, |_, _| -2.0), layer(60, 160, |_, _| -2.0)];
        let owners = owners(&layers, SIZE);
        let ends = (0..SIZE[0]).filter(|x| owners[30 * SIZE[0] + x] == 0).max().unwrap();
        assert!((76..84).contains(&ends), "{ends}");
    }

    #[test]
    fn nobody_sees_the_seam() {
        // One is a bit brighter, and both have stripes.
        let stripes = |x: usize| if x % 8 < 4 { 0.5 } else { 0.0 };
        let layers = [layer(0, 100, |x, _| -2.0 + stripes(x)), layer(60, 150, |x, _| -1.7 + stripes(x))];
        let owners = owners(&layers, SIZE);
        assert_eq!(owners[30 * SIZE[0] + 155], NOBODY);
        let all = blended(&layers, &owners, SIZE);
        let row: Vec<f32> = (0..150).map(|x| all[30 * SIZE[0] + x][1] - stripes(x)).collect();
        for x in 5..145 {
            assert!((row[x] - row[x - 1]).abs() < 0.04, "{x}: {row:?}");
        }
        assert!(row[3] < -1.9 && row[145] > -1.8, "{row:?}");
    }

    #[test]
    fn the_largest_part_is_found() {
        let holes = [(3, 0), (0, 5), (9, 6)];
        let full = |x: usize, y: usize| !holes.contains(&(x, y));
        let part @ [left, top, right, bottom] = largest(full, [10, 7]);
        assert!((left..right).all(|x| (top..bottom).all(|y| full(x, y))), "{part:?}");
        assert_eq!((right - left) * (bottom - top), 48, "{part:?}");
        assert_eq!(largest(|_, _| true, [10, 7]), [0, 0, 10, 7]);
        assert_eq!(largest(|_, _| false, [10, 7]), [0; 4]);
    }
}

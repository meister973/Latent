//! Finds the same things in two photos: corners, and what is around them (after Brown, Szeliski and Winder, 2005).
//! It only knows brightness, as logarithms, so another exposure makes no difference.

use rayon::prelude::*;

/// Both sides of what is remembered around a corner.
const SIDE: usize = 8;
/// Pixels between two of these values.
const APART: f32 = 5.0;
/// Corners in each part of a photo, so that they are everywhere.
const PARTS: [usize; 2] = [24, 16];
const EACH: usize = 4;
/// Further from the border than this, so there is something all around.
const RIM: usize = 26;

pub struct Corner {
    pub at: [f32; 2],
    /// Without its brightness and contrast. First as it is in the photo, which is surest. Then turned so that it gets
    /// brighter to the right, for photos that are turned against each other: those that look up are.
    around: [[f32; SIDE * SIDE]; 2],
}

/// The brightness of a photo. NaN where there is nothing.
pub struct Light {
    pub size: [usize; 2],
    pub values: Vec<f32>,
}

impl Light {
    fn at(&self, x: usize, y: usize) -> f32 {
        self.values[y * self.size[0] + x]
    }

    fn between(&self, [x, y]: [f32; 2]) -> f32 {
        let [width, height] = self.size;
        if !(x >= 0.0 && y >= 0.0 && x < (width - 1) as f32 && y < (height - 1) as f32) {
            return f32::NAN;
        }
        let (left, top) = (x as usize, y as usize);
        let (a, b) = (x - left as f32, y - top as f32);
        let row = |y: usize| self.at(left, y) + (self.at(left + 1, y) - self.at(left, y)) * a;
        row(top) + (row(top + 1) - row(top)) * b
    }

    /// Half as large.
    pub fn half(&self) -> Self {
        let size = self.size.map(|side| side / 2);
        let one = |i: usize| {
            let (x, y) = (i % size[0] * 2, i / size[0] * 2);
            (self.at(x, y) + self.at(x + 1, y) + self.at(x, y + 1) + self.at(x + 1, y + 1)) / 4.0
        };
        Self { size, values: (0..size[0] * size[1]).into_par_iter().map(one).collect() }
    }

    /// Each value with its neighbors by 1, 4, 6, 4, 1 in both directions.
    fn soft(&self) -> Self {
        let [width, height] = self.size;
        let pass = |from: &[f32], step: usize| -> Vec<f32> {
            let one = |i: usize| {
                let (at, end) = if step == 1 { (i % width, width) } else { (i / width, height) };
                if at < 2 || at + 2 >= end {
                    return from[i];
                }
                (from[i - 2 * step] + from[i + 2 * step] + 4.0 * (from[i - step] + from[i + step]) + 6.0 * from[i]) / 16.0
            };
            (0..from.len()).into_par_iter().map(one).collect()
        };
        Self { size: self.size, values: pass(&pass(&self.values, 1), width) }
    }

    /// Those that are easiest to find again, from all of the photo.
    pub fn corners(&self) -> Vec<Corner> {
        let [width, height] = self.size;
        if width < RIM * 3 || height < RIM * 3 {
            return Vec::new();
        }
        let soft = self.soft();
        // How much the brightness changes, along and across.
        let slopes = |i: usize| {
            let (x, y) = (i % width, i / width);
            if x == 0 || y == 0 || x + 1 >= width || y + 1 >= height {
                return [0.0; 3];
            }
            let dx = (soft.at(x + 1, y) - soft.at(x - 1, y)) / 2.0;
            let dy = (soft.at(x, y + 1) - soft.at(x, y - 1)) / 2.0;
            [dx * dx, dx * dy, dy * dy]
        };
        let slopes: Vec<[f32; 3]> = (0..width * height).into_par_iter().map(slopes).collect();
        let sums: [Light; 3] = std::array::from_fn(|c| {
            Light { size: self.size, values: slopes.par_iter().map(|v| v[c]).collect() }.soft().soft()
        });
        // Large only where it changes in every direction.
        let strength = |i: usize| {
            let [a, b, c] = [0, 1, 2].map(|c| sums[c].values[i]);
            let strength = (a * c - b * b) / (a + c + 1e-6);
            if strength.is_finite() { strength } else { 0.0 }
        };
        let strength = Light { size: self.size, values: (0..width * height).into_par_iter().map(strength).collect() };

        let part = |i: usize| {
            let [column, row] = [i % PARTS[0], i / PARTS[0]];
            let ends = |i: usize, parts: usize, side: usize| {
                let inside = side - 2 * RIM;
                RIM + inside * i / parts..RIM + inside * (i + 1) / parts
            };
            let mut found: Vec<(f32, usize, usize)> = Vec::new();
            for y in ends(row, PARTS[1], height) {
                for x in ends(column, PARTS[0], width) {
                    let here = strength.at(x, y);
                    // Less is noise.
                    let is_most = || (y - 1..=y + 1).all(|v| (x - 1..=x + 1).all(|u| (u, v) == (x, y) || strength.at(u, v) < here));
                    if here > 2e-5 && is_most() {
                        found.push((here, x, y));
                    }
                }
            }
            found.sort_by(|a, b| b.0.total_cmp(&a.0));
            found.truncate(EACH);
            found
        };
        let places: Vec<(f32, usize, usize)> = (0..PARTS[0] * PARTS[1]).into_par_iter().flat_map_iter(part).collect();
        let rough = soft.half().half();
        let corner = |&(here, x, y): &(f32, usize, usize)| {
            // Where the top of the hill is, between the pixels.
            let top = |before: f32, after: f32| {
                let bend = before - 2.0 * here + after;
                if bend < 0.0 { ((before - after) / (2.0 * bend)).clamp(-0.5, 0.5) } else { 0.0 }
            };
            let at = [
                x as f32 + top(strength.at(x - 1, y), strength.at(x + 1, y)),
                y as f32 + top(strength.at(x, y - 1), strength.at(x, y + 1)),
            ];
            let middle = at.map(|v| (v + 0.5) / 4.0 - 0.5);
            let across = rough.between([middle[0] + 1.0, middle[1]]) - rough.between([middle[0] - 1.0, middle[1]]);
            let down = rough.between([middle[0], middle[1] + 1.0]) - rough.between([middle[0], middle[1] - 1.0]);
            let around = |(sin, cos): (f32, f32)| {
                let mut around: [f32; SIDE * SIDE] = std::array::from_fn(|i| {
                    let [x, y] = [i % SIDE, i / SIDE].map(|v| (v as f32 - (SIDE - 1) as f32 / 2.0) * APART / 4.0);
                    rough.between([middle[0] + x * cos - y * sin, middle[1] + x * sin + y * cos])
                });
                let count = around.len() as f32;
                let mean = around.iter().sum::<f32>() / count;
                let spread = (around.iter().map(|v| (v - mean).powi(2)).sum::<f32>() / count).sqrt();
                // Also not if a part of it is missing.
                (spread > 0.02).then(|| {
                    around.iter_mut().for_each(|v| *v = (*v - mean) / spread);
                    around
                })
            };
            Some(Corner { at, around: [around((0.0, 1.0))?, around(down.atan2(across).sin_cos())?] })
        };
        places.par_iter().filter_map(corner).collect()
    }
}

/// Which corners of `a` and `b` are the same. A few are wrong.
pub fn same(a: &[Corner], b: &[Corner]) -> Vec<[usize; 2]> {
    let mut all: Vec<[usize; 2]> = (0..2).flat_map(|way| same_by(a, b, way)).collect();
    all.sort_unstable();
    all.dedup();
    all
}

fn same_by(a: &[Corner], b: &[Corner], way: usize) -> Vec<[usize; 2]> {
    /// The next best has to be this much worse.
    const CLEAR: f32 = 0.6;
    let best = |of: &Corner, among: &[Corner]| -> Option<(usize, bool)> {
        let (mut first, mut second, mut at) = (f32::INFINITY, f32::INFINITY, None);
        for (i, other) in among.iter().enumerate() {
            let parts = of.around[way].as_chunks::<8>().0.iter().zip(other.around[way].as_chunks::<8>().0);
            let mut sums = [0.0f32; 8];
            for (p, q) in parts {
                (0..8).for_each(|i| sums[i] += (p[i] - q[i]) * (p[i] - q[i]));
            }
            let apart: f32 = sums.iter().sum();
            if apart < first {
                (first, second, at) = (apart, first, Some(i));
            } else if apart < second {
                second = apart;
            }
        }
        Some((at?, first < second * CLEAR && first < 0.5 * (SIDE * SIDE) as f32))
    };
    let there: Vec<Option<(usize, bool)>> = b.par_iter().map(|corner| best(corner, a)).collect();
    let one = |(i, corner): (usize, &Corner)| {
        let (j, is_clear) = best(corner, b)?;
        (is_clear && there[j].is_some_and(|(back, _)| back == i)).then_some([i, j])
    };
    a.par_iter().enumerate().filter_map(one).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn photo(at: impl Fn([f32; 2]) -> [f32; 2], brighter: f32) -> Light {
        let size = [420, 300];
        let one = |i: usize| {
            let [x, y] = at([(i % size[0]) as f32, (i / size[0]) as f32]);
            let mut sum = 0.0;
            // Stones of different brightness, with soft edges.
            for (dx, dy) in [(0.0, 0.0), (0.5, 0.0), (0.0, 0.5), (0.5, 0.5)] {
                let stone = |x: f32, y: f32, side: f32| {
                    let v = ((x / side).floor() * 12.99 + (y / side * 1.3).floor() * 78.2).sin() * 43758.5;
                    v - v.floor()
                };
                sum += stone(x + dx, y + dy, 23.0) + 0.5 * stone(x + dx + 7.0, y + dy + 3.0, 11.0);
            }
            sum / 4.0 + brighter
        };
        Light { size, values: (0..size[0] * size[1]).map(one).collect() }
    }

    #[test]
    fn the_same_things_are_found() {
        // Moved by some of its width and turned, by degrees.
        for (degrees, aside) in [(4.0f32, 190.0), (25.0, 120.0), (-90.0, 60.0)] {
            let (sin, cos) = degrees.to_radians().sin_cos();
            let there = |[x, y]: [f32; 2]| {
                let (u, v) = (x - 210.0, y - 150.0);
                [u * cos - v * sin + 210.0 + aside, u * sin + v * cos + 150.0]
            };
            let (a, b) = (photo(|at| at, 0.0).corners(), photo(there, 1.5).corners());
            assert!(a.len() > 250 && b.len() > 250, "{} {}", a.len(), b.len());
            let same = same(&a, &b);
            let right = same.iter().filter(|[i, j]| {
                let [x, y] = there(b[*j].at);
                (x - a[*i].at[0]).hypot(y - a[*i].at[1]) < 1.0
            });
            let right = right.count();
            eprintln!("{degrees}: {right} of {}", same.len());
            assert!(right > 25 && right * 10 > same.len() * 7, "{degrees}: {right} of {}", same.len());
        }
    }

    #[test]
    fn nothing_has_no_corners() {
        let empty = |value: f32| Light { size: [200, 200], values: vec![value; 40_000] };
        assert!(empty(0.5).corners().is_empty() && empty(f32::NAN).corners().is_empty());
        assert!(Light { size: [10, 10], values: vec![0.0; 100] }.corners().is_empty());
        assert!(same(&[], &[]).is_empty());
    }
}

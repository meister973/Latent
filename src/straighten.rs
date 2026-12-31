//! Finds the small rotation that makes a photo level, from its straight lines.
//!
//! Edges are followed from column to column (and row to row) with sub-pixel positions and cut into
//! straight pieces. Then each possible tilt collects votes. Level lines have to be tilted by just
//! that much. Upright lines may also lean towards each other, as they do when the camera looks up
//! or down: then they all point at one place, and the tilt is where that place lies.
//! A wrong rotation is worse than none, so most of the work is to notice weak evidence.

use std::path::Path;

use anyhow::Result;

use crate::{
    crop::Crop,
    edits::Edits,
    gpu::{Gpu, GpuImage},
    raw::{self, Negative, RawFile},
};

/// The longer side of the picture to look at. Larger ones aren't more exact.
pub const EDGE: u32 = 1200;
/// Photos are seldom tilted more than this by accident.
const MAX_TILT: f32 = 10.0;
/// Lines are followed up to this slope. More than the tangent of `MAX_TILT`, because of
/// perspective.
const MAX_SLOPE: f32 = 0.32;
/// Shorter pieces say too little. As a share of the longer side, like all lengths below.
const MIN_LENGTH: f32 = 0.035;
/// How sure it has to be, from 0 to 1.
const ENOUGH: f32 = 0.5;

/// Brightness only, encoded like for a screen.
pub struct Gray {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u8>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Level {
    /// What to turn the photo by, in degrees clockwise, as in `Crop::angle`.
    pub angle: f32,
    /// 0 to 1.
    pub sure: f32,
    /// How fast upright lines converge after that: 1 / the way to where they meet, in units of the
    /// longer side. Positive if that is above the photo. 0 if it isn't clear.
    pub lean: f32,
    /// Like `sure`, but for making upright lines parallel. Leveling alone is wrong more often the
    /// more they converge, this isn't.
    pub sure_upright: f32,
}

impl Level {
    /// The angle, if the photo says clearly enough what is level.
    pub fn answer(&self) -> Option<f32> {
        (self.sure >= ENOUGH).then_some(self.angle)
    }

    /// The angle and `lean`, if at least the angle is clear enough.
    pub fn upright(&self) -> Option<(f32, f32)> {
        let lean = if self.sure_upright >= ENOUGH { self.lean } else { 0.0 };
        (self.sure.max(self.sure_upright) >= ENOUGH).then_some((self.angle, lean))
    }
}

/// A straight piece of an edge.
#[derive(Clone, Copy, Debug)]
pub struct Line {
    pub upright: bool,
    /// The middle, from the middle of the photo.
    pub at: [f32; 2],
    pub length: f32,
    /// Tangent of the angle it is turned by, clockwise, from level or upright.
    pub tilt: f32,
    pub weight: f32,
}

impl From<&image::RgbImage> for Gray {
    fn from(image: &image::RgbImage) -> Self {
        let gray = |p: &image::Rgb<u8>| {
            let [r, g, b] = p.0.map(u32::from);
            ((r + 2 * g + b) / 4) as u8
        };
        Self {
            width: image.width() as usize,
            height: image.height() as usize,
            pixels: image.pixels().map(gray).collect(),
        }
    }
}

impl Gray {
    /// Both directions are the same work on a picture with its rows and columns swapped.
    /// Also smooths it a little.
    fn prepared(&self, swap: bool) -> (usize, usize, Vec<f32>) {
        let (w, h) = (self.width, self.height);
        let (across, down) = if swap { (h, w) } else { (w, h) };
        let mut out = vec![0.0; across * down];
        // Blocks, because walking down columns of the whole picture is slow.
        const BLOCK: usize = 32;
        for top in (0..down).step_by(BLOCK) {
            for left in (0..across).step_by(BLOCK) {
                for y in top..(top + BLOCK).min(down) {
                    for x in left..(left + BLOCK).min(across) {
                        let from = if swap { x * w + y } else { y * w + x };
                        out[y * across + x] = self.pixels[from] as f32;
                    }
                }
            }
        }
        for row in out.chunks_exact_mut(across) {
            let mut before = row[0];
            for x in 0..across {
                let now = row[x];
                let after = row[(x + 1).min(across - 1)];
                row[x] = (before + 2.0 * now + after) / 4.0;
                before = now;
            }
        }
        (across, down, out)
    }
}

/// The straight pieces of all edges that run roughly from left to right in `gray`, or from top to
/// bottom.
fn lines(gray: &Gray, upright: bool) -> Vec<Line> {
    let (w, h, pixels) = gray.prepared(upright);
    let long = w.max(h) as f32;
    // Pictures have borders of their own: frames, and black corners where the lens was corrected.
    let margin = (long * 0.012) as usize + 3;
    if w < 4 * margin || h < 4 * margin {
        return Vec::new();
    }
    // Change from the rows above to those below.
    let mut slopes = vec![0.0f32; w * h];
    for y in 2..h - 2 {
        let row = |y: usize| &pixels[y * w..(y + 1) * w];
        let (a, b, c, d) = (row(y - 2), row(y - 1), row(y + 1), row(y + 2));
        for (x, out) in slopes[y * w..(y + 1) * w].iter_mut().enumerate() {
            *out = (d[x] - a[x]) + 2.0 * (c[x] - b[x]);
        }
    }
    let mut sizes: Vec<f32> = slopes.iter().step_by(7).map(|v| v.abs()).collect();
    let middle = sizes.len() / 2;
    let typical = *sizes.select_nth_unstable_by(middle, f32::total_cmp).1;
    let least = (typical * 2.5).clamp(5.0, 40.0);

    /// An edge on its way through the columns.
    struct Trace {
        points: Vec<[f32; 2]>,
        rising: bool,
    }
    let mut open: Vec<Trace> = Vec::new();
    let mut lines = Vec::new();
    let shortest = MIN_LENGTH * long;
    let mut finish = |trace: Trace| {
        if trace.points.len() as f32 >= shortest * 0.8 {
            split(&trace.points, shortest, &mut |points, fit| {
                let [slope, x, y, spread] = fit;
                let length = (points[points.len() - 1][0] - points[0][0]) / long;
                let n = points.len() as f32;
                // How far off the slope can be, with neighboring points not being independent.
                let doubt = spread * (12.0 * 4.0 / n).sqrt() / (length * long);
                let [x, y] = [x - w as f32 / 2.0, y - h as f32 / 2.0].map(|v| v / long);
                lines.push(Line {
                    upright,
                    at: if upright { [y, x] } else { [x, y] },
                    length,
                    tilt: if upright { -slope } else { slope },
                    weight: length.min(0.5).powf(1.5) / (1.0 + (doubt / 0.005).powi(2)),
                });
            });
        }
    };
    let mut found: Vec<(f32, bool)> = Vec::new();
    // Column by column would be slow, so all edges in a block of columns are collected first.
    const BLOCK: usize = 32;
    let mut columns: Vec<Vec<(f32, bool)>> = vec![Vec::new(); BLOCK];
    for left in (margin..w - margin).step_by(BLOCK) {
        let right = (left + BLOCK).min(w - margin);
        columns.iter_mut().for_each(Vec::clear);
        for y in margin..h - margin {
            let (above, rest) = slopes[(y - 1) * w..(y + 2) * w].split_at(w);
            let (here, below) = rest.split_at(w);
            for x in left..right {
                let v = here[x].abs();
                if v < least {
                    continue;
                }
                let sign = here[x].signum();
                let (a, b) = (above[x] * sign, below[x] * sign);
                if v <= a || v < b {
                    continue;
                }
                let across = pixels[y * w + x + 2] - pixels[y * w + x - 2]
                    + 2.0 * (pixels[y * w + x + 1] - pixels[y * w + x - 1]);
                if across.abs() > MAX_SLOPE * 1.5 * v {
                    continue;
                }
                let bend = a + b - 2.0 * v;
                let part = if bend < 0.0 {
                    (a - b) / (2.0 * bend)
                } else {
                    0.0
                };
                columns[x - left].push((y as f32 + part, sign > 0.0));
            }
        }
        for x in left..right {
            std::mem::swap(&mut found, &mut columns[x - left]);
            let x = x as f32;
            let mut next = Vec::with_capacity(open.len());
            // Both are sorted from top to bottom, or nearly.
            let mut start = 0;
            let mut taken = vec![false; found.len()];
            for mut trace in open.drain(..) {
                let last = trace.points[trace.points.len() - 1];
                while start < found.len() && found[start].0 < last[1] - 4.0 {
                    start += 1;
                }
                let best = (start..found.len())
                    .take_while(|&i| found[i].0 < last[1] + 2.0)
                    .filter(|&i| !taken[i] && found[i].1 == trace.rising)
                    .map(|i| (i, (found[i].0 - last[1]).abs()))
                    .filter(|(_, d)| *d < 1.0)
                    .min_by(|a, b| a.1.total_cmp(&b.1));
                if let Some((i, _)) = best {
                    taken[i] = true;
                    trace.points.push([x, found[i].0]);
                    next.push(trace);
                } else if x - last[0] <= 2.0 {
                    next.push(trace);
                } else {
                    finish(trace);
                }
            }
            for (&(y, rising), _) in found.iter().zip(&taken).filter(|(_, taken)| !**taken) {
                next.push(Trace {
                    points: vec![[x, y]],
                    rising,
                });
            }
            next.sort_unstable_by(|a, b| {
                a.points[a.points.len() - 1][1].total_cmp(&b.points[b.points.len() - 1][1])
            });
            open = next;
        }
    }
    open.into_iter().for_each(finish);
    lines
}

/// Slope, middle, and the average distance from the straight line through `points`.
fn fit(points: &[[f32; 2]]) -> [f32; 4] {
    let n = points.len() as f32;
    let mean = |i: usize| points.iter().map(|p| p[i]).sum::<f32>() / n;
    let (x, y) = (mean(0), mean(1));
    let (mut xx, mut xy, mut yy) = (0.0, 0.0, 0.0);
    for p in points {
        let (dx, dy) = (p[0] - x, p[1] - y);
        xx += dx * dx;
        xy += dx * dy;
        yy += dy * dy;
    }
    let slope = xy / xx.max(1e-6);
    [slope, x, y, ((yy - slope * xy).max(0.0) / n).sqrt()]
}

/// Cut an edge where it bends, until all pieces are straight.
fn split(points: &[[f32; 2]], shortest: f32, each: &mut impl FnMut(&[[f32; 2]], [f32; 4])) {
    let n = points.len();
    if n < 8 || points[n - 1][0] - points[0][0] < shortest {
        return;
    }
    let line = fit(points);
    let [slope, x, y, _] = line;
    // Averages of a few points, so that noise doesn't count as a bend.
    let group = (n / 12).clamp(3, 12);
    let bend = points.chunks_exact(group).fold(0.0f32, |most, p| {
        let off: f32 = p.iter().map(|p| p[1] - y - slope * (p[0] - x)).sum();
        most.max((off / group as f32).abs())
    });
    if bend < 0.6 {
        if slope.abs() <= MAX_SLOPE {
            each(points, line);
        }
        return;
    }
    // The point that is furthest from the line between both ends.
    let (a, b) = (points[0], points[n - 1]);
    let slope = (b[1] - a[1]) / (b[0] - a[0]);
    let off = |p: &[f32; 2]| (p[1] - a[1] - slope * (p[0] - a[0])).abs();
    let furthest = (1..n - 1).max_by(|&i, &j| off(&points[i]).total_cmp(&off(&points[j])));
    let at = furthest.unwrap_or(n / 2).clamp(4, n - 4);
    split(&points[..at], shortest, each);
    split(&points[at..], shortest, each);
}

/// What a tilt has going for it.
#[derive(Clone, Copy, Debug, Default)]
pub struct Votes {
    /// Tangent of the tilt.
    pub tilt: f32,
    /// How fast upright lines converge: 0 if they are parallel.
    pub lean: f32,
    pub upright: f32,
    pub level: f32,
}

impl Votes {
    fn total(&self) -> f32 {
        (self.upright + self.level) * (1.0 - 0.3 * self.lean.abs())
    }
}

/// 1 for a line that agrees, falling to 0 at `reach`.
fn agrees(off: f32, reach: f32) -> f32 {
    let far = (off / reach).powi(2);
    if far < 1.0 { (1.0 - far).powi(2) } else { 0.0 }
}

fn vote(lines: &[Line], tilt: f32, lean: f32, reach: f32) -> Votes {
    let mut votes = Votes {
        tilt,
        lean,
        ..Default::default()
    };
    for line in lines {
        if line.upright {
            // From here to where all upright lines meet.
            let expected = (tilt - lean * line.at[0]) / (1.0 + lean * line.at[1]);
            votes.upright += line.weight * agrees(line.tilt - expected, reach);
        } else {
            votes.level += line.weight * agrees(line.tilt - tilt, reach);
        }
    }
    votes
}

/// Everything the decision is made from. For tuning.
#[derive(Clone, Copy, Debug, Default)]
pub struct Evidence {
    pub best: Votes,
    /// Its `lean`, but more exact. The formula for [`Level::sure`] was fitted to the rough one.
    pub lean: f32,
    /// The most votes for a clearly different tilt.
    pub rival: f32,
    /// The most votes of level lines if they may converge, as on a wall seen from the side.
    pub receding: f32,
    /// The weight of all lines.
    pub all: f32,
}

pub fn evidence(lines: &[Line]) -> Evidence {
    const REACH: f32 = 0.011; // 0.6 degrees
    const STEP: f32 = 0.0025;
    let steps = (MAX_TILT.to_radians().tan() / STEP) as i32;
    let mut lines = lines.to_vec();
    lines.sort_unstable_by(|a, b| b.weight.total_cmp(&a.weight));
    lines.truncate(200);
    let best_at = |tilt: f32| {
        (-16..=16)
            .map(|lean| vote(&lines, tilt, lean as f32 * 0.05, REACH))
            .max_by(|a, b| a.total().total_cmp(&b.total()))
            .unwrap_or_default()
    };
    let tilts: Vec<Votes> = (-steps..=steps).map(|i| best_at(i as f32 * STEP)).collect();
    let most = |a: &&Votes, b: &&Votes| a.total().total_cmp(&b.total());
    let Some(&rough) = tilts.iter().max_by(most) else {
        return Evidence::default();
    };
    let rival = tilts
        .iter()
        .filter(|v| (v.tilt - rough.tilt).abs() > 0.016)
        .map(Votes::total)
        .fold(0.0, f32::max);
    let level: Vec<&Line> = lines.iter().filter(|l| !l.upright).collect();
    let mut receding = 0.0f32;
    for tilt in (-steps / 2..=steps / 2).map(|i| i as f32 * 2.0 * STEP) {
        for fan in (-10..=10).map(|i| i as f32 * 0.1) {
            let off = |l: &Line| l.tilt - tilt - fan * l.at[1];
            let votes = level.iter().map(|l| l.weight * agrees(off(l), REACH));
            receding = receding.max(votes.sum());
        }
    }
    // Then exactly, listening only to lines that nearly agree.
    let mut best = rough;
    for (reach, step, lean_step) in [(0.009, 0.001, 0.02), (0.007, 0.0003, 0.006)] {
        let from = best;
        let near = (-4..=4).flat_map(|i| (-4..=4).map(move |j| (i as f32, j as f32)));
        best = near
            .map(|(i, j)| {
                let (tilt, lean) = (from.tilt + i * step, from.lean + j * lean_step);
                vote(&lines, tilt, lean, reach)
            })
            .max_by(|a, b| a.total().total_cmp(&b.total()))
            .unwrap_or(from);
    }
    Evidence {
        best: Votes {
            tilt: best.tilt,
            ..rough
        },
        lean: best.lean,
        rival,
        receding,
        all: lines.iter().map(|l| l.weight).sum(),
    }
}

impl Evidence {
    /// The formula was fitted by eye to about 350 photos, see SPEC.md.
    pub fn level(&self, lines: &[Line]) -> Level {
        let votes = self.best;
        // One edge can be anything, like a table seen at an angle. Several in different places
        // that agree are hardly chance.
        let spread = |upright: bool| {
            let (mut sum, mut mean, mut square) = (1e-6, 0.0, 0.0);
            for line in lines.iter().filter(|l| l.upright == upright) {
                let lean = if upright {
                    votes.lean * line.at[0]
                } else {
                    0.0
                };
                let weight = line.weight * agrees(line.tilt - votes.tilt + lean, 0.011);
                let at = line.at[if upright { 0 } else { 1 }];
                sum += weight;
                mean += weight * at;
                square += weight * at * at;
            }
            let variance = square / sum - (mean / sum).powi(2);
            variance.max(0.0).sqrt()
        };
        let share_of = |upright: bool| 0.6 + 0.4 * (spread(upright) / 0.06).min(1.0);
        let upright = votes.upright * share_of(true);
        let receding = (1.3 * votes.level / self.receding.max(1e-6)).min(1.0);
        let level = votes.level * share_of(false) * receding.powi(3);
        // Upright and level lines that agree on the same tilt count extra.
        let both = votes.upright.min(votes.level);
        let angle = -votes.tilt.atan().to_degrees();
        // Things that lie on a table are rarely level, even if their edges agree.
        let most = if votes.upright > 0.05 { 7.0 } else { 4.0 };
        let likely = 1.0 / (1.0 + (angle / most).powi(2));
        let amount = (upright + level + both) * likely;
        let distinct = (0.85 - self.rival / (votes.total() + both).max(1e-6)).max(0.0);
        let share = (votes.upright + votes.level) / self.all.max(1e-6);
        let evidence = amount * distinct * share;
        let sure = |evidence: f32| evidence / (evidence + 0.04);
        Level {
            angle,
            sure: sure(evidence * (1.0 - 2.0 * votes.lean.abs()).max(0.0)),
            sure_upright: sure(evidence),
            // Lines close to each other say little about where they meet.
            lean: if votes.upright > 0.05 && spread(true) > 0.08 { self.lean } else { 0.0 },
        }
    }
}

/// For a photo that is on the graphics card. `turns` are the quarter turns from its crop.
/// Lenses bend lines a little. If nothing is known about this one, [`of_file`] is more exact.
fn of_image(gpu: &Gpu, image: &GpuImage, turns: u8) -> Result<Level> {
    // Without the user's edits, so that the answer doesn't depend on them.
    let edits = Edits {
        sharpness: 0.0,
        crop: Crop {
            turns,
            ..Default::default()
        },
        ..Default::default()
    };
    Ok(find(&Gray::from(&gpu.render_small(image, &edits, EDGE)?)))
}

/// For a file. Also returns its upright size, or one with nearly that shape.
/// Uses the camera's preview if it is large enough: that is fast, and cameras correct the lens in
/// it. Bent lines were off by up to a degree.
pub fn of_file(gpu: &Gpu, path: &Path, turns: u8) -> Result<(Level, [f32; 2])> {
    let picture = match raw::open_picture(path) {
        Some(picture) => picture?,
        None => {
            let file = RawFile::open(path)?;
            match file.preview() {
                Some(preview) if preview.width().max(preview.height()) >= EDGE => preview,
                _ => {
                    let mut image = gpu.upload_raw(&Negative::new(file.decode()?)?)?;
                    image.lenses = file.lenses().into();
                    return Ok((of_image(gpu, &image, turns)?, image.size()));
                }
            }
        }
    };
    let size = [picture.width() as f32, picture.height() as f32];
    let small = if picture.width().max(picture.height()) > EDGE {
        picture.thumbnail(EDGE, EDGE)
    } else {
        picture
    };
    let upright = match turns % 4 {
        0 => small,
        1 => small.rotate90(),
        2 => small.rotate180(),
        _ => small.rotate270(),
    };
    Ok((find(&Gray::from(&upright.into_rgb8())), size))
}

/// How to turn `gray` to make it level.
pub fn find(gray: &Gray) -> Level {
    let lines = find_lines(gray);
    evidence(&lines).level(&lines)
}

pub fn find_lines(gray: &Gray) -> Vec<Line> {
    let (mut level, upright) = rayon::join(|| lines(gray, false), || lines(gray, true));
    level.extend(upright);
    level
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: [usize; 2] = [900, 600];

    /// A picture of brightness 0 to 1 at each place, in pixels from the middle, seen after turning
    /// it clockwise by `tilt` degrees. With soft edges and a little noise.
    fn picture(tilt: f32, scene: impl Fn(f32, f32) -> f32) -> Gray {
        let (sin, cos) = tilt.to_radians().sin_cos();
        let mut seed = 1u32;
        let mut pixels = Vec::new();
        for i in 0..SIZE[0] * SIZE[1] {
            let mut sum = 0.0;
            for part in 0..16 {
                let x = (i % SIZE[0]) as f32 + (part % 4) as f32 / 4.0 - SIZE[0] as f32 / 2.0;
                let y = (i / SIZE[0]) as f32 + (part / 4) as f32 / 4.0 - SIZE[1] as f32 / 2.0;
                sum += scene(x * cos + y * sin, y * cos - x * sin) / 16.0;
            }
            pixels.push((sum * 200.0 + 20.0 + random(&mut seed) * 6.0) as u8);
        }
        Gray {
            width: SIZE[0],
            height: SIZE[1],
            pixels,
        }
    }

    /// 0 to 1.
    fn random(seed: &mut u32) -> f32 {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 17;
        *seed ^= *seed << 5;
        *seed as f32 / u32::MAX as f32
    }

    fn assert_undoes(tilt: f32, scene: impl Fn(f32, f32) -> f32) {
        let level = find(&picture(tilt, scene));
        let close = level
            .answer()
            .is_some_and(|angle| (angle + tilt).abs() < 0.15);
        assert!(close, "tilted by {tilt}: {level:?}");
    }

    fn step(on: bool) -> f32 {
        if on { 0.8 } else { 0.3 }
    }

    #[test]
    fn a_horizon_becomes_level() {
        for tilt in [-3.0, -0.7, 0.0, 1.3, 3.0] {
            assert_undoes(tilt, |_, y| step(y < 40.0));
        }
    }

    #[test]
    fn walls_and_shelves_become_level() {
        for tilt in [-7.0, -2.2, 0.4, 5.5] {
            assert_undoes(tilt, |x, y| {
                step(x.rem_euclid(230.0) < 90.0 && y.rem_euclid(170.0) < 80.0)
            });
        }
    }

    #[test]
    fn converging_walls_are_not_a_tilt() {
        // The camera looks up: everything upright points at a place 2500 pixels above the middle.
        let scene = |x: f32, y: f32| step((x / (1.0 + y / 2500.0)).rem_euclid(200.0) < 100.0);
        for tilt in [-2.0, 0.0, 3.0] {
            assert_undoes(tilt, scene);
        }
    }

    #[test]
    fn walls_can_be_made_upright() {
        for (tilt, away) in [(0.0, 1300.0), (2.0, 1800.0), (-3.0, -4000.0)] {
            // In a corner of what the camera sees when it looks up, or down.
            let scene = |x: f32, y: f32| step((x / (1.0 + y / away)).rem_euclid(200.0) < 100.0);
            let level = find(&picture(tilt, scene));
            let (angle, lean) = level.upright().unwrap();
            assert!((angle + tilt).abs() < 0.15, "{level:?}");
            assert!((lean - SIZE[0] as f32 / away).abs() < 0.03, "{level:?}");
        }
    }

    #[test]
    fn slanted_things_do_not_matter() {
        for tilt in [-2.0, 1.0] {
            assert_undoes(tilt, |x, y| {
                let roof = (x * 0.5 + y).rem_euclid(140.0) < 60.0;
                if y > 60.0 {
                    step(true)
                } else {
                    step(roof) * 0.5
                }
            });
        }
    }

    #[test]
    fn photos_without_level_lines_get_no_answer() {
        let nothing: [(&str, Gray); 5] = [
            ("flat", picture(0.0, |_, _| 0.5)),
            (
                "round",
                picture(0.0, |x, y| step(x.hypot(y).rem_euclid(120.0) < 60.0)),
            ),
            (
                "steep",
                picture(25.0, |x, _| step(x.rem_euclid(120.0) < 60.0)),
            ),
            ("noise", {
                let mut gray = picture(0.0, |_, _| 0.5);
                let mut seed = 7;
                gray.pixels.fill_with(|| (random(&mut seed) * 255.0) as u8);
                gray
            }),
            (
                "tiny",
                Gray {
                    width: 3,
                    height: 1,
                    pixels: vec![0, 255, 0],
                },
            ),
        ];
        for (name, gray) in &nothing {
            let level = find(gray);
            assert_eq!(level.answer(), None, "{name}: {level:?}");
        }
    }

    #[test]
    fn lines_that_disagree_get_no_answer() {
        // Equally strong lines that lean by 3 degrees to either side, evenly mixed.
        let level = find(&picture(0.0, |x, y| {
            let slope = if (y / 60.0).floor().rem_euclid(2.0) == 0.0 {
                0.052
            } else {
                -0.052
            };
            step((x + slope * y).rem_euclid(90.0) < 45.0)
        }));
        assert_eq!(level.answer(), None, "{level:?}");
    }

    #[test]
    fn a_photo_on_the_graphics_card_gives_the_same_answer() {
        let Ok(gpu) = Gpu::headless() else {
            eprintln!("skipped: no graphics card");
            return;
        };
        let gray = picture(2.0, |x, y| step(x.rem_euclid(230.0) < 90.0 && y < 80.0));
        let (w, h) = (gray.width as u32, gray.height as u32);
        let upright = image::GrayImage::from_raw(w, h, gray.pixels).unwrap();
        let on_its_side = image::DynamicImage::from(upright).rotate270();
        let image = gpu.upload_picture(on_its_side).unwrap();
        let level = of_image(&gpu, &image, 1).unwrap();
        assert!((level.angle + 2.0).abs() < 0.15, "{level:?}");
        assert!(level.answer().is_some());
    }
}

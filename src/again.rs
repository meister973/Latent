//! Finds in other photos what is selected in one.
//!
//! EdgeTAM turns a photo into 64 x 64 places with 256 numbers each, which are alike where things look
//! alike. A place of another photo belongs to the thing if it is more like the selected places than like
//! those around them. The same network then draws the outline, from a box and a few points. This is close
//! to PerSAM (https://arxiv.org/abs/2305.03048). More examples make it better, so a corrected photo helps
//! to find the thing in the others.

use anyhow::{Context, Result};
use image::RgbImage;
use rayon::prelude::*;
use rten_tensor::prelude::*;

use crate::{
    select::Hint,
    select_ai::{self, Model, OBJECT_MASK, ObjectSeen},
};

/// Places in a row and in a column, and numbers for each.
const GRID: usize = 64;
const DEPTH: usize = 256;
/// What the network says on average about 22 different photos. Without that, everything looks alike.
const CENTER: &[u8; DEPTH * 4] = include_bytes!("../data/again-center.bin");
/// How many of the most similar places count.
const NEAREST: usize = 5;
/// Of each example, for what is selected and for the rest.
const MOST: usize = 1024;
/// How alike the best places have to be. In 22 photos without the thing it was at most 0.74, in 47 with
/// it at least that, and 0.86 or more in most.
const SOMEWHERE: f32 = 0.72;
const CLEARLY: f32 = 0.8;
/// Below this, someone should have a look.
pub const SURE: f32 = 0.85;

/// Both parts of the network. Takes about 200 MB while it works.
pub struct Eye {
    look: rten::Model,
    draw: rten::Model,
}

/// What the network sees in one photo.
pub struct Sight {
    seen: ObjectSeen,
    /// One row of [`DEPTH`] for each place, each of the length 1.
    places: Vec<f32>,
}

/// What the thing looks like, and what is around it.
#[derive(Default)]
pub struct Examples {
    thing: Vec<f32>,
    rest: Vec<f32>,
}

pub struct Found {
    /// From 0 to 255, [`OBJECT_MASK`] in a row and in a column.
    pub weights: Vec<u8>,
    /// From 0 to 1.
    pub sure: f32,
}

impl Eye {
    /// Only if [`Model::Object`] is here.
    pub fn open() -> Result<Self> {
        Ok(Self { look: Model::Object.load(0)?, draw: Model::Object.load(1)? })
    }

    pub fn see(&self, photo: &RgbImage) -> Result<Sight> {
        let seen = select_ai::see_objects(&self.look, photo)?;
        // There are finer ones, too, and one of them has just as many numbers.
        let raw = seen.iter().map(|(_, value)| value).find(|value| value.shape()[..] == [1, DEPTH, GRID, GRID]);
        let raw = raw.context("The AI model answered nonsense")?.to_vec();
        let center: &[f32] = &bytemuck::pod_collect_to_vec::<u8, f32>(CENTER);
        let mut places = vec![0.0; raw.len()];
        places.par_chunks_mut(DEPTH).enumerate().for_each(|(i, place)| {
            for (c, v) in place.iter_mut().enumerate() {
                *v = raw[c * GRID * GRID + i] - center[c];
            }
            let length = dot(place, place).sqrt().max(1e-6);
            place.iter_mut().for_each(|v| *v /= length);
        });
        Ok(Sight { seen, places })
    }

    /// None if it doesn't seem to be in the photo.
    pub fn find(&self, sight: &Sight, examples: &Examples) -> Result<Option<Found>> {
        let Some((guess, alike)) = examples.compare(sight) else { return Ok(None) };
        if alike < SOMEWHERE {
            return Ok(None);
        }
        let Some((region, hint)) = where_to_look(&guess) else { return Ok(None) };
        let masks = select_ai::object_masks(&self.draw, &sight.seen, &hint)?;
        // Of the outlines, the one that has most in common with the guess.
        let common = |mask: &[f32]| {
            let share = shrunk(|i| if mask[i] > 0.0 { 1.0 } else { 0.0 }, [OBJECT_MASK; 2]);
            let both = |f: fn(f32, f32) -> f32| -> f32 {
                share.iter().zip(&region).map(|(a, b)| f(*a, if *b { 1.0 } else { 0.0 })).sum()
            };
            both(f32::min) / both(f32::max).max(1e-6)
        };
        let masks = masks.chunks_exact(OBJECT_MASK * OBJECT_MASK).map(|mask| (common(mask), mask));
        let best = masks.max_by(|a, b| a.0.total_cmp(&b.0));
        let (common, mask) = best.context("The AI model answered nonsense")?;
        let sure = if alike < CLEARLY { common.min(0.5) } else { common };
        Ok(Some(Found { weights: mask.iter().map(|v| select_ai::weight(*v)).collect(), sure }))
    }
}

impl Examples {
    /// `weights` are from 0 to 255 and cover the whole photo, `size` is their width and height.
    pub fn add(&mut self, sight: &Sight, weights: &[u8], size: [usize; 2]) {
        let share = shrunk(|i| f32::from(weights[i]) / 255.0, size);
        let mut take = |into: fn(&mut Self) -> &mut Vec<f32>, wanted: &dyn Fn(f32) -> bool| {
            let all: Vec<usize> = (0..share.len()).filter(|i| wanted(share[*i])).collect();
            for i in all.iter().step_by(all.len().div_ceil(MOST).max(1)) {
                into(self).extend_from_slice(&sight.places[i * DEPTH..][..DEPTH]);
            }
        };
        // On the edge are a bit of both, which would only confuse.
        take(|all| &mut all.thing, &|v| v > 0.6);
        take(|all| &mut all.rest, &|v| v < 0.1);
    }

    /// Nothing can be found with it, for example because the selection was tiny.
    pub fn is_empty(&self) -> bool {
        self.thing.is_empty()
    }

    /// For each place, how much more it is like the thing than like the rest. And how alike the most
    /// similar places are.
    fn compare(&self, sight: &Sight) -> Option<(Vec<f32>, f32)> {
        if self.is_empty() {
            return None;
        }
        let both: Vec<[f32; 2]> = sight.places.par_chunks(DEPTH)
            .map(|place| [alike(place, &self.thing), alike(place, &self.rest)])
            .collect();
        let mut like: Vec<f32> = both.iter().map(|[thing, _]| *thing).collect();
        like.sort_unstable_by(|a, b| b.total_cmp(a));
        let best = like[..40].iter().sum::<f32>() / 40.0;
        let more: Vec<f32> = both.iter().map(|[thing, rest]| thing - rest).collect();
        // Single places are often wrong.
        let at = |x: usize, y: usize| more[y.min(GRID - 1) * GRID + x.min(GRID - 1)];
        let smooth = |i: usize| {
            let (x, y) = (i % GRID, i / GRID);
            let around = at(x + 1, y) + at(x, y + 1) + at(x.saturating_sub(1), y) + at(x, y.saturating_sub(1));
            0.4 * more[i] + 0.15 * around
        };
        Some(((0..more.len()).map(smooth).collect(), best))
    }
}

/// The average of the most similar ones.
fn alike(place: &[f32], others: &[f32]) -> f32 {
    let mut best = [-1.0f32; NEAREST];
    for other in others.chunks_exact(DEPTH) {
        let v = dot(place, other);
        if v > best[NEAREST - 1] {
            let at = best.iter().position(|b| v > *b).unwrap_or(NEAREST - 1);
            best[at..].rotate_right(1);
            best[at] = v;
        }
    }
    let count = (others.len() / DEPTH).clamp(1, NEAREST);
    best[..count].iter().sum::<f32>() / count as f32
}

/// In a form that the compiler turns into vector instructions.
fn dot(a: &[f32], b: &[f32]) -> f32 {
    const LANES: usize = 16;
    let mut sums = [0.0f32; LANES];
    for (a, b) in a.chunks_exact(LANES).zip(b.chunks_exact(LANES)) {
        for i in 0..LANES {
            sums[i] += a[i] * b[i];
        }
    }
    sums.iter().sum()
}

/// The average of what is in each place of the grid.
fn shrunk(at: impl Fn(usize) -> f32, [w, h]: [usize; 2]) -> Vec<f32> {
    let mut sums = vec![(0.0f32, 0u32); GRID * GRID];
    for y in 0..h {
        let row = y * GRID / h * GRID;
        for x in 0..w {
            let (sum, count) = &mut sums[row + x * GRID / w];
            *sum += at(y * w + x);
            *count += 1;
        }
    }
    sums.iter().map(|(sum, count)| sum / (*count).max(1) as f32).collect()
}

/// The places that probably show the thing, and what to tell the network about them.
fn where_to_look(guess: &[f32]) -> Option<(Vec<bool>, Hint)> {
    let region = strongest(guess)?;
    let places: Vec<usize> = (0..guess.len()).filter(|i| region[*i]).collect();
    let xy = |i: usize| [i % GRID, i / GRID];
    let ends = |axis: usize| {
        let all = places.iter().map(|i| xy(*i)[axis]);
        (all.clone().min().unwrap_or(0), all.max().unwrap_or(0))
    };
    let ((left, right), (top, bottom)) = (ends(0), ends(1));
    let unit = |v: usize| v as f32 / GRID as f32;
    let middle = |i: usize| xy(i).map(|v| (v as f32 + 0.5) / GRID as f32);
    let apart = |a: usize, b: usize| {
        let ([ax, ay], [bx, by]) = (xy(a), xy(b));
        (ax as f32 - bx as f32).hypot(ay as f32 - by as f32)
    };

    // The place that fits best, then others that fit well and are far from the ones before.
    let mut inside = vec![places.iter().copied().max_by(|a, b| guess[*a].total_cmp(&guess[*b]))?];
    let mut sorted: Vec<f32> = places.iter().map(|i| guess[*i]).collect();
    sorted.sort_unstable_by(f32::total_cmp);
    let good = sorted[sorted.len() * 2 / 5];
    while inside.len() < 4 {
        let far = |i: usize| inside.iter().map(|other| apart(i, *other)).fold(f32::MAX, f32::min);
        let next = places.iter().copied().filter(|i| guess[*i] >= good).max_by(|a, b| far(*a).total_cmp(&far(*b)));
        match next {
            Some(next) if far(next) >= 4.0 => inside.push(next),
            _ => break,
        }
    }
    // What is clearly something else, in the middle of it.
    let within = |i: &usize| (left..=right).contains(&xy(*i)[0]) && (top..=bottom).contains(&xy(*i)[1]);
    let other = (0..guess.len()).filter(within).min_by(|a, b| guess[*a].total_cmp(&guess[*b]));
    let hint = Hint {
        area: Some([unit(left), unit(top), unit(right + 1), unit(bottom + 1)]),
        inside: inside.into_iter().map(middle).collect(),
        outside: other.filter(|i| guess[*i] < -0.05).map(middle).into_iter().collect(),
        ..Default::default()
    };
    Some((region, hint))
}

/// Of all connected places above 0, those that together are most like the thing.
fn strongest(guess: &[f32]) -> Option<Vec<bool>> {
    let mut left: Vec<bool> = guess.iter().map(|v| *v > 0.0).collect();
    let mut best = (0.0, Vec::new());
    for start in 0..guess.len() {
        if !std::mem::take(&mut left[start]) {
            continue;
        }
        let (mut region, mut next) = (vec![start], 0);
        while let Some(at) = region.get(next).copied() {
            next += 1;
            let (x, y) = (at % GRID, at / GRID);
            let around = [
                (x > 0).then(|| at - 1),
                (x + 1 < GRID).then_some(at + 1),
                (y > 0).then(|| at - GRID),
                (y + 1 < GRID).then_some(at + GRID),
            ];
            region.extend(around.into_iter().flatten().filter(|at| std::mem::take(&mut left[*at])));
        }
        let sum: f32 = region.iter().map(|i| guess[*i]).sum();
        if sum > best.0 {
            best = (sum, region);
        }
    }
    let mut all = vec![false; guess.len()];
    best.1.iter().for_each(|i| all[*i] = true);
    (!best.1.is_empty()).then_some(all)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A photo of nothing but these kinds of places.
    fn sight(kind: impl Fn(usize, usize) -> usize) -> Sight {
        let mut places = vec![0.0; GRID * GRID * DEPTH];
        for (i, place) in places.chunks_exact_mut(DEPTH).enumerate() {
            place[kind(i % GRID, i / GRID)] = 1.0;
        }
        Sight { seen: Default::default(), places }
    }

    #[test]
    fn the_same_thing_is_found_somewhere_else() {
        let inside = |x: usize, y: usize, [l, t, r, b]: [usize; 4]| (l..r).contains(&x) && (t..b).contains(&y);
        // The thing is 1, something next to it is 2.
        let first = sight(|x, y| if inside(x, y, [10, 10, 20, 30]) { 1 } else { 2 * usize::from(x > 40) });
        let mut weights = vec![0u8; 128 * 128];
        (0..weights.len()).filter(|i| inside(i % 128, i / 128, [20, 20, 40, 60])).for_each(|i| weights[i] = 255);
        let mut examples = Examples::default();
        examples.add(&first, &weights, [128, 128]);
        assert_eq!(examples.thing.len() / DEPTH, 200);

        let second = sight(|x, y| if inside(x, y, [40, 20, 60, 30]) { 1 } else { 2 * usize::from(x < 30) });
        let (guess, alike) = examples.compare(&second).unwrap();
        assert!(alike > 0.99);
        let (region, hint) = where_to_look(&guess).unwrap();
        assert!((0..region.len()).all(|i| !region[i] || inside(i % GRID, i / GRID, [39, 19, 61, 31])));
        assert_eq!(region.iter().filter(|v| **v).count(), 200);
        let [l, t, r, b] = hint.area.unwrap().map(|v| (v * GRID as f32) as usize);
        assert_eq!([l, t, r, b], [40, 20, 60, 30]);
        assert_eq!(hint.inside.len(), 4);
        for [x, y] in &hint.inside {
            assert!((l as f32..r as f32).contains(&(x * GRID as f32)) && (t as f32..b as f32).contains(&(y * GRID as f32)));
        }

        let (_, alike) = examples.compare(&sight(|_, _| 7)).unwrap();
        assert!(alike < SOMEWHERE, "it isn't there");
        assert!(Examples::default().compare(&second).is_none());
    }
}

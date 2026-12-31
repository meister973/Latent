//! Puts photos of the same thing with different exposures together, into one with the light of all.
//!
//! Everything is in linear colors of the camera, and in units of the photo that the others are fitted to:
//! 1 is where that one ends, and others know what is above. Only two whole photos are in memory at a time.

use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

use anyhow::{Context, Result, ensure};
use half::f16;
use rayon::prelude::*;

use crate::{
    align::{self, Place, Small},
    auto::Proxy,
    crop::Crop,
    dng::{Dng, MOST_HEADROOM},
    edits::Edits,
    folder,
    raw::{Flips, Negative, RawFile, RawFrame, open_picture},
};

/// More don't make it better, and take long.
pub const MOST_PHOTOS: usize = 9;

/// One of the photos, developed.
pub struct Frame {
    pub size: [usize; 2],
    pub pixels: Vec<[f16; 3]>,
    /// How much light it got compared to the one that the others are fitted to.
    pub exposure: f32,
    /// How much noise it has for the same light, by the same measure.
    pub gain: f32,
    /// The least light that is white and blown out in all colors.
    pub white: [f32; 3],
}

/// A new photo, and settings to start with.
#[derive(Debug)]
pub struct Merged {
    pub path: PathBuf,
    pub edits: Edits,
    /// Some of it looked different in each photo, and is from one of them.
    pub moved: bool,
    /// What the first step of its history is called.
    pub called: &'static str,
}

/// What is known about a photo before it is developed.
pub struct Shot {
    pub path: PathBuf,
    /// Light on the sensor times its amplification.
    pub exposure: f32,
    iso: f32,
}

/// Merges `photos` into a new file next to them. `None` if it was stopped.
pub fn hdr(photos: &[PathBuf], stop: &AtomicBool, progress: &dyn Fn(f32)) -> Result<Option<Merged>> {
    ensure!(photos.len() >= 2, "Select two or more photos of the same thing");
    ensure!(photos.len() <= MOST_PHOTOS, "Select {MOST_PHOTOS} photos at most");
    let mut shots = photos.iter().map(|path| look_at(path)).collect::<Result<Vec<_>>>()?;
    shots.sort_by(|a, b| a.exposure.total_cmp(&b.exposure));
    let range = shots[shots.len() - 1].exposure / shots[0].exposure;
    ensure!(range > 1.2, "All of these photos have the same exposure. HDR needs darker and brighter ones");

    // The one in the middle is what the photo will look like.
    let first = shots.remove(shots.len() / 2);
    shots.sort_by(|a, b| {
        let away = |shot: &Shot| (shot.exposure / first.exposure).ln().abs();
        away(a).total_cmp(&away(b))
    });
    let darkest = shots.iter().map(|shot| shot.exposure).fold(first.exposure, f32::min);
    let steps = shots.len() as f32 * 2.0 + 3.0;
    let is_stopped = || stop.load(Ordering::Relaxed);

    let file = RawFile::open(&first.path)?;
    let negative = Negative::new(file.decode()?)?;
    let mut color = negative.color;
    ensure!(color.from_xyz.is_some() && negative.is_rgb(), "Photos of this camera can't be merged");
    let size = [negative.width as usize, negative.height as usize];
    let lens = file.lenses().measured(&negative).of_camera(size.map(|side| side as f32));
    let (metadata, turned) = (file.metadata()?, negative.orientation);
    let most = color.wb[..3].iter().fold(0.0f32, |a, b| a.max(*b));
    let white = std::array::from_fn(|c| most / color.wb[c]);
    let frame = Frame { size, pixels: developed(&negative)?, exposure: 1.0, gain: 1.0, white };
    drop((negative, file));
    let mut sum = Sum::new(frame, first.exposure == darkest);
    progress(1.0 / steps);

    for (i, shot) in shots.iter().enumerate() {
        if is_stopped() {
            return Ok(None);
        }
        let name = folder::name(&shot.path);
        let negative = Negative::new(RawFile::open(&shot.path)?.decode()?)?;
        let same = negative.color.camera == color.camera && [negative.width as usize, negative.height as usize] == size;
        ensure!(same, "{name} is from another camera, or has another size");
        let frame = Frame {
            size,
            pixels: developed(&negative)?,
            exposure: shot.exposure / first.exposure,
            gain: shot.iso / first.iso,
            white,
        };
        drop(negative);
        progress((i as f32 * 2.0 + 2.0) / steps);
        sum.add(frame, shot.exposure == darkest).with_context(|| format!("{name} doesn't fit to the others"))?;
        progress((i as f32 * 2.0 + 3.0) / steps);
    }
    if is_stopped() {
        return Ok(None);
    }

    let crop = without(sum.rim, size, turned);
    let (pixels, headroom, moved) = sum.finish();
    color.headroom += headroom;
    ensure!(color.headroom <= MOST_HEADROOM, "These exposures are too far apart");
    let small = shrunk(&pixels, size, 2048);
    let small = RawFrame { color, orientation: Flips::default(), camera: String::new(), ..small };
    let preview = small.render(2048, &Edits::default());
    let edits = Proxy::from_raw(&small).tone(&Edits { crop, ..Default::default() });
    let path = free_name(&first.path, "HDR");
    Dng { size, pixels: &pixels, color, metadata, lens, preview }.write(&path)?;
    progress(1.0);
    Ok(Some(Merged { path, edits, moved, called: "Merged to HDR" }))
}

/// Leaves out the sides with this many useless pixels, unless that is most of the photo.
fn without(rim: [usize; 4], size: [usize; 2], turned: Flips) -> Crop {
    if rim == [0; 4] {
        return Crop::default();
    }
    // The lens correction moves things a little.
    let share = |i: usize| if rim[i] > 0 { ((rim[i] + 2) as f32 / size[i % 2] as f32 + 0.002).min(0.25) } else { 0.0 };
    let [a, b] = [[share(0), share(1)], [1.0 - share(2), 1.0 - share(3)]].map(|at| turned.stored_to_upright(at));
    Crop { rect: [a[0].min(b[0]), a[1].min(b[1]), a[0].max(b[0]), a[1].max(b[1])], ..Default::default() }
}

/// Whether there is something to merge.
pub fn is_possible(photos: &[PathBuf]) -> bool {
    (2..=MOST_PHOTOS).contains(&photos.len())
}

fn look_at(path: &Path) -> Result<Shot> {
    let name = folder::name(path);
    ensure!(open_picture(path).is_none(), "{name} isn't a raw photo. HDR needs the light that only raws have");
    let shot = RawFile::open(path).with_context(|| name.clone())?.lenses().shot;
    ensure!(shot.shutter > 0.0, "{name} doesn't say how it was exposed");
    let iso = shot.iso.max(1) as f32;
    // Lenses without contacts don't say, and then it is hopefully the same for all.
    let opening = if shot.aperture > 0.0 { shot.aperture } else { 1.0 };
    Ok(Shot { path: path.to_owned(), exposure: shot.shutter * iso / (opening * opening), iso })
}

pub fn developed(negative: &Negative) -> Result<Vec<[f16; 3]>> {
    let mut pixels = Vec::with_capacity(negative.width as usize * negative.height as usize);
    negative.develop(|_, rows| {
        pixels.extend(rows.iter().map(|[r, g, b, _]| [*r, *g, *b]));
        Ok(())
    })?;
    Ok(pixels)
}

/// Like DSC01234-HDR.dng for the kind "HDR", with a number if there is one already.
pub fn free_name(photo: &Path, kind: &str) -> PathBuf {
    let photo = crate::versions::file(photo);
    let stem = photo.file_stem().unwrap_or_default().to_string_lossy();
    let name = |i: u32| photo.with_file_name(if i == 1 { format!("{stem}-{kind}.dng") } else { format!("{stem}-{kind}-{i}.dng") });
    (1..).map(name).find(|path| !path.exists()).expect("there is always one more number")
}

/// At most about `edge` pixels long.
pub fn shrunk(pixels: &[[f16; 3]], [width, height]: [usize; 2], edge: usize) -> RawFrame {
    let step = width.max(height).div_ceil(edge).max(1);
    let (w, h) = (width / step, height / step);
    let of = |i: usize| {
        let (x, y) = (i % w * step, i / w * step);
        let mut sum = [0.0f32; 3];
        for row in y..y + step {
            for px in &pixels[row * width + x..][..step] {
                (0..3).for_each(|c| sum[c] += px[c].to_f32());
            }
        }
        let [r, g, b] = sum.map(|v| f16::from_f32(v / (step * step) as f32));
        [r, g, b, f16::ZERO]
    };
    RawFrame {
        width: w as u32,
        height: h as u32,
        pixels: (0..w * h).into_par_iter().map(of).collect(),
        color: crate::raw::ColorParams::PICTURE,
        orientation: Flips::default(),
        camera: String::new(),
    }
}

/// How far from the end of the sensor a value is, from 0 to 1. Close to it colors are wrong already.
fn unclipped(most: f32) -> f32 {
    let t = ((0.93 - most) / 0.18).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Noise of the sensor itself, compared to that of light that fills it.
const DARK_NOISE: f32 = 0.0005;
/// Even where the darkest photo has nothing to say, somebody has to.
const LEAST: f32 = 1e-6;
/// Less weight than this is only from there.
const UNKNOWN: f32 = LEAST * 1e4;

/// The average of the photos so far.
pub struct Sum {
    size: [usize; 2],
    pixels: Vec<[f16; 3]>,
    /// How much light the average stands for. 0 where all were blown out.
    weights: Vec<f32>,
    /// The exposure of the darkest photo.
    darkest: f32,
    moved: bool,
    /// How many pixels at the left, top, right and bottom are blown out and not in the darkest photo.
    rim: [usize; 4],
}

impl Sum {
    /// Starts with the photo that all others are fitted to.
    pub fn new(frame: Frame, is_darkest: bool) -> Self {
        let least = if is_darkest { LEAST } else { 0.0 };
        let (width, pixels) = (frame.size[0], &frame.pixels);
        let mut weights = vec![0.0; pixels.len()];
        weights.par_chunks_mut(width).enumerate().for_each(|(y, row)| {
            for (x, weight) in row.iter_mut().enumerate() {
                let (mut most, mut light) = (0.0f32, 0.0);
                for (i, dy) in [-1i32, 0, 1].into_iter().enumerate() {
                    for (j, dx) in [-1i32, 0, 1].into_iter().enumerate() {
                        let near = pixels[at(frame.size, x as i32 + dx, y as i32 + dy)].map(f16::to_f32);
                        most = most.max(near[0]).max(near[1]).max(near[2]);
                        if (i, j) == (1, 1) {
                            light = gray(near);
                        }
                    }
                }
                *weight = worth(light, 1.0, 1.0) * unclipped(most).max(least);
            }
        });
        Self { size: frame.size, pixels: frame.pixels, weights, darkest: 1.0, moved: false, rim: [0; 4] }
    }

    /// Moves the photo to where it fits and adds it. What looks different in it is left out.
    pub fn add(&mut self, mut frame: Frame, is_darkest: bool) -> Result<()> {
        ensure!(frame.size == self.size, "it has another size");
        let size = self.size;
        let mine = Small::new(size, |i| (gray(self.pixels[i].map(f16::to_f32)), self.weights[i] >= UNKNOWN));
        let theirs = Small::new(size, |i| {
            let px = frame.pixels[i].map(f16::to_f32);
            (gray(px), px[0].max(px[1]).max(px[2]) < 0.85)
        });
        let place = place(&self.pixels, &frame).context("nothing in it looks the same")?;
        // Cameras round: 1/30 of a second is 1/32.
        if let Some(exposure) = align::ratio(&mine, &theirs, &place) {
            frame.exposure = exposure;
        }
        let ghosts = Ghosts::find(&mine, &theirs, &place, frame.exposure);
        self.moved |= ghosts.any;
        if is_darkest {
            self.darkest = self.darkest.min(frame.exposure);
        }

        let least = if is_darkest { LEAST } else { 0.0 };
        let stays = place.is_still();
        let width = size[0];
        let rows = self.pixels.par_chunks_mut(width).zip(self.weights.par_chunks_mut(width));
        let row = |(y, (pixels, weights)): (usize, (&mut [[f16; 3]], &mut [f32]))| {
            let mut rim = [0; 4];
            for (x, (pixel, weight)) in pixels.iter_mut().zip(weights).enumerate() {
                let mut there = if stays { [x as f32, y as f32] } else { place.of([x as f32, y as f32]) };
                let mut found = sample(&frame, there, stays);
                if found.is_none() && is_darkest && *weight == 0.0 {
                    // Nobody knows. What is closest at least has a color, and is cropped away later.
                    let ends = [x, y, size[0] - 1 - x, size[1] - 1 - y];
                    let beyond = |i: usize| if i < 2 { there[i] <= -0.5 } else { there[i - 2] >= size[i - 2] as f32 - 0.5 };
                    if let Some(side) = (0..4).find(|i| beyond(*i)) {
                        rim[side] = rim[side].max(ends[side] + 1);
                    }
                    there = std::array::from_fn(|i| there[i].clamp(0.0, size[i] as f32 - 1.0));
                    found = sample(&frame, there, stays);
                }
                let Some((px, most)) = found else { continue };
                let mut new = px.map(|v| v / frame.exposure);
                let mut same = 1.0 - ghosts.at([x as f32, y as f32]);
                // Where the others say that it is blown out in this one, or it is in them, it can't be darker.
                let old = pixel.map(f16::to_f32);
                let top = 1.0 / frame.exposure;
                let shares = (0..3).filter(|c| *weight < UNKNOWN || old[*c] >= top).map(|c| new[c] / old[c].clamp(1e-3, top));
                let other = ((0.95 - shares.fold(1.0, f32::min)) / 0.15).clamp(0.0, 1.0);
                if other > 0.0 {
                    if is_darkest && *weight < UNKNOWN {
                        // Nobody else knows more. Where something went by, that it was white is closer.
                        let bright = (0..3).map(|c| old[c] / frame.white[c]).fold(0.0, f32::max);
                        (0..3).for_each(|c| new[c] += (frame.white[c] * bright - new[c]) * other * (1.0 - same));
                    } else {
                        same *= 1.0 - other;
                    }
                }
                let own = worth(gray(new), frame.exposure, frame.gain) * (unclipped(most) * same).max(least);
                let all = *weight + own;
                if all > 0.0 {
                    let share = own / all;
                    let mixed = |c: usize| {
                        let old = pixel[c].to_f32();
                        f16::from_f32(old + (new[c] - old) * share)
                    };
                    *pixel = std::array::from_fn(mixed);
                    *weight = all;
                }
            }
            rim
        };
        let widest = |a: [usize; 4], b: [usize; 4]| std::array::from_fn(|i| a[i].max(b[i]));
        let rim = rows.enumerate().map(row).reduce(|| [0; 4], widest);
        self.rim = widest(self.rim, rim);
        Ok(())
    }

    /// The photo with 1 where the darkest one ends, how many stops that is above the first one, and whether
    /// something moved.
    pub fn finish(self) -> (Vec<[f16; 3]>, f32, bool) {
        let Self { mut pixels, darkest, moved, .. } = self;
        // Exactly 1 has to stay it, to be known as blown out.
        pixels.par_iter_mut().for_each(|px| *px = px.map(|v| f16::from_f32((v.to_f32() * darkest).min(1.0))));
        (pixels, -darkest.log2(), moved)
    }
}

/// Where everything is in `frame`.
fn place(mine: &[[f16; 3]], frame: &Frame) -> Option<Place> {
    // What both can show.
    let top = (1.0 / frame.exposure).min(1.0);
    let small = |pixels: &[[f16; 3]], exposure: f32| {
        Small::new(frame.size, |i| (gray(pixels[i].map(|v| (v.to_f32() / exposure).min(top))), true))
    };
    align::find(&small(mine, 1.0), &small(&frame.pixels, frame.exposure), top, 0.003 / frame.exposure.min(1.0))
}

/// The opposite of how much noise there is, for light in units of the first photo.
fn worth(light: f32, exposure: f32, gain: f32) -> f32 {
    exposure * exposure / (gain * light.max(0.0) * exposure + DARK_NOISE)
}

fn gray([r, g, b]: [f32; 3]) -> f32 {
    0.25 * r + 0.5 * g + 0.25 * b
}

fn at([width, height]: [usize; 2], x: i32, y: i32) -> usize {
    y.clamp(0, height as i32 - 1) as usize * width + x.clamp(0, width as i32 - 1) as usize
}

/// The color between pixels, and the brightest value around it. `None` outside the photo.
pub fn sample(frame: &Frame, [x, y]: [f32; 2], stays: bool) -> Option<([f32; 3], f32)> {
    let [width, height] = frame.size;
    if !(x > -0.5 && y > -0.5 && x < width as f32 - 0.5 && y < height as f32 - 0.5) {
        return None;
    }
    let (left, top) = (x.floor(), y.floor());
    // Cubic curves through the values, which keep things as sharp as they are.
    let cubic = |t: f32| {
        let (t2, t3) = (t * t, t * t * t);
        [-0.5 * t3 + t2 - 0.5 * t, 1.5 * t3 - 2.5 * t2 + 1.0, -1.5 * t3 + 2.0 * t2 + 0.5 * t, 0.5 * t3 - 0.5 * t2]
    };
    let (across, down) = (cubic(x - left), cubic(y - top));
    let (mut sum, mut most) = ([0.0; 3], 0.0f32);
    for (j, wy) in down.into_iter().enumerate() {
        for (i, wx) in across.into_iter().enumerate() {
            let px = frame.pixels[at(frame.size, left as i32 + i as i32 - 1, top as i32 + j as i32 - 1)].map(f16::to_f32);
            // The last row and column would be further away than the first.
            if !stays || (i < 3 && j < 3) {
                most = most.max(px[0]).max(px[1]).max(px[2]);
            }
            (0..3).for_each(|c| sum[c] += px[c] * wx * wy);
        }
    }
    Some((sum, most))
}

/// Where something is in one photo but not in the others.
struct Ghosts {
    size: [usize; 2],
    share: Vec<f32>,
    any: bool,
}

impl Ghosts {
    fn find(mine: &Small, theirs: &Small, place: &Place, exposure: f32) -> Self {
        let size @ [width, height] = mine.size;
        let new: Vec<Option<(f32, bool)>> = (0..width * height)
            .into_par_iter()
            .map(|i| {
                let there = place.of(Small::full([i % width, i / width]));
                let (light, sure) = theirs.at_least(Small::own(there))?;
                Some((light / exposure, sure))
            })
            .collect();
        // How different they are anyway, from noise.
        let spread = |light: f32| (light.max(0.0) + 0.001).sqrt();
        let pairs = || (0..new.len()).filter(|i| mine.ok[*i]).filter_map(|i| Some((mine.light[i], new[i].filter(|new| new.1)?.0)));
        let mut noise: Vec<f32> = pairs().step_by(7).map(|(a, b)| (a - b).abs() / spread(a)).collect();
        let noise = align::median(&mut noise).unwrap_or(0.0) * 1.48;
        // 1 or more is certainly something else. Edges may be off by a little.
        let difference = |i: usize| {
            let Some((v, sure)) = new[i] else { return 0.0 };
            let (mut low, mut high, mut ok) = (f32::INFINITY, f32::NEG_INFINITY, true);
            let (x, y) = ((i % width) as i32, (i / width) as i32);
            for (dx, dy) in around(1) {
                let near = at(size, x + dx, y + dy);
                ok &= mine.ok[near];
                (low, high) = (low.min(mine.light[near]), high.max(mine.light[near]));
            }
            if !ok {
                // It was at least that bright.
                return if sure && v < low { (low - v) / (0.2 * low + 4.0 * noise * spread(low)) } else { 0.0 };
            }
            let here = mine.light[i];
            let most = 0.05 * v.max(here) + 4.0 * noise * spread(v.max(here)) + 0.35 * (high - low);
            // What is blown out there can still be too bright for what is here.
            if sure || v > here { (v - here).abs() / most } else { 0.0 }
        };
        let differences: Vec<f32> = (0..new.len()).into_par_iter().map(difference).collect();
        let found: Vec<bool> = differences.iter().map(|v| *v > 1.0).collect();
        let count = |list: &[bool], i: usize, reach: i32| {
            let (x, y) = ((i % width) as i32, (i / width) as i32);
            around(reach).filter(|(dx, dy)| list[at(size, x + dx, y + dy)]).count()
        };
        // Single places are noise.
        let mut sure: Vec<bool> = (0..new.len()).into_par_iter().map(|i| found[i] && count(&found, i, 1) >= 4).collect();
        let any = sure.iter().filter(|v| **v).count() * 5000 > sure.len();
        // The rest of the same thing can look a lot like what is behind it.
        let mut open: Vec<usize> = (0..sure.len()).filter(|i| sure[*i]).collect();
        while let Some(i) = open.pop() {
            for (dx, dy) in around(1) {
                let near = at(size, (i % width) as i32 + dx, (i / width) as i32 + dy);
                if !sure[near] && differences[near] > 0.5 {
                    sure[near] = true;
                    open.push(near);
                }
            }
        }
        // And it goes on a little.
        let wide: Vec<bool> = (0..new.len()).into_par_iter().map(|i| count(&sure, i, 3) > 0).collect();
        let share = (0..new.len()).into_par_iter().map(|i| count(&wide, i, 1) as f32 / 9.0).collect();
        Self { size, share, any }
    }

    fn at(&self, full: [f32; 2]) -> f32 {
        let [x, y] = Small::own(full).map(|v| v.max(0.0));
        let (left, top) = (x as i32, y as i32);
        let (a, b) = (x - left as f32, y - top as f32);
        let share = |dx, dy| self.share[at(self.size, left + dx, top + dy)];
        let top = share(0, 0) + (share(1, 0) - share(0, 0)) * a;
        let bottom = share(0, 1) + (share(1, 1) - share(0, 1)) * a;
        top + (bottom - top) * b
    }
}

fn around(reach: i32) -> impl Iterator<Item = (i32, i32)> {
    (-reach..=reach).flat_map(move |dy| (-reach..=reach).map(move |dx| (dx, dy)))
}

/// Finds x in `a` x = `b`. `None` if there isn't exactly one.
pub fn solve<const N: usize>(mut a: [[f64; N]; N], mut b: [f64; N]) -> Option<[f64; N]> {
    for i in 0..N {
        let best = (i..N).max_by(|p, q| a[*p][i].abs().total_cmp(&a[*q][i].abs()))?;
        if a[best][i].abs() < 1e-12 {
            return None;
        }
        a.swap(i, best);
        b.swap(i, best);
        for row in i + 1..N {
            let factor = a[row][i] / a[i][i];
            for column in i..N {
                a[row][column] -= factor * a[i][column];
            }
            b[row] -= factor * b[i];
        }
    }
    for i in (0..N).rev() {
        let known: f64 = (i + 1..N).map(|j| a[i][j] * b[j]).sum();
        b[i] = (b[i] - known) / a[i][i];
    }
    b.iter().all(|v| v.is_finite()).then_some(b)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::{edits::Name, raw::ColorParams};
    use rawler::{decoders::RawMetadata, exif::Exif, formats::tiff::Rational};

    const SIZE: [usize; 2] = [720, 480];

    /// Light that goes from 0.004 to 12, with detail of all sizes, around any place. A window on the right.
    fn scene([x, y]: [f32; 2]) -> [f32; 3] {
        // Lenses are never sharper than the pixels.
        const PLACES: [f32; 5] = [-0.8, -0.4, 0.0, 0.4, 0.8];
        let v = PLACES.iter().flat_map(|dy| PLACES.iter().map(move |dx| light([x + dx, y + dy]))).sum::<f32>() / 25.0;
        [v * 0.6, v, v * 0.8]
    }

    pub(crate) fn light([x, y]: [f32; 2]) -> f32 {
        let waves = (x * 0.031 + y * 0.012).sin() + (y * 0.043 - x * 0.017).cos() + 0.6 * (x * 0.21).sin() * (y * 0.17).cos();
        let stones = ((x / 37.0).floor() * 12.99 + (y / 29.0).floor() * 78.2).sin() * 43758.5;
        let soft = |v: f32| 1.0 / (1.0 + (-v / 0.8).exp());
        let window = soft(x - 420.0) * soft(610.0 - x) * soft(y - 90.0) * soft(330.0 - y);
        0.08 * (0.7 * waves + 1.2 * (stones - stones.floor())).exp2() * (1.0 + 30.0 * window)
    }

    /// Noise like that of a camera at a high ISO.
    pub(crate) struct Random(pub u32);

    impl Random {
        pub fn next(&mut self) -> f32 {
            let mut one = || {
                self.0 = self.0.wrapping_mul(1664525).wrapping_add(1013904223);
                (self.0 >> 12) as f32 / (1u32 << 20) as f32 - 0.5
            };
            (one() + one() + one()) * 2.0
        }
    }

    fn photo(exposure: f32, place: impl Fn([f32; 2]) -> [f32; 2], change: impl Fn([f32; 2], &mut [f32; 3])) -> Frame {
        let mut random = Random((exposure * 1000.0) as u32);
        let pixels = (0..SIZE[0] * SIZE[1]).map(|i| {
            let at = place([(i % SIZE[0]) as f32, (i / SIZE[0]) as f32]);
            let mut light = scene(at);
            change(at, &mut light);
            light.map(|v| {
                let v = v * exposure;
                f16::from_f32((v + (v * 2e-5 + 1e-8).sqrt() * random.next()).min(1.0))
            })
        });
        Frame { size: SIZE, pixels: pixels.collect(), exposure, gain: 1.0, white: [1.0; 3] }
    }

    fn still(at: [f32; 2]) -> [f32; 2] {
        at
    }

    /// Handheld: turned by half a degree, moved and tilted. Says where in the first photo this place is.
    fn held([x, y]: [f32; 2]) -> [f32; 2] {
        let (u, v) = (x - 360.0, y - 240.0);
        let (sin, cos) = 0.009f32.sin_cos();
        let d = 1.0 + 1.5e-5 * u - 1e-5 * v;
        [(u * cos - v * sin) / d + 360.0 + 17.4, (u * sin + v * cos) / d + 240.0 - 9.7]
    }

    /// Of all places: the median and the 99th of 100 relative differences to the scene.
    fn off(pixels: &[[f16; 3]], headroom: f32, inside: impl Fn(usize, usize) -> bool) -> [f32; 2] {
        let mut all: Vec<f32> = (0..pixels.len())
            .filter(|i| inside(i % SIZE[0], i / SIZE[0]))
            .map(|i| {
                let (is, wanted) = (pixels[i][1].to_f32() * headroom.exp2(), scene([(i % SIZE[0]) as f32, (i / SIZE[0]) as f32])[1]);
                (is - wanted).abs() / wanted
            })
            .collect();
        all.sort_by(f32::total_cmp);
        [all[all.len() / 2], all[all.len() * 99 / 100]]
    }

    fn away_from_edges(x: usize, y: usize) -> bool {
        (30..SIZE[0] - 30).contains(&x) && (30..SIZE[1] - 30).contains(&y)
    }

    #[test]
    fn three_exposures_have_the_light_of_all() {
        let mut sum = Sum::new(photo(1.0, still, |_, _| ()), false);
        let before = off(&sum.pixels, 0.0, |_, _| true);
        // The camera says 1/16, but it was a bit more.
        sum.add(Frame { exposure: 0.0625, ..photo(0.068, still, |_, _| ()) }, true).unwrap();
        sum.add(photo(8.0, still, |_, _| ()), false).unwrap();
        let (pixels, headroom, moved) = sum.finish();
        assert!((headroom - (1.0f32 / 0.068).log2()).abs() < 0.02, "{headroom}");
        assert!(!moved);
        let after = off(&pixels, headroom, |_, _| true);
        eprintln!("{before:?} {after:?}");
        assert!(after[0] < before[0] * 0.6 && after[1] < 0.05, "{before:?} {after:?}");
    }

    #[test]
    fn photos_from_the_hand_are_lined_up() {
        let mut sum = Sum::new(photo(1.0, still, |_, _| ()), false);
        sum.add(photo(0.125, held, |_, _| ()), true).unwrap();
        sum.add(photo(4.0, |at| held(held(at)), |_, _| ()), false).unwrap();
        let (pixels, headroom, _) = sum.finish();
        let after = off(&pixels, headroom, away_from_edges);
        eprintln!("{after:?}");
        // Most of that is at the edges of the stones, where a tenth of a pixel makes a difference.
        assert!(after[0] < 0.01 && after[1] < 0.12, "{after:?}");
    }

    #[test]
    fn places_are_found_to_a_fifth_of_a_pixel() {
        for (exposure, place) in [(0.25, held as fn([f32; 2]) -> [f32; 2]), (4.0, held), (1.0, |[x, y]| [x - 61.0, y + 33.3])] {
            let found = super::place(&photo(1.0, still, |_, _| ()).pixels, &photo(exposure, place, |_, _| ())).unwrap();
            for at in [[100.0, 100.0], [600.0, 100.0], [360.0, 240.0], [120.0, 400.0], [640.0, 420.0]] {
                // `place` goes the other way.
                let back = place(found.of(at));
                let apart = (back[0] - at[0]).hypot(back[1] - at[1]);
                assert!(apart < 0.2, "{exposure} {at:?} {back:?}");
            }
        }
    }

    /// What the photo in the middle shows only as white, at a side that isn't in the dark one.
    #[test]
    fn the_rim_has_colors_and_is_cropped() {
        let sky = |[_, y]: [f32; 2], light: &mut [f32; 3]| {
            if y < 60.0 {
                *light = [2.0, 3.0, 4.0];
            }
        };
        let mut sum = Sum::new(photo(1.0, still, sky), false);
        sum.add(photo(0.125, |[x, y]| [x, y + 20.0], sky), true).unwrap();
        let rim = sum.rim;
        assert!(rim[0] == 0 && (20..=21).contains(&rim[1]) && rim[3] == 0, "{rim:?}");
        let (pixels, headroom, _) = sum.finish();
        for y in [0, 10, 30] {
            let px = pixels[y * SIZE[0] + 300].map(|v| v.to_f32() * headroom.exp2());
            assert!(px.iter().zip([2.0, 3.0, 4.0]).all(|(a, b)| (a / b - 1.0).abs() < 0.1), "{y} {px:?}");
        }
        assert_eq!(without([0; 4], SIZE, Flips::default()), Crop::default());
        // Upright, the top of the stored photo is on the right.
        let [left, top, right, bottom] = without([0, 20, 0, 0], SIZE, Flips::from_exif(6)).rect;
        assert!(left == 0.0 && top == 0.0 && bottom == 1.0 && (0.94..0.96).contains(&right), "{right}");
    }

    /// They are white in the first photo, so there is nothing else to show.
    #[test]
    fn nobody_is_a_hole_in_the_sky() {
        let sky = |person: bool| move |[x, y]: [f32; 2], light: &mut [f32; 3]| {
            if y < 200.0 {
                *light = if person && (300.0..340.0).contains(&x) && y > 100.0 { [0.05; 3] } else { [2.0, 3.0, 4.0] };
            }
        };
        let mut sum = Sum::new(photo(1.0, still, sky(false)), false);
        sum.add(photo(0.125, still, sky(true)), true).unwrap();
        let (pixels, headroom, moved) = sum.finish();
        assert!(moved);
        let at = |x: usize, y: usize| pixels[y * SIZE[0] + x].map(|v| v.to_f32() * headroom.exp2());
        assert!(at(320, 150).iter().all(|v| (v - 1.0).abs() < 0.05), "{:?}", at(320, 150));
        for y in [40, 150] {
            assert!((at(200, y)[2] - 4.0).abs() < 0.3, "{:?}", at(200, y));
        }
    }

    /// Someone walks through the photo.
    #[test]
    fn what_moved_is_from_one_photo() {
        let person = |left: f32| move |[x, y]: [f32; 2], light: &mut [f32; 3]| {
            if (left..left + 50.0).contains(&x) && (150.0..400.0).contains(&y) {
                *light = [0.05, 0.03, 0.02];
            }
        };
        let first = photo(1.0, still, person(100.0));
        let wanted = first.pixels.clone();
        let mut sum = Sum::new(first, false);
        sum.add(photo(0.125, held, person(180.0)), true).unwrap();
        sum.add(photo(4.0, |[x, y]| [x + 3.0, y], person(260.0)), false).unwrap();
        let (pixels, headroom, moved) = sum.finish();
        assert!(moved);
        // Like in the first photo, everywhere where someone was, up to its own noise.
        let mut worst = 0.0f32;
        for left in [100usize, 180, 260] {
            let (mut here, mut place) = (0.0f32, 0);
            for i in (160..390).flat_map(|y| (left + 4..left + 46).map(move |x| y * SIZE[0] + x)) {
                let (is, was) = (pixels[i][1].to_f32() * headroom.exp2(), wanted[i][1].to_f32());
                if (is - was).abs() / was > here {
                    (here, place) = ((is - was).abs() / was, i);
                }
            }
            eprintln!("{left}: {here} at {} {}, {} instead of {}", place % SIZE[0], place / SIZE[0], pixels[place][1].to_f32() * headroom.exp2(), wanted[place][1]);
            worst = worst.max(here);
        }
        assert!(worst < 0.15, "{worst}");
    }

    #[test]
    fn other_photos_are_refused() {
        let mut sum = Sum::new(photo(1.0, still, |_, _| ()), false);
        let other = photo(0.25, |[x, y]| [y * 1.7 + 900.0, 5000.0 - x * 2.1], |_, light| *light = light.map(|v| 0.01 / v));
        assert!(sum.add(other, true).is_err());
    }

    /// Three files like those of a camera, and what its lens does.
    pub(crate) fn bracket(folder: &Path) -> (Vec<PathBuf>, crate::lens::Curve) {
        let color = ColorParams {
            wb: [2.0, 1.0, 1.5, 1.0],
            from_xyz: Some([[[0.8, -0.2, -0.1], [-0.5, 1.3, 0.2], [-0.1, 0.2, 0.6]]; 2]),
            scene_linear: true,
            camera: Name::new("Sony ILCE-7M4"),
            ..ColorParams::PICTURE
        };
        let lens = crate::lens::Curve::new(|r| [1.0 - 0.03 * r * r, 1.0 - 0.031 * r * r, 1.0 - 0.032 * r * r], |r| 1.0 + 0.4 * r * r);
        let mut files = Vec::new();
        for (name, shutter, exposure) in [("a", 100, 1.0), ("b", 1600, 0.0625), ("c", 25, 4.0)] {
            let exif = Exif {
                exposure_time: Some(Rational { n: 1, d: shutter }),
                fnumber: Some(Rational { n: 8, d: 1 }),
                iso_speed_ratings: Some(100),
                orientation: Some(6),
                date_time_original: Some("2026:12:30 10:20:30".into()),
                lens_model: Some("FE 28-70mm F3.5-5.6 OSS".into()),
                ..Default::default()
            };
            let metadata = RawMetadata {
                exif,
                make: "Sony".into(),
                model: "ILCE-7M4".into(),
                lens: None,
                unique_image_id: None,
                rating: None,
            };
            let pixels = photo(exposure, still, |_, _| ()).pixels;
            let preview = image::RgbImage::new(90, 60);
            let path = folder.join(format!("{name}.dng"));
            Dng { size: SIZE, pixels: &pixels, color, metadata, lens: Some(lens.clone()), preview }.write(&path).unwrap();
            // Nothing was lost on the way.
            let negative = Negative::new(RawFile::open(&path).unwrap().decode().unwrap()).unwrap();
            assert!(developed(&negative).unwrap() == pixels);
            files.push(path);
        }
        (files, lens)
    }

    /// Files like those of a camera, all the way to the finished one and back.
    #[test]
    fn a_merged_photo_is_a_raw_like_any_other() {
        let folder = std::env::temp_dir().join(format!("latent-merge-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let (files, lens) = bracket(&folder);
        let go = AtomicBool::new(false);
        let merged = hdr(&files, &go, &|_| ()).unwrap().unwrap();
        assert_eq!(merged.path, folder.join("a-HDR.dng"));
        assert!(merged.edits.highlights < 0.0, "{:?}", merged.edits);

        let file = RawFile::open(&merged.path).unwrap();
        let negative = Negative::new(file.decode().unwrap()).unwrap();
        for color in [negative.color, file.color().unwrap()] {
            assert!((color.headroom - 4.0).abs() < 0.03 && color.baseline.is_none(), "{color:?}");
            assert_eq!(color.camera.get(), "Sony ILCE-7M4");
            assert!(color.wb.iter().zip([2.0, 1.0, 1.5, 1.0]).all(|(a, b)| (a - b).abs() < 1e-3), "{color:?}");
        }
        let after = off(&developed(&negative).unwrap(), negative.color.headroom, |_, _| true);
        assert!(after[0] < 0.01 && after[1] < 0.06, "{after:?}");
        let shot = file.lenses();
        assert_eq!((shot.shot.shutter, shot.shot.iso, shot.shot.aperture), (0.01, 100, 8.0));
        assert_eq!(shot.shot.lens, ["FE 28-70mm F3.5-5.6 OSS"]);
        let again = shot.of_camera([720.0, 480.0]).unwrap();
        for r in [0.2, 0.6, 1.0] {
            assert!((again.gain_at(r) - lens.gain_at(r)).abs() < 1e-3);
            assert!(again.bend_at(r).iter().zip(lens.bend_at(r)).all(|(a, b)| (a - b).abs() < 3e-4));
        }
        let preview = file.preview().unwrap();
        assert!(preview.height() > preview.width(), "upright");
        assert!(file.facts().taken.is_some());

        // The next one gets another name, and none are left half finished.
        let next = hdr(&files[..2], &go, &|_| ()).unwrap().unwrap();
        assert_eq!(next.path, folder.join("a-HDR-2.dng"));
        assert!(hdr(&files, &AtomicBool::new(true), &|_| ()).unwrap().is_none());
        let same = hdr(&[files[0].clone(), files[0].clone()], &go, &|_| ()).unwrap_err();
        assert!(same.to_string().contains("same exposure"), "{same}");
        let names: Vec<_> = std::fs::read_dir(&folder).unwrap().flatten().map(|entry| entry.file_name()).collect();
        assert_eq!(names.len(), 5, "{names:?}");
        // Windows keeps files that are open.
        drop(file);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    /// Three exposures of a real raw in `LATENT_BRACKET`, "FILE|FOLDER", with noise. With
    /// `LATENT_HAND=1` they are turned and moved, and something in them moves.
    #[test]
    #[ignore = "makes files"]
    fn make_a_bracket() {
        let names = std::env::var("LATENT_BRACKET").unwrap();
        let (path, to) = names.split_once('|').unwrap();
        let (path, to) = (PathBuf::from(path), PathBuf::from(to));
        let hand = std::env::var("LATENT_HAND").is_ok();
        let file = RawFile::open(&path).unwrap();
        let negative = Negative::new(file.decode().unwrap()).unwrap();
        let size = [negative.width as usize, negative.height as usize];
        let lens = file.lenses().measured(&negative).of_camera(size.map(|side| side as f32));
        let base = Frame { size, pixels: developed(&negative).unwrap(), exposure: 1.0, gain: 1.0, white: [1.0; 3] };
        std::fs::create_dir_all(&to).unwrap();
        for (n, stops) in [0i32, 2, 4].into_iter().enumerate() {
            let exposure = 2f32.powi(stops);
            let angle = if hand { [0.0f32, 0.004, -0.003][n] } else { 0.0 };
            let (sin, cos) = angle.sin_cos();
            let (cx, cy) = (size[0] as f32 / 2.0, size[1] as f32 / 2.0);
            let pixels: Vec<[f16; 3]> = (0..size[0] * size[1]).into_par_iter().map(|i| {
                let (x, y) = ((i % size[0]) as f32, (i / size[0]) as f32);
                let mut there = [x, y];
                if hand {
                    // A piece of something else, at another place each time.
                    let (l, t) = (cx + [0.0, 500.0, 900.0][n], cy);
                    if (l..l + 300.0).contains(&x) && (t..t + 600.0).contains(&y) {
                        there = [x - l + 400.0, y - t + cy * 1.2];
                    } else {
                        let (u, v) = (x - cx, y - cy);
                        there = [u * cos - v * sin + cx + n as f32 * 13.3, u * sin + v * cos + cy - n as f32 * 8.6];
                    }
                }
                let there = [there[0].clamp(0.0, size[0] as f32 - 1.0), there[1].clamp(0.0, size[1] as f32 - 1.0)];
                let (px, _) = sample(&base, there, false).unwrap();
                let mut random = Random((i as u32).wrapping_mul(2654435761) ^ (n as u32 * 77777 + 1));
                (0..5).for_each(|_| { random.next(); });
                px.map(|v| {
                    let v = v * exposure;
                    let v = if v > 0.98 * exposure { 1.0 } else { v };
                    f16::from_f32((v + (v.max(0.0) * 3e-5 + 1e-7).sqrt() * random.next()).min(1.0))
                })
            }).collect();
            let mut metadata = file.metadata().unwrap();
            metadata.exif.exposure_time = Some(Rational { n: 1, d: 1600 >> stops });
            metadata.exif.fnumber = Some(Rational { n: 8, d: 1 });
            Dng { size, pixels: &pixels, color: negative.color, metadata, lens: lens.clone(), preview: image::RgbImage::new(90, 60) }.write(&to.join(format!("{n}.dng"))).unwrap();
        }
    }
}

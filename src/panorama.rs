//! Puts photos that were taken next to each other together into one large one.
//!
//! First a small copy of each photo is enough to find out where the camera looked (`corners.rs`, `stitch.rs`), where
//! one photo ends and the next begins, and how to make them equally bright there (`seams.rs`). Then the photos are
//! developed again, one after the other, and put to their places. Everything is in linear colors of the camera, and
//! what the lens did is undone, so nothing else has to do that again.

use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use anyhow::{Context, Result, ensure};
use half::f16;
use rayon::prelude::*;

use crate::{
    align,
    corners::{self, Corner, Light},
    crop::Crop,
    dng::{Dng, MOST_HEADROOM},
    edits::{self, Edits},
    folder,
    lens::{Curve, Table},
    merge::{self, Frame, Merged},
    raw::{ColorParams, Flips, Negative, RawFile, RawFrame, open_picture},
    seams::{self, Layer, NOBODY},
    stitch::{self, Eye, Pair, Shape, Turn, View},
};

/// More than a full circle needs, and all pairs of them are compared.
pub const MOST_PHOTOS: usize = 20;
/// Pixels of a photo for each one in the copy that shows where the camera looked, in both directions.
const STEP: usize = 4;
/// Pixels of the panorama for each one in the copy that the seams are made with.
const ROUGH: usize = 8;
/// What is added before taking logarithms, so that noise in the dark means little.
const DARK: f32 = 0.002;

/// Whether there is something to merge.
pub fn is_possible(photos: &[PathBuf]) -> bool {
    (2..=MOST_PHOTOS).contains(&photos.len())
}

/// A photo in small, in linear colors of the camera.
struct Small {
    size: [usize; 2],
    pixels: Vec<[f16; 3]>,
    /// Pixels of the photo for each one here.
    step: f64,
    /// How far the first one is moved from the corner of the photo, in pixels of it.
    shift: [f64; 2],
}

impl Small {
    fn new(negative: &Negative) -> Result<Self> {
        let (width, height) = (negative.width as usize, negative.height as usize);
        let size = [width / STEP, height / STEP];
        let mut small = Self { size, pixels: Vec::new(), step: STEP as f64, shift: [0.0; 2] };
        // Four blocks of the sensor are one pixel here, so nothing has to be demosaiced.
        if let Some(mosaic) = negative.mosaic() {
            let blocks = STEP / 2;
            let one = |i: usize| {
                let (x, y) = (i % size[0] * blocks, i / size[0] * blocks);
                let mut sum = [0.0; 3];
                for (dx, dy) in (0..blocks).flat_map(|dy| (0..blocks).map(move |dx| (dx, dy))) {
                    let [r, g, h, b] = mosaic.block((x + dx) as i64, (y + dy) as i64);
                    sum = [sum[0] + r, sum[1] + (g + h) / 2.0, sum[2] + b];
                }
                sum.map(|v| f16::from_f32(v / (blocks * blocks) as f32))
            };
            small.pixels = (0..size[0] * size[1]).into_par_iter().map(one).collect();
            small.shift = mosaic.offset.map(|v| -(v as f64));
            return Ok(small);
        }
        let mut sums = vec![[0.0f32; 3]; size[0] * size[1]];
        negative.develop(|top, rows| {
            for (y, row) in rows.chunks_exact(width).enumerate() {
                let to = (top as usize + y) / STEP;
                if to < size[1] {
                    let to = &mut sums[to * size[0]..][..size[0]];
                    to.par_iter_mut().zip(row.par_chunks_exact(STEP)).for_each(|(sum, from)| {
                        from.iter().for_each(|px| (0..3).for_each(|c| sum[c] += px[c].to_f32()));
                    });
                }
            }
            Ok(())
        })?;
        small.pixels = sums.par_iter().map(|sum| sum.map(|v| f16::from_f32(v / (STEP * STEP) as f32))).collect();
        Ok(small)
    }

    fn half(&self) -> Self {
        let size = self.size.map(|side| side / 2);
        let one = |i: usize| {
            let at = i / size[0] * 2 * self.size[0] + i % size[0] * 2;
            let four = [0, 1, self.size[0], self.size[0] + 1].map(|d| self.pixels[at + d]);
            std::array::from_fn(|c| f16::from_f32(four.iter().map(|px| px[c].to_f32()).sum::<f32>() / 4.0))
        };
        let pixels = (0..size[0] * size[1]).into_par_iter().map(one).collect();
        Self { size, pixels, step: self.step * 2.0, shift: self.shift }
    }

    /// At a place in pixels of the photo. `None` outside.
    fn at(&self, full: [f64; 2]) -> Option<[f32; 3]> {
        let [x, y] = [0, 1].map(|i| ((full[i] - self.shift[i] + 0.5) / self.step - 0.5) as f32);
        let [width, height] = self.size;
        if !(x >= -0.5 && y >= -0.5 && x <= width as f32 - 0.5 && y <= height as f32 - 0.5) {
            return None;
        }
        let (x, y) = (x.clamp(0.0, (width - 1) as f32), y.clamp(0.0, (height - 1) as f32));
        let (left, top) = ((x as usize).min(width - 2), (y as usize).min(height - 2));
        let (a, b) = (x - left as f32, y - top as f32);
        let [p, q, r, s] = [0, 1, width, width + 1].map(|d| self.pixels[top * width + left + d].map(f16::to_f32));
        Some(std::array::from_fn(|c| {
            let (above, below) = (p[c] + (q[c] - p[c]) * a, r[c] + (s[c] - r[c]) * a);
            above + (below - above) * b
        }))
    }
}

/// How places in the panorama belong to pixels of a photo.
#[derive(Clone)]
struct Lay {
    size: [usize; 2],
    turned: Flips,
    lens: Option<Arc<Table>>,
}

impl Lay {
    /// Pixels in half the diagonal.
    fn radius(&self) -> f64 {
        (self.size[0] as f64).hypot(self.size[1] as f64) / 2.0
    }

    /// Where the corner of the upright photo is.
    fn half(&self) -> [f64; 2] {
        let (width, height) = self.turned.display_size(self.size[0] as u32, self.size[1] as u32);
        [width, height].map(|side| f64::from(side) / 2.0 / self.radius())
    }

    /// From a place as in `stitch.rs` to pixels of the stored photo: for red, green and blue. And how much brighter
    /// it has to be.
    fn pixels(&self, place: [f64; 2]) -> ([[f32; 2]; 3], f32) {
        // Turning around the middle, without rounding.
        let [x, y] = if self.turned.transpose { [place[1], place[0]] } else { place };
        let way = [if self.turned.horizontal { -x } else { x }, if self.turned.vertical { -y } else { y }];
        let radius = self.radius();
        let size = self.size.map(|side| side as f64);
        let Some(lens) = &self.lens else {
            return ([std::array::from_fn(|i| (way[i] * radius + size[i] / 2.0 - 0.5) as f32); 3], 1.0);
        };
        // The middle of a lens may be next to that of the photo.
        let middle = [0, 1].map(|i| (f64::from(lens.center[i]) - 0.5) * size[i] / radius);
        let away = [0, 1].map(|i| way[i] - middle[i]);
        let [r, g, b, gain] = lens.at(away[0].hypot(away[1]) as f32);
        let at = |bend: f32| std::array::from_fn(|i| ((middle[i] + away[i] * f64::from(bend)) * radius + size[i] / 2.0 - 0.5) as f32);
        ([at(r), at(g), at(b)], gain)
    }

    /// How many pixels it is to the border of the photo. Less than 0 outside.
    fn inside(&self, [x, y]: [f32; 2]) -> f32 {
        let [width, height] = self.size.map(|side| side as f32);
        (x + 0.5).min(y + 0.5).min(width - 0.5 - x).min(height - 0.5 - y)
    }
}

/// What is known about a photo after the first look.
struct Photo {
    path: PathBuf,
    lay: Lay,
    small: Small,
    corners: [Vec<Corner>; 2],
    /// How much brighter the same light is in it than in others, by the settings of the camera.
    exposure: f32,
    /// The same, as it is shown. Different for merged photos, which know more light than they show.
    shown: f32,
    /// In units of half the diagonal, if the camera knows.
    focal: Option<f64>,
    color: ColorParams,
}

/// If the camera doesn't say anything: like 35 mm on a full frame.
const USUAL_FOCAL: f64 = 1.62;

impl Photo {
    fn new(path: &Path) -> Result<Self> {
        let name = folder::name(path);
        ensure!(open_picture(path).is_none(), "{name} isn't a raw photo. Panoramas are made of raws");
        let file = RawFile::open(path).with_context(|| name.clone())?;
        let negative = Negative::new(file.decode()?).with_context(|| name.clone())?;
        let color = negative.color;
        ensure!(color.from_xyz.is_some() && negative.is_rgb(), "Photos of this camera can't be merged");
        let size = [negative.width as usize, negative.height as usize];
        let lenses = file.lenses().measured(&negative);
        let lens = lenses.table(&edits::Lens::default(), size.map(|side| side as f32));
        let shot = &lenses.shot;
        // Lenses without contacts say nothing, and then it is hopefully the same for all.
        let known = |v: f32| if v > 0.0 { v } else { 1.0 };
        let shown = known(shot.shutter) * known(shot.iso as f32) / known(shot.aperture).powi(2);
        // Half the diagonal of 36 x 24 mm.
        let focal = (shot.focal_35 > 0.0).then(|| f64::from(shot.focal_35) / 21.63);
        let lay = Lay { size, turned: negative.orientation, lens };
        let small = Small::new(&negative)?;
        drop(negative);
        let light = seen(&small, &lay, focal.unwrap_or(USUAL_FOCAL));
        let corners = [light.corners(), light.half().corners()];
        let small = small.half();
        Ok(Self { path: path.to_owned(), lay, small, corners, exposure: shown * color.unit(), shown, focal, color })
    }

    /// Where a corner is, by the size it was found in.
    fn place(&self, corner: &Corner, level: usize) -> [f64; 2] {
        let by = (1 << level) as f32;
        let (sphere, _) = sphere(&self.lay, self.focal.unwrap_or(USUAL_FOCAL));
        let way = sphere(corner.at.map(|v| f64::from((v + 0.5) * by - 0.5)));
        way.expect("corners are inside")
    }
}

/// Lays the photo on the inside of a ball around the camera. There things keep their shape when the camera turns, also
/// at the sides of wide lenses. Gives the place for a pixel of it, and its size.
fn sphere(lay: &Lay, focal: f64) -> (impl Fn([f64; 2]) -> Option<[f64; 2]> + Sync, [usize; 2]) {
    let half = lay.half();
    let scale = lay.radius() * focal / STEP as f64;
    let most = half.map(|v| (v / focal).atan());
    let size = most.map(|v| (v * scale * 2.0) as usize);
    let place = move |[x, y]: [f64; 2]| {
        let across = (x + 0.5) / scale - most[0];
        let down = (y + 0.5) / scale - most[1];
        let place = [across.tan() * focal, down.tan() / across.cos() * focal];
        (place[0].abs() < half[0] && place[1].abs() < half[1]).then_some(place)
    };
    (place, size)
}

/// The brightness of a photo as it is for `corners.rs`.
fn seen(small: &Small, lay: &Lay, focal: f64) -> Light {
    let (place, size) = sphere(lay, focal);
    let one = |i: usize| {
        let place = place([(i % size[0]) as f64, (i / size[0]) as f64])?;
        let ([_, at, _], gain) = lay.pixels(place);
        let px = small.at(at.map(f64::from))?;
        Some((gray(px).max(0.0) * gain + DARK).log2())
    };
    Light { size, values: (0..size[0] * size[1]).into_par_iter().map(|i| one(i).unwrap_or(f32::NAN)).collect() }
}

fn gray([r, g, b]: [f32; 3]) -> f32 {
    0.25 * r + 0.5 * g + 0.25 * b
}

/// Everything that is decided before the photos are put together.
struct Plan {
    eye: Eye,
    view: View,
    photos: Vec<Photo>,
    turns: Vec<Turn>,
    /// The small copy for the seams.
    rough: View,
    owners: Vec<u8>,
    /// How much brighter each photo gets at each place, for each color. After `exposure`.
    gains: Vec<Vec<[f16; 3]>>,
}

/// Finds out where all photos belong.
fn plan(mut photos: Vec<Photo>, shape: Option<Shape>) -> Result<Plan> {
    let count = photos.len();
    let numbers: Vec<[usize; 2]> = (0..count).flat_map(|a| (a + 1..count).map(move |b| [a, b])).collect();
    let pair = |both: &[usize; 2]| {
        let [a, b] = both.map(|i| &photos[i]);
        let places = (0..2).flat_map(|level| {
            let same = corners::same(&a.corners[level], &b.corners[level]);
            same.into_iter().map(move |[i, j]| [a.place(&a.corners[level][i], level), b.place(&b.corners[level][j], level)])
        });
        Pair { photos: *both, places: places.collect() }
    };
    let pairs: Vec<Pair> = numbers.par_iter().map(pair).collect();
    let mut focals: Vec<f32> = photos.iter().filter_map(|photo| photo.focal).map(|v| v as f32).collect();
    let focal = align::median(&mut focals).map(f64::from);
    let found = stitch::find(count, &pairs, focal);
    let found = found.context("Nothing in these photos looks the same. Panoramas need photos that overlap by a third or so")?;
    if let Some(i) = found.turns.iter().position(Option::is_none) {
        anyhow::bail!("{} doesn't overlap with the others", folder::name(&photos[i].path));
    }
    let mut turns: Vec<Turn> = found.turns.into_iter().flatten().collect();
    stitch::level(&mut turns);
    let (half, radius) = (photos[0].lay.half(), photos[0].lay.radius());
    let view = View::around(&found.eye, &mut turns, half, radius, shape)?;

    let rough = view.smaller(ROUGH);
    let eye = found.eye;
    let shrunk = radius * eye.focal / view.scale;
    let mut layers: Vec<Layer> = photos.iter().zip(&turns).map(|(photo, turn)| layer(photo, turn, &eye, &rough, shrunk)).collect();
    photos.iter_mut().for_each(|photo| photo.corners = Default::default());
    // Cameras round, and a lens isn't open exactly as far as it says.
    let more = brightness(&layers);
    for ((photo, layer), more) in photos.iter_mut().zip(&mut layers).zip(more) {
        photo.exposure *= more.exp2();
        layer.light.par_iter_mut().for_each(|light| *light = light.map(|v| f16::from_f32(v.to_f32() - more)));
    }
    let owners = seams::owners(&layers, rough.size);
    let all = seams::blended(&layers, &owners, rough.size);
    // Something else next to a seam isn't a reason to make it much brighter.
    let gain = |layer: &Layer| {
        let one = |(i, light): (usize, &[f16; 3])| {
            if layer.inside[i] > 0.0 {
                std::array::from_fn(|c| f16::from_f32((all[i][c] - light[c].to_f32()).clamp(-1.0, 1.0).exp2()))
            } else {
                [f16::ONE; 3]
            }
        };
        layer.light.par_iter().enumerate().map(one).collect()
    };
    let gains = layers.iter().map(gain).collect();
    Ok(Plan { eye, view, photos, turns, rough, owners, gains })
}

/// Where a photo is in the small panorama. `shrunk`: pixels of the photo for one of the large panorama.
fn layer(photo: &Photo, turn: &Turn, eye: &Eye, rough: &View, shrunk: f64) -> Layer {
    let back = stitch::back(turn);
    let width = rough.size[0];
    // What is between two places here has to be inside as well, with all that is needed around it.
    let rim = (ROUGH as f64 * shrunk * 1.5) as f32 + 3.0;
    let one = |i: usize| {
        let place = eye.place(stitch::turned(&back, rough.way([(i % width) as f64, (i / width) as f64])))?;
        let ([_, at, _], gain) = photo.lay.pixels(place);
        let inside = photo.lay.inside(at) - rim;
        let px = photo.small.at(at.map(f64::from)).filter(|_| inside > 0.0)?;
        Some((px.map(|v| f16::from_f32(((v.max(0.0) * gain + DARK) / photo.exposure).log2())), inside))
    };
    let (light, inside) = (0..width * rough.size[1]).into_par_iter().map(|i| one(i).unwrap_or(([f16::ZERO; 3], 0.0))).unzip();
    Layer { light, inside }
}

/// By how many stops each photo is brighter than its settings say.
fn brightness(layers: &[Layer]) -> Vec<f32> {
    let count = layers.len();
    // All of it is only about differences, so somebody has to say that they are small.
    let mut sums = vec![vec![0.0; count]; count];
    let mut right = vec![0.0; count];
    (0..count).for_each(|i| sums[i][i] = 1e-3);
    for a in 0..count {
        for b in a + 1..count {
            let (first, second) = (&layers[a], &layers[b]);
            let both = (0..first.inside.len()).into_par_iter().filter(|i| first.inside[*i] > 0.0 && second.inside[*i] > 0.0);
            let mut apart: Vec<f32> = both.map(|i| second.light[i][1].to_f32() - first.light[i][1].to_f32()).collect();
            if apart.len() < 100 {
                continue;
            }
            let weight = (apart.len() as f64).sqrt();
            let Some(apart) = align::median(&mut apart).map(f64::from).filter(|v| v.abs() < 3.0) else { continue };
            sums[a][a] += weight;
            sums[b][b] += weight;
            sums[a][b] -= weight;
            sums[b][a] -= weight;
            right[a] -= weight * apart;
            right[b] += weight * apart;
        }
    }
    stitch::solve(sums, right).map_or_else(|| vec![0.0; count], |all| all.into_iter().map(|v| v as f32).collect())
}

impl Plan {
    /// Adds what is seen of photo `n`. `unit` is the exposure whose 1 is 1 in the panorama.
    fn add(&self, n: usize, frame: &Frame, unit: f32, to: &mut [[f16; 3]]) {
        let (photo, turn) = (&self.photos[n], stitch::back(&self.turns[n]));
        let by = unit / photo.exposure;
        let apart = photo.lay.lens.as_ref().is_some_and(|lens| lens.fringes);
        // If the panorama is smaller than the photos, more than one place belongs to each pixel.
        let fine = (photo.lay.radius() * self.eye.focal / self.view.scale - 0.15).ceil().clamp(1.0, 6.0) as usize;
        let white = {
            let wb = photo.color.wb;
            let most = wb[..3].iter().fold(0.0f32, |a, b| a.max(*b));
            move |mut px: [f32; 3]| {
                // Where a color is blown out it was at least as bright as the others, or a photo with less light
                // next to it would make it pink.
                let clipped = px.map(|v| ((v - 0.97) / 0.025).clamp(0.0, 1.0));
                if clipped.iter().any(|v| *v > 0.0) {
                    let light = (0..3).map(|c| px[c] * wb[c]).fold(0.0, f32::max).min(most);
                    (0..3).for_each(|c| px[c] += (light / wb[c] - px[c]).max(0.0) * clipped[c]);
                }
                px
            }
        };
        let [width, _] = self.view.size;
        let (small, last) = (self.rough.size, self.rough.size.map(|side| side - 1));
        let mine = n as u8;
        let ends: Vec<(usize, usize)> = (0..small[1])
            .map(|y| {
                let row = &self.owners[y * small[0]..][..small[0]];
                match (row.iter().position(|who| *who == mine), row.iter().rposition(|who| *who == mine)) {
                    (Some(from), Some(to)) => (from.saturating_sub(1), to + 2),
                    _ => (usize::MAX, 0),
                }
            })
            .collect();
        to.par_chunks_mut(width).enumerate().for_each(|(y, row)| {
            let v = ((y as f32 + 0.5) / ROUGH as f32 - 0.5).clamp(0.0, last[1] as f32);
            let near = [v as usize, (v as usize + 1).min(last[1])];
            let from = ends[near[0]].0.min(ends[near[1]].0);
            let until = ends[near[0]].1.max(ends[near[1]].1);
            if from >= until {
                return;
            }
            // The rest of the last small one belongs to it.
            let until = if until > last[0] { width } else { until * ROUGH };
            for (x, to) in row.iter_mut().enumerate().take(until).skip(from * ROUGH) {
                let u = ((x as f32 + 0.5) / ROUGH as f32 - 0.5).clamp(0.0, last[0] as f32);
                // How much of it is from this photo, and of all.
                let (left, a, b) = (u as usize, u.fract(), v.fract());
                let right = (left + 1).min(last[0]);
                let (mut share, mut all, mut gain) = (0.0, 0.0, [0.0; 3]);
                for (row, by_row) in [(near[0], 1.0 - b), (near[1], b)] {
                    for (column, by_column) in [(left, 1.0 - a), (right, a)] {
                        let (i, part) = (row * small[0] + column, by_row * by_column);
                        if self.owners[i] != NOBODY {
                            all += part;
                        }
                        if self.owners[i] == mine {
                            share += part;
                        }
                        let here = self.gains[n][i];
                        (0..3).for_each(|c| gain[c] += here[c].to_f32() * part);
                    }
                }
                if share <= 0.0 {
                    continue;
                }
                let (mut sum, mut count) = ([0.0; 3], 0.0);
                for i in 0..fine * fine {
                    let at = [(x, i % fine), (y, i / fine)].map(|(v, i)| v as f64 + (i as f64 + 0.5) / fine as f64 - 0.5);
                    let Some(place) = self.eye.place(stitch::turned(&turn, self.view.way(at))) else { continue };
                    let ([r, g, b], brighter) = photo.lay.pixels(place);
                    let Some((mut px, _)) = merge::sample(frame, g, false) else { continue };
                    if apart {
                        for (c, at) in [(0, r), (2, b)] {
                            if let Some((there, _)) = merge::sample(frame, at, false) {
                                px[c] = there[c];
                            }
                        }
                    }
                    let px = white(px);
                    (0..3).for_each(|c| sum[c] += px[c] * brighter);
                    count += 1.0;
                }
                if count > 0.0 {
                    let by = by * share / all / count;
                    *to = std::array::from_fn(|c| f16::from_f32(to[c].to_f32() + sum[c] * gain[c] * by));
                }
            }
        });
    }

    /// The largest part without empty corners.
    fn crop(&self) -> Crop {
        let [width, height] = self.rough.size;
        let full = |x: usize, y: usize| {
            let (x, y) = (x.max(1), y.max(1));
            x + 1 < width
                && y + 1 < height
                && (y - 1..=y + 1).all(|v| (x - 1..=x + 1).all(|u| self.owners[v * width + u] != NOBODY))
        };
        let [left, top, right, bottom] = seams::largest(full, [width, height]);
        if (right - left) * (bottom - top) * 5 < width * height {
            return Crop::default();
        }
        let share = |v: usize, i: usize| ((v * ROUGH) as f32 / self.view.size[i] as f32).min(1.0);
        Crop { rect: [share(left, 0), share(top, 1), share(right, 0), share(bottom, 1)], ..Default::default() }
    }
}

/// Merges `photos` into a new file next to them. `None` if it was stopped.
pub fn merge(photos: &[PathBuf], shape: Option<Shape>, stop: &AtomicBool, progress: &dyn Fn(f32)) -> Result<Option<Merged>> {
    ensure!(photos.len() >= 2, "Select two or more photos that overlap");
    ensure!(photos.len() <= MOST_PHOTOS, "Select {MOST_PHOTOS} photos at most");
    let is_stopped = || stop.load(Ordering::Relaxed);
    // The second look takes longer than the first, and writing it down like one more.
    let steps = photos.len() as f32 * 3.0 + 3.0;
    let mut all: Vec<Photo> = Vec::new();
    for (i, path) in photos.iter().enumerate() {
        if is_stopped() {
            return Ok(None);
        }
        let photo = Photo::new(path)?;
        let name = folder::name(path);
        if let Some(first) = all.first() {
            ensure!(photo.color.camera == first.color.camera && photo.lay.size == first.lay.size, "{name} is from another camera, or has another size");
            ensure!(photo.lay.turned == first.lay.turned, "{name} was taken with the camera held in another way");
        }
        all.push(photo);
        progress((i + 1) as f32 / steps);
    }
    let mut plan = plan(all, shape)?;
    let done = photos.len() as f32 + 1.0;
    progress(done / steps);

    // What a photo with the least exposure can still show has to fit.
    let unit = plan.photos.iter().map(|photo| photo.exposure).fold(f32::INFINITY, f32::min);
    let mut shown: Vec<f32> = plan.photos.iter().map(|photo| photo.shown).collect();
    let shown = align::median(&mut shown).unwrap_or(unit);
    let size = plan.view.size;
    let mut pixels = vec![[f16::ZERO; 3]; size[0] * size[1]];
    for n in 0..photos.len() {
        if is_stopped() {
            return Ok(None);
        }
        if plan.owners.contains(&(n as u8)) {
            let negative = Negative::new(RawFile::open(&plan.photos[n].path)?.decode()?)?;
            let frame = Frame { size: plan.photos[n].lay.size, pixels: merge::developed(&negative)?, exposure: 1.0, gain: 1.0, white: [1.0; 3] };
            drop(negative);
            plan.add(n, &frame, unit, &mut pixels);
        }
        plan.gains[n] = Vec::new();
        progress((done + 2.0 * (n + 1) as f32) / steps);
    }
    if is_stopped() {
        return Ok(None);
    }
    // More than that is as bright as it gets.
    pixels.par_iter_mut().for_each(|px| *px = px.map(|v| f16::from_f32(v.to_f32().min(1.0))));

    let first = &plan.photos[photos.len() / 2];
    let mut color = first.color;
    color.headroom = (shown / unit).log2();
    ensure!((0.0..=MOST_HEADROOM).contains(&color.headroom), "The exposures of these photos are too far apart");
    let mut metadata = RawFile::open(&first.path)?.metadata()?;
    metadata.exif.orientation = Some(1);
    let edits = Edits { crop: plan.crop(), ..Default::default() };
    let small = RawFrame { color, orientation: Flips::default(), camera: String::new(), ..merge::shrunk(&pixels, size, 2048) };
    let preview = small.render(2048, &Edits::default());
    let path = merge::free_name(&plan.photos[0].path, "Panorama");
    // A lens that does nothing, so that nobody looks for one that fits its name.
    let lens = Some(Curve::new(|_| [1.0; 3], |_| 1.0));
    Dng { size, pixels: &pixels, color, metadata, lens, preview }.write(&path)?;
    progress(1.0);
    Ok(Some(Merged { path, edits, moved: false, called: "Merged to a panorama" }))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::{
        edits::Name,
        merge::tests::{Random, light},
        stitch::{Way, tests::looking},
    };
    use rawler::{decoders::RawMetadata, exif::Exif, formats::tiff::Rational};

    const SIZE: [usize; 2] = [1200, 800];
    /// Pixels for one radian.
    const FOCAL: f64 = 1000.0;

    /// Stones all around, up to 45 degrees up and down.
    fn scene([x, y, z]: Way) -> [f32; 3] {
        let at = [(x.atan2(z) * FOCAL + 5000.0) as f32, (y.asin() * FOCAL + 900.0) as f32];
        const PLACES: [[f32; 2]; 5] = [[0.0, 0.0], [-0.6, -0.3], [0.3, -0.6], [0.6, 0.3], [-0.3, 0.6]];
        let v = PLACES.iter().map(|[dx, dy]| light([at[0] + dx, at[1] + dy])).sum::<f32>() / 5.0;
        // Without the bright window that is in there once.
        let v = v.min(0.6);
        [v * 0.6, v, v * 0.8]
    }

    fn lens() -> Curve {
        Curve::new(|r| [1.0 - 0.05 * r * r, 1.0 - 0.052 * r * r, 1.0 - 0.054 * r * r], |r| 1.0 + 0.6 * r * r)
    }

    /// What a camera sees that is held like `turned` says, by the direction of each color.
    fn seen_by(turn: &Turn, size: [usize; 2], turned: Flips, focal: f64, exposure: f32, lens: &Curve, scene: &(dyn Fn(Way) -> [f32; 3] + Sync)) -> Vec<[f16; 3]> {
        let upright = turned.display_size(size[0] as u32, size[1] as u32);
        let upright = [upright.0, upright.1].map(f64::from);
        let table = lens.table(&edits::Lens::default(), size.map(|side| side as f32));
        let full = size.map(|side| side as f64);
        let one = |i: usize| {
            let at = [(i % size[0]) as f64 + 0.5, (i / size[0]) as f64 + 0.5];
            let unit = [0, 1].map(|i| (at[i] / full[i]) as f32);
            // Close enough for all three: they are only a pixel or two apart.
            let place = table.corrected(unit);
            let r = ((place[0] - 0.5) * table.units[0]).hypot((place[1] - 0.5) * table.units[1]);
            let [red, green, blue, gain] = table.at(r);
            let mut random = Random((i as u32).wrapping_mul(2654435761) ^ (exposure * 777.0) as u32);
            (0..5).for_each(|_| _ = random.next());
            std::array::from_fn(|c| {
                let by = f64::from(green / [red, green, blue][c]);
                let there = [0, 1].map(|i| ((f64::from(place[i]) - 0.5) * by + 0.5) as f32);
                let there = turned.stored_to_upright(there);
                let [x, y] = [0, 1].map(|i| (f64::from(there[i]) - 0.5) * upright[i]);
                let length = (x * x + y * y + focal * focal).sqrt();
                let v = scene(stitch::turned(turn, [x / length, y / length, focal / length]))[c] * exposure / gain;
                f16::from_f32((v + (v * 2e-5 + 1e-8).sqrt() * random.next()).min(1.0))
            })
        };
        (0..size[0] * size[1]).into_par_iter().map(one).collect()
    }

    fn write(path: &Path, size: [usize; 2], orientation: u16, pixels: &[[f16; 3]], shutter: u32, lens: Curve) {
        let color = ColorParams {
            wb: [2.0, 1.0, 1.5, 1.0],
            from_xyz: Some([[[0.8, -0.2, -0.1], [-0.5, 1.3, 0.2], [-0.1, 0.2, 0.6]]; 2]),
            scene_linear: true,
            camera: Name::new("Sony ILCE-7M4"),
            ..ColorParams::PICTURE
        };
        let exif = Exif {
            exposure_time: Some(Rational { n: 1, d: shutter }),
            fnumber: Some(Rational { n: 8, d: 1 }),
            iso_speed_ratings: Some(100),
            orientation: Some(orientation),
            date_time_original: Some("2026:12:30 10:20:30".into()),
            ..Default::default()
        };
        let metadata = RawMetadata { exif, make: "Sony".into(), model: "ILCE-7M4".into(), lens: None, unique_image_id: None, rating: None };
        let preview = image::RgbImage::new(90, 60);
        Dng { size, pixels, color, metadata, lens: Some(lens), preview }.write(path).unwrap();
    }

    /// Photos that look there, not equally bright.
    fn photos(folder: &Path, turns: &[Turn], orientation: u16) -> Vec<PathBuf> {
        let one = |(i, turn): (usize, &Turn)| {
            let file = folder.join(format!("{}.dng", char::from(b'a' + i as u8)));
            // The second one is darker, and the third a bit more than it says.
            let (shutter, exposure) = [(100, 1.0), (200, 0.5), (100, 1.06)][i % 3];
            let pixels = seen_by(turn, SIZE, Flips::from_exif(orientation), FOCAL, exposure, &lens(), &scene);
            write(&file, SIZE, orientation, &pixels, shutter, lens());
            file
        };
        turns.iter().enumerate().map(one).collect()
    }

    /// Three photos from left to right, held by hand.
    pub(crate) fn row(folder: &Path) -> (Vec<PathBuf>, Vec<Turn>) {
        let turns = [(0.0, 1.0, 1.0), (32.0, -2.0, -1.5), (63.0, 2.0, 0.5)].map(|(aside, up, roll)| looking(aside, up, roll));
        (photos(folder, &turns, 1), turns.into())
    }

    fn folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("latent-panorama-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    /// Merges them and compares every pixel inside with what was there.
    fn check(files: &[PathBuf], turns: &[Turn], shape: Shape) -> Merged {
        let plan = plan(files.iter().map(|file| Photo::new(file).unwrap()).collect(), None).unwrap();
        assert_eq!(plan.view.shape, shape);
        let radius = plan.photos[0].lay.radius();
        eprintln!("{:?} {:?}", plan.eye, plan.view);
        assert!((plan.eye.focal * radius / FOCAL - 1.0).abs() < 0.015, "{:?}", plan.eye);
        for (i, photo) in plan.photos.iter().enumerate() {
            let (is, wanted) = (photo.exposure / plan.photos[0].exposure, [1.0, 0.5, 1.06][i % 3]);
            assert!((is / wanted - 1.0).abs() < 0.02, "{is} instead of {wanted}");
        }

        let merged = merge(files, None, &AtomicBool::new(false), &|_| ()).unwrap().unwrap();
        let file = RawFile::open(&merged.path).unwrap();
        let negative = Negative::new(file.decode().unwrap()).unwrap();
        assert_eq!([negative.width as usize, negative.height as usize], plan.view.size);
        assert_eq!(negative.orientation, Flips::default());
        // Shown as bright as most of them were, and the lens isn't corrected again.
        assert!((negative.color.headroom - 1.0).abs() < 0.05, "{}", negative.color.headroom);
        let again = file.lenses().measured(&negative).table(&edits::Lens::default(), plan.view.size.map(|side| side as f32));
        let bent = again.map_or(0.0, |table| table.points.iter().flatten().map(|v| (v - 1.0).abs()).fold(0.0, f32::max));
        assert!(bent < 1e-4, "{bent}");

        let pixels = merge::developed(&negative).unwrap();
        let world = stitch::then(&turns[1], &stitch::back(&plan.turns[1]));
        let [width, height] = plan.view.size;
        let rect = merged.edits.crop.rect;
        assert!((rect[2] - rect[0]) * (rect[3] - rect[1]) > 0.6, "{rect:?}");
        let inside = |x: usize, y: usize| {
            let at = [x as f32 / width as f32, y as f32 / height as f32];
            (0..2).all(|i| (rect[i]..rect[i + 2]).contains(&at[i]))
        };
        // The whole may be a hair wider than it was, so what is up to five pixels away counts too.
        // At the seams that makes less than a tenth of a pixel.
        let places: Vec<usize> = (0..width * height).step_by(97).filter(|i| inside(i % width, i / width)).collect();
        let mut off: Vec<f32> = places.par_iter().map(|i| {
            let is = pixels[*i].map(|v| v.to_f32() * negative.color.headroom.exp2());
            let near = (-5..=5).flat_map(|dy| (-5..=5).map(move |dx| [dx, dy].map(f64::from)));
            let apart = near.map(|[dx, dy]| {
                let way = plan.view.way([(i % width) as f64 + dx, (i / width) as f64 + dy]);
                let wanted = scene(stitch::turned(&world, way));
                (0..3).map(|c| (is[c] / wanted[c] - 1.0).abs()).fold(0.0, f32::max)
            });
            apart.fold(f32::INFINITY, f32::min)
        }).collect();
        off.sort_by(f32::total_cmp);
        let [half, most] = [off[off.len() / 2], off[off.len() * 99 / 100]];
        eprintln!("{half} {most}");
        assert!(half < 0.03 && most < 0.2, "{half} {most}");
        merged
    }

    #[test]
    fn upright_photos_become_one() {
        let folder = folder("upright");
        let turns = [(0.0, 3.0, 0.5), (21.0, 1.0, -1.0), (42.0, 2.0, 1.0)].map(|(aside, up, roll)| looking(aside, up, roll));
        let files = photos(&folder, &turns, 6);
        check(&files, &turns, Shape::Cylinder);
        let error = {
            let flat = folder.join("flat.dng");
            write(&flat, SIZE, 1, &vec![[f16::from_f32(0.2); 3]; SIZE[0] * SIZE[1]], 100, lens());
            merge(&[files[0].clone(), flat], None, &AtomicBool::new(false), &|_| ()).unwrap_err().to_string()
        };
        assert!(error.contains("held in another way"), "{error}");
        std::fs::remove_dir_all(&folder).unwrap();
    }

    /// Each photo ends at another brightness, and there the camera's own white is pink or green.
    #[test]
    fn blown_out_skies_have_no_color() {
        let folder = folder("sky");
        let sky = |way: Way| if way[1] < -0.12 { [4.0; 3] } else { scene(way) };
        let turns = [looking(0.0, 0.0, 0.0), looking(28.0, 0.0, 0.0)];
        let files = ["a", "b"].map(|name| folder.join(format!("{name}.dng")));
        for (i, (turn, file)) in turns.iter().zip(&files).enumerate() {
            let (shutter, exposure) = [(100, 1.0), (200, 0.5)][i];
            let flat = Curve::new(|_| [1.0; 3], |_| 1.0);
            write(file, SIZE, 1, &seen_by(turn, SIZE, Flips::default(), FOCAL, exposure, &flat, &sky), shutter, flat);
        }
        let merged = merge(&files, None, &AtomicBool::new(false), &|_| ()).unwrap().unwrap();
        let negative = Negative::new(RawFile::open(&merged.path).unwrap().decode().unwrap()).unwrap();
        let (width, pixels) = (negative.width as usize, merge::developed(&negative).unwrap());
        for x in (60..width - 60).step_by(20) {
            // By how much the darker one could still tell.
            let [r, g, b] = pixels[80 * width + x].map(f16::to_f32);
            let light = [r * 2.0, g, b * 1.5];
            let (low, high) = (light.iter().copied().fold(9.0, f32::min), light.iter().copied().fold(0.0, f32::max));
            // From 1 on everything is white.
            assert!(low > 0.93 && (low >= 0.98 || high / low < 1.05), "{x}: {light:?}");
        }
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn two_rows_become_one() {
        let folder = folder("rows");
        let turns: Vec<Turn> = [(0.0, 30.0, 1.0), (33.0, 28.0, -1.0), (1.0, 0.0, 0.5), (32.0, -1.0, -0.5)].map(|(aside, up, roll)| looking(aside, up, roll)).into();
        let files = photos(&folder, &turns, 1);
        check(&files, &turns, Shape::Sphere);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    /// The sensor may start with another color than red. Without demosaicing everything has to be at the same place.
    #[test]
    fn small_copies_fit_to_the_photo() {
        let size = [128, 96];
        for (pattern, crop) in [("RGGB", [0, 0]), ("RGGB", [1, 1]), ("BGGR", [0, 0]), ("GRBG", [2, 1])] {
            // Brighter to the right and down, up to 0.9.
            let light = |x: usize, y: usize| 0.1 + (x as f64 * 2.0 + y as f64) * 0.002;
            let data = (0..size[0] * size[1]).map(|i| (100.0 + 16_000.0 * light(i % size[0], i / size[0])) as u16).collect();
            let negative = Negative::from_bayer(pattern, size, [[0, 0], size], [crop, size], data);
            let small = Small::new(&negative).unwrap();
            assert_eq!(small.step, 4.0);
            for small in [small.half(), small] {
                for place in [[20.0, 20.0], [70.0, 33.0], [90.5, 60.0]] {
                    let is = small.at(place).unwrap();
                    let wanted = 0.1 + ((place[0] + crop[0] as f64) * 2.0 + place[1] + crop[1] as f64) * 0.002;
                    // Each color is from half of the pixels, so up to a half pixel aside.
                    assert!(is.iter().all(|v| (f64::from(*v) - wanted).abs() < 0.0035), "{pattern} {crop:?} {place:?}: {is:?} {wanted}");
                }
            }
        }
    }

    #[test]
    fn photos_in_a_row_become_one() {
        let folder = folder("row");
        let (files, turns) = row(&folder);
        let go = AtomicBool::new(false);
        assert_eq!(check(&files, &turns, Shape::Cylinder).path, folder.join("a-Panorama.dng"));

        // One that has nothing to do with them.
        let other = folder.join("other.dng");
        let sky = |[_, y, _]: Way| [0.2 + 0.1 * y as f32; 3];
        write(&other, SIZE, 1, &seen_by(&turns[0], SIZE, Flips::default(), FOCAL, 1.0, &lens(), &sky), 100, lens());
        let error = merge(&[files[0].clone(), files[1].clone(), other.clone()], None, &go, &|_| ()).unwrap_err().to_string();
        assert!(error.contains("other.dng doesn't overlap"), "{error}");
        let error = merge(&[files[0].clone(), other], None, &go, &|_| ()).unwrap_err().to_string();
        assert!(error.contains("looks the same"), "{error}");
        assert!(merge(&files, None, &AtomicBool::new(true), &|_| ()).unwrap().is_none());
        let count = std::fs::read_dir(&folder).unwrap().count();
        assert_eq!(count, 5, "nothing half finished is left");
        std::fs::remove_dir_all(&folder).unwrap();
    }

    /// Photos next to each other, cut out of a real raw in `LATENT_PANORAMA`, "FILE|FOLDER". They are turned, bent,
    /// darker in the corners and not equally bright, and somebody walks through them.
    #[test]
    #[ignore = "makes files"]
    fn make_a_panorama() {
        let names = std::env::var("LATENT_PANORAMA").unwrap();
        let (path, to) = names.split_once('|').unwrap();
        std::fs::create_dir_all(to).unwrap();
        let file = RawFile::open(Path::new(path)).unwrap();
        let negative = Negative::new(file.decode().unwrap()).unwrap();
        let full = [negative.width as usize, negative.height as usize];
        let base = Frame { size: full, pixels: merge::developed(&negative).unwrap(), exposure: 1.0, gain: 1.0, white: [1.0; 3] };
        // The photo is on the inside of a ball, 110 degrees wide. `LATENT_LARGE=2` makes everything twice as large.
        let large: f64 = std::env::var("LATENT_LARGE").map_or(1.0, |v| v.parse().unwrap());
        let focal = full[0] as f64 / 110f64.to_radians();
        let size = [full[0] as f64 / 5.0, full[1] as f64 * 0.3].map(|side| (side * large) as usize * 2);
        let lens = Curve::new(|r| [1.0 - 0.03 * r * r, 1.0 - 0.0305 * r * r, 1.0 - 0.031 * r * r], |r| 1.0 + 0.8 * r * r);
        let rows = [(-34.0, 1.0, 0.8), (-12.0, -2.0, -1.0), (11.0, 1.5, 1.2), (33.0, -1.0, -0.6)];
        for (n, (aside, up, roll)) in rows.into_iter().enumerate() {
            let exposure = [0.5, 0.35, 0.5, 0.7][n];
            let person = (-20.0 + 14.0 * n as f64).to_radians();
            let scene = |[x, y, z]: Way| {
                let (across, down) = (x.atan2(z), y.asin());
                if (across - person).abs() < 0.035 && (-0.02..0.22).contains(&down) {
                    return [0.02, 0.03, 0.05];
                }
                let at = [across * focal + full[0] as f64 / 2.0, down * focal + full[1] as f64 / 2.0].map(|v| v as f32);
                merge::sample(&base, at, false).map_or([0.0; 3], |(px, _)| px.map(|v| v.max(0.0)))
            };
            let pixels = seen_by(&looking(aside, up, roll), size, Flips::default(), focal * large, exposure, &lens, &scene);
            let mut metadata = file.metadata().unwrap();
            metadata.exif.exposure_time = Some(Rational { n: 1, d: (100.0 / exposure) as u32 });
            metadata.exif.fnumber = Some(Rational { n: 8, d: 1 });
            metadata.exif.orientation = Some(1);
            let preview = image::RgbImage::new(90, 60);
            Dng { size, pixels: &pixels, color: negative.color, metadata, lens: Some(lens.clone()), preview }.write(&Path::new(to).join(format!("{n}.dng"))).unwrap();
        }
    }
}

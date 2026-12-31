//! How bright the surroundings of each place in a photo are, for the highlights and shadows sliders. They change
//! large areas and leave small things in them their contrast.
//!
//! This is a guided filter (He, Sun and Tang, 2010) worked out on a small copy: near each place, the surroundings
//! are a straight line of the brightness of a pixel. In even areas and in textures the line is flat, and every
//! pixel gets the average. At strong edges it is steep, and every pixel gets its own brightness, so nothing glows
//! around them. The lines change slowly, so they are good for the photo in full size, too.

use rayon::prelude::*;

use crate::raw::ColorParams;

/// The longer side of the small copy, at most.
const EDGE: u32 = 640;
/// Half of the window, as a share of the longer side.
const REACH: f32 = 1.0 / 80.0;
/// Variance in a window from which on it is rather an edge than a texture, in stops squared.
const EDGES: f32 = 0.2;
/// Keeps noise in black areas from counting as much as anything brighter. In light of the sensor.
const DARK: f32 = 0.0005;
/// How far from its surroundings a pixel can be, in stops. The same as in `image.wgsl`.
const MOST: f32 = 4.0;

/// Slope and height of a line: from the brightness of a pixel to that of its surroundings, both in stops.
pub type Line = [f32; 2];

/// What makes one number of camera colors: how much each counts, in the light that the camera found, and what is
/// added to it. Never depends on the settings, or the surroundings would.
pub fn weights(color: &ColorParams) -> [f32; 4] {
    [color.wb[0] * 0.25, color.wb[1] * 0.5, color.wb[2] * 0.25, DARK * color.unit()]
}

pub fn stops(px: [f32; 4], weights: [f32; 4]) -> f32 {
    let light = px[0] * weights[0] + px[1] * weights[1] + px[2] * weights[2];
    (light.max(0.0) + weights[3]).log2()
}

/// How much brighter a pixel is than its surroundings, in stops. The same math is in `image.wgsl`.
pub fn detail(stops: f32, [slope, height]: Line) -> f32 {
    (stops - (slope * stops + height)).clamp(-MOST, MOST)
}

pub struct Surroundings {
    size: [u32; 2],
    /// See [`Surroundings::scale`].
    scale: [f32; 2],
    pub lines: Vec<Line>,
}

impl Surroundings {
    /// How many pixels become one in both directions, and how large that makes the small copy.
    pub fn grid(width: u32, height: u32) -> (u32, [u32; 2]) {
        let step = width.max(height).div_ceil(EDGE).max(1);
        (step, [width, height].map(|side| (side / step).max(1)))
    }

    /// `pixels` are what [`Surroundings::grid`] asks for.
    pub fn new(photo: [u32; 2], pixels: &[[f32; 4]], color: &ColorParams) -> Self {
        let (_, size) = Self::grid(photo[0], photo[1]);
        Self { size, scale: Self::scale(photo), lines: lines(size, pixels, color) }
    }

    /// From texture coordinates of the photo to those of the small copy, where the last few pixels may be missing.
    pub fn scale(photo: [u32; 2]) -> [f32; 2] {
        let (step, size) = Self::grid(photo[0], photo[1]);
        [0, 1].map(|i| photo[i] as f32 / (step * size[i]).min(photo[i]) as f32)
    }

    /// The same on the processor, from all pixels of the photo.
    pub fn of(photo: [u32; 2], pixel: impl Fn(usize) -> [f32; 4] + Sync, color: &ColorParams) -> Self {
        let (step, [width, height]) = Self::grid(photo[0], photo[1]);
        let cell = |i: u32| {
            let (left, top) = (i % width * step, i / width * step);
            let mut sum = [0.0; 4];
            for y in top..(top + step).min(photo[1]) {
                for x in left..(left + step).min(photo[0]) {
                    let px = pixel(y as usize * photo[0] as usize + x as usize);
                    (0..4).for_each(|c| sum[c] += px[c]);
                }
            }
            sum.map(|v| v / (step * step) as f32)
        };
        let pixels: Vec<_> = (0..width * height).into_par_iter().map(cell).collect();
        Self::new(photo, &pixels, color)
    }

    /// The line at a place in texture coordinates of the photo, between the four nearest like in the shader.
    pub fn at(&self, uv: [f32; 2]) -> Line {
        let place = [0, 1].map(|i| (uv[i] * self.scale[i] * self.size[i] as f32 - 0.5).clamp(0.0, (self.size[i] - 1) as f32));
        let low = place.map(|v| v as u32);
        let part = [0, 1].map(|i| place[i] - low[i] as f32);
        let line = |x: u32, y: u32| {
            let [x, y] = [(low[0] + x).min(self.size[0] - 1), (low[1] + y).min(self.size[1] - 1)];
            self.lines[(y * self.size[0] + x) as usize]
        };
        let mix = |a: Line, b: Line, share: f32| [0, 1].map(|i| a[i] + (b[i] - a[i]) * share);
        mix(mix(line(0, 0), line(1, 0), part[0]), mix(line(0, 1), line(1, 1), part[0]), part[1])
    }
}

/// One for each pixel of a small copy.
pub fn lines(size: [u32; 2], pixels: &[[f32; 4]], color: &ColorParams) -> Vec<Line> {
    let size = size.map(|side| side as usize);
    let reach = ((size[0].max(size[1]) as f32 * REACH).round() as usize).max(1);
    let weights = weights(color);
    let squares = pixels.iter().map(|px| {
        let v = stops(*px, weights);
        [v, v * v]
    });
    let mut all: Vec<Line> = squares.collect();
    average(&mut all, size, reach);
    for v in &mut all {
        let variance = (v[1] - v[0] * v[0]).max(0.0);
        // Squared, so that it goes quickly from one to the other.
        let slope = variance * variance / (variance * variance + EDGES * EDGES);
        *v = [slope, v[0] * (1.0 - slope)];
    }
    average(&mut all, size, reach);
    all
}

/// Every value becomes the average of those at most `reach` away in both directions.
fn average(all: &mut [Line], [width, height]: [usize; 2], reach: usize) {
    // Sums of 32 bits would drift.
    let add = |sum: &mut [f64; 2], v: Line, sign: f64| (0..2).for_each(|i| sum[i] += f64::from(v[i]) * sign);
    let mut row = vec![[0.0; 2]; width];
    for line in all.chunks_exact_mut(width) {
        row.copy_from_slice(line);
        let mut sum = [0.0; 2];
        row.iter().take(reach).for_each(|v| add(&mut sum, *v, 1.0));
        for x in 0..width {
            if let Some(v) = row.get(x + reach) {
                add(&mut sum, *v, 1.0);
            }
            if x > reach {
                add(&mut sum, row[x - reach - 1], -1.0);
            }
            let count = (x + reach + 1).min(width) - x.saturating_sub(reach);
            line[x] = sum.map(|v| (v / count as f64) as f32);
        }
    }
    // The same downward, for all columns at once.
    let from = all.to_vec();
    let mut sums = vec![[0.0; 2]; width];
    let whole = |sums: &mut [[f64; 2]], y: usize, sign: f64| {
        sums.iter_mut().zip(&from[y * width..]).for_each(|(sum, v)| add(sum, *v, sign));
    };
    (0..reach.min(height)).for_each(|y| whole(&mut sums, y, 1.0));
    for (y, line) in all.chunks_exact_mut(width).enumerate() {
        if y + reach < height {
            whole(&mut sums, y + reach, 1.0);
        }
        if y > reach {
            whole(&mut sums, y - reach - 1, -1.0);
        }
        let count = (y + reach + 1).min(height) - y.saturating_sub(reach);
        line.iter_mut().zip(&sums).for_each(|(to, sum)| *to = sum.map(|v| (v / count as f64) as f32));
    }
}

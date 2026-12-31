//! Settings the program can work out by itself: white balance, tone, and the histogram.
//! All of it looks at a [`Proxy`], a small copy of the photo, so it takes a few milliseconds.

use std::sync::{
    Mutex, OnceLock,
    atomic::{AtomicU32, Ordering::Relaxed},
};

use half::f16;
use rayon::prelude::*;

use crate::{
    look::{Edits, Look, MAX_EXPOSURE, TEMPERATURE_STOPS, TINT_STOPS, decode, luma},
    mask::{Here, Mask, Masks, Strength, Weights},
    raw::{ColorParams, Flips, RawFrame},
    regions::{self, Line},
};

const EDGE: u32 = 360;
/// Pixels counted at once for a histogram.
const CHUNK: usize = 1 << 13;
pub const BINS: usize = 128;

/// Red, green and blue counts, dark to bright.
pub type Histogram = [[u32; BINS]; 3];

/// A photo shrunk to at most [`EDGE`] pixels: linear camera colors, turned the way the file
/// stores them.
pub struct Proxy {
    width: usize,
    height: usize,
    pixels: Vec<[f32; 4]>,
    /// How bright the surroundings of each pixel are. Made like those for the shader, only smaller, and also not
    /// before something needs them.
    lines: OnceLock<Vec<Line>>,
    color: ColorParams,
    /// Makes it upright.
    orientation: Flips,
    /// Of the masks that were used last.
    weights: Mutex<Weights>,
}

/// Adds up a photo that arrives a few rows at a time.
pub struct ProxyBuilder {
    full_width: usize,
    step: usize,
    proxy: Proxy,
}

impl ProxyBuilder {
    pub fn new(width: u32, height: u32, color: ColorParams) -> Self {
        let (step, size) = Proxy::grid(width, height);
        let pixels = vec![[0.0; 4]; (size[0] * size[1]) as usize];
        let proxy = Proxy::new(size, pixels, color, Flips::default());
        Self { full_width: width as usize, step: step as usize, proxy }
    }

    /// Add whole rows, starting with row `top` of the photo.
    pub fn add<P: Sync>(&mut self, top: u32, rows: &[P], linear: impl Fn(&P) -> [f32; 4] + Sync) {
        let (step, width) = (self.step, self.proxy.width);
        let count = (self.full_width / width).min(step) as f32;
        let shrunk: Vec<Vec<[f32; 4]>> = rows
            .par_chunks(self.full_width)
            .map(|row| {
                let cells = row.chunks(step).take(width);
                let sum = |cell: &[P]| {
                    let mut sum = [0.0; 4];
                    for px in cell {
                        let px = linear(px);
                        (0..4).for_each(|c| sum[c] += px[c]);
                    }
                    sum.map(|v| v / count)
                };
                cells.map(sum).collect()
            })
            .collect();
        for (y, row) in (top as usize..).zip(shrunk) {
            let start = y / step * width;
            // The last few rows may not fill a cell. They are left out.
            let Some(cells) = self.proxy.pixels.get_mut(start..start + width) else {
                break;
            };
            for (cell, sum) in cells.iter_mut().zip(row) {
                (0..4).for_each(|c| cell[c] += sum[c] / step as f32);
            }
        }
    }

    /// `orientation` turns the photo upright.
    pub fn finish(self, orientation: Flips) -> Proxy {
        Proxy { orientation, ..self.proxy }
    }
}

impl Proxy {
    /// How many pixels become one in both directions, and how large that makes it.
    pub(crate) fn grid(width: u32, height: u32) -> (u32, [u32; 2]) {
        let step = width.max(height).div_ceil(EDGE).max(1);
        (step, [width, height].map(|side| (side / step).max(1)))
    }

    /// `pixels` are what [`Proxy::grid`] asks for. `orientation` turns the photo upright.
    pub(crate) fn new([width, height]: [u32; 2], pixels: Vec<[f32; 4]>, color: ColorParams, orientation: Flips) -> Self {
        let weights = Weights::new(&Masks::default(), [width, height], Flips::default(), Default::default);
        let weights = Mutex::new(weights);
        Self { width: width as usize, height: height as usize, pixels, lines: OnceLock::new(), color, orientation, weights }
    }

    pub fn from_raw(frame: &RawFrame) -> Self {
        let mut builder = ProxyBuilder::new(frame.width, frame.height, frame.color);
        builder.add(0, &frame.pixels, |px| px.map(f16::to_f32));
        builder.finish(frame.orientation)
    }

    pub fn from_picture(image: &image::RgbaImage) -> Self {
        let linear: Vec<f32> = (0..256).map(|v| decode(v as f32 / 255.0)).collect();
        let mut builder = ProxyBuilder::new(image.width(), image.height(), ColorParams::PICTURE);
        let (pixels, _) = image.as_raw().as_chunks::<4>();
        builder.add(0, pixels, |px| {
            let [r, g, b] = [px[0], px[1], px[2]].map(|v| linear[v as usize]);
            [r, g, b, 0.0]
        });
        builder.finish(Flips::default())
    }

    pub fn color(&self) -> ColorParams {
        self.color
    }

    /// The linear camera color at a place in units of the stored image.
    pub fn at(&self, at: [f32; 2]) -> [f32; 4] {
        self.pixels[self.index(at)]
    }

    /// What is known about the surroundings of that place, see `regions.rs`.
    pub fn line_at(&self, at: [f32; 2]) -> Line {
        self.lines()[self.index(at)]
    }

    fn index(&self, at: [f32; 2]) -> usize {
        let x = (at[0].max(0.0) * self.width as f32) as usize;
        let y = (at[1].max(0.0) * self.height as f32) as usize;
        y.min(self.height - 1) * self.width + x.min(self.width - 1)
    }

    /// Takes a few milliseconds the first time. Don't ask for them first inside of a `rayon` job.
    fn lines(&self) -> &[Line] {
        self.lines.get_or_init(|| regions::lines([self.width as u32, self.height as u32], &self.pixels, &self.color))
    }

    /// The same, if this look needs them. They make no difference otherwise.
    fn lines_for(&self, look: &Look, masks: &[Strength]) -> Option<&[Line]> {
        look.needs_lines(masks).then(|| self.lines())
    }

    /// The upright photo as it looks with the default settings, for [`crate::mask::Guide`].
    fn unedited(&self) -> image::RgbImage {
        let look = Look::new(&self.color, &Edits::as_recorded());
        let (w, h) = self.orientation.display_size(self.width as u32, self.height as u32);
        image::RgbImage::from_fn(w, h, |x, y| {
            let at = [(x as f32 + 0.5) / w as f32, (y as f32 + 0.5) / h as f32];
            let px = self.at(self.orientation.upright_to_stored(at));
            image::Rgb(look.to_srgb(px).map(|v| (v * 255.0).round() as u8))
        })
    }

    /// How bright a place of the upright photo is without any edits, as in
    /// [`crate::mask::Brightness`].
    pub fn brightness_at(&self, at: [f32; 2]) -> f32 {
        let px = self.at(self.orientation.upright_to_stored(at));
        let light = luma(Look::new(&self.color, &Edits::as_recorded()).to_srgb(px).map(decode));
        let bent = if light > 0.008856 { light.cbrt() } else { 7.787 * light + 16.0 / 116.0 };
        (116.0 * bent - 16.0).clamp(0.0, 100.0)
    }

    /// The color at a place in the texture as [`crate::edits::PointColor`] needs it: with these edits, but before
    /// the sliders for color.
    pub fn color_at(&self, at: [f32; 2], edits: &Edits) -> [f32; 3] {
        let edits = Edits {
            point_colors: Vec::new(),
            mixer: Default::default(),
            black_white: false,
            vibrance: 0.0,
            saturation: 0.0,
            grading: Default::default(),
            ..edits.clone()
        };
        let look = Look::new(&self.color, &edits);
        let lines = self.lines_for(&look, &[]);
        // What is around it as well, because of noise.
        let step = [1.0 / self.width as f32, 1.0 / self.height as f32];
        let mut sum = [0.0; 3];
        for i in 0..9 {
            let near = [i % 3, i / 3].map(|v| v as f32 - 1.0);
            let near = [at[0] + near[0] * step[0], at[1] + near[1] * step[1]];
            let rgb = look.to_srgb_with(self.at(near), &Here::default().with(lines.map(|lines| lines[self.index(near)])));
            sum.iter_mut().zip(rgb).for_each(|(sum, v)| *sum += v / 9.0);
        }
        sum
    }

    pub fn histogram(&self, edits: &Edits) -> Histogram {
        let look = Look::new(&self.color, edits);
        let mut weights = self.weights.lock().unwrap_or_else(|e| e.into_inner());
        weights.update(&edits.masks, self.orientation, || self.unedited());
        let strengths: Vec<Strength> = edits.masks.iter().filter(|mask| mask.on).map(Mask::strength).collect();
        let (weights, lines) = (&*weights, self.lines_for(&look, &strengths));
        // Added up in one place. Handing histograms from one job to the next puts several of them on
        // the stack for every job a worker takes on while it waits, which has overflowed it.
        let sum: [[AtomicU32; BINS]; 3] = [const { [const { AtomicU32::new(0) }; BINS] }; 3];
        self.pixels.par_chunks(CHUNK).enumerate().for_each(|(chunk, pixels)| {
            let mut bins: Histogram = [[0; BINS]; 3];
            for (i, px) in (chunk * CHUNK..).zip(pixels) {
                let (x, y) = (i % self.width, i / self.width);
                let rgb = look.to_srgb_with(*px, &weights.at(x as u32, y as u32).with(lines.map(|lines| lines[i])));
                for (bins, v) in bins.iter_mut().zip(rgb) {
                    bins[((v * BINS as f32) as usize).min(BINS - 1)] += 1;
                }
            }
            for (sum, count) in sum.iter().flatten().zip(bins.iter().flatten()) {
                sum.fetch_add(*count, Relaxed);
            }
        });
        sum.map(|bins| bins.map(AtomicU32::into_inner))
    }

    /// Brightness as shown on screen, darkest first.
    fn shown(&self, edits: &Edits) -> Vec<f32> {
        let look = Look::new(&self.color, edits);
        let lines = self.lines_for(&look, &[]);
        let show = |(i, px): (usize, &[f32; 4])| luma(look.to_srgb_with(*px, &Here::default().with(lines.map(|lines| lines[i]))));
        let mut shown: Vec<f32> = self.pixels.par_iter().enumerate().map(show).collect();
        shown.par_sort_unstable_by(f32::total_cmp);
        shown
    }

    /// Camera colors as stops, balanced the way the camera chose. `None` where that says nothing
    /// about the light: too dark, or clipped.
    fn balanced_stops(&self, px: &[f32; 4]) -> Option<[f32; 3]> {
        let usable = px[..3].iter().all(|v| (0.002..0.95).contains(v));
        usable.then(|| std::array::from_fn(|c| (px[c] * self.color.wb[c]).log2()))
    }

    /// Temperature and tint that make the photo's near-gray areas gray.
    ///
    /// Averaging the whole photo ("gray world") fails when one color fills it. So this averages,
    /// then again with less say for pixels far from that average, until what remains is one group
    /// of similar pixels: in most photos, the gray and white things.
    ///
    /// Leaves or a red blanket form such a group too. But light only varies a lot between warm and
    /// cool, hardly between green and magenta, and cameras are seldom far off. So pixels that would
    /// be gray only under an unlikely light count less.
    pub fn white_balance(&self) -> Option<(f32, f32)> {
        const LIKELY_WARMTH: f32 = 0.4;
        const LIKELY_GREEN: f32 = 0.1;
        /// How much the camera's own choice counts, as a share of all pixels.
        const CAMERA_SHARE: f32 = 0.04;
        // Warmth and greenness in stops, and how much each pixel counts.
        let samples: Vec<([f32; 2], f32)> = self
            .pixels
            .iter()
            .filter_map(|px| {
                let [r, g, b] = self.balanced_stops(px)?;
                let cast = [(r - b) / 2.0, g - (r + b) / 2.0];
                let unlikely = (cast[0] / LIKELY_WARMTH).powi(2) + (cast[1] / LIKELY_GREEN).powi(2);
                let brightness = g.exp2().sqrt(); // bright things tell more about the light
                Some((cast, brightness * (-unlikely / 2.0).exp()))
            })
            .collect();
        if samples.len() < self.pixels.len() / 100 + 1 {
            return None;
        }
        let camera = samples.len() as f32 * CAMERA_SHARE;
        let mut cast = [0.0f32; 2];
        for spread in [f32::INFINITY, 0.6, 0.4, 0.3, 0.2, 0.2, 0.2, 0.2] {
            let mut sum = [0.0; 2];
            let mut total = camera;
            for (sample, weight) in &samples {
                let d = [sample[0] - cast[0], sample[1] - cast[1]];
                let far = (d[0] * d[0] + d[1] * d[1]) / (2.0 * spread * spread);
                let weight = weight * (-far).exp();
                sum[0] += weight * sample[0];
                sum[1] += weight * sample[1];
                total += weight;
            }
            cast = sum.map(|v| v / total);
        }
        Some(sliders_against(cast))
    }

    /// Temperature and tint that make the given spot gray. `at` is in units of the stored image.
    pub fn white_balance_at(&self, at: [f32; 2]) -> Option<(f32, f32)> {
        let [r, g, b] = self.balanced_stops(&self.at(at))?;
        Some(sliders_against([(r - b) / 2.0, g - (r + b) / 2.0]))
    }

    /// Exposure, highlights, shadows, whites and blacks for an even, full-range photo.
    /// Leaves color, contrast and crop as they are.
    pub fn tone(&self, edits: &Edits) -> Edits {
        /// Average brightness to aim for, and how far to go there: a night photo stays dark.
        const TARGET: f32 = 0.45;
        const EFFORT: f32 = 0.65;
        let mut edits = Edits {
            exposure: 0.0,
            highlights: 0.0,
            shadows: 0.0,
            whites: 0.0,
            blacks: 0.0,
            ..edits.clone()
        };
        let round = |v: f32, step: f32| (v / step).round() * step;
        let share = |shown: &[f32], test: &dyn Fn(f32) -> bool| {
            shown.iter().filter(|v| test(**v)).count() as f32 / shown.len() as f32
        };
        let percentile = |shown: &[f32], p: f32| shown[((shown.len() - 1) as f32 * p) as usize];
        // The exposure at which `measure` reaches `target`.
        let solve = |target: f32, measure: &dyn Fn(&[f32]) -> f32| {
            let (mut low, mut high) = (-MAX_EXPOSURE, MAX_EXPOSURE);
            for _ in 0..8 {
                let exposure = (low + high) / 2.0;
                if measure(&self.shown(&Edits { exposure, ..edits.clone() })) < target {
                    low = exposure;
                } else {
                    high = exposure;
                }
            }
            (low + high) / 2.0
        };
        let mut exposure = solve(TARGET, &|s| s.iter().sum::<f32>() / s.len() as f32);
        if exposure < 0.0 {
            // A white wall or snow is supposed to be bright. Only darken what is blown out.
            let blown = share(&self.shown(&edits), &|v| v > 0.96);
            exposure *= (blown / 0.04).min(1.0);
        }
        // Photos without anything bright look gray: lift them until something is.
        let to_white = solve(0.9, &|s| percentile(s, 0.97)).min(1.0);
        edits.exposure = round((exposure.max(to_white) * EFFORT).clamp(-2.0, 2.0), 0.05);

        let shown = self.shown(&edits);
        let bright = share(&shown, &|v| v > 0.85);
        let dark = share(&shown, &|v| v < 0.12);
        edits.highlights = 0.0 - round((bright * 300.0).min(70.0), 1.0);
        edits.shadows = round((dark * 150.0).min(50.0), 1.0);

        // Stretch part of the way to nearly black and nearly white.
        let shown = self.shown(&edits);
        edits.whites = round(
            ((0.95 - percentile(&shown, 0.99)) * 300.0).clamp(0.0, 35.0),
            1.0,
        );
        edits.blacks = 0.0
            - round(
                ((percentile(&shown, 0.01) - 0.03) * 500.0).clamp(0.0, 25.0),
                1.0,
            );
        edits
    }
}

/// Slider positions that cancel a cast, given as warmth and greenness in stops.
fn sliders_against([warmth, green]: [f32; 2]) -> (f32, f32) {
    let slider = |v: f32| (v * 100.0).round().clamp(-100.0, 100.0) + 0.0; // + 0.0: never "-0"
    (
        slider(-warmth / TEMPERATURE_STOPS),
        slider(green / TINT_STOPS),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mask::{self, How, Mask, Part, Shape};

    const RAW: ColorParams = ColorParams {
        wb: [2.4, 1.0, 1.6, 1.0],
        scene_linear: true,
        ..ColorParams::PICTURE
    };

    /// A proxy of the given balanced colors under light with a cast (in stops).
    fn scene(colors: &[([f32; 3], usize)], cast: [f32; 3]) -> Proxy {
        let pixels = colors.iter().flat_map(|(rgb, count)| {
            let px = |i: usize| {
                let shade = 0.4 + 0.6 * i as f32 / *count as f32;
                let mut px = [0.0; 4];
                (0..3).for_each(|c| px[c] = rgb[c] * shade * cast[c].exp2() / RAW.wb[c]);
                px
            };
            (0..*count).map(px).collect::<Vec<_>>()
        });
        let pixels: Vec<_> = pixels.collect();
        Proxy {
            width: pixels.len(),
            height: 1,
            pixels,
            lines: OnceLock::new(),
            color: RAW,
            orientation: Flips::default(),
            weights: Mutex::default(),
        }
    }

    #[test]
    fn surroundings_wait_until_something_needs_them() {
        let mask = |shadows: f32, on: bool| {
            let adjust = mask::Adjust { exposure: 1.0, shadows, ..Default::default() };
            Edits { masks: Masks::new(vec![Mask { adjust, on, ..Default::default() }]), ..Default::default() }
        };
        let shadows = Edits { shadows: 50.0, ..Default::default() };
        let picture = image::RgbaImage::from_fn(60, 40, |x, y| image::Rgba([x as u8 * 4, y as u8 * 6, 90, 255]));
        let new = || Proxy::from_picture(&picture);
        let proxy = new();
        for edits in [Edits::default(), Edits { plain_regions: true, ..shadows.clone() }, mask(0.0, true), mask(50.0, false)] {
            let before = proxy.histogram(&edits);
            proxy.color_at([0.5, 0.5], &edits);
            assert!(proxy.lines.get().is_none(), "{edits:?}");
            // They would make no difference.
            let ready = new();
            ready.lines();
            assert!(ready.histogram(&edits) == before);
        }
        for edits in [shadows, Edits { highlights: -50.0, ..Default::default() }, mask(50.0, true)] {
            let proxy = new();
            proxy.histogram(&edits);
            assert!(proxy.lines.get().is_some(), "{edits:?}");
        }
    }

    #[test]
    fn brightness_ranges_ignore_the_settings() {
        let mut proxy = scene(&[([0.8; 3], 60), ([0.02; 3], 60)], [0.0; 3]);
        proxy.weights = Mutex::new(Weights::new(
            &Masks::default(),
            [120, 1],
            Flips::default(),
            Default::default,
        ));
        assert!(proxy.brightness_at([0.4, 0.5]) > 80.0 && proxy.brightness_at([0.9, 0.5]) < 30.0);
        let range = mask::Brightness { from: 60.0, to: 100.0, soft_below: 10.0, soft_above: 10.0 };
        let part = Part { how: How::Add, inverted: false, shape: Shape::Brightness(range) };
        let mut mask = Mask { parts: vec![part], ..Default::default() };
        mask.adjust.exposure = -5.0;
        for exposure in [-2.0, 0.0, 3.0] {
            let edits = Edits { exposure, ..Default::default() };
            let edits = Edits { masks: Masks::new(vec![mask.clone()]), ..edits };
            assert_ne!(proxy.histogram(&edits), proxy.histogram(&Edits { exposure, ..Default::default() }));
            proxy.histogram(&edits);
            let weights = proxy.weights.lock().unwrap();
            assert_eq!([50, 100].map(|x| weights.at(x, 0).strength.exposure), [-5.0, 0.0], "{exposure}");
        }
    }

    fn after(proxy: &Proxy, (temperature, tint): (f32, f32), px: usize) -> [f32; 3] {
        let edits = Edits {
            temperature,
            tint,
            ..Default::default()
        };
        Look::new(&proxy.color, &edits).to_srgb(proxy.pixels[px])
    }

    fn assert_gray(rgb: [f32; 3]) {
        let spread = rgb.iter().fold(0.0f32, |m, v| m.max((v - rgb[1]).abs()));
        assert!(spread < 0.04, "{rgb:?}");
    }

    #[test]
    fn the_histogram_knows_about_masks() {
        let picture = image::RgbaImage::from_pixel(90, 60, image::Rgba([100, 100, 100, 255]));
        let proxy = Proxy::from_picture(&picture);
        let left = Shape::Linear { full: [0.5, 0.5], none: [0.5001, 0.5] };
        let mut edits = Edits::default();
        for exposure in [1.0, -2.0] {
            edits.masks = Masks::new(vec![Mask {
                parts: vec![Part { how: How::Add, inverted: false, shape: left.clone() }],
                adjust: mask::Adjust { exposure, ..Default::default() },
                ..Default::default()
            }]);
            let [_, green, _] = proxy.histogram(&edits);
            let half = 90 * 60 / 2;
            assert_eq!(green[100 * BINS / 255], half);
            let moved: Vec<u32> = green.iter().copied().filter(|v| *v > 0).collect();
            assert_eq!(moved, [half; 2]);
            assert_eq!(green.iter().position(|v| *v > 0).unwrap() < 50, exposure < 0.0);
        }
    }

    #[test]
    fn a_color_cast_is_removed() {
        for cast in [[0.4, 0.0, -0.4], [-0.4, 0.05, 0.4], [0.0, 0.1, 0.0]] {
            let proxy = scene(&[([0.3; 3], 500), ([0.4, 0.2, 0.1], 100)], cast);
            assert_gray(after(&proxy, proxy.white_balance().unwrap(), 250));
        }
    }

    #[test]
    fn a_large_red_wall_does_not_turn_gray_things_blue() {
        let proxy = scene(
            &[([0.3; 3], 500), ([0.5, 0.05, 0.05], 400)],
            [0.1, 0.0, -0.1],
        );
        assert_gray(after(&proxy, proxy.white_balance().unwrap(), 250));
    }

    #[test]
    fn leaves_do_not_turn_a_photo_purple() {
        let proxy = scene(&[([0.1, 0.16, 0.07], 900), ([0.3; 3], 60)], [0.0; 3]);
        let (temperature, tint) = proxy.white_balance().unwrap();
        assert!(
            tint < 10.0 && temperature.abs() < 15.0,
            "{temperature} {tint}"
        );
    }

    #[test]
    fn the_picked_spot_becomes_gray() {
        let proxy = scene(&[([0.3, 0.25, 0.2], 10), ([0.1, 0.3, 0.1], 10)], [0.0; 3]);
        assert_gray(after(
            &proxy,
            proxy.white_balance_at([0.2, 0.5]).unwrap(),
            4,
        ));
    }

    #[test]
    fn black_photos_have_no_white_balance() {
        assert_eq!(scene(&[([0.0; 3], 50)], [0.0; 3]).white_balance(), None);
    }

    #[test]
    fn auto_tone_brightens_dark_photos_and_calms_bright_ones() {
        let color = Edits {
            temperature: 12.0,
            ..Default::default()
        };
        let dark = scene(&[([0.02; 3], 500), ([0.2; 3], 50)], [0.0; 3]).tone(&color);
        assert!(dark.exposure > 0.5 && dark.temperature == 12.0, "{dark:?}");
        let bright = scene(&[([0.8; 3], 500), ([0.2; 3], 50)], [0.0; 3]).tone(&color);
        assert!(bright.exposure < 0.0, "{bright:?}");
    }

    #[test]
    fn adding_a_photo_in_bands_gives_its_averages() {
        let (width, height) = (1000, 700);
        let value = |i: usize| [(i % 1000) as f32, (i / 1000) as f32, 1.0, 0.0];
        let pixels: Vec<usize> = (0..width * height).collect();
        let mut builder = ProxyBuilder::new(width as u32, height as u32, RAW);
        for (n, rows) in pixels.chunks(width * 64).enumerate() {
            builder.add(n as u32 * 64, rows, |i| value(*i));
        }
        let proxy = builder.finish(Flips::default()); // cells of 3 x 3 pixels
        assert_eq!((proxy.width, proxy.height), (333, 233));
        for (x, y) in [(0, 0), (332, 0), (100, 22), (5, 232)] {
            let px = proxy.pixels[y * proxy.width + x];
            let expected = [x as f32 * 3.0 + 1.0, y as f32 * 3.0 + 1.0, 1.0];
            assert!(
                (0..3).all(|c| (px[c] - expected[c]).abs() < 1e-2),
                "{px:?} {expected:?}"
            );
        }
    }

    #[test]
    fn the_histogram_counts_every_pixel_once() {
        let proxy = scene(&[([0.3; 3], 100)], [0.0; 3]);
        let bins = proxy.histogram(&Edits::default());
        assert!(
            bins.iter()
                .all(|channel| channel.iter().sum::<u32>() == 100)
        );
    }
}

//! What a film would have made of the light: from the spectrum of a color to the layers of the film, the
//! dyes in it, and for negatives on through an enlarger to photographic paper.
//!
//! The measurements of films and papers are from the spektrafilm project (`data/README.md`). The steps are
//! those of textbooks, like Hunt's "The Reproduction of Colour": each layer sees the light through its
//! sensitivity, its curve says how much dye that makes, and the dyes take away light by Beer's law.
//!
//! What isn't about colors is only worked out here and drawn by `image.wgsl`: [`Film::grain`], how light
//! spreads in the film ([`Image::blur`]) and what its base throws back ([`GLOW`]).
//!
//! A [`Film`] is made once, in a few milliseconds, and then only looks things up. It never changes how
//! bright middle gray is, and what the sensor clipped stays white.

use std::sync::OnceLock;

use miniz_oxide::inflate::decompress_to_vec_zlib_with_limit;
use serde::Deserialize;

use crate::{
    look::{BASE_GAIN, MID_GRAY},
    table::{Matrix, Rgb, XYZ_TO_PROPHOTO, interpolate, invert, multiply},
};

/// What edits remember is this and the file of the film.
pub const PREFIX: &str = "film:";
const DATA: &[u8] = include_bytes!("../data/films.json.z");

/// From 380 to 780 nm in steps of 5.
const WAVES: usize = 81;
type Spectrum = [f32; WAVES];

/// Points per side of the tables that turn one set of three layers into the next.
const GRID: usize = 25;
/// Points from gray to the strongest colors.
const COLORS: usize = 25;
/// The curves in the data go from here to [`BRIGHTEST`], in powers of ten around middle gray.
const DARKEST: f32 = -3.0;
const BRIGHTEST: f32 = 4.0;
/// Kelvin of the lamp in an enlarger, and of the light that films for studios are made for.
const LAMP: f32 = 3200.0;

#[derive(Deserialize)]
struct Data {
    films: Vec<Stock>,
    papers: Vec<Stock>,
}

/// Something with three layers that are sensitive to red, green and blue, in this order.
#[derive(Deserialize)]
pub struct Stock {
    key: String,
    pub group: String,
    pub name: String,
    paper: Option<String>,
    /// More light makes less dye.
    reversal: bool,
    /// Made for lamps instead of daylight.
    tungsten: bool,
    /// As powers of ten.
    sensitivity: [Vec<f32>; 3],
    /// How much light each dye takes away, as density at one unit of it.
    dyes: [Vec<f32>; 3],
    base: Vec<f32>,
    /// Units of dye by light, from [`DARKEST`] to [`BRIGHTEST`].
    curves: [Vec<f32>; 3],
    /// Papers have none.
    image: Option<Image>,
}

/// What isn't about colors, from the makers' data sheets. See `tools/make-films.py`.
#[derive(Clone, Copy, Deserialize)]
pub struct Image {
    /// How much the density of each layer differs between circles of 48 micrometers, times 1000.
    grain: Rgb,
    /// How large the smallest clumps of dye are, in micrometers.
    pub clump: f32,
    /// How far light spreads in each layer, in micrometers.
    pub blur: Rgb,
    /// How much stronger small differences become than large ones.
    pub edge: f32,
    /// Whether a layer under the others catches most of what the base would throw back.
    blocks_glow: bool,
}

impl Image {
    /// How much of the light the base throws back into the red, green and blue layer. Red is the lowest, and
    /// the yellow layer above green keeps nearly all from blue.
    pub fn glow(&self) -> Rgb {
        let share = if self.blocks_glow { GLOW[0] } else { GLOW[1] };
        [share, share * 0.3, share * 0.03]
    }
}

/// About half of the light gets through all layers, and half of that meets the back of the base at such an
/// angle that all of it is thrown back. It crosses the layer against that twice. How dark this layer is isn't
/// published: this is for densities of about 0.6 and 0.35.
const GLOW: [f32; 2] = [0.005, 0.025];

/// How far from where it came in most of that light is, in micrometers. The base is about 125 thick, and light is
/// thrown back completely if it is more than 42 degrees from straight: 2 * 125 * tan(42.5 degrees).
pub const GLOW_AWAY: f32 = 229.0;

/// Micrometers per pixel, as if the whole photo was taken on 35 mm film. Panoramas and squares get the same
/// amount of film.
pub fn micrometers([width, height]: [u32; 2]) -> f32 {
    (36_000.0 * 24_000.0 / (width as f32 * height as f32).max(1.0)).sqrt()
}

/// Steps of [`Film::grain`]. The first is for [`FAINTEST`], in stops around middle gray, then one for each.
pub const LIGHTS: usize = 16;
pub const FAINTEST: f32 = -8.0;

impl Stock {
    pub fn image(&self) -> Image {
        self.image.expect("a test looks at all films")
    }

    /// Slides are what was in the camera. Only a negative can be exposed more and still be printed the same.
    pub fn is_negative(&self) -> bool {
        self.paper.is_some()
    }

    /// For [`crate::edits::Style`].
    pub fn key(&self) -> String {
        format!("{PREFIX}{}", self.key)
    }

    /// How much light of each wavelength comes through or back.
    fn passes(&self, dyes: Rgb) -> Spectrum {
        std::array::from_fn(|i| {
            let density = self.base[i] + (0..3).map(|c| self.dyes[c][i] * dyes[c]).sum::<f32>();
            (-density * std::f32::consts::LN_10).exp()
        })
    }

    /// `light` as each layer sees it.
    fn seen_in(&self, light: &Spectrum) -> [Spectrum; 3] {
        std::array::from_fn(|c| std::array::from_fn(|i| 10f32.powf(self.sensitivity[c][i]) * light[i]))
    }

    fn most(&self) -> f32 {
        self.curves.iter().flatten().fold(0.0, |most, v| v.max(most))
    }
}

fn data() -> &'static Data {
    static ALL: OnceLock<Data> = OnceLock::new();
    ALL.get_or_init(|| {
        let bytes = decompress_to_vec_zlib_with_limit(DATA, 1 << 22).expect("a test unpacks it");
        serde_json::from_slice(&bytes).expect("a test reads it")
    })
}

/// All films, in the order of the list.
pub fn stocks() -> &'static [Stock] {
    &data().films
}

pub fn is_film(key: &str) -> bool {
    key.starts_with(PREFIX)
}

fn find(key: &str) -> Option<usize> {
    let key = key.strip_prefix(PREFIX)?;
    stocks().iter().position(|film| film.key == key)
}

pub fn stock(key: &str) -> Option<&'static Stock> {
    find(key).map(|i| &stocks()[i])
}

/// Makes the film the first time, and then keeps it: 0.4 MB each.
pub fn film(key: &str) -> Option<&'static Film> {
    static ALL: OnceLock<Vec<OnceLock<Film>>> = OnceLock::new();
    let i = find(key)?;
    let all = ALL.get_or_init(|| stocks().iter().map(|_| OnceLock::new()).collect());
    Some(all[i].get_or_init(|| Film::new(&stocks()[i], BASE_GAIN)))
}

fn total(a: &Spectrum, b: &Spectrum) -> f32 {
    a.iter().zip(b).map(|(a, b)| a * b).sum()
}

fn wave(i: usize) -> f32 {
    380.0 + 5.0 * i as f32
}

/// How the eye sees each wavelength, as X, Y and Z. From Wyman, Sloan and Shirley, "Simple Analytic
/// Approximations to the CIE XYZ Color Matching Functions", 2013.
fn eye() -> [Spectrum; 3] {
    let bell = |wave: f32, middle: f32, left: f32, right: f32| {
        let t = (wave - middle) / if wave < middle { left } else { right };
        (-0.5 * t * t).exp()
    };
    let x = |w| {
        1.056 * bell(w, 599.8, 37.9, 31.0) + 0.362 * bell(w, 442.0, 16.0, 26.7) - 0.065 * bell(w, 501.1, 20.4, 26.2)
    };
    let y = |w| 0.821 * bell(w, 568.8, 46.9, 40.5) + 0.286 * bell(w, 530.9, 16.3, 31.1);
    let z = |w| 1.217 * bell(w, 437.0, 11.8, 36.0) + 0.681 * bell(w, 459.0, 26.0, 13.8);
    [std::array::from_fn(|i| x(wave(i))), std::array::from_fn(|i| y(wave(i))), std::array::from_fn(|i| z(wave(i)))]
}

/// Daylight of a color temperature, from 4000 K, by the formula of the CIE.
fn daylight(kelvin: f32) -> Spectrum {
    /// From 380 to 780 nm in steps of 10.
    #[rustfmt::skip]
    const PARTS: [[f32; 41]; 3] = [
        [63.4, 65.8, 94.8, 104.8, 105.9, 96.8, 113.9, 125.6, 125.5, 121.3, 121.3, 113.5, 113.1, 110.8, 106.5,
            108.8, 105.3, 104.4, 100.0, 96.0, 95.1, 89.1, 90.5, 90.3, 88.4, 84.0, 85.1, 81.9, 82.6, 84.9, 81.3,
            71.9, 74.3, 76.4, 63.3, 71.7, 77.0, 65.2, 47.7, 68.6, 65.0],
        [38.5, 35.0, 43.4, 46.3, 43.9, 37.1, 36.7, 35.9, 32.6, 27.9, 24.3, 20.1, 16.2, 13.2, 8.6, 6.1, 4.2, 1.9,
            0.0, -1.6, -3.5, -3.5, -5.8, -7.2, -8.6, -9.5, -10.9, -10.7, -12.0, -14.0, -13.6, -12.0, -13.3,
            -12.9, -10.6, -11.6, -12.2, -10.2, -7.8, -11.2, -10.4],
        [3.0, 1.2, -1.1, -0.5, -0.7, -1.2, -2.6, -2.9, -2.8, -2.6, -2.6, -1.8, -1.5, -1.3, -1.2, -1.0, -0.5,
            -0.3, 0.0, 0.2, 0.5, 2.1, 3.2, 4.1, 4.7, 5.1, 6.7, 7.3, 8.6, 9.8, 10.2, 8.3, 9.6, 8.5, 7.0, 7.6, 8.0,
            6.7, 5.2, 7.4, 6.8],
    ];
    let t = 1000.0 / kelvin;
    let x = if kelvin <= 7000.0 {
        0.244063 + t * (0.09911 + t * (2.9678 - t * 4.6070))
    } else {
        0.237040 + t * (0.24748 + t * (1.9018 - t * 2.0064))
    };
    let y = -3.0 * x * x + 2.87 * x - 0.275;
    let below = 0.0241 + 0.2562 * x - 0.7341 * y;
    let shares = [1.0, (-1.3515 - 1.7703 * x + 5.9114 * y) / below, (0.03 - 31.4424 * x + 30.0717 * y) / below];
    std::array::from_fn(|i| {
        let part = |values: &[f32; 41]| (values[i / 2] + values[i.div_ceil(2)]) / 2.0;
        PARTS.iter().zip(shares).map(|(values, share)| part(values) * share).sum()
    })
}

/// What a glowing wire sends out, by Planck's law. Only the shape matters.
fn glow(kelvin: f32) -> Spectrum {
    std::array::from_fn(|i| {
        let wave = wave(i);
        (560.0 / wave).powi(5) / ((1.438_777e7 / (wave * kelvin)).exp() - 1.0) * 1e4
    })
}

/// From a spectrum in the light of a print viewer (D50) to linear ProPhoto, with white as 1.
struct Viewer {
    seen: [Spectrum; 3],
}

impl Viewer {
    fn new() -> Self {
        let (light, mut seen) = (daylight(5000.0), eye());
        const D50: Rgb = [0.9642, 1.0, 0.8251];
        for (seen, white) in seen.iter_mut().zip(D50) {
            seen.iter_mut().zip(light).for_each(|(v, light)| *v *= light);
            let sum: f32 = seen.iter().sum();
            seen.iter_mut().for_each(|v| *v *= white / sum);
        }
        Self { seen }
    }

    fn xyz(&self, spectrum: &Spectrum) -> Rgb {
        std::array::from_fn(|c| total(&self.seen[c], spectrum))
    }

    fn see(&self, spectrum: &Spectrum) -> Rgb {
        multiply(&XYZ_TO_PROPHOTO, self.xyz(spectrum))
    }
}

/// A smooth spectrum between 0 and 1 for each color, like things have that aren't lamps: a parabola, bent
/// so that it stays inside. From Jakob and Hanika, "A Low-Dimensional Function Space for Efficient Spectral
/// Upsampling", 2019.
///
/// Leaves, paints and dyes that aren't red still throw back deep red, which eyes hardly see and films do. Without
/// that, all films would make greens too green. It was tried on the spectra of a color chart, and on the averages
/// of 1279 things by Otsu, Yamamoto and Hachisuka: on both it makes the red layer a third to a half less wrong.
fn thing(terms: Rgb) -> Spectrum {
    std::array::from_fn(|i| {
        let at = (wave(i) - 580.0) / 200.0;
        let v = (terms[0] * at + terms[1]) * at + terms[2];
        let smooth = 0.5 + 0.5 * v / (1.0 + v * v).sqrt();
        smooth + 0.7 * step(wave(i), 620.0, 720.0) * (0.5 - smooth).max(0.0)
    })
}

/// From 0 to 1 between two places, without corners.
fn step(at: f32, from: f32, to: f32) -> f32 {
    let t = ((at - from) / (to - from)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// The light on the scene, as it arrives in the film: glass keeps ultraviolet out.
fn outside(tungsten: bool) -> Spectrum {
    let light = if tungsten { glow(LAMP) } else { daylight(5500.0) };
    std::array::from_fn(|i| light[i] * step(wave(i), 380.0, 420.0))
}

/// Where a color is in the tables below: which of red, green and blue is the strongest, and how strong the
/// next two are compared to it. Gray is at the end of all three, at exactly 1.
fn place(rgb: Rgb) -> (usize, f32, f32, f32) {
    let strongest = if rgb[0] >= rgb[1] && rgb[0] >= rgb[2] {
        0
    } else if rgb[1] >= rgb[2] {
        1
    } else {
        2
    };
    let most = rgb[strongest].max(1e-9);
    let share = |i: usize| {
        let share = (rgb[(strongest + i) % 3] / most).clamp(0.0, 1.0);
        ((share + NEAR_NONE).sqrt() - NEAR_NONE.sqrt()) / ((1.0 + NEAR_NONE).sqrt() - NEAR_NONE.sqrt())
    };
    (strongest, share(1), share(2), most)
}

/// The other way around for one of the shares.
fn share_at(place: f32) -> f32 {
    (place * ((1.0 + NEAR_NONE).sqrt() - NEAR_NONE.sqrt()) + NEAR_NONE.sqrt()).powi(2) - NEAR_NONE
}

/// Steps are smaller toward strong colors, but not without end: next to nothing and nothing are about the
/// same, or noise in strong colors would become stronger.
const NEAR_NONE: f32 = 0.03;
/// Nothing around us has the strongest colors of ProPhoto. They are taken for a little less.
const STRONGEST: f32 = 0.03;

/// The [`thing`] for each color of linear ProPhoto, by [`place`].
fn things() -> &'static [Rgb] {
    static ALL: OnceLock<Vec<Rgb>> = OnceLock::new();
    ALL.get_or_init(|| {
        let viewer = Viewer::new();
        let to_xyz = invert(&XYZ_TO_PROPHOTO);
        let mut all = vec![[0.0; 3]; 3 * COLORS * COLORS];
        for strongest in 0..3 {
            // From gray to the strongest colors, each starting from its neighbor.
            for a in (0..COLORS).rev() {
                for b in (0..COLORS).rev() {
                    let at = |a: usize, b: usize| (strongest * COLORS + a) * COLORS + b;
                    let start = if b + 1 < COLORS {
                        all[at(a, b + 1)]
                    } else if a + 1 < COLORS {
                        all[at(a + 1, b)]
                    } else {
                        [0.0; 3]
                    };
                    let mut color = [0.5; 3];
                    for (i, share) in [(1, a), (2, b)] {
                        let share = share_at(share as f32 / (COLORS - 1) as f32);
                        color[(strongest + i) % 3] *= STRONGEST + (1.0 - STRONGEST) * share;
                    }
                    all[at(a, b)] = find_thing(&viewer, multiply(&to_xyz, color), start);
                }
            }
        }
        all
    })
}

/// The [`thing`] that looks like `xyz`, or as close as things get. By the method of Levenberg and Marquardt.
fn find_thing(viewer: &Viewer, xyz: Rgb, start: Rgb) -> Rgb {
    // Differences that look about equally large.
    let shown = |terms: Rgb| viewer.xyz(&thing(terms)).map(|v| v.max(1e-6).cbrt());
    let wanted = xyz.map(|v| v.max(1e-6).cbrt());
    // Prefers smooth spectra where many are as good, and where none is good enough.
    const SMOOTH: f32 = 3e-7;
    let error = |terms: Rgb, seen: Rgb| {
        (0..3).map(|c| (seen[c] - wanted[c]).powi(2) + SMOOTH * terms[c].powi(2)).sum::<f32>()
    };
    let (mut best, mut seen, mut care) = (start, shown(start), 1e-3f32);
    for _ in 0..25 {
        let slopes: Matrix = std::array::from_fn(|i| {
            let mut moved = best;
            let step = 0.01 * best[i].abs().max(1.0);
            moved[i] += step;
            let there = shown(moved);
            std::array::from_fn(|c| (there[c] - seen[c]) / step)
        });
        let down: Rgb = std::array::from_fn(|i| {
            (0..3).map(|c| slopes[i][c] * (wanted[c] - seen[c])).sum::<f32>() - SMOOTH * best[i]
        });
        let bend: Matrix = std::array::from_fn(|i| {
            std::array::from_fn(|j| {
                let v: f32 = (0..3).map(|c| slopes[i][c] * slopes[j][c]).sum();
                if i == j { v * (1.0 + care) + SMOOTH } else { v }
            })
        });
        let step = multiply(&invert(&bend), down);
        let there: Rgb = std::array::from_fn(|i| best[i] + step[i]);
        let new = shown(there);
        if step.iter().all(|v| v.is_finite()) && error(there, new) < error(best, seen) {
            let gained = error(best, seen) - error(there, new);
            (best, seen, care) = (there, new, care * 0.2);
            if gained < 1e-10 {
                break;
            }
        } else {
            care *= 8.0;
            if care > 1e6 {
                break;
            }
        }
    }
    best
}

/// A function of three values from 0 to `most`, as a table.
struct Cells {
    most: f32,
    cells: Vec<Rgb>,
}

impl Cells {
    fn new(most: f32, of: impl Fn(Rgb) -> Rgb) -> Self {
        let at = |i: usize| (i % GRID) as f32 / (GRID - 1) as f32 * most;
        let cells = (0..GRID.pow(3)).map(|i| of([at(i / GRID / GRID), at(i / GRID), at(i)])).collect();
        Self { most, cells }
    }

    fn at(&self, dyes: Rgb) -> Rgb {
        interpolate(GRID, dyes.map(|v| (v / self.most).clamp(0.0, 1.0)), |i| self.cells[i])
    }
}

/// A curve by light, in powers of ten around middle gray.
struct Response(Vec<f32>);

impl Response {
    fn at(&self, light: f32) -> f32 {
        let end = self.0.len() - 1;
        let at = ((light - DARKEST) / (BRIGHTEST - DARKEST) * end as f32).clamp(0.0, end as f32);
        let i = (at as usize).min(end - 1);
        self.0[i] + (self.0[i + 1] - self.0[i]) * (at - i as f32)
    }
}

/// The paper, and what the lamp of the enlarger is set to.
struct Print {
    /// What the layers of the paper see through the dyes of the negative, as powers of ten.
    through: Cells,
    curves: [Response; 3],
}

/// How one photo is exposed and printed.
#[derive(Clone, Copy)]
pub struct Lab {
    /// More light on the negative, as a power of ten.
    extra: f32,
    /// Filters in the enlarger as powers of ten, or on the camera for slides, which need them for a neutral gray.
    filters: Rgb,
    black: Rgb,
    white: Rgb,
}

pub struct Film {
    /// What each layer sees of each color by [`place`], as powers of ten compared to gray.
    colors: Vec<Rgb>,
    /// Dye by light if the other layers had none to say.
    curves: [Response; 3],
    /// The same with them, for gray things. This is what was measured.
    gray: [Response; 3],
    /// How much each layer holds back the others.
    hold: Matrix,
    most: Rgb,
    reversal: bool,
    print: Option<Print>,
    /// What the dyes of the picture look like, in linear ProPhoto. As cube roots.
    shown: Cells,
    image: Option<Image>,
    /// The brightest light of a photo without changes, as a power of ten.
    clipped: f32,
    /// Exposed like the maker says.
    usual: Lab,
}

/// Developing one layer sets something free that holds back its neighbors, which makes colors stronger. How
/// much isn't published: chosen so that known colors come out about as strong as people know it from these
/// films. The first is for neighbors, the second for red and blue, which have green between them.
const HOLD_NEGATIVE: [f32; 2] = [0.32, 0.12];
const HOLD_SLIDE: [f32; 2] = [0.10, 0.04];

impl Film {
    /// `clipped` is the brightest that a photo gets without changes, which becomes white.
    pub fn new(stock: &Stock, clipped: f32) -> Self {
        let viewer = Viewer::new();
        let layers = stock.seen_in(&outside(stock.tungsten));
        let gray = layers.map(|layer| layer.iter().sum::<f32>());
        let colors = things().iter().map(|terms| {
            let thing = thing(*terms);
            // The things were made for half of the light.
            std::array::from_fn(|c| (total(&layers[c], &thing) / gray[c] / 0.5).max(1e-6).log10())
        });

        let [near, far] = if stock.reversal { HOLD_SLIDE } else { HOLD_NEGATIVE };
        let hold = [[0.0, near, far], [near, 0.0, near], [far, near, 0.0]];
        let measured = stock.curves.each_ref().map(|curve| Response(curve.clone()));
        let most = stock.curves.each_ref().map(|curve| curve.iter().fold(0.0f32, |most, v| most.max(*v)));

        let print = stock.paper.as_ref().and_then(|paper| data().papers.iter().find(|known| known.key == *paper));
        let picture = print.unwrap_or(stock);
        let shown = Cells::new(picture.most(), |dyes| viewer.see(&picture.passes(dyes)).map(f32::cbrt));
        let print = print.map(|paper| {
            let layers = paper.seen_in(&glow(LAMP));
            let through = |dyes| {
                let light = stock.passes(dyes);
                std::array::from_fn(|c| total(&layers[c], &light).max(1e-9).log10())
            };
            Print {
                through: Cells::new(stock.most(), through),
                curves: paper.curves.each_ref().map(|curve| Response(curve.clone())),
            }
        });
        let mut film = Self {
            colors: colors.collect(),
            curves: [const { Response(Vec::new()) }; 3],
            gray: measured,
            hold,
            most,
            reversal: stock.reversal,
            print,
            shown,
            image: stock.image,
            clipped: (clipped / MID_GRAY).log10(),
            usual: Lab { extra: 0.0, filters: [0.0; 3], black: [0.0; 3], white: [1.0; 3] },
        };
        film.curves = film.without_hold();
        film.usual = film.balanced(0.0);
        film
    }

    /// How much is developed in each layer at first, from which the others are held back.
    fn developed(&self, light: Rgb) -> Rgb {
        std::array::from_fn(|c| {
            let dye = self.gray[c].at(light[c]);
            if self.reversal { self.most[c] - dye } else { dye }
        })
    }

    /// Curves were measured with gray light, so with all layers holding each other back. Those without that,
    /// from which other colors start.
    fn without_hold(&self) -> [Response; 3] {
        let steps = self.gray[0].0.len();
        let light = |i: usize| DARKEST + (BRIGHTEST - DARKEST) * i as f32 / (steps - 1) as f32;
        let held: Vec<Rgb> = (0..steps).map(|i| multiply(&self.hold, self.developed([light(i); 3]))).collect();
        std::array::from_fn(|c| {
            // What `light(i)` is like for this layer when the others hold it back.
            let mut left: Vec<f32> = (0..steps).map(|i| light(i) - held[i][c]).collect();
            for i in 1..steps {
                left[i] = left[i].max(left[i - 1] + 1e-5);
            }
            let dye = |wanted: f32| {
                let next = left.partition_point(|v| *v < wanted).clamp(1, steps - 1);
                let share = ((wanted - left[next - 1]) / (left[next] - left[next - 1])).clamp(0.0, 1.0);
                self.gray[c].0[next - 1] * (1.0 - share) + self.gray[c].0[next] * share
            };
            Response((0..steps).map(|i| dye(light(i))).collect())
        })
    }

    fn exposed(&self, light: Rgb, lab: &Lab) -> Rgb {
        std::array::from_fn(|c| light[c] + lab.extra + if self.print.is_none() { lab.filters[c] } else { 0.0 })
    }

    /// From light as powers of ten to the dyes in the film.
    fn develop(&self, light: Rgb, lab: &Lab) -> Rgb {
        let light = self.exposed(light, lab);
        let held = multiply(&self.hold, self.developed(light));
        std::array::from_fn(|c| self.curves[c].at(light[c] - held[c]))
    }

    /// From light as powers of ten to what is seen, before black and white are where they belong.
    fn see(&self, light: Rgb, lab: &Lab) -> Rgb {
        let mut dyes = self.develop(light, lab);
        if let Some(print) = &self.print {
            let seen = print.through.at(dyes);
            dyes = std::array::from_fn(|c| print.curves[c].at(seen[c] + lab.filters[c]));
        }
        self.shown.at(dyes).map(|v| v.powi(3))
    }

    /// For a negative that got this many stops more light than its maker says. It is printed so that middle
    /// gray stays the same, but shadows and highlights are on other parts of the curves.
    pub fn lab(&self, stops: f32) -> Lab {
        if stops == 0.0 || self.print.is_none() { self.usual } else { self.balanced(stops * std::f32::consts::LOG10_2) }
    }

    /// Sets the filters so that gray is gray and as bright as before, like in every lab, and black and
    /// white to the ends of what a screen can show.
    fn balanced(&self, extra: f32) -> Lab {
        let mut lab = Lab { extra, filters: [0.0; 3], black: [0.0; 3], white: [1.0; 3] };
        if let Some(print) = &self.print {
            // Somewhere to start: the middle of the curves.
            lab.filters = print.through.at(self.develop([0.0; 3], &lab)).map(|v| -v);
        }
        let shown = |lab: &Lab| Self::finish(self.see([0.0; 3], lab), lab).map(|v| v.max(1e-5).log10());
        let wanted = MID_GRAY.log10();
        for _ in 0..40 {
            lab.black = self.see([-10.0; 3], &lab);
            lab.white = self.see([self.clipped; 3], &lab);
            let now = shown(&lab);
            if now.iter().all(|v| (v - wanted).abs() < 1e-5) {
                break;
            }
            const STEP: f32 = 0.01;
            let slopes: [Rgb; 3] = std::array::from_fn(|i| {
                let mut moved = lab;
                moved.filters[i] += STEP;
                shown(&moved)
            });
            let slopes: Matrix = std::array::from_fn(|c| std::array::from_fn(|i| (slopes[i][c] - now[c]) / STEP));
            let step = multiply(&invert(&slopes), now.map(|v| wanted - v));
            lab.filters = std::array::from_fn(|c| lab.filters[c] + step[c].clamp(-0.3, 0.3));
        }
        lab
    }

    /// How much denser a layer gets with light there, both in powers of ten.
    pub(crate) fn slope(&self, c: usize, at: f32) -> f32 {
        (self.gray[c].at(at + 0.1) - self.gray[c].at(at - 0.1)).abs() / 0.2
    }

    /// What the grain of this film is like, as changes of the light in front of it, so that everything after
    /// it, like the curve of the paper, makes of grain what it makes of the photo.
    ///
    /// For each brightness and layer, how many stops red, green and blue have to change for as much dye as
    /// one unit of the noise in the shader stands for, and only in this layer.
    pub fn grain(&self, lab: &Lab) -> [[Rgb; 3]; LIGHTS] {
        let Some(image) = &self.image else { return [[[0.0; 3]; 3]; LIGHTS] };
        // The noise in `film_grain` has two sizes: half as much of one that is 2.2 times as large. Through a
        // circle of 48 micrometers, 1/99 of it is left for clumps of one micrometer.
        let unit = 99.0 / image.clump / 1000.0;
        let steepest: Rgb = std::array::from_fn(|c| {
            (-20..=20).map(|i| self.slope(c, i as f32 / 10.0)).fold(0.0, f32::max)
        });
        // Each layer sees a bit of the other colors, too.
        const STEP: f32 = 0.02;
        let seen = |moved: usize, step: f32| {
            self.layers(std::array::from_fn(|c| if c == moved { MID_GRAY * 10f32.powf(step) } else { MID_GRAY }))
        };
        let moves: [Rgb; 3] = std::array::from_fn(|i| {
            let (up, down) = (seen(i, STEP), seen(i, -STEP));
            std::array::from_fn(|c| (up[c] - down[c]) / (2.0 * STEP))
        });
        let sees: Matrix = std::array::from_fn(|c| std::array::from_fn(|i| moves[i][c]));
        std::array::from_fn(|i| {
            let light = (FAINTEST + i as f32) * std::f32::consts::LOG10_2;
            let light = self.exposed([light; 3], lab);
            // Where the curve is flat, no light makes such a difference. Black and white hide it anyway.
            let slopes: Rgb = std::array::from_fn(|c| self.slope(c, light[c]).max(0.2 * steepest[c]));
            // What is developed in a layer holds the others back.
            let held: Matrix = std::array::from_fn(|c| {
                std::array::from_fn(|other| f32::from(c == other) - self.hold[c][other] * slopes[other])
            });
            // The curves were measured with all of them together.
            let alone: Rgb = std::array::from_fn(|c| slopes[c] / held[c].iter().sum::<f32>());
            let back = invert(&std::array::from_fn(|c| {
                let all = std::array::from_fn(|i| (0..3).map(|other| held[c][other] * sees[other][i]).sum::<f32>());
                all.map(|v| v * alone[c])
            }));
            std::array::from_fn(|c| {
                let grain = if self.reversal {
                    // The number is for a density of 1. Twice the clumps are twice the density, but only 1.4
                    // times the noise.
                    self.gray[c].at(light[c]).max(0.05).sqrt()
                } else {
                    let [first, .., last] = GRAIN_BY_LIGHT;
                    let at = light[c].clamp(first.0, last.0);
                    let i = GRAIN_BY_LIGHT.partition_point(|step| step.0 < at).clamp(1, GRAIN_BY_LIGHT.len() - 1);
                    let (low, high) = (GRAIN_BY_LIGHT[i - 1], GRAIN_BY_LIGHT[i]);
                    low.1 + (high.1 - low.1) * (at - low.0) / (high.0 - low.0)
                };
                std::array::from_fn(|i| back[i][c] * image.grain[c] * grain * unit / std::f32::consts::LOG10_2)
            })
        })
    }

    fn finish(rgb: Rgb, lab: &Lab) -> Rgb {
        std::array::from_fn(|c| ((rgb[c] - lab.black[c]) / (lab.white[c] - lab.black[c])).max(0.0))
    }

    /// What each layer sees of a color in linear ProPhoto, as powers of ten around middle gray.
    fn layers(&self, light: Rgb) -> Rgb {
        let (strongest, a, b, most) = place(light);
        let end = (COLORS - 1) as f32;
        let split = |share: f32| {
            let i = ((share * end) as usize).min(COLORS - 2);
            (i, share * end - i as f32)
        };
        let ((a, a_part), (b, b_part)) = (split(a), split(b));
        let cell = |a: usize, b: usize| self.colors[(strongest * COLORS + a) * COLORS + b];
        let bright = (most / MID_GRAY).log10();
        std::array::from_fn(|c| {
            let row = |a| cell(a, b)[c] * (1.0 - b_part) + cell(a, b + 1)[c] * b_part;
            bright + row(a) * (1.0 - a_part) + row(a + 1) * a_part
        })
    }

    /// From the light of the scene to a finished picture, both in linear ProPhoto.
    pub fn show(&self, light: Rgb, lab: &Lab) -> Rgb {
        Self::finish(self.see(self.layers(light), lab), lab).map(|v| v.min(1.0))
    }
}

/// How the grain of a negative changes with light, as a power of ten around middle gray, compared to there.
/// From the curves of Kodak's Vision3 films, which are all alike: the largest crystals catch the first light.
const GRAIN_BY_LIGHT: [(f32, f32); 8] =
    [(-3.0, 1.0), (-2.0, 1.05), (-1.1, 1.55), (-0.5, 1.2), (0.0, 1.0), (1.0, 1.0), (2.0, 0.8), (2.5, 0.7)];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        look::{encode, luma},
        table::{PROPHOTO_TO_SRGB, SRGB_TO_PROPHOTO, to_oklab},
    };

    /// The 18 colors of a ColorChecker, as sRGB in 8 bits. Published by its maker.
    const CHART: [[u8; 3]; 18] = [
        [115, 82, 68], [194, 150, 130], [98, 122, 157], [87, 108, 67], [133, 128, 177], [103, 189, 170],
        [214, 126, 44], [80, 91, 166], [193, 90, 99], [94, 60, 108], [157, 188, 64], [224, 163, 46],
        [56, 61, 150], [70, 148, 73], [175, 54, 60], [231, 199, 31], [187, 86, 149], [8, 133, 161],
    ];

    fn light(rgb: [u8; 3]) -> Rgb {
        multiply(&SRGB_TO_PROPHOTO, rgb.map(|v| crate::look::decode(f32::from(v) / 255.0)))
    }

    fn shown(film: &Film, light: Rgb) -> Rgb {
        multiply(&PROPHOTO_TO_SRGB, film.show(light, &film.usual)).map(encode)
    }

    fn films() -> impl Iterator<Item = (&'static Stock, &'static Film)> {
        stocks().iter().map(|stock| (stock, film(&stock.key()).unwrap()))
    }

    #[test]
    fn all_films_are_there() {
        assert_eq!(stocks().len(), 16);
        let papers = &data().papers;
        for (i, stock) in stocks().iter().enumerate() {
            assert!(stocks()[..i].iter().all(|other| other.key != stock.key && other.name != stock.name));
            assert!(stock.paper.as_ref().is_none_or(|paper| papers.iter().any(|known| known.key == *paper)));
            assert_eq!(stock.paper.is_none(), stock.reversal, "{}", stock.name);
            // What edits remember.
            assert_eq!(crate::edits::Name::new(&stock.key()).get(), stock.key());
        }
        for stock in stocks().iter().chain(papers) {
            for measured in stock.sensitivity.iter().chain(&stock.dyes).chain([&stock.base]) {
                assert_eq!(measured.len(), WAVES, "{}", stock.key);
            }
        }
        assert!(stock("film:unknown").is_none() && film("film:unknown").is_none() && stock("Camera VV").is_none());
    }

    #[test]
    fn light_and_eyes_are_like_the_published_ones() {
        let eye = eye();
        let xyz = eye.map(|seen| total(&seen, &daylight(6504.0)));
        let sum: f32 = xyz.iter().sum();
        let (x, y) = (xyz[0] / sum, xyz[1] / sum);
        assert!((x - 0.3127).abs() < 0.003 && (y - 0.3290).abs() < 0.003, "{x} {y}");
        let xyz = eye.map(|seen| total(&seen, &glow(2856.0)));
        let sum: f32 = xyz.iter().sum();
        let (x, y) = (xyz[0] / sum, xyz[1] / sum);
        assert!((x - 0.4476).abs() < 0.004 && (y - 0.4074).abs() < 0.004, "{x} {y}");
    }

    #[test]
    fn things_have_the_color_they_were_made_for() {
        let viewer = Viewer::new();
        for rgb in CHART.map(light).into_iter().chain([[0.18; 3], [0.9; 3]]) {
            let most = rgb.iter().fold(0.0f32, |most, v| most.max(*v));
            let wanted = rgb.map(|v| v / most * 0.5);
            let xyz = multiply(&invert(&XYZ_TO_PROPHOTO), wanted);
            let found = viewer.see(&thing(find_thing(&viewer, xyz, [0.0; 3])));
            assert!(wanted.iter().zip(found).all(|(a, b)| (a - b).abs() < 0.004), "{wanted:?} {found:?}");
        }
    }

    #[test]
    fn gray_stays_gray_and_as_bright_and_white_stays_white() {
        for (stock, film) in films() {
            let name = &stock.name;
            let gray = shown(film, [MID_GRAY; 3]);
            assert!(gray.iter().all(|v| (v - encode(MID_GRAY)).abs() < 0.002), "{name}: {gray:?}");
            for light in [BASE_GAIN, 5.0, 64.0] {
                assert!(shown(film, [light; 3]).iter().all(|v| *v > 0.998), "{name} at {light}");
            }
            assert!(shown(film, [0.0; 3]).iter().all(|v| v.abs() < 0.002), "{name}");
            let mut last = 0.0;
            for i in 0..=300 {
                let light = MID_GRAY * (i as f32 / 20.0 - 11.0).exp2();
                let [r, g, b] = shown(film, [light; 3]);
                // Films have a tint in the shadows, but no more than that.
                assert!(r.max(g).max(b) - r.min(g).min(b) < 0.07, "{name} at {light}: {r} {g} {b}");
                assert!(luma([r, g, b]) >= last - 1e-4, "{name} at {light}");
                last = luma([r, g, b]);
            }
        }
    }

    /// How strong the colors of the chart are on average, compared to before.
    fn strength(film: &Film) -> f32 {
        let one = |rgb: Rgb| {
            let [_, a, b] = to_oklab(multiply(&PROPHOTO_TO_SRGB, rgb));
            a.hypot(b)
        };
        CHART.iter().map(|rgb| one(film.show(light(*rgb), &film.usual)) / one(light(*rgb))).sum::<f32>() / 18.0
    }

    #[test]
    fn colors_are_like_people_know_them_from_these_films() {
        for (stock, film) in films() {
            for rgb in CHART {
                let [before, after] = [light(rgb), film.show(light(rgb), &film.usual)]
                    .map(|rgb| to_oklab(multiply(&PROPHOTO_TO_SRGB, rgb)));
                let turned = (before[1] * after[2] - before[2] * after[1])
                    .atan2(before[1] * after[1] + before[2] * after[2])
                    .to_degrees();
                assert!(turned.abs() < 32.0, "{} turns {rgb:?} by {turned}", stock.name);
                assert!((after[0] - before[0]).abs() < 0.2, "{} {rgb:?}", stock.name);
            }
        }
        let of = |key: &str| strength(film(key).unwrap());
        let [velvia, provia] = ["film:fujifilm_velvia_100", "film:fujifilm_provia_100f"].map(of);
        let [ektar, portra] = ["film:kodak_ektar_100", "film:kodak_portra_160"].map(of);
        assert!(velvia > ektar && ektar > portra + 0.1 && portra > provia, "{velvia} {ektar} {portra} {provia}");
    }

    #[test]
    fn grain_is_what_the_makers_measured_in_each_layer() {
        for (stock, film) in films() {
            let image = stock.image();
            let lab = film.lab(0.0);
            let grain = film.grain(&lab)[-FAINTEST as usize];
            for layer in 0..3 {
                // One unit of the noise, which is large, so a small part of it.
                const PART: f32 = 0.05;
                let light = |sign: f32| std::array::from_fn(|i| MID_GRAY * (grain[layer][i] * PART * sign).exp2());
                let [more, less] = [1.0, -1.0].map(|sign| film.develop(film.layers(light(sign)), &lab));
                let dye: Rgb = std::array::from_fn(|c| (more[c] - less[c]).abs() / 2.0 / PART * image.clump / 99.0 * 1000.0);
                for c in 0..3 {
                    // Slides are measured at another density than middle gray has.
                    let wanted = if c != layer { 0.0 } else { image.grain[c] };
                    let limit = if !stock.reversal { 0.2 } else if c == layer { 0.35 } else { 0.2 };
                    assert!((dye[c] - wanted).abs() < limit * image.grain[layer], "{} {layer}: {dye:?} of {:?}", stock.name, image.grain);
                }
            }
        }
    }

    #[test]
    fn a_negative_with_more_light_has_less_grain_and_the_same_gray() {
        for (stock, film) in films().filter(|(stock, _)| stock.is_negative()) {
            let at = |stops: f32| {
                let lab = film.lab(stops);
                let gray = multiply(&PROPHOTO_TO_SRGB, film.show([MID_GRAY; 3], &lab)).map(encode);
                assert!(gray.iter().all(|v| (v - encode(MID_GRAY)).abs() < 0.003), "{} {stops}: {gray:?}", stock.name);
                let white = film.show([5.0; 3], &lab);
                assert!(white.iter().all(|v| *v > 0.995), "{} {stops}: {white:?}", stock.name);
                // How green changes with the light of the shadows, three stops below.
                film.grain(&lab)[(-3.0 - FAINTEST) as usize][1][1]
            };
            let [under, usual, over] = [-2.0, 0.0, 2.0].map(at);
            assert!(under > 1.2 * usual && usual > over, "{}: {under} {usual} {over}", stock.name);
        }
        let slide = film("film:kodak_ektachrome_100").unwrap();
        assert_eq!(slide.show([0.3; 3], &slide.lab(2.0)), slide.show([0.3; 3], &slide.usual));
    }

    #[test]
    fn similar_light_makes_similar_pictures() {
        // Also for the strongest colors, at the borders between the tables, and with nothing at all.
        let mut worst = (0.0, String::new());
        for (stock, film) in films() {
            for from in 0..6 {
                let corner = |i: usize| [1, 2, 4, 3, 5, 6].map(|bits| [0, 1, 2].map(|c| f32::from(bits >> c & 1 == 1)))[i % 6];
                for bright in [0.02, 0.2, 1.0] {
                    let mut last: Option<Rgb> = None;
                    for i in 0..=400 {
                        let light = crate::table::mix(corner(from), corner(from + 1), i as f32 / 400.0).map(|v| v * bright);
                        let now = film.show(light, &film.usual);
                        assert!(now.iter().all(|v| (0.0..=1.0).contains(v)), "{} {light:?} {now:?}", stock.name);
                        let now = now.map(encode);
                        if let Some(last) = last {
                            let step = now.iter().zip(last).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
                            if step > worst.0 { worst = (step, format!("{} {light:?}: {last:?} {now:?}", stock.name)); }
                        }
                        last = Some(now);
                    }
                }
            }
        }
        assert!(worst.0 < 0.05, "{worst:?}");
    }

    #[test]
    fn tables_are_close_to_what_they_stand_for() {
        let viewer = Viewer::new();
        for (stock, film) in films() {
            let paper = data().papers.iter().find(|paper| Some(&paper.key) == stock.paper.as_ref());
            for i in 0..500u32 {
                let dyes = [7919, 104_729, 1_299_709].map(|k| (i.wrapping_mul(k) % 1009) as f32 / 1008.0);
                if let (Some(print), Some(paper)) = (&film.print, paper) {
                    let dyes = dyes.map(|v| v * print.through.most);
                    let (light, found) = (stock.passes(dyes), print.through.at(dyes));
                    for (layer, found) in paper.seen_in(&glow(LAMP)).iter().zip(found) {
                        assert!((total(layer, &light).log10() - found).abs() < 0.002, "{}", stock.name);
                    }
                }
                let dyes = dyes.map(|v| v * film.shown.most);
                let exact = viewer.see(&paper.unwrap_or(stock).passes(dyes));
                for (exact, found) in exact.iter().zip(film.shown.at(dyes)) {
                    assert!((encode(exact.max(0.0)) - encode(found.powi(3).max(0.0))).abs() < 0.02, "{}", stock.name);
                }
            }
        }
    }

    /// The colors here are made from guessed spectra. This compares them with those of real things. Lines of a name
    /// and the reflectance from 380 nm in steps of 10, like the "BabelColor average" of a ColorChecker, which may
    /// not be in the repo.
    #[test]
    #[ignore = "needs LATENT_SPECTRA"]
    fn real_things_look_like_guessed_ones() {
        let text = std::fs::read_to_string(std::env::var("LATENT_SPECTRA").unwrap()).unwrap();
        let things: Vec<(&str, Spectrum)> = text
            .lines()
            .map(|line| {
                let (name, values) = line.split_once(' ').unwrap();
                let values: Vec<f32> = values.split(' ').map(|v| v.parse().unwrap()).collect();
                let at = |i: usize| values[i.min(values.len() - 1)];
                (name, std::array::from_fn(|i| (at(i / 2) + at(i.div_ceil(2))) / 2.0))
            })
            .collect();
        let viewer = Viewer::new();
        let lab = |rgb: Rgb| to_oklab(multiply(&PROPHOTO_TO_SRGB, rgb));
        for (stock, film) in films() {
            let layers = stock.seen_in(&outside(stock.tungsten));
            let gray = layers.map(|layer| layer.iter().sum::<f32>());
            let off = |thing: &Spectrum| {
                let light = std::array::from_fn(|c| (total(&layers[c], thing) / gray[c] / MID_GRAY).log10());
                let real = lab(Film::finish(film.see(light, &film.usual), &film.usual).map(|v| v.min(1.0)));
                let guessed = lab(film.show(viewer.see(thing), &film.usual));
                guessed.iter().zip(real).map(|(a, b)| (a - b).powi(2)).sum::<f32>().sqrt()
            };
            let mut all: Vec<(f32, &str)> = things.iter().map(|(name, thing)| (off(thing), *name)).collect();
            all.sort_by(|a, b| b.0.total_cmp(&a.0));
            let average = all.iter().map(|(off, _)| off).sum::<f32>() / all.len() as f32;
            println!("{:28} {average:.3} on average, at most {:.3} for {}", stock.name, all[0].0, all[0].1);
            assert!(average < 0.02 && all[0].0 < 0.05, "{}", stock.name);
        }
    }
}

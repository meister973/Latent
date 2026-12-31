//! The color math after exposure: tone curves, profiles, LUTs and every color slider.
//!
//! All of it runs on the CPU, for a grid of colors ([`Grade::bake`]). The shader only looks up its
//! pixels in that grid. So the graphics card does the same small amount of work however much is
//! switched on, and nothing has to be written twice.

use std::sync::Arc;

use half::f16;
use rayon::prelude::*;

use crate::{
    edits::{COLORS, Edits, Grading, Mixer, PointColor, Points},
    film::{Film, Lab},
    look::{MID_GRAY, decode, decode_any, encode, encode_any, gray_of, luma, smoothstep},
    profile::{CameraProfile, Creative},
    table::{
        Cube, Curve, HueSat, PROPHOTO_TO_SRGB, Rgb, SRGB_TO_PROPHOTO, from_hsv, from_oklab, mix,
        multiply, to_hsv, to_oklab, tone,
    },
};

/// Points per side of the grid that goes to the graphics card. 64 instead of 48 makes the worst
/// errors half as large and takes 2 MB instead of 0.9.
pub const GRID: usize = 64;
/// The brightest linear value in the grid. More than this is white in every tone curve.
const GRID_LIMIT: f32 = 64.0;
/// Puts one point of the grid at exactly 1, where the light of finished pictures and of profiles is
/// cut off. Corners between points would be rounded.
const GRID_BEND: f32 = 16.0 / 33.0;

/// Where in the grid a linear value is, from 0 to 1. Spreads the points about evenly over what the
/// eye can tell apart. The shader has the same function.
pub fn to_grid(v: f32) -> f32 {
    let root = v.max(0.0).sqrt();
    let end = GRID_LIMIT.sqrt();
    (root / (root + GRID_BEND) * (end + GRID_BEND) / end).min(1.0)
}

fn from_grid(at: f32) -> f32 {
    let end = GRID_LIMIT.sqrt();
    let share = at * end / (end + GRID_BEND);
    (GRID_BEND * share / (1.0 - share)).powi(2)
}

/// Adobe's default tone curve, at the squares of 0/20 to 20/20. From `dng_render.cpp` in the DNG
/// SDK, Copyright 2006-2012 Adobe Systems Incorporated, which allows use in other programs.
const ADOBE_CURVE: [f32; 21] = [
    0.0, 0.00206, 0.0083, 0.02491, 0.05667, 0.10433, 0.16962, 0.25326, 0.34392, 0.43431, 0.52069,
    0.60069, 0.67347, 0.73894, 0.79717, 0.84825, 0.8923, 0.92941, 0.95968, 0.98318, 1.0,
];
/// Lightroom also takes a little light away, depending on the photo. This is typical.
const ADOBE_BLACK: f32 = 0.001;

/// How the light of the scene becomes a picture.
pub enum Base {
    /// Latent's own, in linear sRGB.
    Own(Sigmoid),
    /// Adobe's way, in linear ProPhoto RGB.
    Profile(Box<Profile>),
    /// Like a film, in linear ProPhoto RGB too.
    Film(Filmed),
}

#[derive(Clone, Copy)]
pub struct Sigmoid {
    pub contrast: f32,
    /// 0 selects the plain curve used for finished pictures.
    pub knee: f32,
    /// Brings the clipping point of an unadjusted raw to exactly 1.
    pub scale: f32,
}

impl Sigmoid {
    fn at(&self, v: f32) -> f32 {
        if self.knee > 0.0 {
            let p = v.powf(self.contrast);
            p / (p + self.knee) * self.scale
        } else {
            MID_GRAY * (v / MID_GRAY).powf(self.contrast)
        }
    }

    /// The light that becomes `shown`. Needs a knee.
    fn undo(&self, shown: f32) -> f32 {
        let part = (shown / self.scale).clamp(0.0, 0.999);
        (part * self.knee / (1.0 - part)).powf(1.0 / self.contrast)
    }

    /// `light` is in linear ProPhoto if `wide`. With `open`, colors outside of sRGB keep their sign.
    fn show(&self, light: Rgb, wide: bool, open: bool) -> Rgb {
        let light = if wide { multiply(&PROPHOTO_TO_SRGB, light) } else { light };
        light.map(|v| if open { self.at(v.abs()).copysign(v) } else { self.at(v.max(0.0)) })
    }
}

pub struct Filmed {
    pub film: &'static Film,
    pub lab: Lab,
    /// How much of it, and how the rest looks: Latent's own.
    pub amount: f32,
    pub own: Sigmoid,
    /// Of the light, before the film sees it.
    pub contrast: f32,
    /// A finished picture had a curve already. This takes it away again.
    pub undo: Option<Sigmoid>,
}

impl Filmed {
    /// From light in linear ProPhoto to linear sRGB.
    fn apply(&self, light: Rgb) -> Rgb {
        let light = match &self.undo {
            Some(curve) => {
                let shown = multiply(&PROPHOTO_TO_SRGB, light);
                let light = shown.map(|v| curve.undo(v.abs()).copysign(v));
                multiply(&SRGB_TO_PROPHOTO, light).map(|v| v.max(0.0))
            }
            None => light,
        };
        let light = if self.contrast == 1.0 {
            light
        } else {
            light.map(|v| MID_GRAY * (v / MID_GRAY).powf(self.contrast))
        };
        multiply(&PROPHOTO_TO_SRGB, self.film.show(light, &self.lab))
    }
}

pub struct Profile {
    pub contrast: f32,
    /// What contrast leaves alone.
    pub pivot: f32,
    pub hue_sat: Option<HueSat>,
    pub camera: Option<Arc<CameraProfile>>,
    /// Finished pictures don't need a tone curve.
    pub is_scene: bool,
    pub creative: Option<(Arc<Creative>, Adjust, f32)>,
}

impl Profile {
    /// From and to linear ProPhoto.
    fn apply(&self, mut rgb: Rgb) -> Rgb {
        if let Some(table) = &self.hue_sat {
            rgb = table.apply(rgb, 1.0, f32::INFINITY);
        }
        if self.contrast != 1.0 {
            rgb = rgb.map(|v| self.pivot * (v / self.pivot).powf(self.contrast));
        }
        let camera = self.camera.as_deref();
        let black = if !self.is_scene || camera.is_some_and(|camera| camera.exact_black) {
            0.0
        } else {
            ADOBE_BLACK
        };
        rgb = rgb.map(|v| ((v - black) / (1.0 - black)).clamp(0.0, 1.0));
        if let Some(table) = camera.and_then(|camera| camera.look.as_ref()) {
            rgb = table.apply(rgb, 1.0, 1.0);
        }
        if let Some((creative, _, amount)) = &self.creative
            && let Some(table) = &creative.table
        {
            rgb = table.apply(rgb, *amount, 1.0);
        }
        if self.is_scene {
            rgb = match camera.and_then(|camera| camera.curve.as_ref()) {
                Some(curve) => tone(rgb, |v| curve.at(v)),
                None => tone(rgb, adobe_curve),
            };
        }
        if let Some((creative, adjust, amount)) = &self.creative {
            if !adjust.is_nothing() {
                rgb = adjust.apply(rgb.map(encode)).map(decode);
            }
            if let Some((cube, share)) = &creative.cube {
                rgb = cube.apply(rgb, amount * share);
            }
        }
        rgb
    }
}

fn adobe_curve(v: f32) -> f32 {
    let steps = (ADOBE_CURVE.len() - 1) as f32;
    let at = v.clamp(0.0, 1.0).sqrt() * steps;
    let i = (at as usize).min(ADOBE_CURVE.len() - 2);
    // Catmull-Rom, which is smooth and goes through all points.
    let point = |i: isize| ADOBE_CURVE[i.clamp(0, steps as isize) as usize];
    let [a, b, c, d] = [-1, 0, 1, 2].map(|d| point(i as isize + d));
    let t = at - i as f32;
    let bent = (2.0 * a - 5.0 * b + 4.0 * c - d + (3.0 * (b - c) + d - a) * t) * t;
    (b + 0.5 * t * (c - a + bent)).clamp(0.0, 1.0)
}

/// Sliders and curves that work on a finished picture, from 0 to 1 with gamma.
#[derive(Default)]
pub struct Adjust {
    dehaze: f32,
    all: Option<Curve>,
    channels: [Option<Curve>; 3],
    points: Vec<Similar>,
    /// Show only what this one of `points` changes in color.
    pub isolate: Option<usize>,
    mixer: Option<Mixer>,
    gray: Option<[f32; 8]>,
    vibrance: f32,
    /// Less than nothing, so that the default is zero.
    saturation: f32,
    grading: Option<Grading>,
    /// See [`Grade::open`].
    open: bool,
}

impl Adjust {
    /// `amount` scales everything and is 1 for the user's own settings.
    pub fn new(edits: &Edits, amount: f32) -> Self {
        let scale = |values: [f32; 8]| values.map(|v| v / 100.0 * amount);
        let curve = |points: &Points| {
            let curve = Curve::through(points.get())?;
            Some(if amount == 1.0 {
                curve
            } else {
                Curve::from_fn(|x| (x + (curve.at(x) - x) * amount).clamp(0.0, 1.0))
            })
        };
        let mixer = Mixer {
            hue: scale(edits.mixer.hue),
            saturation: scale(edits.mixer.saturation),
            luminance: scale(edits.mixer.luminance),
        };
        let mut grading = edits.grading;
        let mut colored = false;
        for tone in [
            &mut grading.shadows,
            &mut grading.midtones,
            &mut grading.highlights,
            &mut grading.all,
        ] {
            tone.saturation *= amount / 100.0;
            tone.luminance *= amount / 100.0;
            colored |= tone.saturation != 0.0 || tone.luminance != 0.0;
        }
        Self {
            dehaze: edits.dehaze / 100.0 * amount,
            all: curve(&edits.curves.all),
            channels: [
                curve(&edits.curves.red),
                curve(&edits.curves.green),
                curve(&edits.curves.blue),
            ],
            points: edits.point_colors.iter().map(|point| Similar::new(point, amount)).collect(),
            isolate: None,
            mixer: (mixer != Mixer::default()).then_some(mixer),
            gray: edits.black_white.then(|| scale(edits.gray_mixer)),
            vibrance: edits.vibrance / 100.0 * amount,
            saturation: (edits.saturation / 100.0 * amount).max(-1.0),
            grading: colored.then_some(grading),
            open: false,
        }
    }

    fn is_nothing(&self) -> bool {
        self.dehaze == 0.0
            && self.all.is_none()
            && self.channels.iter().all(Option::is_none)
            && self.points.is_empty()
            && self.mixer.is_none()
            && self.gray.is_none()
            && self.vibrance == 0.0
            && self.saturation == 0.0
            && self.grading.is_none()
    }

    fn apply(&self, mut rgb: Rgb) -> Rgb {
        if self.dehaze != 0.0 {
            rgb = fit(dehaze(rgb, self.dehaze), self.open);
        }
        // Colors that sRGB doesn't have are as far from the ends as before.
        let bent = |curve: &Curve, v: f32| curve.at(v) + v - v.clamp(0.0, 1.0);
        if let Some(curve) = &self.all {
            rgb = tone(rgb, |v| bent(curve, v));
        }
        for (v, curve) in rgb.iter_mut().zip(&self.channels) {
            if let Some(curve) = curve {
                *v = bent(curve, *v);
            }
        }
        let chosen = self.isolate.and_then(|i| self.points.get(i)).map(|point| point.share(rgb));
        if !self.points.is_empty() {
            rgb = change_similar(rgb, &self.points, self.open);
        }
        if let Some(gray) = &self.gray {
            let [hue, strength, _] = to_hsv(rgb);
            // Near gray the hue is mostly noise, which must not turn into grain.
            let stops = by_color(hue, gray) * smoothstep(0.08, 0.6, strength) * 1.2;
            rgb = [(gray_of(rgb) * stops.exp2()).min(1.0); 3];
        } else if let Some(mixer) = &self.mixer {
            rgb = fit(mix_any(rgb, mixer), self.open);
        }
        let gray = gray_of(rgb);
        let chroma = rgb[0].max(rgb[1]).max(rgb[2]) - rgb[0].min(rgb[1]).min(rgb[2]);
        let strength = (1.0 + self.saturation) * (1.0 + self.vibrance * (1.0 - chroma.min(1.0)));
        rgb = fit(rgb.map(|v| gray + (v - gray) * strength), self.open);
        if let Some(grading) = &self.grading {
            rgb = fit(grade(rgb, grading), self.open);
        }
        if let Some(share) = chosen {
            rgb = mix([0.15 + gray_of(rgb) * 0.5; 3], rgb, share);
        }
        rgb
    }
}

/// The color mixer. Stronger colors than sRGB has are first brought to its edge, and then made as much
/// stronger again.
fn mix_any(rgb: Rgb, mixer: &Mixer) -> Rgb {
    let least = rgb[0].min(rgb[1]).min(rgb[2]);
    if least >= 0.0 {
        return mix_colors(rgb, mixer);
    }
    let middle = |rgb: Rgb| gray_of(rgb).max(0.3 * rgb[0].max(rgb[1]).max(rgb[2])).max(1e-4);
    let gray = middle(rgb);
    let more = 1.0 - least / gray;
    let mixed = mix_colors(rgb.map(|v| gray + (v - gray) / more), mixer);
    let gray = middle(mixed);
    mixed.map(|v| gray + (v - gray) * more)
}

fn mix_colors(rgb: Rgb, mixer: &Mixer) -> Rgb {
    let [hue, strength, value] = to_hsv(rgb);
    if strength <= 0.0 {
        return rgb;
    }
    let before = luma(rgb);
    // A full slider turns a color halfway to the next primary.
    let turned = from_hsv([hue + by_color(hue, &mixer.hue) * 0.5, strength, value]);
    let same = before / luma(turned).max(1e-4);
    let turned = turned.map(|v| v * same);
    let more = 1.0 + by_color(hue, &mixer.saturation);
    let stops = by_color(hue, &mixer.luminance) * smoothstep(0.08, 0.5, strength) * 0.8;
    turned.map(|v| (before + (v - before) * more) * stops.exp2())
}

/// A [`PointColor`], ready to be compared with others.
struct Similar {
    lab: [f32; 3],
    /// How much its range is wider than usual.
    reach: f32,
    /// In radians, as a share of the color, and in stops of lightness.
    change: [f32; 3],
}

impl Similar {
    fn new(point: &PointColor, amount: f32) -> Self {
        let part = |v: f32| v / 100.0 * amount;
        Self {
            lab: to_oklab(point.color.map(decode)),
            reach: ((point.range - 50.0) / 25.0).exp2(),
            // A full slider turns a color by 60 degrees.
            change: [part(point.hue) * 1.05, part(point.saturation), part(point.luminance) * 0.5],
        }
    }

    /// From 0 for other colors to 1 for this one.
    fn share(&self, rgb: Rgb) -> f32 {
        self.share_of(to_oklab(rgb.map(decode_any)))
    }

    fn share_of(&self, [light, a, b]: [f32; 3]) -> f32 {
        let [own_light, own_a, own_b] = self.lab;
        let (color, own_color) = (a.hypot(b), own_a.hypot(own_b));
        let lighter = (light - own_light) / (0.25 * self.reach);
        let (other, has_color) = if own_color < 0.02 {
            // Grays have no hue to compare.
            ((a - own_a).hypot(b - own_b) / (0.03 * self.reach), 1.0)
        } else {
            let turned = (a * own_b - b * own_a).atan2(a * own_a + b * own_b);
            let stronger = (color - own_color) / ((0.05 + 0.5 * own_color) * self.reach);
            let hue = turned / (0.35 * self.reach);
            (hue.hypot(stronger), smoothstep(0.1 * own_color, 0.4 * own_color, color))
        };
        (1.0 - smoothstep(0.5, 1.5, lighter.hypot(other))) * has_color
    }
}

/// The nearest color that there is: in sRGB, or if `open` in ProPhoto, which has all that a camera sees. Both
/// ways as sRGB values.
fn fit(rgb: Rgb, open: bool) -> Rgb {
    if rgb.iter().all(|v| (0.0..=1.0).contains(v)) {
        return rgb;
    }
    if !open {
        return rgb.map(|v| v.clamp(0.0, 1.0));
    }
    let wide = multiply(&SRGB_TO_PROPHOTO, rgb.map(decode_any));
    // Usually nothing is to be done, and this runs several times for each point of the grid.
    if wide.iter().all(|v| (0.0..=1.0).contains(v)) {
        return rgb;
    }
    multiply(&PROPHOTO_TO_SRGB, wide.map(|v| v.clamp(0.0, 1.0))).map(encode_any)
}

fn change_similar(rgb: Rgb, points: &[Similar], open: bool) -> Rgb {
    let lab = to_oklab(rgb.map(decode_any));
    let mut change = [0.0; 3];
    for point in points {
        let share = point.share_of(lab);
        for (sum, v) in change.iter_mut().zip(point.change) {
            *sum += v * share;
        }
    }
    let [hue, saturation, lightness] = change;
    if change == [0.0; 3] {
        return rgb;
    }
    let [light, a, b] = lab;
    let light = (light * lightness.exp2()).min(1.0);
    let strength = (1.0 + saturation).max(0.0);
    let (sin, cos) = hue.sin_cos();
    let [a, b] = [(a * cos - b * sin) * strength, (a * sin + b * cos) * strength];
    let color = |share: f32| from_oklab([light, a * share, b * share]);
    let fits = |rgb: Rgb| {
        let rgb = if open { multiply(&SRGB_TO_PROPHOTO, rgb) } else { rgb };
        rgb.iter().all(|v| (-1e-3..=1.001).contains(v))
    };
    // Paler if there is no color like that, instead of another hue.
    let mut result = color(1.0);
    if !fits(result) {
        let (mut low, mut high) = (0.0, 1.0);
        for _ in 0..10 {
            let middle = (low + high) / 2.0;
            if fits(color(middle)) { low = middle } else { high = middle }
        }
        result = color(low);
    }
    fit(result.map(encode_any), open)
}

/// Blends the values of the two nearest of [`COLORS`]. `hue` is from 0 to 6.
fn by_color(hue: f32, values: &[f32; 8]) -> f32 {
    let degrees = hue * 60.0;
    let next = COLORS.iter().position(|(_, at)| *at > degrees).unwrap_or(COLORS.len());
    let from = COLORS[next - 1].1;
    let to = COLORS.get(next).map_or(360.0, |(_, at)| *at);
    let share = smoothstep(from, to, degrees);
    values[next - 1] * (1.0 - share) + values[next % COLORS.len()] * share
}

/// Haze adds light that is about the same everywhere. Take it away, or add some. May leave the range from
/// 0 to 1.
pub fn dehaze(rgb: Rgb, amount: f32) -> Rgb {
    if amount < 0.0 {
        return mix(rgb, [0.75; 3], -amount * 0.45);
    }
    let haze = 0.2 * amount;
    let gray = gray_of(rgb);
    // Keeps white white, and middle tones about as bright as before.
    let clear = ((gray - haze * (1.0 - gray)).max(0.0)).powf(1.0 - 0.25 * amount);
    let gain = clear / gray.max(1e-4);
    rgb.map(|v| clear + (v * gain - clear) * (1.0 + 0.2 * amount))
}

/// Turns a color by some radians, as bright as it was. May leave the range from 0 to 1.
pub fn turn(rgb: Rgb, angle: f32) -> Rgb {
    let [light, a, b] = to_oklab(rgb.map(decode_any));
    let (sin, cos) = angle.sin_cos();
    from_oklab([light, a * cos - b * sin, a * sin + b * cos]).map(encode_any)
}

fn grade(rgb: Rgb, grading: &Grading) -> Rgb {
    let gray = gray_of(rgb);
    let middle = 0.5 - grading.balance / 100.0 * 0.35;
    let reach = 0.1 + 0.4 * grading.blending / 100.0;
    let bright = smoothstep(middle - reach, middle + reach, gray);
    let between = 4.0 * gray * (1.0 - gray);
    // Leaves black and white alone.
    let inside = between.max(0.0).sqrt();
    let mut result = rgb;
    for (tone, share) in [
        (&grading.shadows, 1.0 - bright),
        (&grading.midtones, between),
        (&grading.highlights, bright),
        (&grading.all, 1.0),
    ] {
        let color = from_hsv([tone.hue / 60.0, 1.0, 1.0]);
        let level = luma(color);
        for c in 0..3 {
            let tint = (color[c] - level) * tone.saturation * 0.35 + tone.luminance * 0.2;
            result[c] += tint * share * inside;
        }
    }
    result
}

pub struct Grade {
    pub base: Base,
    /// `Own` starts from linear ProPhoto too, because a LUT needs all colors.
    pub wide: bool,
    /// Display values that become 0 and 1.
    pub black: f32,
    pub white: f32,
    pub adjust: Adjust,
    pub lut: Option<(Arc<Cube>, f32)>,
    pub open: bool,
}

impl Grade {
    /// Also make colors that sRGB doesn't have, with values below 0 or above 1. Those that it has stay the
    /// same. Then it starts from ProPhoto.
    pub fn open(&mut self) {
        (self.open, self.wide, self.adjust.open) = (true, true, true);
    }

    /// From linear light, after exposure, to sRGB from 0 to 1.
    pub fn show(&self, light: Rgb) -> Rgb {
        let rgb = match &self.base {
            Base::Own(curve) => curve.show(light, self.wide, self.open),
            Base::Profile(profile) => multiply(&PROPHOTO_TO_SRGB, profile.apply(light)),
            Base::Film(filmed) => filmed.apply(light),
        };
        let mut rgb = fit(rgb.map(encode_any), self.open);
        if let Base::Film(filmed) = &self.base
            && filmed.amount != 1.0
        {
            let own = fit(filmed.own.show(light, self.wide, self.open).map(encode_any), self.open);
            rgb = fit(mix(own, rgb, filmed.amount), self.open);
        }
        if let Some((cube, amount)) = &self.lut {
            let after = if cube.space.is_scene() {
                // This kind makes a picture from light by itself.
                cube.at(cube.space.enter(light))
            } else {
                cube.at(rgb)
            };
            rgb = fit(mix(rgb, after, *amount), self.open);
        }
        rgb = rgb.map(|v| (v - self.black) / (self.white - self.black));
        self.adjust.apply(fit(rgb, self.open))
    }

    /// The grid for the shader, with red changing fastest.
    pub fn bake(&self) -> Vec<[f16; 4]> {
        let lights: Vec<f32> =
            (0..GRID).map(|i| from_grid(i as f32 / (GRID - 1) as f32)).collect();
        let light = |i: usize| [i % GRID, i / GRID % GRID, i / GRID / GRID].map(|i| lights[i]);
        (0..GRID * GRID * GRID)
            .into_par_iter()
            .with_min_len(1024)
            .map(|i| {
                let [r, g, b] = self.show(light(i)).map(f16::from_f32);
                [r, g, b, f16::ONE]
            })
            .collect()
    }
}

/// From linear sRGB to what [`Base::Profile`] starts with.
pub fn widen(rgb: Rgb) -> Rgb {
    multiply(&SRGB_TO_PROPHOTO, rgb)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edits::Tone;

    fn close(a: Rgb, b: Rgb, tolerance: f32) -> bool {
        a.iter().zip(b).all(|(a, b)| (a - b).abs() <= tolerance)
    }

    fn adjust(change: impl FnOnce(&mut Edits), rgb: Rgb) -> Rgb {
        let mut edits = Edits::default();
        change(&mut edits);
        Adjust::new(&edits, 1.0).apply(rgb)
    }

    const RED: Rgb = [0.8, 0.2, 0.15];
    const BLUE: Rgb = [0.2, 0.3, 0.8];

    #[test]
    fn grid_covers_light_and_comes_back() {
        for v in [0.0, 1e-4, 0.01, 0.18, 1.0, 10.0] {
            assert!((from_grid(to_grid(v)) - v).abs() < 1e-3 * v.max(1e-3), "{v}");
        }
        assert_eq!((to_grid(0.0), to_grid(1e6)), (0.0, 1.0));
        let one = to_grid(1.0) * (GRID - 1) as f32;
        assert!((one - one.round()).abs() < 1e-4, "{one}");
    }

    #[test]
    fn no_changes_change_nothing() {
        for rgb in [RED, BLUE, [0.0; 3], [1.0; 3], [0.4; 3]] {
            assert!(close(adjust(|_| (), rgb), rgb, 1e-6));
        }
    }

    #[test]
    fn point_colors_change_what_looks_similar() {
        let change = |change: fn(&mut PointColor), rgb| {
            let mut point = PointColor { color: BLUE, ..Default::default() };
            change(&mut point);
            adjust(|edits| edits.point_colors = vec![point], rgb)
        };
        let similar = [0.25, 0.33, 0.75];
        for rgb in [RED, BLUE, similar, [0.5; 3], [0.0; 3], [1.0; 3]] {
            assert!(close(change(|_| (), rgb), rgb, 1e-3), "no change changes nothing");
        }
        for rgb in [RED, [0.5; 3], [1.0; 3], [0.0; 3], [0.2, 0.7, 0.3]] {
            assert!(close(change(|point| point.saturation = -100.0, rgb), rgb, 1e-3), "{rgb:?}");
        }
        for rgb in [BLUE, similar] {
            let [_, strength, _] = to_hsv(change(|point| point.saturation = -100.0, rgb));
            assert!(strength < 0.05, "{strength}");
            assert!(luma(change(|point| point.luminance = 100.0, rgb)) > luma(rgb) + 0.08);
            let [r, _, b] = change(|point| point.hue = 100.0, rgb);
            assert!(r > b - 0.05, "blue turns to purple");
        }
        // As strong as possible, but the same hue.
        let [r, g, b] = change(|point| point.saturation = 100.0, BLUE);
        assert!(b > BLUE[2] && r < g + 0.05 && [r, g, b].iter().all(|v| (0.0..=1.0).contains(v)));
        // A wider range reaches more.
        let further = [0.3, 0.55, 0.7];
        let narrow = change(|point| (point.saturation, point.range) = (-100.0, 10.0), further);
        let wide = change(|point| (point.saturation, point.range) = (-100.0, 90.0), further);
        assert!(close(narrow, further, 1e-3));
        assert!(to_hsv(wide)[1] < 0.2);
    }

    #[test]
    fn grays_can_be_picked_too() {
        let point = PointColor { color: [0.5; 3], luminance: -100.0, ..Default::default() };
        let darker = |rgb| adjust(|edits| edits.point_colors = vec![point], rgb);
        assert!(darker([0.5; 3])[0] < 0.4);
        assert!(close(darker(RED), RED, 1e-3) && close(darker([1.0; 3]), [1.0; 3], 1e-3));
    }

    #[test]
    fn color_sliders_only_change_their_color() {
        let darker = |edits: &mut Edits| edits.mixer.luminance[5] = -100.0;
        assert!(luma(adjust(darker, BLUE)) < luma(BLUE) - 0.05);
        assert!(close(adjust(darker, RED), RED, 1e-4));
        assert!(close(adjust(darker, [0.5; 3]), [0.5; 3], 1e-4), "gray has no color");
        let paler = |edits: &mut Edits| edits.mixer.saturation[5] = -100.0;
        let [_, strength, _] = to_hsv(adjust(paler, BLUE));
        assert!(strength < 0.3, "{strength}");
        let turned = adjust(|edits| edits.mixer.hue[0] = 100.0, [0.8, 0.2, 0.2]);
        assert!(turned[1] > turned[2] + 0.1, "red turns to orange: {turned:?}");
    }

    #[test]
    fn black_and_white_can_weigh_colors() {
        let red_filter = |edits: &mut Edits| {
            edits.black_white = true;
            edits.gray_mixer[0] = 80.0;
            edits.gray_mixer[5] = -80.0;
        };
        let (red, blue) = (adjust(red_filter, RED), adjust(red_filter, BLUE));
        assert!(red[0] == red[1] && red[1] == red[2]);
        assert!(red[0] > luma(RED) + 0.05 && blue[0] < luma(BLUE) - 0.05);
    }

    #[test]
    fn grading_tints_shadows_and_highlights_apart() {
        let split = |edits: &mut Edits| {
            edits.grading.shadows = Tone { hue: 240.0, saturation: 60.0, luminance: 0.0 };
            edits.grading.highlights = Tone { hue: 40.0, saturation: 60.0, luminance: 0.0 };
        };
        let (dark, light) = (adjust(split, [0.15; 3]), adjust(split, [0.85; 3]));
        assert!(dark[2] > dark[0] + 0.03 && light[0] > light[2] + 0.03, "{dark:?} {light:?}");
        assert!(close(adjust(split, [0.0; 3]), [0.0; 3], 1e-6));
        assert!(close(adjust(split, [1.0; 3]), [1.0; 3], 1e-6));
    }

    #[test]
    fn turning_colors_keeps_gray_and_brightness() {
        let red = [0.7, 0.3, 0.3];
        let same = |a: Rgb, b: Rgb| a.iter().zip(b).all(|(a, b)| (a - b).abs() < 0.002);
        assert!(same(turn([0.4; 3], 2.0), [0.4; 3]) && same(turn(red, std::f32::consts::TAU), red));
        let green = turn(red, 2.1);
        assert!(green[1] > green[0] && green[1] > green[2], "{green:?}");
        assert!((to_oklab(green.map(decode))[0] - to_oklab(red.map(decode))[0]).abs() < 0.01);
    }

    #[test]
    fn dehaze_adds_contrast_and_keeps_white() {
        for amount in [-100.0, 50.0, 100.0] {
            let shown: Vec<f32> = (0..=100)
                .map(|i| adjust(|edits| edits.dehaze = amount, [i as f32 / 100.0; 3])[0])
                .collect();
            assert!(shown.is_sorted(), "{amount}");
            assert!(amount < 0.0 || shown[100] > 0.999);
        }
        assert!(adjust(|edits| edits.dehaze = 100.0, [0.3; 3])[0] < 0.27);
    }

    #[test]
    fn adobe_curve_is_smooth_and_rises() {
        let shown: Vec<f32> = (0..=1000).map(|i| adobe_curve(i as f32 / 1000.0)).collect();
        assert!(shown.is_sorted());
        assert!((shown[100] - 0.1949).abs() < 1e-3 && shown[1000] == 1.0);
    }
}

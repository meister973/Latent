//! What the user can change about a photo.
//!
//! Saved to disk by name (see `library.rs`): don't rename fields or change what they mean. New
//! fields have to do nothing by default, or `library.rs` has to switch them off for older files.

use std::{collections::HashSet, sync::Mutex};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::{crop::Crop, heal::Spots, look::Basics, mask::Masks};

pub const MAX_EXPOSURE: f32 = 5.0;

/// The default means "as the camera shot it".
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Edits {
    /// In stops.
    pub exposure: f32,
    /// Everything from here on runs from -100 to 100.
    pub contrast: f32,
    pub highlights: f32,
    pub shadows: f32,
    pub whites: f32,
    pub blacks: f32,
    /// Throw away what is brighter than the first color that the sensor clipped, like before 0.7.
    pub clip_highlights: bool,
    /// Highlights and shadows look at each pixel by itself, like before 1.3, and not at its surroundings. See
    /// `regions.rs`.
    pub plain_regions: bool,
    /// What the photo was lit with, if it isn't what the camera thought.
    pub light: Light,
    /// Positive is warmer. This and `tint` are on top of the light.
    pub temperature: f32,
    /// Positive is more magenta, negative more green.
    pub tint: f32,
    /// Saturation that spares colors which are strong already.
    pub vibrance: f32,
    pub saturation: f32,
    /// Contrast of large, small and hazy things.
    pub clarity: f32,
    pub texture: f32,
    pub dehaze: f32,
    /// From 0 to 100.
    pub sharpness: f32,
    pub sharpening: Sharpening,
    /// Noise reduction, from 0 to 100. 50 suits the noise that was measured in the photo.
    pub noise: f32,
    pub color_noise: f32,
    /// How much of the photo comes from the AI denoiser, from 0 (not used) to 100.
    pub ai_denoise: f32,
    /// Leave out the sharpening that every raw starts with, like before 0.8. See [`Basics`].
    pub plain_sharpness: bool,
    /// The same for noise reduction.
    pub plain_color: bool,
    /// Both are the same for every raw, like before 1.3, and don't depend on how noisy it is.
    pub fixed_basics: bool,
    pub style: Style,
    pub curves: Curves,
    pub mixer: Mixer,
    pub black_white: bool,
    /// How bright each color becomes in black and white, by [`COLORS`].
    pub gray_mixer: [f32; 8],
    pub grading: Grading,
    /// Colors that were picked in the photo to be changed. At most [`MAX_POINT_COLORS`].
    pub point_colors: Vec<PointColor>,
    pub calibration: Calibration,
    pub grain: Grain,
    pub vignette: Vignette,
    pub defringe: Defringe,
    pub lens: Lens,
    pub masks: Masks,
    pub spots: Spots,
    pub crop: Crop,
}

/// How to correct the faults of the lens. Works if something is known about it.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Lens {
    pub on: bool,
    /// Where the numbers are from: [`crate::lens::CAMERA`], the name of a file, or empty for the best
    /// there is.
    pub profile: Name,
    /// From 0 to 200. 100 is what the numbers say.
    pub distortion: f32,
    pub vignetting: f32,
    /// Remove colored edges, too.
    pub fringes: bool,
}

impl Default for Lens {
    fn default() -> Self {
        Self { on: true, profile: Name::EMPTY, distortion: 100.0, vignetting: 100.0, fringes: true }
    }
}

impl Lens {
    pub const OFF: Self =
        Self { on: false, profile: Name::EMPTY, distortion: 100.0, vignetting: 100.0, fringes: true };
}

/// The color of light. The default is what the camera found.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Light {
    /// Its temperature, or 0 for the default.
    pub kelvin: f32,
    /// Positive for light that is greener than daylight and candles, which makes the photo more
    /// magenta. From -150 to 150, like Adobe's.
    pub tint: f32,
}

impl Light {
    pub fn is_known(self) -> bool {
        self.kelvin > 0.0
    }
}

/// The colors that can be adjusted apart from each other, and their hues in degrees.
pub const COLORS: [(&str, f32); 8] = [
    ("Red", 0.0),
    ("Orange", 30.0),
    ("Yellow", 60.0),
    ("Green", 120.0),
    ("Aqua", 180.0),
    ("Blue", 240.0),
    ("Purple", 270.0),
    ("Magenta", 300.0),
];

/// Profiles and LUTs. Amounts are from 0 to 200, in percent.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Style {
    /// The name of a camera profile or the file of a creative profile. Empty is Latent's own.
    pub profile: Name,
    pub amount: f32,
    /// The file of a LUT.
    pub lut: Name,
    pub lut_amount: f32,
    /// Only for films.
    pub film: Emulsion,
}

/// What a film does besides its colors. All but the exposure are from 0 to 200, in percent of what it really
/// does.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Emulsion {
    /// Stops of light more or less on a negative, which is then printed as bright as always.
    pub exposure: f32,
    pub grain: f32,
    /// The red light around bright things.
    pub glow: f32,
    pub softness: f32,
}

impl Default for Emulsion {
    fn default() -> Self {
        Self { exposure: 0.0, grain: 100.0, glow: 100.0, softness: 100.0 }
    }
}

impl Emulsion {
    /// The same colors, for pictures that don't show the rest.
    pub fn colors(self) -> Self {
        Self { exposure: self.exposure, ..Default::default() }
    }
}

impl Default for Style {
    fn default() -> Self {
        Self {
            profile: Name::default(),
            amount: 100.0,
            lut: Name::default(),
            lut_amount: 100.0,
            film: Emulsion::default(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Curves {
    /// Changes brightness and keeps the hue.
    pub all: Points,
    pub red: Points,
    pub green: Points,
    pub blue: Points,
}

pub const MAX_POINTS: usize = 16;

pub const MAX_POINT_COLORS: usize = 8;

/// One color of the photo and what to do with everything that looks similar.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PointColor {
    /// In sRGB from 0 to 1, as it is before the sliders for color.
    pub color: [f32; 3],
    pub hue: f32,
    pub saturation: f32,
    pub luminance: f32,
    /// How different a color may be, from 0 to 100.
    pub range: f32,
}

impl Default for PointColor {
    fn default() -> Self {
        Self { color: [0.5; 3], hue: 0.0, saturation: 0.0, luminance: 0.0, range: 50.0 }
    }
}

/// Takes the color out of seams next to much brighter things, from 0 to 100. Lenses make them where
/// something is a little out of focus, so they can't be corrected like other colored edges.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Defringe {
    pub purple: f32,
    pub green: f32,
}

/// Points of a curve from left to right, from 0 to 1. None is a straight line.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Points {
    count: usize,
    /// Zero after the first `count`.
    points: [[f32; 2]; MAX_POINTS],
}

impl Points {
    /// Leaves out what can't be used, and points after the first [`MAX_POINTS`].
    pub fn new(points: impl IntoIterator<Item = [f32; 2]>) -> Self {
        let mut all = Self::default();
        for [x, y] in points {
            let last = all.get().last().map_or(-1.0, |p| p[0]);
            if x.is_finite() && y.is_finite() && x > last && x <= 1.0 && all.count < MAX_POINTS {
                all.points[all.count] = [x, y.clamp(0.0, 1.0)];
                all.count += 1;
            }
        }
        let straight = all.get().iter().all(|p| p[0] == p[1]);
        let ends = all.get().first().zip(all.get().last());
        if all.count < 2 || straight && ends == Some((&[0.0, 0.0], &[1.0, 1.0])) {
            return Self::default();
        }
        all
    }

    pub fn get(&self) -> &[[f32; 2]] {
        &self.points[..self.count]
    }
}

impl Serialize for Points {
    fn serialize<S: Serializer>(&self, to: S) -> Result<S::Ok, S::Error> {
        self.get().serialize(to)
    }
}

impl<'de> Deserialize<'de> for Points {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        Vec::deserialize(from).map(Self::new)
    }
}

/// One value for each of [`COLORS`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Mixer {
    pub hue: [f32; 8],
    pub saturation: [f32; 8],
    pub luminance: [f32; 8],
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Grading {
    pub shadows: Tone,
    pub midtones: Tone,
    pub highlights: Tone,
    pub all: Tone,
    /// How far shadows and highlights reach into each other, from 0 to 100.
    pub blending: f32,
    /// Positive makes more of the photo count as highlights.
    pub balance: f32,
}

impl Default for Grading {
    fn default() -> Self {
        Self {
            shadows: Tone::default(),
            midtones: Tone::default(),
            highlights: Tone::default(),
            all: Tone::default(),
            blending: 50.0,
            balance: 0.0,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tone {
    /// In degrees.
    pub hue: f32,
    /// From 0 to 100.
    pub saturation: f32,
    pub luminance: f32,
}

/// How to sharpen. How much is [`Edits::sharpness`].
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Sharpening {
    /// In pixels, from 0.5 to 3.
    pub radius: f32,
    /// Leaves out even areas, from 0 to 100.
    pub masking: f32,
}

impl Default for Sharpening {
    fn default() -> Self {
        Self { radius: 1.0, masking: 0.0 }
    }
}

/// Moves the colors that all others are mixed from: red, green and blue. Grays stay as they are.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Calibration {
    /// Positive goes from red to yellow, from green to aqua and from blue to purple.
    pub hue: [f32; 3],
    pub saturation: [f32; 3],
}

/// From 0 to 100.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Grain {
    pub amount: f32,
    pub size: f32,
    pub roughness: f32,
}

impl Default for Grain {
    fn default() -> Self {
        Self {
            amount: 0.0,
            size: 25.0,
            roughness: 50.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Vignette {
    /// Negative darkens the corners.
    pub amount: f32,
    /// How far from the middle it starts, from 0 to 100.
    pub midpoint: f32,
    /// Positive is rounder.
    pub roundness: f32,
    /// From 0 to 100.
    pub feather: f32,
}

impl Default for Vignette {
    fn default() -> Self {
        Self {
            amount: 0.0,
            midpoint: 50.0,
            roundness: 0.0,
            feather: 50.0,
        }
    }
}

/// Text that is as cheap to copy as a number. Each different one is kept until the program ends, so
/// only use it for things like file names.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Name(&'static str);

impl Name {
    pub const EMPTY: Self = Self("");

    pub fn new(text: &str) -> Self {
        static ALL: Mutex<Option<HashSet<&'static str>>> = Mutex::new(None);
        let mut all = ALL.lock().unwrap_or_else(|e| e.into_inner());
        let all = all.get_or_insert_default();
        Self(all.get(text).copied().unwrap_or_else(|| {
            let text: &'static str = text.to_owned().leak();
            all.insert(text);
            text
        }))
    }

    pub fn get(self) -> &'static str {
        self.0
    }

    pub fn is_empty(self) -> bool {
        self.0.is_empty()
    }
}

impl Serialize for Name {
    fn serialize<S: Serializer>(&self, to: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(to)
    }
}

impl<'de> Deserialize<'de> for Name {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        String::deserialize(from).map(|text| Self::new(&text))
    }
}

impl Edits {
    /// Nothing done to the photo at all, also not to what the lens did. Masks and healing belong to
    /// places in this one.
    pub fn as_recorded() -> Self {
        Self { lens: Lens::OFF, clip_highlights: true, plain_sharpness: true, plain_color: true, ..Default::default() }
    }

    /// Goes `share` of the way to `full`. More than 1 makes the difference bigger.
    ///
    /// Settings that say how much change gradually. Those that say which kind, like a hue or the
    /// size of the grain, are taken from `full`.
    pub fn toward(&self, full: &Self, share: f32) -> Self {
        if share <= 0.0 {
            return self.clone();
        }
        if share == 1.0 {
            return Self {
                crop: self.crop,
                lens: self.lens,
                masks: self.masks.clone(),
                spots: self.spots.clone(),
                ..full.clone()
            };
        }
        let mix = |field: fn(&Self) -> f32| {
            let (from, to) = (field(self), field(full));
            from + (to - from) * share
        };
        let mix_all = |field: fn(&Self) -> [f32; 8]| {
            let (from, to) = (field(self), field(full));
            std::array::from_fn(|i| from[i] + (to[i] - from[i]) * share)
        };
        let mix_three = |field: fn(&Self) -> [f32; 3]| {
            let (from, to) = (field(self), field(full));
            std::array::from_fn(|i| from[i] + (to[i] - from[i]) * share)
        };
        let tone = |field: fn(&Grading) -> Tone| {
            let (from, to) = (field(&self.grading), field(&full.grading));
            Tone {
                hue: to.hue,
                saturation: from.saturation + (to.saturation - from.saturation) * share,
                luminance: from.luminance + (to.luminance - from.luminance) * share,
            }
        };
        let curve = |field: fn(&Curves) -> Points| {
            let (from, to) = (field(&self.curves), field(&full.curves));
            let straight = from == Points::default();
            // Between two bent curves there is no simple in between.
            if !straight {
                return to;
            }
            Points::new(to.get().iter().map(|[x, y]| [*x, x + (y - x) * share]))
        };
        // What raws start with turns into numbers if `full` has all of it in numbers.
        let number = |own: f32, basic: f32, becomes: bool| if becomes { Basics::and(basic, own) } else { own };
        let sharpness = number(self.sharpness, Basics::SHARPNESS, full.plain_sharpness && !self.plain_sharpness);
        let color_noise = number(self.color_noise, Basics::COLOR_NOISE, full.plain_color && !self.plain_color);
        let same_profile = self.style.profile == full.style.profile;
        let before = if same_profile { self.style.amount } else { 0.0 };
        let same_lut = self.style.lut == full.style.lut;
        let lut_before = if same_lut { self.style.lut_amount } else { 0.0 };
        let film_before = if same_profile { self.style.film } else { full.style.film };
        let film = |of: fn(&Emulsion) -> f32| of(&film_before) + (of(&full.style.film) - of(&film_before)) * share;
        let mixed = Self {
            exposure: mix(|e| e.exposure),
            contrast: mix(|e| e.contrast),
            highlights: mix(|e| e.highlights),
            shadows: mix(|e| e.shadows),
            whites: mix(|e| e.whites),
            blacks: mix(|e| e.blacks),
            clip_highlights: full.clip_highlights,
            plain_regions: full.plain_regions,
            light: if full.light.is_known() { full.light } else { self.light },
            temperature: mix(|e| e.temperature),
            tint: mix(|e| e.tint),
            vibrance: mix(|e| e.vibrance),
            saturation: mix(|e| e.saturation),
            clarity: mix(|e| e.clarity),
            texture: mix(|e| e.texture),
            dehaze: mix(|e| e.dehaze),
            sharpness: sharpness + (full.sharpness - sharpness) * share,
            sharpening: full.sharpening,
            noise: mix(|e| e.noise),
            color_noise: color_noise + (full.color_noise - color_noise) * share,
            ai_denoise: mix(|e| e.ai_denoise),
            plain_sharpness: full.plain_sharpness,
            plain_color: full.plain_color,
            fixed_basics: full.fixed_basics,
            style: Style {
                amount: before + (full.style.amount - before) * share,
                lut_amount: lut_before + (full.style.lut_amount - lut_before) * share,
                film: Emulsion {
                    exposure: film(|f| f.exposure),
                    grain: film(|f| f.grain),
                    glow: film(|f| f.glow),
                    softness: film(|f| f.softness),
                },
                ..full.style
            },
            curves: Curves {
                all: curve(|c| c.all),
                red: curve(|c| c.red),
                green: curve(|c| c.green),
                blue: curve(|c| c.blue),
            },
            mixer: Mixer {
                hue: mix_all(|e| e.mixer.hue),
                saturation: mix_all(|e| e.mixer.saturation),
                luminance: mix_all(|e| e.mixer.luminance),
            },
            black_white: full.black_white,
            gray_mixer: mix_all(|e| e.gray_mixer),
            grading: Grading {
                shadows: tone(|g| g.shadows),
                midtones: tone(|g| g.midtones),
                highlights: tone(|g| g.highlights),
                all: tone(|g| g.all),
                ..full.grading
            },
            point_colors: if self.point_colors == full.point_colors {
                self.point_colors.clone()
            } else {
                let part = |point: &PointColor| PointColor {
                    hue: point.hue * share,
                    saturation: point.saturation * share,
                    luminance: point.luminance * share,
                    ..*point
                };
                full.point_colors.iter().map(part).collect()
            },
            calibration: Calibration {
                hue: mix_three(|e| e.calibration.hue),
                saturation: mix_three(|e| e.calibration.saturation),
            },
            grain: Grain { amount: mix(|e| e.grain.amount), ..full.grain },
            vignette: Vignette { amount: mix(|e| e.vignette.amount), ..full.vignette },
            defringe: Defringe {
                purple: mix(|e| e.defringe.purple),
                green: mix(|e| e.defringe.green),
            },
            lens: self.lens,
            masks: self.masks.clone(),
            spots: self.spots.clone(),
            crop: self.crop,
        };
        Self { crop: self.crop, ..mixed.sanitized() }
    }

    /// Make values from a file safe to use.
    pub fn sanitized(self) -> Self {
        let signed = |v: f32| v.clamp(-100.0, 100.0);
        let share = |v: f32| v.clamp(0.0, 100.0);
        let double = |v: f32| v.clamp(0.0, 200.0);
        let tone = |tone: Tone| Tone {
            hue: tone.hue.clamp(0.0, 360.0),
            saturation: share(tone.saturation),
            luminance: signed(tone.luminance),
        };
        Self {
            exposure: self.exposure.clamp(-MAX_EXPOSURE, MAX_EXPOSURE),
            contrast: signed(self.contrast),
            highlights: signed(self.highlights),
            shadows: signed(self.shadows),
            whites: signed(self.whites),
            blacks: signed(self.blacks),
            clip_highlights: self.clip_highlights,
            plain_regions: self.plain_regions,
            light: if self.light.kelvin > 0.0 {
                Light {
                    kelvin: self.light.kelvin.clamp(2000.0, 50_000.0),
                    tint: self.light.tint.clamp(-150.0, 150.0),
                }
            } else {
                Light::default()
            },
            temperature: signed(self.temperature),
            tint: signed(self.tint),
            vibrance: signed(self.vibrance),
            saturation: signed(self.saturation),
            clarity: signed(self.clarity),
            texture: signed(self.texture),
            dehaze: signed(self.dehaze),
            sharpness: share(self.sharpness),
            sharpening: Sharpening {
                radius: self.sharpening.radius.clamp(0.5, 3.0),
                masking: share(self.sharpening.masking),
            },
            noise: share(self.noise),
            color_noise: share(self.color_noise),
            ai_denoise: share(self.ai_denoise),
            plain_sharpness: self.plain_sharpness,
            plain_color: self.plain_color,
            fixed_basics: self.fixed_basics,
            style: Style {
                amount: double(self.style.amount),
                lut_amount: double(self.style.lut_amount),
                film: Emulsion {
                    exposure: self.style.film.exposure.clamp(-3.0, 3.0),
                    grain: double(self.style.film.grain),
                    glow: double(self.style.film.glow),
                    softness: double(self.style.film.softness),
                },
                ..self.style
            },
            curves: self.curves,
            mixer: Mixer {
                hue: self.mixer.hue.map(signed),
                saturation: self.mixer.saturation.map(signed),
                luminance: self.mixer.luminance.map(signed),
            },
            black_white: self.black_white,
            gray_mixer: self.gray_mixer.map(signed),
            grading: Grading {
                shadows: tone(self.grading.shadows),
                midtones: tone(self.grading.midtones),
                highlights: tone(self.grading.highlights),
                all: tone(self.grading.all),
                blending: share(self.grading.blending),
                balance: signed(self.grading.balance),
            },
            point_colors: self
                .point_colors
                .into_iter()
                .take(MAX_POINT_COLORS)
                .map(|point| PointColor {
                    color: point.color.map(|v| v.clamp(0.0, 1.0)),
                    hue: signed(point.hue),
                    saturation: signed(point.saturation),
                    luminance: signed(point.luminance),
                    range: share(point.range),
                })
                .collect(),
            calibration: Calibration {
                hue: self.calibration.hue.map(signed),
                saturation: self.calibration.saturation.map(signed),
            },
            grain: Grain {
                amount: share(self.grain.amount),
                size: share(self.grain.size),
                roughness: share(self.grain.roughness),
            },
            vignette: Vignette {
                amount: signed(self.vignette.amount),
                midpoint: share(self.vignette.midpoint),
                roundness: signed(self.vignette.roundness),
                feather: share(self.vignette.feather),
            },
            defringe: Defringe {
                purple: share(self.defringe.purple),
                green: share(self.defringe.green),
            },
            lens: Lens {
                distortion: double(self.lens.distortion),
                vignetting: double(self.lens.vignetting),
                ..self.lens
            },
            masks: self.masks.sanitized(),
            spots: self.spots.sanitized(),
            crop: self.crop.sanitized(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_shared() {
        let a = Name::new(&String::from("Portra"));
        assert_eq!(a.get().as_ptr(), Name::new("Portra").get().as_ptr());
        assert!(Name::default().is_empty() && Name::new("").is_empty());
    }

    #[test]
    fn presets_can_be_used_by_halves_and_twice() {
        let from = Edits { exposure: 1.0, contrast: 10.0, ..Default::default() };
        let mut full = Edits { contrast: 30.0, ..from.clone() };
        full.style = Style { profile: Name::new("a.xmp"), amount: 80.0, ..full.style };
        full.grain = Grain { amount: 70.0, size: 45.0, roughness: 45.0 };
        full.curves.red = Points::new([[0.0, 0.2], [1.0, 1.0]]);
        assert_eq!(from.toward(&full, 0.0), from);
        assert_eq!(from.toward(&full, 1.0), full);
        let half = from.toward(&full, 0.5);
        assert_eq!((half.exposure, half.contrast, half.style.amount), (1.0, 20.0, 40.0));
        assert_eq!((half.grain.amount, half.grain.size), (35.0, 45.0));
        assert_eq!(half.curves.red.get(), [[0.0, 0.1], [1.0, 1.0]]);
        let double = from.toward(&full, 2.0);
        assert_eq!((double.contrast, double.style.amount, double.grain.amount), (50.0, 160.0, 100.0));
        // One that turns off what raws start with and has its own number for it.
        let sharp = Edits { sharpness: 67.0, plain_sharpness: true, ..from.clone() };
        assert_eq!(from.toward(&sharp, 0.0), from);
        assert_eq!(from.toward(&sharp, 0.5), Edits { sharpness: 53.5, ..sharp.clone() });
        assert_eq!(from.toward(&sharp, 1.0), sharp);
    }

    #[test]
    fn curves_from_files_are_put_in_order() {
        let points = [[0.0, 0.1], [0.5, 2.0], [0.4, 0.4], [f32::NAN, 0.0], [1.0, 1.0]];
        assert_eq!(Points::new(points).get(), [[0.0, 0.1], [0.5, 1.0], [1.0, 1.0]]);
        assert_eq!(Points::new([[0.0, 0.0], [0.5, 0.5], [1.0, 1.0]]), Points::default());
        assert_eq!(Points::new([[0.3, 0.3]]), Points::default());
        let many = (0..100).map(|i| [i as f32 / 99.0, 0.5]);
        assert_eq!(Points::new(many).get().len(), MAX_POINTS);
    }

    #[test]
    fn edits_survive_saving() {
        let mut edits = Edits::default();
        edits.style.profile = Name::new("Camera VV");
        edits.curves.red = Points::new([[0.0, 0.1], [1.0, 0.9]]);
        edits.mixer.hue[3] = -20.0;
        edits.grading.balance = 5.0;
        let text = serde_json::to_string(&edits).unwrap();
        assert_eq!(serde_json::from_str::<Edits>(&text).unwrap(), edits);
        // Files from before all this.
        let old: Edits = serde_json::from_str(r#"{"exposure": 1.0}"#).unwrap();
        assert_eq!(old, Edits { exposure: 1.0, ..Default::default() });
    }
}

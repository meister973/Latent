//! From linear camera colors to the screen: what the shader needs to know about a photo's settings.
//!
//! [`Look::to_srgb`] is the same math on the CPU, for the histogram, the automatic settings and
//! tests. Keep it in step with `fs` in `image.wgsl`; the test `gpu::tests::shader_matches_the_cpu`
//! compares them. Everything after exposure is in `grade.rs`, for both.

use std::{ops::RangeInclusive, sync::Arc};

use bytemuck::{Pod, Zeroable};

pub use crate::edits::{Edits, MAX_EXPOSURE};
use crate::{
    edits::{Calibration, Light, Name},
    film,
    grade::{Adjust, Base, Filmed, Grade, Profile, Sigmoid, dehaze, turn, widen},
    mask::{Here, Strength},
    measure::Noise,
    profile::Creative,
    raw::ColorParams,
    regions,
    shelf,
    table::{Cube, PROPHOTO_TO_SRGB, SRGB_TO_PROPHOTO, XYZ_TO_PROPHOTO, multiply, xyz_of},
};

/// Fitted to the JPEGs a Sony A7 IV embeds in its raws, over 22 photos: the brightness
/// distribution then differs by 0.012 RMS (display scale 0..=1), against 0.158 without a curve.
pub const BASE_GAIN: f32 = 2.05;
const BASE_CONTRAST: f32 = 1.6;
/// Stays put when contrast changes.
pub const MID_GRAY: f32 = 0.1845;
/// The same for Adobe's curves, which make it as bright on the screen.
const PROFILE_MID_GRAY: f32 = 0.096;
const LUMA: [f32; 3] = [0.2126, 0.7152, 0.0722];
const PROPHOTO_LUMA: [f32; 3] = [0.2880, 0.7119, 0.0001];
/// Exposure in stops for cameras of which Adobe's isn't known. Most have about this.
pub const USUAL_BASELINE: f32 = 0.35;

/// How far a full slider moves red against green (and blue the other way), in stops.
pub const TEMPERATURE_STOPS: f32 = 1.0;
/// How far a full slider moves green.
pub const TINT_STOPS: f32 = 0.5;
/// What the other sliders do at 100. Contrast changes the power, as stops of it.
pub const CONTRAST_STOPS: f32 = 0.7;
/// A share of the stops above mid gray. Any stronger and brighter pixels would end up darker than
/// their neighbors.
pub const HIGHLIGHTS: f32 = 0.34;
pub const SHADOWS_STOPS: f32 = 2.0;
/// How far they move what is shown as white and black.
pub const WHITES: f32 = -0.2;
pub const BLACKS: f32 = -0.1;
pub const SHARPNESS: f32 = 1.5;
/// A full slider. 1 suits the noise that was measured in the photo.
pub const NOISE: f32 = 2.0;
/// What every raw gets before anybody moves a slider, unless its edits are `plain_…`. Sensors see everything a
/// little soft, and noise as colored spots. Pictures from the camera had that done already.
pub struct Basics;

impl Basics {
    /// The sliders for about the same, where nothing is done by itself. Judged by eye: more color noise
    /// reduction takes away hardly more spots, but more of the colors of small things.
    pub const SHARPNESS: f32 = 40.0;
    pub const COLOR_NOISE: f32 = 25.0;
    /// The same for the noisiest photos, where the spots are all over the photo. Judged by eye at ISO 32000: more
    /// than 20 against noise looks like plastic.
    const NOISY_SHARPNESS: f32 = 10.0;
    const NOISY_NOISE: f32 = 20.0;
    const NOISY_COLOR_NOISE: f32 = 50.0;
    /// Color noise where that begins, and where it ends. In photos up to ISO 800 it was below 0.0035, and at ISO
    /// 32000 it was 0.024. Brightness noise doesn't tell them apart, because fine patterns count as noise there.
    const CLEAN: f32 = 0.004;
    const NOISIEST: f32 = 0.02;

    /// The slider for the same as `basic` and `slider` together. It still ends at 100.
    pub fn and(basic: f32, slider: f32) -> f32 {
        basic + slider * (1.0 - basic / 100.0)
    }

    /// The sliders that `edits` are like for this photo. `noise` is what was measured in it, less what the AI took
    /// away.
    pub fn with(color: &ColorParams, edits: &Edits, noise: Noise) -> Detail {
        let one = |basic, plain: bool, slider| if color.scene_linear && !plain { Self::and(basic, slider) } else { slider };
        // Merged photos have their light on another scale.
        let noise = noise[1] / color.unit().sqrt();
        // Doubling the ISO is one step, whichever it is.
        let steps = (noise.max(Self::CLEAN) / Self::CLEAN).log2();
        let share = if edits.fixed_basics { 0.0 } else { (steps / (Self::NOISIEST / Self::CLEAN).log2()).min(1.0) };
        let mix = |clean: f32, noisy: f32| clean + (noisy - clean) * share;
        // What the shader does differently is all there when the noise is twice as strong.
        let noisy = if edits.fixed_basics || !color.scene_linear { 0.0 } else { steps.min(1.0) };
        Detail {
            sharpness: one(mix(Self::SHARPNESS, Self::NOISY_SHARPNESS), edits.plain_sharpness, edits.sharpness),
            noise: one(mix(0.0, Self::NOISY_NOISE), edits.plain_color, edits.noise),
            color_noise: one(mix(Self::COLOR_NOISE, Self::NOISY_COLOR_NOISE), edits.plain_color, edits.color_noise),
            noisy: noisy * noisy * (3.0 - 2.0 * noisy),
        }
    }
}

/// See [`Basics::with`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Detail {
    /// These are like the sliders.
    pub sharpness: f32,
    pub noise: f32,
    pub color_noise: f32,
    /// How much more care the shader takes, from 0 to 1.
    pub noisy: f32,
}

/// How far masks can take shadows and contrast together with the settings for the whole photo.
const MAX_SHADOWS_STOPS: f32 = 4.0;
const MAX_CONTRAST_STOPS: f32 = 1.4;

/// What the shader does by itself, copied straight into its parameters.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub struct Uniforms {
    wb: [f32; 4],
    /// To the linear colors that [`Grade`] starts from.
    from_camera: [[f32; 4]; 3],
    luma: [f32; 3],
    gain: f32,
    /// As a share of the stops between mid gray and where the sensor clips.
    highlights: f32,
    /// In stops.
    shadows: f32,
    mid_gray: f32,
    /// Only the shader does these: they need neighboring pixels. `GpuImage` sets the sharpness, because it knows
    /// how noisy the photo is.
    pub sharpness: f32,
    clarity: f32,
    texture: f32,
    /// Not 0 to use [`recovered`].
    recover: u32,
    /// Not 0 if the light is in linear sRGB with colors outside of it, but [`Grade`] starts from ProPhoto.
    open: u32,
    /// See [`regions::weights`]. All 0 if highlights and shadows look at each pixel by itself.
    around: [f32; 4],
}

pub struct Look {
    pub uniforms: Uniforms,
    pub grade: Grade,
}

impl Look {
    pub fn new(color: &ColorParams, edits: &Edits) -> Self {
        Self::with(color, edits, shelf::look, shelf::lut)
    }

    /// `load_look` and `load_lut` get the files of the profile and the LUT.
    pub fn with(
        color: &ColorParams,
        edits: &Edits,
        load_look: impl Fn(Name) -> Result<Arc<Creative>, String>,
        load_lut: impl Fn(Name) -> Result<Arc<Cube>, String>,
    ) -> Self {
        let shifted = gains(color, edits);
        // The smallest gain has to be 1 so that blown highlights stay white. Move the rest of it
        // behind the clipping, or changing the tint would also change the brightness.
        let min = shifted.into_iter().fold(f32::INFINITY, f32::min);
        let wb = shifted.map(|v| v / min);

        let lut = Some(edits.style.lut).filter(|lut| !lut.is_empty());
        let lut = lut.and_then(|lut| Some((load_lut(lut).ok()?, edits.style.lut_amount / 100.0)));
        let profile = base_profile(color, edits, wb, load_look);
        // A profile brings settings of its own.
        let creative = profile.as_ref().and_then(|(_, profile, _)| profile.creative.as_ref());
        let sum = |field: fn(&Edits) -> f32, limit: f32| {
            let own = creative.map_or(0.0, |(look, _, amount)| field(&look.settings) * amount);
            (field(edits) + own).clamp(-limit, limit)
        };
        let mut contrast = (sum(|e| e.contrast, 100.0) / 100.0 * CONTRAST_STOPS).exp2();
        let mut gain = sum(|e| e.exposure, MAX_EXPOSURE).exp2() * min;
        let (whites, blacks) = (sum(|e| e.whites, 100.0), sum(|e| e.blacks, 100.0));
        let (highlights, shadows) = (sum(|e| e.highlights, 100.0), sum(|e| e.shadows, 100.0));
        let (clarity, texture) = (sum(|e| e.clarity, 100.0), sum(|e| e.texture, 100.0));

        let mut calibration = edits.calibration;
        if let Some((look, _, amount)) = creative {
            let own = look.settings.calibration;
            for i in 0..3 {
                calibration.hue[i] += own.hue[i] * amount;
                calibration.saturation[i] += own.saturation[i] * amount;
            }
        }
        let film = film::film(edits.style.profile.get());
        let wide = profile.is_some() || film.is_some() || lut.as_ref().is_some_and(|(cube, _)| cube.space.is_scene());
        let mut from_camera = color.cam_to_srgb;
        if wide {
            from_camera = columns(|c| widen(column(&color.cam_to_srgb, c)));
        }
        let mut mid_gray = MID_GRAY;
        let base = if let Some((exposure, mut profile, matrix)) = profile {
            gain *= exposure.exp2();
            if let Some(matrix) = matrix {
                from_camera = matrix;
            }
            if profile.is_scene {
                mid_gray = PROFILE_MID_GRAY;
            }
            (profile.contrast, profile.pivot) = (contrast, mid_gray);
            Base::Profile(profile)
        } else {
            let plain = contrast;
            let (mut knee, mut scale) = (0.0, 1.0);
            if color.scene_linear {
                // Some files ask for much more, like those from iPhones.
                gain *= BASE_GAIN * color.headroom.exp2() * color.baseline.map_or(1.0, |stops| (stops - USUAL_BASELINE).exp2());
                contrast *= BASE_CONTRAST;
                (knee, scale) = knee_and_scale(contrast);
            }
            let own = Sigmoid { contrast, knee, scale };
            match film {
                Some(film) => Base::Film(Filmed {
                    film,
                    lab: film.lab(edits.style.film.exposure),
                    amount: edits.style.amount / 100.0,
                    own,
                    contrast: plain,
                    undo: (!color.scene_linear).then(Sigmoid::usual),
                }),
                None => Base::Own(own),
            }
        };
        if calibration != Calibration::default() {
            let moved = moved(&calibration);
            from_camera = columns(|c| {
                let color = column(&from_camera, c);
                if wide {
                    multiply(&SRGB_TO_PROPHOTO, multiply(&moved, multiply(&PROPHOTO_TO_SRGB, color)))
                } else {
                    multiply(&moved, color)
                }
            });
        }
        // The few cameras with four colors have two that are nearly the same, so guessing is harder.
        let has_three = column(&color.cam_to_srgb, 3) == [0.0; 3];
        let recover = color.scene_linear && has_three && !edits.clip_highlights;
        Self {
            uniforms: Uniforms {
                wb,
                from_camera,
                luma: if wide { PROPHOTO_LUMA } else { LUMA },
                gain,
                highlights: highlights / 100.0 * HIGHLIGHTS,
                shadows: shadows / 100.0 * SHADOWS_STOPS,
                mid_gray,
                sharpness: 0.0,
                clarity: clarity / 100.0,
                texture: texture / 100.0,
                recover: recover.into(),
                open: 0,
                around: if edits.plain_regions { [0.0; 4] } else { regions::weights(color) },
            },
            grade: Grade {
                base,
                wide,
                black: blacks / 100.0 * BLACKS,
                white: 1.0 + whites / 100.0 * WHITES,
                adjust: Adjust::new(edits, 1.0),
                lut,
                open: false,
            },
        }
    }

    /// The same without the limits of sRGB, for monitors and files that can show more. Colors that sRGB has
    /// stay as they are, and others get values below 0 or above 1.
    pub fn open(mut self) -> Self {
        self.uniforms.open = (!self.grade.wide).into();
        self.grade.open();
        self
    }

    /// Without what depends on neighboring pixels or on the place in the photo.
    pub fn to_srgb(&self, px: [f32; 4]) -> [f32; 3] {
        self.to_srgb_with(px, &Here::default())
    }

    /// The same where masks add something.
    pub fn to_srgb_with(&self, px: [f32; 4], here: &Here) -> [f32; 3] {
        let (look, mask) = (&self.uniforms, &here.strength);
        // The same steps as in `Look::new`, or a mask over everything would look different.
        let shift = [mask.temperature, -mask.tint, -mask.temperature, -mask.tint].map(f32::exp2);
        let wb: [f32; 4] = std::array::from_fn(|i| look.wb[i] * shift[i]);
        let min = wb.into_iter().fold(f32::INFINITY, f32::min);
        let gain = look.gain * mask.exposure.exp2() * min;
        let wb = wb.map(|v| v / min);
        // The most that any color can be is `peak`.
        let (cam, peak, blown) = if look.recover != 0 {
            recovered(px, wb)
        } else {
            (std::array::from_fn(|i| (px[i] * wb[i]).min(1.0)), 1.0, 0.0)
        };
        let linear = look.from_camera.map(|row| {
            let v: f32 = row.iter().zip(cam).map(|(m, c)| m * c).sum::<f32>() * gain;
            if look.open != 0 { v } else { v.max(0.0) }
        });
        let luma: f32 = linear.iter().zip(look.luma).map(|(v, l)| v * l).sum();
        let around = match here.line {
            Some(line) if self.looks_around() => luma * (-regions::detail(regions::stops(px, look.around), line)).exp2(),
            _ => luma,
        };
        let regions = self.regions(luma, around, gain * peak, mask, blown);
        let mut light = linear.map(|v| v * regions);
        if mask.contrast != 0.0 {
            let power = mask.contrast.clamp(-MAX_CONTRAST_STOPS, MAX_CONTRAST_STOPS).exp2();
            light = light.map(|v| look.mid_gray * (v.abs() / look.mid_gray).powf(power).copysign(v));
        }
        if look.open != 0 {
            light = widen(light).map(|v| v.max(0.0));
        }
        let mut rgb = self.grade.show(light);
        // Masks don't move colors any further out of sRGB than they are.
        let limit = |new: [f32; 3], old: [f32; 3]| -> [f32; 3] {
            std::array::from_fn(|c| new[c].clamp(old[c].min(0.0), old[c].max(1.0)))
        };
        if mask.whites != 0.0 || mask.blacks != 0.0 {
            let room = (1.0 + mask.whites - mask.blacks).max(0.1);
            rgb = limit(rgb.map(|v| (v - mask.blacks) / room), rgb);
        }
        if mask.dehaze != 0.0 {
            rgb = limit(dehaze(rgb, mask.dehaze.clamp(-1.0, 1.0)), rgb);
        }
        let inside = rgb.map(|v| v.clamp(0.0, 1.0));
        let curved = here.curve(inside);
        rgb = std::array::from_fn(|c| curved[c] + rgb[c] - inside[c]);
        if mask.hue != 0.0 {
            rgb = limit(turn(rgb, mask.hue), rgb);
        }
        if mask.saturation != 0.0 {
            let gray = gray_of(rgb);
            let strength = (1.0 + mask.saturation).max(0.0);
            rgb = limit(rgb.map(|v| gray + (v - gray) * strength), rgb);
        }
        rgb
    }

    /// Whether highlights and shadows depend on what is around a pixel.
    pub fn looks_around(&self) -> bool {
        self.uniforms.around[3] > 0.0
    }

    /// Whether anything asks for what is around a pixel: highlights or shadows, for the whole photo or in one of
    /// these masks. The shader decides the same way. Until then, nobody works the lines of `regions.rs` out.
    pub fn needs_lines(&self, masks: &[Strength]) -> bool {
        let is_used = |highlights: f32, shadows: f32| highlights != 0.0 || shadows != 0.0;
        self.looks_around()
            && (is_used(self.uniforms.highlights, self.uniforms.shadows)
                || masks.iter().any(|mask| is_used(mask.highlights, mask.shadows)))
    }

    /// The gain that the highlights and shadows sliders give a pixel this bright with surroundings this bright.
    /// `gain` is what the brightest one gets.
    fn regions(&self, luma: f32, around: f32, gain: f32, mask: &Strength, blown: f32) -> f32 {
        let look = &self.uniforms;
        // Stops between mid gray and where the sensor clips.
        let headroom = (gain / look.mid_gray).log2().max(1.0);
        let highlights = (look.highlights + mask.highlights).clamp(-HIGHLIGHTS, HIGHLIGHTS);
        let shadows = (look.shadows + mask.shadows).clamp(-MAX_SHADOWS_STOPS, MAX_SHADOWS_STOPS);
        let stops_of = |luma: f32| (luma.max(1e-6) / look.mid_gray).log2();
        let stops = stops_of(around);
        let height = stops / headroom;
        let mut bright = smoothstep(0.0, 0.65, height);
        if highlights < 0.0 {
            // What the sensor clipped has no detail to bring back: keep it white, not gray.
            bright *= 1.0 - if look.recover != 0 { blown } else { smoothstep(0.65, 1.0, stops_of(luma) / headroom) };
        }
        let dark = smoothstep(0.5, 4.5, -stops);
        (highlights * headroom * bright + shadows * dark).exp2()
    }
}

fn knee_and_scale(contrast: f32) -> (f32, f32) {
    let knee = MID_GRAY.powf(contrast) * (1.0 - MID_GRAY) / MID_GRAY;
    (knee, 1.0 + knee / BASE_GAIN.powf(contrast))
}

impl Sigmoid {
    /// What raws get when nothing is changed. Finished pictures had something similar.
    fn usual() -> Self {
        let (knee, scale) = knee_and_scale(BASE_CONTRAST);
        Self { contrast: BASE_CONTRAST, knee, scale }
    }
}

/// Balanced colors where the sensor clipped one or two of them (1 in `px`): as bright as the others,
/// because most things that bright are nearly gray. Fills in 0.07 stops from the truth on average, over 22
/// photos from as many cameras that were clipped on purpose. Without it, everything above the first color
/// that clips is lost, which is 0.3 stops off. Also returns the brightest that a color can be, which is
/// what white becomes, and where nothing is known, from 0 to 1. `wb` has 1 for the smallest gain.
fn recovered(px: [f32; 4], wb: [f32; 4]) -> ([f32; 4], f32, f32) {
    let peak = wb[0].max(wb[1]).max(wb[2]);
    let least = px[0].min(px[1]).min(px[2]);
    let cam: [f32; 3] = std::array::from_fn(|i| (px[i] * wb[i]).max(0.0));
    let root = cam.map(f32::cbrt);
    let white = smoothstep(0.95, 0.99, least);
    let all: [f32; 3] = std::array::from_fn(|i| {
        let others = ((root[(i + 1) % 3] + root[(i + 2) % 3]) * 0.5).powi(3);
        let v = cam[i] + (others.max(cam[i]) - cam[i]) * smoothstep(0.95, 0.99, px[i]);
        (v + (peak - v) * white).min(peak)
    });
    ([all[0], all[1], all[2], 0.0], peak, smoothstep(0.7, 1.0, least))
}

/// What linear sRGB becomes when red, green and blue are moved. How far Lightroom goes isn't known:
/// this was chosen by eye.
fn moved(calibration: &Calibration) -> [[f32; 3]; 3] {
    const HUE: f32 = 0.35;
    const SATURATION: f32 = 0.6;
    let colors: [[f32; 3]; 3] = std::array::from_fn(|i| {
        let hue = (calibration.hue[i] / 100.0).clamp(-1.0, 1.0) * HUE;
        let mut color = [0.0; 3];
        color[i] = 1.0;
        color[(i + if hue > 0.0 { 1 } else { 2 }) % 3] = hue.abs();
        let gray = luma(color);
        let strength = 1.0 + (calibration.saturation[i] / 100.0).clamp(-1.0, 1.0) * SATURATION;
        color.map(|v| gray + (v - gray) * strength)
    });
    // Each may only add as much as keeps white as it is: `colors` times these gains has to be 1.
    let [a, b, c] = colors;
    let cross = |p: [f32; 3], q: [f32; 3]| -> [f32; 3] {
        std::array::from_fn(|i| p[(i + 1) % 3] * q[(i + 2) % 3] - p[(i + 2) % 3] * q[(i + 1) % 3])
    };
    let sum = |v: [f32; 3]| v.iter().sum::<f32>();
    let dot = |p: [f32; 3], q: [f32; 3]| p.iter().zip(q).map(|(p, q)| p * q).sum::<f32>();
    let size = dot(a, cross(b, c)).max(1e-3);
    let gains = [sum(cross(b, c)) / size, sum(cross(c, a)) / size, sum(cross(a, b)) / size];
    std::array::from_fn(|row| std::array::from_fn(|i| colors[i][row] * gains[i]))
}

/// The gains of all settings for white balance together.
fn gains(color: &ColorParams, edits: &Edits) -> [f32; 4] {
    let temperature = (edits.temperature / 100.0 * TEMPERATURE_STOPS).exp2();
    let tint = (edits.tint / 100.0 * TINT_STOPS).exp2();
    let [r, g, b, other_g] = balance(color, edits.light);
    // Another light shouldn't make the photo brighter or darker. Before 0.7, warm ones did.
    let same = if edits.clip_highlights { 1.0 } else { color.wb[1] / g };
    let [r, g, b, other_g] = [r, g, b, other_g].map(|gain| gain * same);
    [r * temperature, g / tint, b / temperature, other_g / tint]
}

/// The gains that make things gray that are gray in this light, scaled like [`ColorParams::wb`].
pub fn balance(color: &ColorParams, light: Light) -> [f32; 4] {
    let Some([r, g, b]) = seen(color, light) else { return color.wb };
    let max = r.max(g).max(b);
    [max / r, max / g, max / b, max / g]
}

/// What the camera sees of gray things in this light. `None` if that isn't known.
fn seen(color: &ColorParams, light: Light) -> Option<[f32; 3]> {
    if !light.is_known() || !color.scene_linear {
        return None;
    }
    // Adobe's matrix for this camera makes the numbers mean the same as in Lightroom.
    let camera = shelf::camera_profile(color.camera, "Adobe Standard");
    let seen = camera.and_then(|camera| camera.neutral(light));
    let seen = seen.or_else(|| {
        // Between 2850 and 6500 K, by the inverse of the temperature like in DNG files.
        let share = ((1e6 / light.kelvin - 153.8) / (350.9 - 153.8)).clamp(0.0, 1.0);
        let [candles, daylight] = color.from_xyz?.map(|matrix| multiply(&matrix, xyz_of(light)));
        Some(std::array::from_fn(|i| candles[i] * share + daylight[i] * (1.0 - share)))
    });
    seen.filter(|seen| seen.iter().all(|v| *v > 1e-3))
}

/// The white balance of a raw in the units of light.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct White {
    pub now: Light,
    pub as_shot: Light,
}

impl White {
    /// `None` for pictures, and for the few cameras of which too little is known.
    pub fn of(color: &ColorParams, edits: &Edits) -> Option<Self> {
        let as_shot = light_of(color, &Edits::default())?;
        let only_light = edits.temperature == 0.0 && edits.tint == 0.0;
        let now = match edits.light {
            light if only_light && light.is_known() => light,
            _ if only_light => as_shot,
            _ => light_of(color, edits)?,
        };
        Some(Self { now, as_shot })
    }

    /// Changes the light to `now`.
    pub fn put(&self, edits: &mut Edits) {
        (edits.temperature, edits.tint) = (0.0, 0.0);
        edits.light = if self.now == self.as_shot { Light::default() } else { self.now };
    }
}

pub const KELVIN: RangeInclusive<f32> = 2000.0..=50_000.0;
pub const LIGHT_TINT: f32 = 150.0;

/// The light in which these settings make gray things gray: the other way around than [`balance`].
fn light_of(color: &ColorParams, edits: &Edits) -> Option<Light> {
    let [r, g, b, _] = gains(color, edits);
    let wanted = [(r / g).log2(), (b / g).log2()];
    // By the inverse of the temperature, in which equal steps look about the same.
    let light = |[inverse, tint]: [f32; 2]| Light { kelvin: 1e6 / inverse, tint };
    let away = |at: [f32; 2]| {
        let [r, g, b] = seen(color, light(at))?;
        Some([(g / r).log2() - wanted[0], (g / b).log2() - wanted[1]])
    };
    let size = |away: [f32; 2]| away[0].hypot(away[1]);
    let starts = [40.0, 100.0, 150.0, 200.0, 260.0, 330.0, 420.0].map(|inverse| [inverse, 0.0]);
    let mut best = starts[0];
    let mut error = size(away(best)?);
    for start in starts {
        let found = size(away(start)?);
        if found < error {
            (best, error) = (start, found);
        }
    }
    // Newton's method, with smaller steps where the full one leads astray.
    for _ in 0..30 {
        if error < 1e-4 {
            break;
        }
        let here = away(best)?;
        let [warmer, greener] = [away([best[0] + 1.0, best[1]])?, away([best[0], best[1] + 1.0])?];
        let (a, b) = (warmer[0] - here[0], greener[0] - here[0]);
        let (c, d) = (warmer[1] - here[1], greener[1] - here[1]);
        let area = a * d - b * c;
        if area.abs() < 1e-12 {
            break;
        }
        let step = [(here[1] * b - here[0] * d) / area, (here[0] * c - here[1] * a) / area];
        let tries = (0..6).map(|i| {
            let share = 0.5f32.powi(i);
            let inverse = (best[0] + step[0] * share).clamp(1e6 / KELVIN.end(), 1e6 / KELVIN.start());
            [inverse, (best[1] + step[1] * share).clamp(-LIGHT_TINT, LIGHT_TINT)]
        });
        let better = tries.filter_map(|at| Some((at, size(away(at)?)))).find(|(_, found)| *found < error);
        let Some(better) = better else { break };
        (best, error) = better;
    }
    (error < 0.02).then(|| light(best))
}

/// The profile that `edits` asks for, its exposure in stops, and the matrix from white balanced
/// camera colors to ProPhoto if it has one. `None` is Latent's own rendering.
#[allow(clippy::type_complexity)]
fn base_profile(
    color: &ColorParams,
    edits: &Edits,
    wb: [f32; 4],
    load_look: impl Fn(Name) -> Result<Arc<Creative>, String>,
) -> Option<(f32, Box<Profile>, Option<[[f32; 4]; 3]>)> {
    let key = edits.style.profile;
    if key.is_empty() || film::is_film(key.get()) {
        return None;
    }
    let creative = if shelf::is_file(key) {
        Some(load_look(key).ok()?)
    } else {
        None
    };
    let mut profile = Box::new(Profile {
        contrast: 1.0,
        pivot: MID_GRAY,
        hue_sat: None,
        camera: None,
        is_scene: color.scene_linear,
        creative: None,
    });
    let (mut exposure, mut matrix) = (0.0, None);
    if color.scene_linear {
        const USUAL: &str = "Adobe Standard";
        let name = match &creative {
            Some(look) => look.camera_profile.as_deref().unwrap_or(USUAL),
            None => key.get(),
        };
        let camera = shelf::camera_profile(color.camera, name);
        if camera.is_none() && creative.is_none() {
            return None;
        }
        let camera = camera.or_else(|| shelf::camera_profile(color.camera, USUAL));
        let baseline = color.baseline.or_else(|| shelf::baseline(color.camera));
        exposure = baseline.unwrap_or(USUAL_BASELINE) + color.headroom;
        if let Some(camera) = &camera {
            exposure += camera.exposure;
            if let Some((to_xyz, hue_sat)) = camera.under([1.0 / wb[0], 1.0 / wb[1], 1.0 / wb[2]]) {
                matrix = Some(columns(|c| match c {
                    3 => [0.0; 3],
                    c => multiply(&XYZ_TO_PROPHOTO, to_xyz.map(|row| row[c])),
                }));
                profile.hue_sat = hue_sat;
            }
        }
        profile.camera = camera;
    }
    profile.creative = creative.map(|look| {
        let amount = edits.style.amount / 100.0;
        let adjust = Adjust::new(&look.settings, amount);
        (look, adjust, amount)
    });
    Some((exposure, profile, matrix))
}

fn column(m: &[[f32; 4]; 3], c: usize) -> [f32; 3] {
    m.map(|row| row[c])
}

fn columns(column: impl Fn(usize) -> [f32; 3]) -> [[f32; 4]; 3] {
    let all: [[f32; 3]; 4] = std::array::from_fn(column);
    std::array::from_fn(|row| all.map(|column| column[row]))
}

pub fn luma(rgb: [f32; 3]) -> f32 {
    rgb.iter().zip(LUMA).map(|(v, l)| v * l).sum()
}

/// How bright a color is that sRGB may not have. Without the limits, the strongest blues would be darker
/// than black.
pub fn gray_of(rgb: [f32; 3]) -> f32 {
    luma(rgb.map(|v| v.clamp(0.0, 1.0)))
}

pub fn smoothstep(from: f32, to: f32, v: f32) -> f32 {
    let t = ((v - from) / (to - from)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Linear light to sRGB.
pub fn encode(v: f32) -> f32 {
    if v <= 0.0031308 {
        v * 12.92
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    }
}

/// The same for values that sRGB doesn't have: what is below 0 mirrors what is above.
pub fn encode_any(v: f32) -> f32 {
    encode(v.abs()).copysign(v)
}

pub fn decode_any(v: f32) -> f32 {
    decode(v.abs()).copysign(v)
}

/// sRGB to linear light.
pub fn decode(v: f32) -> f32 {
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edits::Points;

    const RAW: ColorParams = ColorParams {
        wb: [2.4, 1.0, 1.6, 1.0],
        scene_linear: true,
        ..ColorParams::PICTURE
    };

    fn show(color: &ColorParams, edits: Edits, px: [f32; 3]) -> [f32; 3] {
        Look::new(color, &edits).to_srgb([px[0], px[1], px[2], 0.0])
    }

    /// Gray as this sensor sees it.
    fn gray(v: f32) -> [f32; 3] {
        [v / 2.4, v, v / 1.6]
    }

    #[test]
    fn calibration_moves_colors_but_not_grays() {
        let look = |calibration: Calibration| {
            Look::new(&ColorParams::PICTURE, &Edits { calibration, ..Default::default() })
        };
        let hues = [[60.0, -80.0, 100.0], [-100.0, 30.0, -100.0]];
        for hue in hues {
            let moved = moved(&Calibration { hue, saturation: [-100.0, 100.0, 40.0] });
            for row in moved {
                assert!((row.iter().sum::<f32>() - 1.0).abs() < 1e-4, "{moved:?}");
            }
        }
        let none = look(Calibration::default());
        // The well-known one: blue to teal.
        let teal = look(Calibration { hue: [0.0, 0.0, -100.0], ..Default::default() });
        let sky = [0.1, 0.2, 0.5, 0.0];
        let (before, after) = (none.to_srgb(sky), teal.to_srgb(sky));
        assert!(after[1] / after[2] > before[1] / before[2] + 0.1, "{before:?} {after:?}");
        let gray = teal.to_srgb([0.3, 0.3, 0.3, 0.0]);
        assert!((gray[0] - gray[1]).abs() < 1e-3 && (gray[1] - gray[2]).abs() < 1e-3, "{gray:?}");
    }

    #[test]
    fn clipped_highlights_are_white_whatever_the_white_balance() {
        for (temperature, tint) in [(0.0, 0.0), (100.0, 0.0), (-100.0, 50.0), (0.0, 100.0)] {
            let edits = Edits {
                temperature,
                tint,
                exposure: 1.0,
                ..Default::default()
            };
            let rgb = show(&RAW, edits.clone(), [1.0; 3]);
            assert!(rgb.iter().all(|&v| v > 0.995), "{edits:?} {rgb:?}");
        }
    }

    #[test]
    fn light_is_gray_under_itself_and_warmer_light_makes_bluer_photos() {
        let from_xyz = [[0.75, -0.24, -0.06], [-0.57, 1.34, 0.25], [-0.06, 0.12, 0.66]];
        let color = ColorParams { from_xyz: Some([from_xyz; 2]), ..RAW };
        for (kelvin, tint) in [(2000.0, 0.0), (5000.0, 30.0), (12_000.0, -30.0)] {
            let light = Light { kelvin, tint };
            let gains = balance(&color, light);
            assert!(gains.iter().all(|gain| *gain >= 1.0));
            let seen = multiply(&from_xyz, xyz_of(light));
            let gray: Vec<f32> = (0..3).map(|i| seen[i] * gains[i]).collect();
            assert!((gray[0] / gray[1] - 1.0).abs() < 1e-3 && (gray[2] / gray[1] - 1.0).abs() < 1e-3);
        }
        let ratio = |kelvin| {
            let gains = balance(&color, Light { kelvin, tint: 0.0 });
            gains[0] / gains[2]
        };
        assert!(ratio(3000.0) < ratio(5000.0) && ratio(5000.0) < ratio(9000.0));
        let [x, _, z] = xyz_of(Light { kelvin: 6504.0, tint: 0.0 });
        assert!((x - 0.97).abs() < 0.02 && (z - 1.12).abs() < 0.05, "{x} {z}");
        assert_eq!(balance(&RAW, Light::default()), RAW.wb);
    }

    #[test]
    fn white_balance_is_read_as_light_and_moving_starts_from_there() {
        let from_xyz = [[0.75, -0.24, -0.06], [-0.57, 1.34, 0.25], [-0.06, 0.12, 0.66]];
        let candles = [[0.9, -0.3, -0.05], [-0.5, 1.3, 0.2], [-0.05, 0.15, 0.5]];
        let color = ColorParams { from_xyz: Some([candles, from_xyz]), ..RAW };
        for light in [2100.0, 2850.0, 3400.0, 5000.0, 6500.0, 9000.0, 20_000.0].map(|kelvin| Light { kelvin, tint: 0.0 }) {
            for tint in [-80.0, -10.0, 0.0, 35.0, 120.0] {
                let light = Light { tint, ..light };
                // Far from the line of candles and daylight, one of the three sees nothing.
                if seen(&color, light).is_none() {
                    continue;
                }
                let shot = ColorParams { wb: balance(&color, light), ..color };
                let white = White::of(&shot, &Edits::default()).unwrap();
                let near = |a: Light, b: Light| (a.kelvin / b.kelvin - 1.0).abs() < 0.01 && (a.tint - b.tint).abs() < 0.7;
                assert!(near(white.as_shot, light) && white.now == white.as_shot, "{light:?} {white:?}");
                // Sliders from before there were kelvins look the same in the new units.
                let old = Edits { temperature: 20.0, tint: -8.0, ..Default::default() };
                let Some(white) = White::of(&shot, &old) else { continue };
                let mut new = old.clone();
                white.put(&mut new);
                assert_eq!((new.temperature, new.tint, new.light.is_known()), (0.0, 0.0, true));
                let px = gray(0.2);
                let (a, b) = (show(&shot, old, px), show(&shot, new, px));
                assert!(a.iter().zip(b).all(|(a, b)| (a - b).abs() < 0.01), "{light:?} {a:?} {b:?}");
            }
        }
        let mut back = Edits { temperature: 50.0, ..Default::default() };
        let white = White::of(&color, &Edits::default()).unwrap();
        white.put(&mut back);
        assert_eq!(back, Edits::default(), "as shot is nothing at all");
        assert!(White::of(&ColorParams::PICTURE, &Edits::default()).is_none());
    }

    /// Some with all kinds of settings.
    fn different_edits() -> [Edits; 4] {
        let mut colorful = Edits { dehaze: 40.0, vibrance: 40.0, blacks: 20.0, ..Default::default() };
        colorful.mixer.hue = [60.0, -50.0, 0.0, 30.0, 0.0, -80.0, 0.0, 0.0];
        colorful.mixer.saturation[5] = 50.0;
        colorful.grading.shadows.saturation = 30.0;
        colorful.curves.all = Points::new([[0.0, 0.1], [0.5, 0.6], [1.0, 0.9]]);
        colorful.calibration.hue = [30.0, 0.0, -60.0];
        [
            Edits::default(),
            Edits { exposure: 1.0, contrast: 40.0, highlights: -70.0, whites: 20.0, ..Default::default() },
            Edits { saturation: -40.0, dehaze: -30.0, shadows: 50.0, ..Default::default() },
            colorful,
        ]
    }

    #[test]
    fn colors_that_srgb_has_do_not_change_when_there_are_more() {
        let from_camera = [[1.7, -0.5, -0.2, 0.0], [-0.2, 1.5, -0.3, 0.0], [0.0, -0.6, 1.6, 0.0]];
        let raw = ColorParams { cam_to_srgb: from_camera, ..RAW };
        let mask = Strength { contrast: 0.3, whites: 0.05, hue: 0.4, saturation: 0.2, dehaze: 0.2, ..Default::default() };
        let mut masked = Here::default();
        masked.strength = mask;
        let (mut same, mut cut, mut more) = (0, 0, 0);
        for edits in different_edits() {
            for color in [raw, ColorParams::PICTURE] {
                let [closed, open] = [Look::new(&color, &edits), Look::new(&color, &edits).open()];
                for i in 0..9 * 9 * 9 {
                    let px = [i % 9, i / 9 % 9, i / 81].map(|v| (v as f32 / 8.0).powi(2));
                    let px = [px[0], px[1], px[2], 0.0];
                    for here in [&Here::default(), &masked] {
                        let [a, b] = [&closed, &open].map(|look| look.to_srgb_with(px, here));
                        assert!(a.iter().all(|v| (0.0..=1.0).contains(v)));
                        assert!(b.iter().all(|v| (-1.1..=1.5).contains(v)), "{px:?} {b:?}");
                        // What was cut off anywhere on the way is supposed to be different.
                        if b.iter().all(|v| (0.05..0.95).contains(v)) && a.iter().all(|v| (0.05..0.95).contains(v)) {
                            let is_same = a.iter().zip(b).all(|(a, b)| (a - b).abs() < 2e-3);
                            same += i32::from(is_same);
                            cut += i32::from(!is_same);
                        } else if a.iter().zip(b).any(|(a, b)| (a - b).abs() > 0.05) {
                            more += 1;
                        }
                    }
                }
                let white = open.to_srgb([1.0, 1.0, 1.0, 0.0]);
                let expected = closed.to_srgb([1.0, 1.0, 1.0, 0.0]);
                assert!(white.iter().zip(expected).all(|(a, b)| (a - b).abs() < 2e-3), "{white:?} {expected:?}");
            }
        }
        eprintln!("{same} the same, {cut} were cut off on the way, {more} more");
        // A green that no sRGB monitor can show.
        let green = Look::new(&raw, &Edits::default()).open().to_srgb([0.05, 0.3, 0.05, 0.0]);
        assert!(green[2] < -0.1, "{green:?}");
        assert!(same > 2000 && cut < same / 2 && more > 2000, "{same} {cut} {more}");
    }

    #[test]
    #[ignore = "measures"]
    fn how_long_the_grid_takes() {
        let mut film = Edits::default();
        film.style.profile = Name::new("film:kodak_portra_400");
        for (i, edits) in different_edits().iter().chain([&film]).enumerate() {
            let median = |look: Look| {
                let mut times = [(); 15].map(|()| {
                    let start = std::time::Instant::now();
                    std::hint::black_box(look.grade.bake());
                    start.elapsed()
                });
                times.sort_unstable();
                times[7]
            };
            let look = || Look::new(&ColorParams::PICTURE, edits);
            println!("{i}: sRGB {:.1?}, all colors {:.1?}", median(look()), median(look().open()));
        }
    }

    #[test]
    fn films_work_on_raws_and_finished_pictures() {
        let with = |amount: f32| {
            let mut edits = Edits::default();
            (edits.style.profile, edits.style.amount) = (Name::new("film:fujifilm_velvia_100"), amount);
            edits
        };
        let near = |a: [f32; 3], b: [f32; 3], limit: f32| a.iter().zip(b).all(|(a, b)| (a - b).abs() < limit);
        for px in [[0.02, 0.1, 0.05], [0.1, 0.1, 0.1], [0.06, 0.2, 0.02], [0.2, 0.3, 0.05]] {
            let plain = show(&RAW, Edits::default(), px);
            assert!(near(show(&RAW, with(0.0), px), plain, 2e-3), "nothing of it changes nothing");
            let film = show(&RAW, with(100.0), px);
            let half = show(&RAW, with(50.0), px);
            assert!(near(half, std::array::from_fn(|c| (plain[c] + film[c]) / 2.0), 2e-3));
            // The picture that the raw becomes gives the same as the raw, where it wasn't cut off.
            let picture = show(&ColorParams::PICTURE, with(100.0), plain.map(decode));
            if plain.iter().all(|v| (0.02..0.98).contains(v)) {
                assert!(near(picture, film, 0.02), "{px:?}: {picture:?} {film:?}");
            }
        }
        for color in [RAW, ColorParams::PICTURE] {
            assert!(near(show(&color, with(100.0), [1.0; 3]), [1.0; 3], 0.005), "white stays white");
        }
        // One that a later version might have.
        let unknown = Edits { style: crate::edits::Style { profile: Name::new("film:unknown"), ..Default::default() }, ..Default::default() };
        assert_eq!(show(&RAW, unknown, [0.2; 3]), show(&RAW, Edits::default(), [0.2; 3]));
    }

    #[test]
    fn unedited_pictures_are_unchanged() {
        for v in [0.0, 0.002, 0.18, 0.7, 1.0f32] {
            let [r, ..] = show(&ColorParams::PICTURE, Edits::default(), [v; 3]);
            let expected = encode(v);
            assert!((r - expected).abs() < 1e-4, "{v}: {r} {expected}");
        }
    }

    #[test]
    fn sliders_go_the_way_their_names_say() {
        let base = show(&RAW, Edits::default(), gray(0.1));
        let e = Edits::default;
        let brighter = show(&RAW, Edits { exposure: 1.0, ..e() }, gray(0.1));
        assert!(brighter[1] > base[1] + 0.1);
        let warm = show(
            &RAW,
            Edits {
                temperature: 50.0,
                ..e()
            },
            gray(0.1),
        );
        assert!(warm[0] > base[0] && warm[2] < base[2]);
        let magenta = show(&RAW, Edits { tint: 50.0, ..e() }, gray(0.1));
        assert!(magenta[1] < base[1] && (magenta[0] - base[0]).abs() < 0.01);
        let punchy = Edits {
            contrast: 50.0,
            ..e()
        };
        assert!(show(&RAW, punchy.clone(), gray(0.01))[1] < show(&RAW, e(), gray(0.01))[1]);
        assert!(show(&RAW, punchy, gray(0.3))[1] > show(&RAW, e(), gray(0.3))[1]);
    }

    #[test]
    fn one_clipped_color_does_not_take_the_others_with_it() {
        let dark = Edits { highlights: -100.0, exposure: -0.5, ..Default::default() };
        let old = Edits { clip_highlights: true, ..dark.clone() };
        let spread = |[r, g, b]: [f32; 3]| r.max(g).max(b) - r.min(g).min(b);
        let mut last = 0.0;
        for light in [1.1, 1.3, 1.5, 1.7, 1.9] {
            // Gray things, of which the sensor doesn't see all the green, and later all the blue.
            let seen = gray(light).map(|v| v.min(1.0));
            let shown = show(&RAW, dark.clone(), seen);
            assert!(spread(shown) < 0.03, "{light}: {shown:?}");
            assert!(shown[1] > last && shown[1] < 0.99, "{light}: {shown:?} after {last}");
            last = shown[1];
            assert_eq!(show(&RAW, old.clone(), seen), show(&RAW, old.clone(), [1.0; 3]), "{light}");
        }
        // A blue sky stays blue where blue is clipped.
        let [r, _, b] = show(&RAW, dark.clone(), [0.3, 0.9, 1.0]);
        assert!(b > r + 0.1, "{r} {b}");
        // And nothing is left where all three are.
        let white = show(&RAW, dark, [1.0; 3]);
        assert!(white.iter().all(|v| *v > 0.995), "{white:?}");
    }

    #[test]
    fn region_sliders_only_touch_their_region() {
        let e = Edits::default;
        let change =
            |edits: &Edits, v: f32| show(&RAW, edits.clone(), gray(v))[1] - show(&RAW, e(), gray(v))[1];
        let highlights = Edits {
            highlights: -100.0,
            ..e()
        };
        assert!(change(&highlights, 0.45) < -0.03);
        assert!(change(&highlights, 0.05).abs() < 1e-3);
        let white = |edits| show(&RAW, edits, [1.0; 3])[1];
        assert!(white(e()) > 0.999 && white(highlights) > 0.999, "clipped areas stay white");
        let shadows = Edits {
            shadows: 100.0,
            ..e()
        };
        assert!(change(&shadows, 0.01) > 0.05);
        assert!(change(&shadows, 0.2).abs() < 1e-3);
    }

    #[test]
    fn brighter_light_never_gets_darker() {
        for exposure in [-3.0, 0.0, 3.0] {
            for highlights in [-100.0, 100.0] {
                for shadows in [-100.0, 100.0] {
                    let edits = Edits {
                        exposure,
                        highlights,
                        shadows,
                        ..Default::default()
                    };
                    for color in [RAW, ColorParams::PICTURE] {
                        let look = Look::new(&color, &edits);
                        let shown = (0..400).map(|i| {
                            let v = (i as f32 / 400.0 * 16.0 - 14.0).exp2();
                            let [r, g, b, _] = color.wb.map(|gain| (v / gain).min(1.0));
                            look.to_srgb([r, g, b, 0.0])[1]
                        });
                        let shown: Vec<f32> = shown.collect();
                        assert!(shown.is_sorted_by(|a, b| a <= &(b + 1e-4)), "{edits:?}");
                    }
                }
            }
        }
    }

    /// The light, in stops, that shadows at 100 make of a gray picture, and the same with `plain_regions`.
    fn lifted(width: usize, stops: impl Fn(usize, usize) -> f32) -> [Vec<f32>; 2] {
        let color = ColorParams::PICTURE;
        let height = width / 4;
        let pixels: Vec<[f32; 4]> = (0..width * height).map(|i| {
            let v = stops(i % width, i / width).exp2();
            [v, v, v, 0.0]
        }).collect();
        let around = regions::Surroundings::of([width as u32, height as u32], |i| pixels[i], &color);
        [false, true].map(|plain_regions| {
            let look = Look::new(&color, &Edits { shadows: 100.0, plain_regions, ..Default::default() });
            pixels.iter().enumerate().map(|(i, px)| {
                let place = [(i % width) as f32 / width as f32, (i / width) as f32 / height as f32];
                let middle = [place[0] + 0.5 / width as f32, place[1] + 0.5 / height as f32];
                decode(look.to_srgb_with(*px, &Here::default().with(Some(around.at(middle))))[1]).log2()
            }).collect()
        })
    }

    #[test]
    fn even_areas_get_what_they_always_got() {
        for stops in [-12.0, -7.0, -5.0, -3.0, -1.0] {
            let [new, old] = lifted(400, |_, _| stops);
            assert!(new.iter().zip(&old).all(|(a, b)| (a - b).abs() < 2e-3), "{stops}: {} {}", new[0], old[0]);
        }
    }

    #[test]
    fn nothing_glows_around_strong_edges() {
        const WIDTH: usize = 1600;
        for (dark, bright) in [(-6.0, -4.0), (-7.0, -5.0), (-5.0, -1.0)] {
            let [new, _] = lifted(WIDTH, |x, _| if x < WIDTH / 2 { dark } else { bright });
            let row = &new[WIDTH * 200..WIDTH * 201];
            let far = [row[10], row[WIDTH - 10]];
            let off = |range: std::ops::Range<usize>, from: f32| range.map(|x| (row[x] - from).abs()).fold(0.0, f32::max);
            // Right at the edge, and more than 8 pixels away from it.
            let near = off(WIDTH / 2 - 8..WIDTH / 2, far[0]).max(off(WIDTH / 2..WIDTH / 2 + 8, far[1]));
            let away = off(0..WIDTH / 2 - 8, far[0]).max(off(WIDTH / 2 + 8..WIDTH, far[1]));
            println!("{dark} to {bright}: {near:.3} stops at the edge, {away:.3} further away");
            // Without the lines, the far sides would be pulled together by a whole stop.
            assert!(near < 0.16 && away < 0.05, "{dark} {bright}: {near} {away}");
        }
    }

    #[test]
    fn textures_keep_their_contrast_when_shadows_get_brighter() {
        const WIDTH: usize = 1600;
        // Squares of 3 pixels, and of 12, which the small copy still shows.
        for size in [3, 12] {
            let [new, old] = lifted(WIDTH, |x, y| if (x / size + y / size) % 2 == 0 { -5.3 } else { -4.7 });
            let contrast = |all: &[f32]| {
                let middle = all[WIDTH * 150..WIDTH * 250].iter();
                let ends = middle.fold((0.0f32, -99.0f32), |(low, high), v| (low.min(*v), high.max(*v)));
                (ends.1 - ends.0) / 0.6
            };
            let (new, old) = (contrast(&new), contrast(&old));
            println!("{size}: {new:.2} of the contrast, {old:.2} before");
            assert!(new > 0.85 && old < 0.5, "{size}: {new} {old}");
        }
    }

    #[test]
    fn brighter_light_never_gets_darker_next_to_anything() {
        for (highlights, shadows) in [(-100.0, 100.0), (100.0, -100.0), (-100.0, -100.0), (100.0, 100.0)] {
            for color in [RAW, ColorParams::PICTURE] {
                let look = Look::new(&color, &Edits { highlights, shadows, ..Default::default() });
                for slope in [0.0, 0.3, 0.8, 1.0] {
                    for around in [-10.0, -6.0, -3.0, -1.0] {
                        let line = [slope, around * (1.0 - slope)];
                        let shown = (0..400).map(|i| {
                            let v = (i as f32 / 400.0 * 16.0 - 14.0).exp2();
                            let [r, g, b, _] = color.wb.map(|gain| (v / gain).min(1.0));
                            look.to_srgb_with([r, g, b, 0.0], &Here::default().with(Some(line)))[1]
                        });
                        let shown: Vec<f32> = shown.collect();
                        assert!(shown.is_sorted_by(|a, b| a <= &(b + 1e-4)), "{highlights} {shadows} {line:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn edits_from_before_look_as_they_did() {
        // What 1.2.1 made of these.
        let old = Edits { highlights: -80.0, shadows: 70.0, plain_regions: true, ..Default::default() };
        let look = Look::new(&RAW, &old);
        let shown = [0.002, 0.01, 0.05, 0.2, 0.5, 0.8].map(|v| {
            let [r, g, b] = gray(v);
            // Whatever is around it.
            let here = Here::default().with(Some([0.2, -3.0]));
            (look.to_srgb_with([r, g, b, 0.0], &here)[1] * 1000.0).round()
        });
        assert_eq!(shown, [34.0, 163.0, 335.0, 644.0, 761.0, 855.0]);
    }

    #[test]
    fn no_saturation_is_black_and_white() {
        let edits = Edits {
            saturation: -100.0,
            ..Default::default()
        };
        let [r, g, b] = show(&RAW, edits, [0.2, 0.1, 0.02]);
        assert!((r - g).abs() < 1e-4 && (g - b).abs() < 1e-4);
    }

    #[test]
    fn vibrance_spares_strong_colors() {
        let gain = |px: [f32; 3]| {
            let spread = |edits| {
                let [r, _, b] = show(&ColorParams::PICTURE, edits, px);
                r - b
            };
            spread(Edits {
                vibrance: 50.0,
                ..Default::default()
            }) / spread(Edits::default())
        };
        assert!(gain([0.2, 0.18, 0.16]) > gain([0.5, 0.1, 0.02]) + 0.1);
    }

    #[test]
    fn what_raws_start_with_depends_on_their_noise() {
        let start = |edits: &Edits, noise: f32| Basics::with(&RAW, edits, [0.05, noise]);
        let (usual, fixed) = (Edits::default(), Edits { fixed_basics: true, ..Default::default() });
        let clean = Detail { sharpness: 40.0, noise: 0.0, color_noise: 25.0, noisy: 0.0 };
        assert_eq!([0.0, 0.002, 0.004].map(|noise| start(&usual, noise)), [clean; 3], "at low ISO it is always the same");
        assert_eq!([0.002, 0.024].map(|noise| start(&fixed, noise)), [clean; 2]);
        let noisiest = Detail { sharpness: 10.0, noise: 20.0, color_noise: 50.0, noisy: 1.0 };
        assert_eq!([0.02, 0.024, 0.2].map(|noise| start(&usual, noise)), [noisiest; 3], "grain stays");
        let all = [0.004, 0.0054, 0.0077, 0.0108, 0.0153, 0.02].map(|noise| start(&usual, noise));
        for pair in all.windows(2) {
            assert!(pair[1].sharpness < pair[0].sharpness && pair[1].noise > pair[0].noise, "{pair:?}");
            assert!(pair[1].color_noise > pair[0].color_noise && pair[1].noisy >= pair[0].noisy, "{pair:?}");
        }
        // The sliders add to it, and both switches still turn it off.
        let more = start(&Edits { noise: 50.0, color_noise: 100.0, ..Default::default() }, 0.024);
        assert_eq!((more.noise, more.color_noise), (60.0, 100.0));
        let off = start(&Edits { plain_sharpness: true, plain_color: true, ..Default::default() }, 0.024);
        assert_eq!((off.sharpness, off.noise, off.color_noise), (0.0, 0.0, 0.0));
        // Light of 1/4 in a merged photo is what 1 is in others, and noise is judged after a square root.
        let merged = ColorParams { headroom: 2.0, ..RAW };
        assert_eq!(Basics::with(&merged, &usual, [0.0, 0.006]), start(&usual, 0.012));
        let picture = Basics::with(&ColorParams::PICTURE, &usual, [0.05, 0.024]);
        assert_eq!(picture, Detail { sharpness: 0.0, noise: 0.0, color_noise: 0.0, noisy: 0.0 });
    }

    #[test]
    fn noise_below_black_is_black() {
        assert_eq!(show(&RAW, Edits::default(), [-0.01; 3]), [0.0; 3]);
    }
}

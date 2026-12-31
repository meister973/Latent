//! Parts of a photo that get settings of their own.
//!
//! A mask is made of shapes. [`draw`] turns it into weights from 0 to 255 on a grid over the photo,
//! which the shader and the CPU both use. Places are in units of the upright photo before cropping.
//!
//! Part of what is saved with a photo: the rules at the top of `edits.rs` apply here too.

use std::{fmt, ops::Deref, sync::Arc};

use anyhow::{Result, ensure};
use base64::{Engine, prelude::BASE64_STANDARD};
use bytemuck::{Pod, Zeroable};
use image::RgbImage;
use miniz_oxide::{deflate::compress_to_vec_zlib, inflate::decompress_to_vec_zlib_with_limit};
use rayon::prelude::*;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error as _};

use crate::{
    crop::Projection,
    edits::{Curves, MAX_EXPOSURE},
    look::{self, decode, smoothstep},
    raw::Flips,
    regions::Line,
    table::{self, Curve},
};

/// As many as the shader has room for.
pub const MAX_MASKS: usize = 16;
/// The longer side of the grid that masks are drawn on. Soft edges don't need every pixel.
pub const MAX_EDGE: u32 = 2048;
/// More than any real selection. Protects against damaged files.
const MAX_PICTURE_BYTES: usize = 1 << 26;
/// As many colors as one shape can look for.
pub const MAX_SAMPLES: usize = 5;
/// How deep masks can be inside of others. JSON can't be read again if it goes much deeper.
const MAX_DEPTH: usize = 8;
/// As many shapes as masks that are put together can have. Combining two again and again doubles them.
const MAX_SHAPES: usize = 64;
const INVERTED: &str = " (inverted)";

/// All masks of a photo. Cheap to clone.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Masks(Arc<Vec<Mask>>);

impl Masks {
    pub fn new(masks: Vec<Mask>) -> Self {
        Self(Arc::new(masks))
    }

    /// To change them. Other clones stay as they are.
    pub fn edit(&mut self) -> &mut Vec<Mask> {
        Arc::make_mut(&mut self.0)
    }

    /// What the user changes is right from then on, also if Latent wasn't sure about it before.
    pub fn trust_changes(&mut self, before: &Self) {
        if self == before {
            return;
        }
        let was = |of: u64| before.iter().find(|mask| mask.found.is_some_and(|found| found.of == of));
        let fixed = |mask: &Mask| {
            let found = mask.found.filter(|found| found.sure < 1.0);
            found.is_some_and(|found| was(found.of).is_some_and(|was| was.parts != mask.parts))
        };
        let fixed: Vec<usize> = (0..self.len()).filter(|i| fixed(&self[*i])).collect();
        for i in fixed {
            if let Some(found) = &mut self.edit()[i].found {
                found.sure = 1.0;
            }
        }
    }

    /// The one that shows the same as those with this number in other photos.
    pub fn of(&self, of: u64) -> Option<usize> {
        self.iter().position(|mask| mask.found.is_some_and(|found| found.of == of))
    }

    pub fn sanitized(mut self) -> Self {
        if !self.is_empty() {
            let masks = self.edit();
            masks.truncate(MAX_MASKS);
            masks.iter_mut().for_each(Mask::sanitize);
            // A file has the pixels of a copied mask twice.
            let mut seen = Vec::new();
            masks.iter_mut().for_each(|mask| share(&mut mask.parts, &mut seen));
        }
        self
    }

    /// Whether any of them has what Latent didn't have before version 1.4: a name, or another mask in it.
    pub fn have_groups_or_names(&self) -> bool {
        let is_group = |shape: &Shape| matches!(shape, Shape::Group(_));
        self.iter().any(|mask| !mask.name.is_empty() || any_shape(&mask.parts, &is_group))
    }

    /// Whether any of them looks for a brightness or a color, so that [`draw`] needs a [`Guide`].
    pub fn need_guide(&self) -> bool {
        self.iter().any(|mask| need_guide(&mask.parts))
    }
}

pub fn need_guide(parts: &[Part]) -> bool {
    any_shape(parts, &|shape| matches!(shape, Shape::Brightness(_) | Shape::Color(_)))
}

/// Looks also at the shapes inside of groups, and at the groups themselves.
fn any_shape(parts: &[Part], wanted: &dyn Fn(&Shape) -> bool) -> bool {
    parts.iter().any(|part| {
        wanted(&part.shape) || matches!(&part.shape, Shape::Group(group) if any_shape(&group.parts, wanted))
    })
}

/// How many shapes there are, and how deep the groups are inside of each other.
fn extent(parts: &[Part]) -> (usize, usize) {
    parts.iter().fold((0, 0), |(count, depth), part| match &part.shape {
        Shape::Group(group) => {
            let inside = extent(&group.parts);
            (count + inside.0, depth.max(inside.1 + 1))
        }
        _ => (count + 1, depth),
    })
}

/// Lets equal pictures use the same memory. `seen` are those from before.
fn share(parts: &mut [Part], seen: &mut Vec<Arc<Pixels>>) {
    for part in parts {
        match &mut part.shape {
            Shape::Picture(picture) => match seen.iter().find(|one| **one == picture.pixels) {
                Some(same) => picture.pixels = same.clone(),
                None => seen.push(picture.pixels.clone()),
            },
            Shape::Group(group) => share(Arc::make_mut(&mut group.parts).as_mut_slice(), seen),
            _ => {}
        }
    }
}

impl Deref for Masks {
    type Target = [Mask];

    fn deref(&self) -> &[Mask] {
        &self.0
    }
}

impl PartialEq for Masks {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0) || self.0 == other.0
    }
}

impl fmt::Debug for Masks {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Mask {
    /// From the user. Empty if it's called after what it is made of.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub name: String,
    pub on: bool,
    /// How strongly the settings work, from 0 to 200 percent.
    pub amount: f32,
    /// Put together from first to last.
    pub parts: Vec<Part>,
    pub adjust: Adjust,
    /// If other photos have a mask of the same thing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub found: Option<Found>,
}

/// Which masks in different photos show the same thing.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Found {
    /// The same number in all of these photos.
    pub of: u64,
    /// How sure Latent is that this is it. 1 if the user made it, changed it or said that it's right.
    pub sure: f32,
}

impl Mask {
    /// Someone should have a look at it.
    pub fn is_unsure(&self) -> bool {
        self.found.is_some_and(|found| found.sure < crate::again::SURE)
    }

    /// What it's called in the list.
    pub fn title(&self) -> String {
        if !self.name.is_empty() {
            return self.name.clone();
        }
        let mut title = String::new();
        for (i, part) in self.parts.iter().enumerate() {
            title += match part.how {
                _ if i == 0 => "",
                How::Add => " + ",
                How::Subtract => " − ",
                How::Intersect => " & ",
            };
            title += part.shape.name();
            if part.inverted {
                title += INVERTED;
            }
        }
        title
    }

    /// Selects everything else. The parts stay what they are, so each can still be changed: what was added is
    /// taken away and the other way round, starting from the opposite of the first. With the formulas in
    /// [`blend`] that is exact, not only for places that are full or empty.
    pub fn invert(&mut self) {
        for (i, part) in self.parts.iter_mut().enumerate() {
            (part.how, part.inverted) = match (part.how, part.inverted) {
                (how, inverted) if i == 0 => (how, !inverted),
                (How::Add, false) => (How::Subtract, false),
                // The same as subtracting the inverted one, and what inverting it again turns back.
                (How::Add, true) => (How::Intersect, false),
                (How::Subtract, inverted) => (How::Add, inverted),
                (How::Intersect, inverted) => (How::Add, !inverted),
            };
        }
        if let Some(name) = self.name.strip_suffix(INVERTED) {
            self.name = name.to_owned();
        } else if !self.name.is_empty() {
            self.name += INVERTED;
        }
    }

    /// Another one for the same photo, or for any other. It doesn't belong to the masks in other photos that
    /// this one was found with: only one mask of a photo can, see [`Masks::of`].
    pub fn copied(&self) -> Self {
        Self { found: None, ..self.clone() }
    }

    /// Adds, subtracts or intersects what another mask selects now. False if there is nothing to combine, or if
    /// it would get too large.
    pub fn combine(&mut self, how: How, other: &Self) -> bool {
        let [first, rest @ ..] = &*other.parts else { return false };
        // Without brackets it's the same if they only do more of what the first one does.
        let is_flat = rest.iter().all(|part| (part.how == How::Add) == (how != How::Intersect));
        let new = if is_flat {
            let part = |part: &Part| Part { how: if how == How::Intersect { part.how } else { how }, ..part.clone() };
            std::iter::once(Part { how, ..first.clone() }).chain(rest.iter().map(part)).collect()
        } else {
            let name = if other.name.is_empty() { format!("({})", other.title()) } else { other.name.clone() };
            let group = Group { name, parts: Arc::new(other.parts.clone()) };
            vec![Part { how, inverted: false, shape: Shape::Group(group) }]
        };
        let (own, added) = (extent(&self.parts), extent(&new));
        if self.parts.is_empty() || own.0 + added.0 > MAX_SHAPES || added.1 > MAX_DEPTH {
            return false;
        }
        self.parts.extend(new);
        true
    }

    /// Whether it selects a place, and not only what is as bright as something.
    pub fn has_place(&self) -> bool {
        any_shape(&self.parts, &|shape| !matches!(shape, Shape::Brightness(_) | Shape::Group(_)))
    }
}

impl Default for Mask {
    fn default() -> Self {
        Self {
            name: String::new(),
            on: true,
            amount: 100.0,
            parts: Vec::new(),
            adjust: Adjust::default(),
            found: None,
        }
    }
}

/// Settings for a part of the photo, on top of those for all of it. In the same units.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Adjust {
    pub exposure: f32,
    pub contrast: f32,
    pub highlights: f32,
    pub shadows: f32,
    pub whites: f32,
    pub blacks: f32,
    pub temperature: f32,
    pub tint: f32,
    pub saturation: f32,
    pub clarity: f32,
    pub texture: f32,
    pub dehaze: f32,
    /// Below zero is softer.
    pub sharpness: f32,
    /// Below zero takes away less noise than in the rest of the photo.
    pub noise: f32,
    pub color_noise: f32,
    /// Turns all colors, in degrees.
    pub hue: f32,
    pub curves: Curves,
}

impl Adjust {
    /// Has settings that Latent didn't have before version 0.6.
    pub fn is_new(&self) -> bool {
        let Self { noise, color_noise, hue, curves, .. } = self;
        [*noise, *color_noise, *hue] != [0.0; 3] || *curves != Curves::default()
    }
}

/// How far a mask can turn colors, in degrees.
pub const MAX_HUE: f32 = 180.0;
/// Places at which the curves of masks are known, as in the shader.
pub const CURVE_STEPS: usize = 65;
/// What curves add at each place: the one for brightness, then red, green and blue.
pub type Bend = [[f32; 4]; CURVE_STEPS];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Part {
    #[serde(default)]
    pub how: How,
    #[serde(default)]
    pub inverted: bool,
    pub shape: Shape,
}

impl Part {
    pub fn picture(picture: Picture) -> Self {
        Self { how: How::Add, inverted: false, shape: Shape::Picture(picture) }
    }
}

/// What a part does to the ones before it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum How {
    #[default]
    Add,
    Subtract,
    /// Keeps only what is in both.
    Intersect,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Shape {
    /// Everything on the side of `full`, fading out towards `none`.
    Linear { full: [f32; 2], none: [f32; 2] },
    Radial(Radial),
    Brush(Vec<Stroke>),
    Picture(Picture),
    Brightness(Brightness),
    Color(ColorRange),
    Group(Group),
}

/// Another mask as it was when it was combined with this one. Its parts are put together by themselves first.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Group {
    /// What the mask was called.
    pub name: String,
    pub parts: Arc<Vec<Part>>,
}

/// Everything about as bright as this in the photo without any edits. From 0 (black) to 100 (white),
/// in steps that look even.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Brightness {
    pub from: f32,
    pub to: f32,
    /// How far it fades out below `from` and above `to`.
    pub soft_below: f32,
    pub soft_above: f32,
}

/// Everything that has about the same color as some places in the photo without any edits.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ColorRange {
    /// Boxes with the wanted colors: left, top, right and bottom. Not the colors themselves, because
    /// these differ a little between the raw and the camera's picture that thumbnails are made of.
    pub samples: Vec<[f32; 4]>,
    /// How different the color may be, from 0 to 100.
    pub range: f32,
}

/// The inside of an ellipse.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Radial {
    pub center: [f32; 2],
    /// In units of the width and the height.
    pub radii: [f32; 2],
    /// In degrees, clockwise.
    pub angle: f32,
    /// How much of the way from the edge to the center is soft, from 0 to 100.
    pub feather: f32,
}

/// Round dabs of paint along a line. Where they overlap it gets denser.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Stroke {
    /// In units of the longer side of the photo.
    pub radius: f32,
    /// How much of the radius is soft, from 0 to 100.
    pub feather: f32,
    /// How dense one dab is, from 0 to 100.
    pub flow: f32,
    #[serde(default)]
    pub erase: bool,
    pub dabs: Arc<Vec<[f32; 2]>>,
}

/// A selection made pixel by pixel, for example by Lightroom's AI.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Picture {
    /// What it shows, like "Sky".
    pub name: String,
    /// The part of the photo it covers: left, top, right and bottom. Nothing outside is selected.
    pub place: [f32; 4],
    pub pixels: Arc<Pixels>,
}

/// Compressed 8-bit gray.
#[derive(PartialEq, Eq)]
pub struct Pixels {
    size: [u32; 2],
    packed: Vec<u8>,
}

impl Pixels {
    pub fn new(size: [u32; 2], pixels: &[u8]) -> Result<Self> {
        let count = size[0] as usize * size[1] as usize;
        let fits = count > 0 && count <= MAX_PICTURE_BYTES && pixels.len() == count;
        ensure!(fits, "a mask of the wrong size");
        // Differences between neighbors get much smaller than the pixels themselves.
        let row = size[0] as usize;
        let change = |i: usize| match i % row {
            0 => pixels[i],
            _ => pixels[i].wrapping_sub(pixels[i - 1]),
        };
        let changes: Vec<u8> = (0..count).map(change).collect();
        Ok(Self { size, packed: compress_to_vec_zlib(&changes, 6) })
    }

    fn unpack(&self) -> Option<Vec<u8>> {
        let count = self.size[0] as usize * self.size[1] as usize;
        if count == 0 || count > MAX_PICTURE_BYTES {
            return None;
        }
        let mut pixels = decompress_to_vec_zlib_with_limit(&self.packed, count).ok()?;
        for row in pixels.chunks_mut(self.size[0] as usize) {
            let mut value = 0u8;
            for v in row {
                value = value.wrapping_add(*v);
                *v = value;
            }
        }
        (pixels.len() == count).then_some(pixels)
    }
}

impl fmt::Debug for Pixels {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}, {} bytes", self.size, self.packed.len())
    }
}

/// Saved as text: the size, then the bytes in base 64.
impl Serialize for Pixels {
    fn serialize<S: Serializer>(&self, to: S) -> Result<S::Ok, S::Error> {
        let [w, h] = self.size;
        to.serialize_str(&format!("{w}x{h}:{}", BASE64_STANDARD.encode(&self.packed)))
    }
}

impl<'de> Deserialize<'de> for Pixels {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        let text = String::deserialize(from)?;
        let parse = || {
            let (size, packed) = text.split_once(':')?;
            let (w, h) = size.split_once('x')?;
            Some(Self {
                size: [w.parse().ok()?, h.parse().ok()?],
                packed: BASE64_STANDARD.decode(packed).ok()?,
            })
        };
        parse().ok_or_else(|| D::Error::custom("damaged mask"))
    }
}

impl Shape {
    pub fn name(&self) -> &str {
        match self {
            Self::Linear { .. } => "Linear",
            Self::Radial(_) => "Radial",
            Self::Brush(_) => "Brush",
            Self::Picture(picture) => &picture.name,
            Self::Brightness(_) => "Brightness",
            Self::Color(_) => "Color",
            Self::Group(group) => &group.name,
        }
    }

    fn is_finite(&self) -> bool {
        let fine = |values: &[f32]| values.iter().all(|v| v.abs() < 1e3);
        match self {
            Self::Linear { full, none } => fine(full) && fine(none),
            Self::Radial(r) => fine(&r.center) && fine(&r.radii) && fine(&[r.angle, r.feather]),
            Self::Brush(strokes) => strokes.iter().all(|stroke| {
                fine(&[stroke.radius, stroke.feather, stroke.flow])
                    && stroke.dabs.iter().all(|dab| fine(dab))
            }),
            Self::Picture(picture) => fine(&picture.place),
            Self::Brightness(b) => fine(&[b.from, b.to, b.soft_below, b.soft_above]),
            Self::Color(color) => fine(&[color.range]) && color.samples.iter().all(|s| fine(s)),
            Self::Group(_) => true, // `sanitize_parts` looks at each part
        }
    }

    fn sanitize(&mut self) {
        let percent = |v: f32| v.clamp(0.0, 100.0);
        match self {
            Self::Brightness(b) => {
                *b = Brightness {
                    from: percent(b.from),
                    to: percent(b.to.max(b.from)),
                    soft_below: percent(b.soft_below),
                    soft_above: percent(b.soft_above),
                };
            }
            Self::Color(color) => {
                color.samples.truncate(MAX_SAMPLES);
                color.range = percent(color.range);
            }
            _ => {}
        }
    }
}

/// Leaves out what is damaged. `depth` is how many groups there can still be inside of each other.
fn sanitize_parts(parts: &mut Vec<Part>, depth: usize) {
    parts.retain_mut(|part| {
        if let Shape::Group(group) = &mut part.shape {
            if depth == 0 {
                return false;
            }
            let parts = Arc::make_mut(&mut group.parts);
            sanitize_parts(parts, depth - 1);
            return !parts.is_empty();
        }
        let is_fine = part.shape.is_finite(); // before it is put into its range
        part.shape.sanitize();
        is_fine
    });
}

impl Mask {
    fn sanitize(&mut self) {
        let signed = |v: &mut f32| *v = v.clamp(-100.0, 100.0);
        self.amount = self.amount.clamp(0.0, 200.0);
        sanitize_parts(&mut self.parts, MAX_DEPTH);
        let a = &mut self.adjust;
        a.exposure = a.exposure.clamp(-MAX_EXPOSURE, MAX_EXPOSURE);
        [
            &mut a.contrast,
            &mut a.highlights,
            &mut a.shadows,
            &mut a.whites,
            &mut a.blacks,
            &mut a.temperature,
            &mut a.tint,
            &mut a.saturation,
            &mut a.clarity,
            &mut a.texture,
            &mut a.dehaze,
            &mut a.sharpness,
            &mut a.noise,
            &mut a.color_noise,
        ]
        .into_iter()
        .for_each(signed);
        a.hue = a.hue.clamp(-MAX_HUE, MAX_HUE);
    }

    /// What the settings do where the mask is full.
    pub fn strength(&self) -> Strength {
        let a = &self.adjust;
        let amount = self.amount / 100.0;
        let share = amount / 100.0;
        Strength {
            exposure: a.exposure * amount,
            contrast: a.contrast * share * look::CONTRAST_STOPS,
            highlights: a.highlights * share * look::HIGHLIGHTS,
            shadows: a.shadows * share * look::SHADOWS_STOPS,
            whites: a.whites * share * look::WHITES,
            blacks: a.blacks * share * look::BLACKS,
            clarity: a.clarity * share,
            texture: a.texture * share,
            dehaze: a.dehaze * share,
            saturation: a.saturation * share,
            temperature: a.temperature * share * look::TEMPERATURE_STOPS,
            tint: a.tint * share * look::TINT_STOPS,
            sharpness: a.sharpness * share * look::SHARPNESS,
            noise: a.noise * share * look::NOISE,
            color_noise: a.color_noise * share * look::NOISE,
            hue: a.hue.to_radians() * amount,
        }
    }

    /// What its curves add where the mask is full, if it has any.
    pub fn bend(&self) -> Option<Box<Bend>> {
        let Curves { all, red, green, blue } = &self.adjust.curves;
        let curves = [all, red, green, blue].map(|points| Curve::through(points.get()));
        if self.amount == 0.0 || curves.iter().all(Option::is_none) {
            return None;
        }
        let amount = self.amount / 100.0;
        Some(Box::new(std::array::from_fn(|i| {
            let v = i as f32 / (CURVE_STEPS - 1) as f32;
            curves.each_ref().map(|curve| curve.as_ref().map_or(0.0, |curve| (curve.at(v) - v) * amount))
        })))
    }
}

/// What masks add to the settings at some place. In the units of the shader, which gets a copy.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub struct Strength {
    pub exposure: f32,
    pub contrast: f32,
    pub highlights: f32,
    pub shadows: f32,
    pub whites: f32,
    pub blacks: f32,
    pub clarity: f32,
    pub texture: f32,
    pub dehaze: f32,
    pub saturation: f32,
    pub temperature: f32,
    pub tint: f32,
    pub sharpness: f32,
    pub noise: f32,
    pub color_noise: f32,
    /// In radians.
    pub hue: f32,
}

/// The brightness and color of the photo without any edits, on the grid of a mask and upright. Only
/// exists while there is a mask that needs it.
pub struct Guide {
    size: [u32; 2],
    /// CIE Lab in 8 bits each. Brightness fills them, and gray is 128 in the others.
    pixels: Vec<[u8; 3]>,
}

impl Guide {
    /// `photo` is how it looks with the default settings, in the size of the grid.
    pub fn new(photo: RgbImage) -> Self {
        let size = [photo.width(), photo.height()];
        let linear: [f32; 256] = std::array::from_fn(|v| decode(v as f32 / 255.0));
        let (pixels, _) = photo.as_raw().as_chunks::<3>();
        let to_lab = |px: &[u8; 3]| {
            let [r, g, b] = px.map(|v| linear[usize::from(v)]);
            let bent = |v: f32| if v > 0.008856 { v.cbrt() } else { 7.787 * v + 16.0 / 116.0 };
            let x = bent(0.4339 * r + 0.3762 * g + 0.1899 * b);
            let y = bent(0.2126 * r + 0.7152 * g + 0.0722 * b);
            let z = bent(0.0177 * r + 0.1094 * g + 0.8729 * b);
            let lab = [(1.16 * y - 0.16) * 255.0, 500.0 * (x - y) + 128.0, 200.0 * (y - z) + 128.0];
            lab.map(|v| v.round() as u8)
        };
        let pixels = pixels.par_iter().with_min_len(1 << 12).map(to_lab).collect();
        let guide = Self { size, pixels };
        // How much the grid is finer than one on which noise can't be seen.
        match (size[0].max(size[1]) as f32 / 1000.0).round() as usize {
            0 => guide,
            1 => guide.smooth(1, 1),
            // The second look is at fewer pixels further away, for the blotches in color noise.
            _ => guide.smooth(2, 1).smooth(1, 3),
        }
    }

    /// Averages each pixel with neighbors that look about the same. Otherwise noise would give the
    /// masks speckles. Looks at `reach` pixels in each direction, `step` apart.
    fn smooth(self, reach: usize, step: usize) -> Self {
        /// Differences that count half as much, for brightness and for color.
        const TOLERANCE: [f32; 2] = [18.0, 16.0];
        let [w, h] = self.size.map(|v| v as usize);
        let scale = TOLERANCE.map(|v| 1.0 / (v * v));
        let mut pixels = vec![[0; 3]; self.pixels.len()];
        pixels.par_chunks_mut(w).enumerate().for_each(|(y, out)| {
            for (x, out) in out.iter_mut().enumerate() {
                let here = self.pixels[y * w + x].map(f32::from);
                let (mut sum, mut total) = ([0.0; 3], 0.0);
                // Starts at the first one that is still in the photo.
                let around = |at: usize, size: usize| {
                    (at - (at / step).min(reach) * step..(at + reach * step + 1).min(size)).step_by(step)
                };
                for row in around(y, h) {
                    for column in around(x, w) {
                        let px = self.pixels[row * w + column].map(f32::from);
                        let d = [px[0] - here[0], px[1] - here[1], px[2] - here[2]];
                        let color = d[1] * d[1] + d[2] * d[2];
                        let like = 1.0 / (1.0 + d[0] * d[0] * scale[0] + color * scale[1]);
                        let weight = like * like;
                        (0..3).for_each(|i| sum[i] += px[i] * weight);
                        total += weight;
                    }
                }
                // Steps in brightness would show in wide gradients.
                let [l, a, b] = sum.map(|v| v / total);
                *out = [(l + turn(x, y)) as u8, a.round() as u8, b.round() as u8];
            }
        });
        Self { pixels, ..self }
    }

    /// The average color in a box and how much it varies. The box is in units of the photo.
    fn sample(&self, sample: [f32; 4]) -> Spot {
        /// Enough for an average, also of the whole photo.
        const POINTS: usize = 48;
        let range = |from: f32, to: f32, size: u32| {
            let last = size.max(1) as f32 - 1.0;
            let place = |v: f32| (v * size as f32).floor().clamp(0.0, last) as usize;
            let (from, to) = (place(from.min(to)), place(from.max(to)));
            (from..=to).step_by((to - from) / POINTS + 1)
        };
        let (mut sum, mut squares, mut count) = ([0.0; 3], [0.0; 3], 0.0);
        for y in range(sample[1], sample[3], self.size[1]) {
            for x in range(sample[0], sample[2], self.size[0]) {
                let px = self.pixels[y * self.size[0] as usize + x].map(f32::from);
                for i in 0..3 {
                    sum[i] += px[i];
                    squares[i] += px[i] * px[i];
                }
                count += 1.0;
            }
        }
        let color = sum.map(|v| v / count);
        let varies = |i: usize| (squares[i] / count - color[i] * color[i]).max(0.0).sqrt();
        Spot { color, varies: [0, 1, 2].map(varies) }
    }
}

/// See [`Guide`] for the units.
struct Spot {
    color: [f32; 3],
    varies: [f32; 3],
}

/// Different for each pixel, from 0 to 1. Rounding up or down by it hides the steps in wide gradients.
fn turn(x: usize, y: usize) -> f32 {
    (52.982_92 * (0.06711056 * x as f32 + 0.00583715 * y as f32).fract()).fract()
}

/// Masks on a small grid, for what is drawn without the graphics card.
#[derive(Default)]
pub struct Weights {
    size: [u32; 2],
    layers: Vec<Layer>,
    guide: Option<Guide>,
}

struct Layer {
    parts: Vec<Part>,
    weights: Vec<u8>,
    strength: Strength,
    bend: Option<Box<Bend>>,
}

impl Layer {
    fn weight(&self, index: usize) -> f32 {
        f32::from(self.weights[index]) / 255.0
    }
}

/// What all masks do together at one place. The default is nothing.
#[derive(Default)]
pub struct Here<'a> {
    pub strength: Strength,
    /// What the surroundings are, see `regions.rs`. Without it, highlights and shadows look at the pixel alone.
    pub line: Option<Line>,
    layers: &'a [Layer],
    index: usize,
}

impl Here<'_> {
    /// The same with what is known about the surroundings.
    pub fn with(self, line: Option<Line>) -> Self {
        Self { line, ..self }
    }

    /// Applies the curves, like `curved` in the shader.
    pub fn curve(&self, rgb: [f32; 3]) -> [f32; 3] {
        if self.layers.iter().all(|layer| layer.bend.is_none()) {
            return rgb;
        }
        let curve = |which: usize, v: f32| {
            let at = v.clamp(0.0, 1.0) * (CURVE_STEPS - 1) as f32;
            let low = (at as usize).min(CURVE_STEPS - 2);
            let added = |layer: &Layer| {
                let Some(bend) = &layer.bend else { return 0.0 };
                let (a, b) = (bend[low][which], bend[low + 1][which]);
                (a + (b - a) * (at - low as f32)) * layer.weight(self.index)
            };
            (v + self.layers.iter().map(added).sum::<f32>()).clamp(0.0, 1.0)
        };
        let rgb = table::tone(rgb, |v| curve(0, v));
        std::array::from_fn(|i| curve(i + 1, rgb[i]))
    }
}

impl Weights {
    /// `flips` tells how the grid lies in relation to the upright photo. `photo` is only asked for
    /// when a mask needs it, see [`Guide::new`].
    pub fn new(
        masks: &Masks,
        size: [u32; 2],
        flips: Flips,
        photo: impl FnOnce() -> RgbImage,
    ) -> Self {
        let mut all = Self { size, ..Default::default() };
        all.update(masks, flips, photo);
        all
    }

    /// Draws only the masks that look different now.
    pub fn update(&mut self, masks: &Masks, flips: Flips, photo: impl FnOnce() -> RgbImage) {
        if !masks.need_guide() {
            self.guide = None;
        } else if self.guide.is_none() {
            self.guide = Some(Guide::new(photo()));
        }
        let on = || masks.iter().filter(|mask| mask.on);
        self.layers.truncate(on().count());
        for (i, mask) in on().enumerate() {
            match self.layers.get_mut(i) {
                Some(layer) if layer.parts == mask.parts => {
                    (layer.strength, layer.bend) = (mask.strength(), mask.bend());
                }
                old => {
                    let layer = Layer {
                        parts: mask.parts.clone(),
                        weights: draw(&mask.parts, self.size, flips, self.guide.as_ref()),
                        strength: mask.strength(),
                        bend: mask.bend(),
                    };
                    match old {
                        Some(old) => *old = layer,
                        None => self.layers.push(layer),
                    }
                }
            }
        }
    }

    /// All masks together at a point of the grid.
    pub fn at(&self, x: u32, y: u32) -> Here<'_> {
        let index = (y * self.size[0] + x) as usize;
        let mut sum = [0.0; 16];
        for layer in &self.layers {
            let weight = layer.weight(index);
            let strength: [f32; 16] = bytemuck::cast(layer.strength);
            (0..16).for_each(|i| sum[i] += strength[i] * weight);
        }
        Here { strength: bytemuck::cast(sum), line: None, layers: &self.layers, index }
    }
}

/// The size of the grid for a photo of `size` pixels.
pub fn grid(size: [u32; 2]) -> [u32; 2] {
    let scale = (MAX_EDGE as f32 / size[0].max(size[1]) as f32).min(1.0);
    size.map(|v| ((v as f32 * scale).round() as u32).max(1))
}

/// A shape with everything that doesn't change from pixel to pixel worked out. In pixels.
enum Ready {
    Linear { full: [f32; 2], step: [f32; 2] },
    Radial { center: [f32; 2], turn: [f32; 2], radii: [f32; 2], inner: f32 },
    Brush(Vec<Paint>),
    Picture { pixels: Vec<u8>, size: [u32; 2], place: [f32; 4] },
    /// The weight for each brightness of the guide.
    Brightness(Box<[f32; 256]>),
    /// Each has a color, and how much a difference from it counts.
    Color(Vec<([f32; 3], [f32; 3])>),
    Group(Vec<Step>),
    Nothing,
}

/// A [`Part`] that is ready.
struct Step {
    how: How,
    inverted: bool,
    shape: Ready,
}

impl Step {
    fn all(parts: &[Part], size: [f32; 2], guide: Option<&Guide>) -> Vec<Self> {
        let ready = |part: &Part| Self { how: part.how, inverted: part.inverted, shape: Ready::new(&part.shape, size, guide) };
        parts.iter().map(ready).collect()
    }
}

struct Paint {
    radius: f32,
    inner: f32,
    flow: f32,
    erase: bool,
    dabs: Vec<[f32; 2]>,
}

impl Ready {
    fn new(shape: &Shape, [w, h]: [f32; 2], guide: Option<&Guide>) -> Self {
        match shape {
            Shape::Brightness(range) => {
                let weight = |v: usize| {
                    let v = v as f32 / 2.55;
                    // Even hard ends cover more than one step of the guide.
                    let (below, above) = (range.soft_below.max(1.0), range.soft_above.max(1.0));
                    // There is nothing beyond black and white, so ranges up to them don't fade.
                    let dark = if range.from <= 0.0 { 1.0 } else { smoothstep(range.from - below, range.from, v) };
                    let bright = if range.to >= 100.0 { 0.0 } else { smoothstep(range.to, range.to + above, v) };
                    dark * (1.0 - bright)
                };
                Self::Brightness(Box::new(std::array::from_fn(weight)))
            }
            Shape::Color(range) => {
                let Some(guide) = guide else { return Self::Nothing };
                let tolerance = COLOR_LEAST + range.range / 100.0 * COLOR_MOST;
                let spots = range.samples.iter().map(|sample| {
                    let Spot { color, varies } = guide.sample(*sample);
                    let reach = |i: usize| {
                        // The same thing in light and shade should still be selected.
                        let tolerance = if i == 0 { tolerance * COLOR_SHADES } else { tolerance };
                        // Boxes over several shades mean all of them, but texture isn't a reason to
                        // select much more.
                        1.0 / (tolerance + (varies[i] / 2.0).min(tolerance / 2.0))
                    };
                    (color, [0, 1, 2].map(reach))
                });
                Self::Color(spots.collect())
            }
            Shape::Linear { full, none } => {
                let full = [full[0] * w, full[1] * h];
                let way = [none[0] * w - full[0], none[1] * h - full[1]];
                let length = (way[0] * way[0] + way[1] * way[1]).max(1e-3);
                Self::Linear { full, step: way.map(|v| v / length) }
            }
            Shape::Radial(radial) => {
                let radii = [radial.radii[0] * w, radial.radii[1] * h].map(|r| r.abs().max(0.5));
                let (sin, cos) = radial.angle.to_radians().sin_cos();
                Self::Radial {
                    center: [radial.center[0] * w, radial.center[1] * h],
                    turn: [cos, sin],
                    radii,
                    inner: inner(radial.feather, radii[0].min(radii[1])),
                }
            }
            Shape::Brush(strokes) => Self::Brush(
                strokes
                    .iter()
                    .map(|stroke| {
                        let radius = (stroke.radius * w.max(h)).max(0.5);
                        Paint {
                            radius,
                            inner: inner(stroke.feather, radius),
                            flow: (stroke.flow / 100.0).clamp(0.0, 1.0),
                            erase: stroke.erase,
                            dabs: stroke.dabs.iter().map(|[x, y]| [x * w, y * h]).collect(),
                        }
                    })
                    .collect(),
            ),
            Shape::Picture(picture) => match picture.pixels.unpack() {
                Some(pixels) => {
                    let [l, t, r, b] = picture.place;
                    let place = [l * w, t * h, r * w, b * h];
                    Self::Picture { pixels, size: picture.pixels.size, place }
                }
                None => Self::Nothing,
            },
            Shape::Group(group) => Self::Group(Step::all(&group.parts, [w, h], guide)),
        }
    }

    /// The weights of row `y`, of which every value is 0 before. `guide` is the same row of it.
    fn row(&self, y: f32, guide: &[[u8; 3]], row: &mut [f32]) {
        let x_of = |x: usize| x as f32 + 0.5;
        match self {
            Self::Linear { full, step } => {
                for (x, v) in row.iter_mut().enumerate() {
                    let along = (x_of(x) - full[0]) * step[0] + (y - full[1]) * step[1];
                    *v = 1.0 - smoothstep(0.0, 1.0, along);
                }
            }
            Self::Radial { center, turn: [cos, sin], radii, inner } => {
                for (x, v) in row.iter_mut().enumerate() {
                    let (dx, dy) = (x_of(x) - center[0], y - center[1]);
                    let across = (dx * cos + dy * sin) / radii[0];
                    let down = (dy * cos - dx * sin) / radii[1];
                    *v = 1.0 - smoothstep(*inner, 1.0, (across * across + down * down).sqrt());
                }
            }
            Self::Brush(strokes) => {
                for paint in strokes {
                    for [cx, cy] in &paint.dabs {
                        let dy = y - cy;
                        let half = paint.radius * paint.radius - dy * dy;
                        if half <= 0.0 {
                            continue;
                        }
                        let half = half.sqrt();
                        let from = (cx - half).max(0.0) as usize;
                        let to = ((cx + half).max(0.0) as usize + 1).min(row.len());
                        if from >= to {
                            continue;
                        }
                        // This runs millions of times. Without branches and calls the compiler
                        // does several pixels at once.
                        let (scale, slope) = (1.0 / paint.radius, 1.0 / (1.0 - paint.inner));
                        let start = x_of(from) - cx;
                        let target = if paint.erase { 0.0 } else { 1.0 };
                        for (i, v) in row[from..to].iter_mut().enumerate() {
                            let dx = start + i as f32;
                            let away = (dx * dx + dy * dy).sqrt() * scale;
                            let t = ((1.0 - away) * slope).clamp(0.0, 1.0);
                            let dab = paint.flow * t * t * (3.0 - 2.0 * t);
                            *v += (target - *v) * dab;
                        }
                    }
                }
            }
            Self::Picture { pixels, size: [w, h], place: [l, t, r, b] } => {
                let scale = [*w as f32 / (r - l), *h as f32 / (b - t)];
                let v = (y - t) * scale[1] - 0.5;
                // Half a pixel further out it has faded to nothing.
                if !(v > -1.0 && v < *h as f32) {
                    return;
                }
                let line = |y: i64| {
                    let inside = (0..i64::from(*h)).contains(&y);
                    let start = y.max(0) as usize * *w as usize;
                    inside.then(|| &pixels[start..start + *w as usize])
                };
                let lines = [line(v.floor() as i64), line(v.floor() as i64 + 1)];
                let down = v - v.floor();
                for (x, out) in row.iter_mut().enumerate() {
                    let u = (x_of(x) - l) * scale[0] - 0.5;
                    if !(u > -1.0 && u < *w as f32) {
                        continue;
                    }
                    let (left, across) = (u.floor(), u - u.floor());
                    let at = |line: Option<&[u8]>| {
                        let get = |x: f32| {
                            let v = line.filter(|_| x >= 0.0).and_then(|line| line.get(x as usize));
                            v.map_or(0.0, |v| f32::from(*v) / 255.0)
                        };
                        get(left) * (1.0 - across) + get(left + 1.0) * across
                    };
                    *out = at(lines[0]) * (1.0 - down) + at(lines[1]) * down;
                }
            }
            Self::Brightness(weights) => {
                for (v, px) in row.iter_mut().zip(guide) {
                    *v = weights[usize::from(px[0])];
                }
            }
            Self::Color(spots) => {
                for (v, px) in row.iter_mut().zip(guide) {
                    let px = px.map(f32::from);
                    // The nearest of the colors decides.
                    let nearest = spots.iter().fold(f32::INFINITY, |nearest, (color, scale)| {
                        let d: [f32; 3] = std::array::from_fn(|i| (px[i] - color[i]) * scale[i]);
                        nearest.min(d[0] * d[0] + d[1] * d[1] + d[2] * d[2])
                    });
                    *v = 1.0 - smoothstep(COLOR_FULL, 1.0, nearest.sqrt());
                }
            }
            Self::Group(steps) => blend(steps, y, guide, row, &mut vec![0.0; row.len()]),
            Self::Nothing => {}
        }
    }
}

/// Puts one row together. `all` is 0 before, and `one` is room for one shape.
fn blend(steps: &[Step], y: f32, guide: &[[u8; 3]], all: &mut [f32], one: &mut [f32]) {
    for (i, step) in steps.iter().enumerate() {
        one.fill(0.0);
        step.shape.row(y, guide, one);
        for (all, one) in all.iter_mut().zip(&*one) {
            let v = if step.inverted { 1.0 - one } else { *one };
            *all = match step.how {
                // There is nothing yet to take something away from.
                _ if i == 0 => v,
                How::Add => *all + v - *all * v,
                How::Subtract => *all * (1.0 - v),
                How::Intersect => *all * v,
            };
        }
    }
}

/// How far a color may be from a sample at the slider's ends, in units of the guide.
const COLOR_LEAST: f32 = 4.0;
const COLOR_MOST: f32 = 40.0;
/// How much further its brightness may be.
const COLOR_SHADES: f32 = 3.0;
/// The share of that distance in which the mask is full.
const COLOR_FULL: f32 = 0.3;

/// Where a soft edge starts, in units of the radius. Even hard edges are a pixel wide.
fn inner(feather: f32, radius: f32) -> f32 {
    (1.0 - feather / 100.0).clamp(0.0, 1.0 - 1.0 / radius.max(1.0))
}

/// The weights of a mask on a grid of `size` that covers the photo the way the file stores it.
/// `flips` turns that upright. Shapes that need a guide are empty without one of the same size.
pub fn draw(parts: &[Part], size: [u32; 2], flips: Flips, guide: Option<&Guide>) -> Vec<u8> {
    draw_area(parts, size, flips, guide, None).0
}

/// Left, top, width and height of a part of the grid.
type Area = [u32; 4];

/// The part of the grid, as the file stores the photo, in which the weights of `new` can differ from those of
/// `old`: where a brush was used since. `None` if that could be anywhere.
pub fn changed(old: &[Part], new: &[Part], size: [u32; 2], flips: Flips) -> Option<Area> {
    if old.len() != new.len() {
        return None;
    }
    let mut pairs = old.iter().zip(new).filter(|(old, new)| old != new);
    let (Some((old, new)), None) = (pairs.next(), pairs.next()) else { return None };
    if (old.how, old.inverted) != (new.how, new.inverted) {
        return None;
    }
    let (Shape::Brush(old), Shape::Brush(new)) = (&old.shape, &new.shape) else { return None };
    // What was painted, or taken back.
    let (less, more) = if new.len() < old.len() || (new.len() == old.len() && new.last()?.dabs.len() < old.last()?.dabs.len()) {
        (new, old)
    } else {
        (old, new)
    };
    let same = less.iter().zip(more).take_while(|(less, more)| less == more).count();
    let mut seen = 0;
    if let Some(last) = less.get(same) {
        let longer = more.get(same)?;
        let grown = Stroke { dabs: longer.dabs.clone(), ..last.clone() };
        if same + 1 != less.len() || grown != *longer || !longer.dabs.starts_with(&last.dabs) {
            return None;
        }
        seen = last.dabs.len();
    }
    let (width, height) = flips.display_size(size[0], size[1]);
    let sides = [width, height];
    let mut around = [f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY];
    for (i, stroke) in more[same..].iter().enumerate() {
        // As in `Ready::new`.
        let radius = (stroke.radius * width.max(height) as f32).max(0.5);
        for dab in &stroke.dabs[if i == 0 { seen } else { 0 }..] {
            for side in 0..2 {
                let at = dab[side] * sides[side] as f32;
                around[side] = around[side].min(at - radius);
                around[side + 2] = around[side + 2].max(at + radius);
            }
        }
    }
    // A step more, for rounding.
    let from = [0, 1].map(|side| (around[side].floor() - 1.0).clamp(0.0, sides[side] as f32 - 1.0) as u32);
    let to = [0, 1].map(|side| (around[side + 2].ceil() + 1.0).clamp(from[side] as f32 + 1.0, sides[side] as f32) as u32);
    Some(turned([from[0], from[1], to[0] - from[0], to[1] - from[1]], size, flips))
}

/// From the upright photo to the way the file stores it, which has `size`.
fn turned([mut x, mut y, mut width, mut height]: Area, size: [u32; 2], flips: Flips) -> Area {
    if flips.transpose {
        (x, y, width, height) = (y, x, height, width);
    }
    if flips.horizontal {
        x = size[0] - x - width;
    }
    if flips.vertical {
        y = size[1] - y - height;
    }
    [x, y, width, height]
}

/// Like [`draw`], but only this part of the grid. `None` is all of it. Returns which part it is.
pub fn draw_area(parts: &[Part], size: [u32; 2], flips: Flips, guide: Option<&Guide>, area: Option<Area>) -> (Vec<u8>, Area) {
    let area = area.unwrap_or([0, 0, size[0], size[1]]);
    let (width, height) = flips.display_size(size[0], size[1]);
    // The rows of the upright photo that it takes.
    let ends = [[area[0], area[1]], [area[0] + area[2], area[1] + area[3]]];
    let ends = ends.map(|[x, y]| {
        let at = flips.stored_to_upright([x as f32 / size[0] as f32, y as f32 / size[1] as f32]);
        (at[1] * height as f32).round() as usize
    });
    let (first, last) = (ends[0].min(ends[1]), ends[0].max(ends[1]));
    let row_length = width as usize;
    let upright = [width as f32, height as f32];
    let guide = guide.filter(|guide| guide.size == [width, height]);
    let steps = Step::all(parts, upright, guide);
    let mut weights = vec![0; row_length * (last - first)];
    weights.par_chunks_mut(row_length).enumerate().for_each_init(
        || (vec![0.0f32; row_length], vec![0.0f32; row_length]),
        |(all, one), (row, out)| {
            let y = first + row;
            all.fill(0.0);
            let start = y * row_length;
            let guide = guide.map_or(&[][..], |guide| &guide.pixels[start..start + row_length]);
            blend(&steps, y as f32 + 0.5, guide, all, one);
            for (x, (out, v)) in out.iter_mut().zip(&*all).enumerate() {
                *out = (v * 255.0 + turn(x, y) * 0.98 + 0.01) as u8;
            }
        },
    );
    if flips == Flips::default() && area[2] == width {
        return (weights, area);
    }
    let place = Projection::from_corners(|p| flips.stored_to_upright(p));
    let [w, h] = size.map(|v| v as f32);
    let at = |i: usize| {
        let (x, y) = (area[0] as usize + i % area[2] as usize, area[1] as usize + i / area[2] as usize);
        let [x, y] = place.apply([(x as f32 + 0.5) / w, (y as f32 + 0.5) / h]);
        weights[((y * upright[1]) as usize - first) * row_length + (x * upright[0]) as usize]
    };
    let all = area[2] as usize * area[3] as usize;
    ((0..all).into_par_iter().with_min_len(1 << 14).map(at).collect(), area)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{edits::{Edits, Points}, look::Look, raw::ColorParams};

    const SIZE: [u32; 2] = [90, 60];

    fn part(shape: Shape) -> Part {
        Part { how: How::Add, inverted: false, shape }
    }

    fn linear() -> Part {
        part(Shape::Linear { full: [0.25, 0.5], none: [0.75, 0.5] })
    }

    fn circle(x: f32) -> Part {
        let radii = [0.2, 0.3]; // round in a photo that is 3:2
        part(Shape::Radial(Radial { center: [x, 0.5], radii, angle: 0.0, feather: 50.0 }))
    }

    fn at(weights: &[u8], x: usize, y: usize) -> u8 {
        weights[y * 90 + x]
    }

    #[test]
    fn drawing_only_where_the_brush_was_is_the_same() {
        let dabs = |n: usize| -> Arc<Vec<[f32; 2]>> {
            Arc::new((0..n).map(|i| [0.2 + i as f32 * 0.03, 0.9 - (i as f32 * 0.7).sin().abs() * 0.5]).collect())
        };
        let stroke = |n, erase| Stroke { radius: 0.06, feather: 40.0, flow: 60.0, erase, dabs: dabs(n) };
        let mask = |strokes: Vec<Stroke>| vec![linear(), part(Shape::Brush(strokes)), Part { how: How::Subtract, ..circle(0.4) }];
        let steps = [
            mask(vec![stroke(5, false)]),
            mask(vec![stroke(9, false)]),
            mask(vec![stroke(9, false), stroke(3, true)]),
            mask(vec![stroke(9, false)]),
            mask(vec![stroke(2, false)]),
        ];
        for bits in 0..8 {
            let flips = Flips { transpose: bits & 1 != 0, horizontal: bits & 2 != 0, vertical: bits & 4 != 0 };
            let mut layer = draw(&steps[0], SIZE, flips, None);
            for pair in steps.windows(2) {
                let area = changed(&pair[0], &pair[1], SIZE, flips).expect("only the brush");
                let (weights, [x, y, width, height]) = draw_area(&pair[1], SIZE, flips, None, Some(area));
                assert!(width * height < SIZE[0] * SIZE[1], "{width}x{height}");
                assert_eq!(weights.len(), (width * height) as usize);
                for (row, new) in weights.chunks(width as usize).enumerate() {
                    let start = (y as usize + row) * SIZE[0] as usize + x as usize;
                    layer[start..start + new.len()].copy_from_slice(new);
                }
                assert!(layer == draw(&pair[1], SIZE, flips, None), "{flips:?}");
            }
        }
        // Anything else can change all of it.
        let same = |a: &[Part], b: &[Part]| changed(a, b, SIZE, Flips::default());
        let wider = mask(vec![Stroke { radius: 0.07, ..stroke(9, false) }]);
        assert_eq!([same(&steps[0], &wider), same(&steps[0], &steps[0][..2]), same(&[linear()], &[circle(0.5)])], [None; 3]);
    }

    #[test]
    #[ignore = "measures"]
    fn how_long_a_dab_takes() {
        let stroke = |n: usize| Stroke {
            radius: 0.03,
            feather: 50.0,
            flow: 50.0,
            erase: false,
            dabs: Arc::new((0..n).map(|i| [0.1 + 0.8 * (i as f32 * 0.01).sin().abs(), 0.1 + 0.8 * i as f32 / 2000.0]).collect()),
        };
        let (old, new) = ([part(Shape::Brush(vec![stroke(1500)]))], [part(Shape::Brush(vec![stroke(1502)]))]);
        let size = [2048, 1365];
        let median = |work: &dyn Fn()| {
            let mut times = [(); 15].map(|()| {
                let start = std::time::Instant::now();
                work();
                start.elapsed()
            });
            times.sort_unstable();
            times[7]
        };
        let all = median(&|| drop(std::hint::black_box(draw(&new, size, Flips::default(), None))));
        let area = changed(&old, &new, size, Flips::default());
        let part = median(&|| {
            let area = changed(&old, &new, size, Flips::default());
            drop(std::hint::black_box(draw_area(&new, size, Flips::default(), None, area)));
        });
        println!("all of it {all:.1?}, only {area:?} {part:.1?}");
    }

    #[test]
    fn shapes_are_where_they_should_be() {
        let weights = draw(&[linear()], SIZE, Flips::default(), None);
        assert_eq!([at(&weights, 10, 30), at(&weights, 80, 5)], [255, 0]);
        assert!(at(&weights, 45, 30).abs_diff(126) < 6);

        let weights = draw(&[circle(0.5)], SIZE, Flips::default(), None);
        assert_eq!([at(&weights, 45, 30), at(&weights, 2, 2), at(&weights, 64, 30)], [255, 0, 0]);
        assert!(at(&weights, 45, 30 + 13).abs_diff(at(&weights, 45 + 13, 30)) < 6);

        let stroke = Stroke {
            radius: 0.1,
            feather: 0.0,
            flow: 50.0,
            erase: false,
            dabs: Arc::new(vec![[0.5, 0.5], [0.52, 0.5]]),
        };
        let erase = Stroke { erase: true, flow: 100.0, dabs: Arc::new(vec![[0.4, 0.5]]), ..stroke.clone() };
        let weights = draw(&[part(Shape::Brush(vec![stroke, erase]))], SIZE, Flips::default(), None);
        assert!(at(&weights, 47, 30).abs_diff(191) < 3, "two dabs of a half each");
        assert_eq!([at(&weights, 38, 30), at(&weights, 60, 30), at(&weights, 47, 45)], [0; 3]);

        let picture = Picture {
            name: "Sky".into(),
            place: [0.5, 0.0, 1.0, 0.5],
            pixels: Arc::new(Pixels::new([2, 2], &[0, 255, 255, 255]).unwrap()),
        };
        let weights = draw(&[part(Shape::Picture(picture))], SIZE, Flips::default(), None);
        assert!(at(&weights, 78, 7) > 250 && at(&weights, 57, 7) < 20 && at(&weights, 78, 22) > 250);
        assert_eq!([at(&weights, 20, 7), at(&weights, 78, 45)], [0, 0]);
    }

    #[test]
    fn curves_do_the_same_as_for_the_whole_photo() {
        let points = |points: &[[f32; 2]]| Points::new(points.iter().copied());
        let curves = Curves {
            all: points(&[[0.0, 0.05], [0.3, 0.2], [0.7, 0.85], [1.0, 1.0]]),
            green: points(&[[0.0, 0.0], [0.5, 0.6], [1.0, 0.9]]),
            ..Default::default()
        };
        let whole = Edits { curves, ..Default::default() };
        let adjust = Adjust { curves, ..Default::default() };
        let everywhere = part(Shape::Linear { full: [2.0, 0.0], none: [3.0, 0.0] });
        let mask = |amount| Mask { parts: vec![everywhere.clone()], adjust, amount, ..Default::default() };
        let look = |edits: &Edits| Look::new(&ColorParams::PICTURE, edits);
        let (plain, curved) = (look(&Edits::default()), look(&whole));
        let weights = |amount| {
            let masks = Masks::new(vec![mask(amount)]);
            Weights::new(&masks, SIZE, Flips::default(), Default::default)
        };
        let (full, half, none) = (weights(100.0), weights(50.0), weights(0.0));
        for px in [[0.02, 0.1, 0.3, 0.0], [0.5, 0.4, 0.1, 0.0], [0.2, 0.2, 0.2, 0.0]] {
            let (before, wanted) = (plain.to_srgb(px), curved.to_srgb(px));
            let close = |a: [f32; 3], b: [f32; 3]| a.iter().zip(b).all(|(a, b)| (a - b).abs() < 0.004);
            let shown = |weights: &Weights| plain.to_srgb_with(px, &weights.at(3, 3));
            assert!(!close(before, wanted));
            assert!(close(shown(&full), wanted), "{:?} {wanted:?}", shown(&full));
            assert!(shown(&none) == before);
            // Half of it is in between.
            let between = |i: usize| (shown(&half)[i] - before[i]) / (wanted[i] - before[i]);
            assert!((0..3).filter(|i| (wanted[*i] - before[*i]).abs() > 0.03).all(|i| (0.3..0.7).contains(&between(i))));
        }
    }

    #[test]
    fn older_masks_open_and_new_settings_stay_in_range() {
        let old = r#"{"on":true,"amount":100.0,"parts":[],"adjust":{"exposure":1.0}}"#;
        let mut mask: Mask = serde_json::from_str(old).unwrap();
        assert_eq!(mask.adjust, Adjust { exposure: 1.0, ..Default::default() });
        (mask.adjust.hue, mask.adjust.noise) = (900.0, -500.0);
        mask.sanitize();
        assert_eq!((mask.adjust.hue, mask.adjust.noise), (180.0, -100.0));
    }

    #[test]
    fn parts_add_up_and_take_away() {
        let two = |how, inverted| {
            let second = Part { how, inverted, ..circle(0.7) };
            draw(&[circle(0.5), second], SIZE, Flips::default(), None)
        };
        let (left, both, right) = (40, 54, 70);
        let row = |weights: &[u8]| [left, both, right].map(|x| at(weights, x, 30) > 100);
        assert_eq!(row(&two(How::Add, false)), [true, true, true]);
        assert_eq!(row(&two(How::Subtract, false)), [true, false, false]);
        assert_eq!(row(&two(How::Intersect, true)), [true, false, false]);
        assert_eq!(row(&two(How::Intersect, false)), [false, true, false]);
        // What is left when the first one was removed still shows something.
        let alone = draw(&[Part { how: How::Subtract, ..circle(0.5) }], SIZE, Flips::default(), None);
        assert_eq!(at(&alone, 45, 30), 255);
    }

    const HOWS: [How; 3] = [How::Add, How::Subtract, How::Intersect];

    /// Three soft shapes that overlap, put together in all ways.
    fn all_masks() -> Vec<Mask> {
        let ways: Vec<_> = HOWS.into_iter().flat_map(|how| [(how, false), (how, true)]).collect();
        let mut all = Vec::new();
        for inverted in [false, true] {
            for second in &ways {
                for third in &ways {
                    let put = |(how, inverted): (How, bool), part| Part { how, inverted, ..part };
                    let parts = vec![put((How::Add, inverted), linear()), put(*second, circle(0.4)), put(*third, circle(0.6))];
                    all.push(Mask { parts, ..Default::default() });
                }
            }
        }
        all
    }

    fn drawn(mask: &Mask) -> Vec<u8> {
        draw(&mask.parts, SIZE, Flips::default(), None)
    }

    /// The largest difference between what is there and what should be, from 0 to 1.
    fn furthest(weights: &[u8], wanted: impl Fn(usize) -> f32) -> f32 {
        let off = weights.iter().enumerate().map(|(i, v)| (f32::from(*v) / 255.0 - wanted(i)).abs());
        off.fold(0.0, f32::max)
    }

    /// One step of the grid, because each place is rounded up or down.
    const STEP: f32 = 1.01 / 255.0;

    #[test]
    fn an_inverted_mask_is_the_exact_opposite() {
        for mask in all_masks() {
            let before = drawn(&mask);
            let mut other = mask.clone();
            other.invert();
            let off = furthest(&drawn(&other), |i| 1.0 - f32::from(before[i]) / 255.0);
            assert!(off <= STEP, "{off} {}", mask.title());
            assert_eq!(other.parts.len(), 3, "each part can still be changed");
            other.invert();
            let off = furthest(&drawn(&other), |i| f32::from(before[i]) / 255.0);
            assert!(off <= STEP, "{off} {}", mask.title());
        }
        // The usual ones are the same again to the last bit.
        for (how, inverted) in [(How::Add, false), (How::Subtract, false), (How::Intersect, false), (How::Add, true)] {
            let mask = Mask { parts: vec![linear(), Part { how, inverted, ..circle(0.5) }], ..Default::default() };
            let mut twice = mask.clone();
            twice.invert();
            twice.invert();
            assert_eq!(twice, mask);
            assert!(drawn(&twice) == drawn(&mask));
        }
        let mut named = Mask { name: "Face".into(), parts: vec![linear()], ..Default::default() };
        named.invert();
        assert_eq!(named.title(), "Face (inverted)");
        named.invert();
        assert_eq!(named.title(), "Face");
    }

    #[test]
    fn masks_follow_the_laws_of_de_morgan() {
        let all = all_masks();
        let not = |mask: &Mask| {
            let mut mask = mask.clone();
            mask.invert();
            mask
        };
        let with = |a: &Mask, how, b: &Mask| {
            let mut a = a.clone();
            assert!(a.combine(how, b));
            a
        };
        for (a, b) in all.iter().zip(all.iter().rev()).step_by(5) {
            for (one, other) in [
                (not(&with(a, How::Add, b)), with(&not(a), How::Intersect, &not(b))),
                (not(&with(a, How::Intersect, b)), with(&not(a), How::Add, &not(b))),
                (with(a, How::Subtract, b), with(a, How::Intersect, &not(b))),
            ] {
                let other = drawn(&other);
                let off = furthest(&drawn(&one), |i| f32::from(other[i]) / 255.0);
                assert!(off <= STEP, "{off}: {} and {}", a.title(), b.title());
            }
        }
    }

    #[test]
    fn combined_masks_are_exact() {
        let own = Mask { parts: vec![circle(0.3), Part { how: How::Add, ..circle(0.5) }], ..Default::default() };
        let first = drawn(&own);
        for other in all_masks() {
            let second = drawn(&other);
            for how in HOWS {
                let mut both = own.clone();
                assert!(both.combine(how, &other));
                let off = furthest(&drawn(&both), |i| {
                    let (a, b) = (f32::from(first[i]) / 255.0, f32::from(second[i]) / 255.0);
                    match how {
                        How::Add => a + b - a * b,
                        How::Subtract => a * (1.0 - b),
                        How::Intersect => a * b,
                    }
                });
                // The two were rounded as well.
                assert!(off <= 3.0 * STEP, "{off} {how:?} {}", other.title());
            }
        }
        // What was taken away from the other mask isn't taken away from this one.
        let mut other = Mask { parts: vec![circle(0.5), Part { how: How::Subtract, ..circle(0.3) }], ..Default::default() };
        let mut both = Mask { parts: vec![circle(0.3)], ..Default::default() };
        assert!(both.combine(How::Add, &other));
        assert_eq!(at(&drawn(&both), 27, 30), 255);
        assert_eq!(both.title(), "Radial + (Radial − Radial)");
        // Without brackets where these change nothing, so that all can still be changed by hand.
        other.parts[1].how = How::Add;
        for (how, count) in [(How::Add, 3), (How::Subtract, 3), (How::Intersect, 2)] {
            let mut both = Mask { parts: vec![circle(0.3)], ..Default::default() };
            assert!(both.combine(how, &other));
            assert_eq!(both.parts.len(), count, "{how:?}");
        }
        assert!(!own.clone().combine(How::Add, &Mask::default()) && !Mask::default().combine(How::Add, &own));
    }

    #[test]
    fn masks_inside_of_masks_survive_saving_but_do_not_grow_without_end() {
        let start = Mask { parts: vec![linear(), Part { how: How::Subtract, ..circle(0.4) }], ..Default::default() };
        let (mut a, mut b) = (start.clone(), start);
        let mut count = 0;
        while a.combine(How::Add, &b) {
            std::mem::swap(&mut a, &mut b);
            count += 1;
        }
        assert!((3..20).contains(&count), "{count}");
        // One in another, as deep as it goes.
        let mut deep = Mask { parts: vec![linear(), Part { how: How::Subtract, ..circle(0.4) }], ..Default::default() };
        for depth in 0.. {
            let mut next = Mask { parts: vec![circle(0.5)], ..Default::default() };
            if !next.combine(How::Subtract, &deep) {
                assert_eq!(depth, MAX_DEPTH);
                break;
            }
            deep = next;
        }
        let masks = Masks::new(vec![a, b, deep]);
        let edits = Edits { masks, ..Default::default() };
        let text = serde_json::json!({"snapshots": [{"edits": edits}]}).to_string();
        let again: serde_json::Value = serde_json::from_str(&text).unwrap();
        let again: Edits = serde_json::from_value(again["snapshots"][0]["edits"].clone()).unwrap();
        assert_eq!(again.masks.sanitized(), edits.masks);
        assert!(edits.masks.have_groups_or_names());

        // Ranges in a group need the photo, too, and what is damaged is left out.
        let range = part(Shape::Brightness(Brightness { from: 60.0, to: 100.0, soft_below: 20.0, soft_above: 20.0 }));
        let broken = part(Shape::Linear { full: [f32::NAN; 2], none: [0.0; 2] });
        let group = |parts| part(Shape::Group(Group { name: "G".into(), parts: Arc::new(parts) }));
        let parts = vec![linear(), group(vec![range.clone(), broken.clone()]), group(vec![broken])];
        let masks = Masks::new(vec![Mask { parts, ..Default::default() }]);
        assert!(masks.need_guide());
        assert_eq!(masks.sanitized()[0].parts, [linear(), group(vec![range])]);
    }

    #[test]
    fn copies_of_a_picture_share_its_pixels() {
        let pixels = Arc::new(Pixels::new([2, 2], &[0, 255, 255, 255]).unwrap());
        let picture = Picture { name: "Sky".into(), place: [0.0, 0.0, 1.0, 1.0], pixels };
        let found = Some(Found { of: 7, sure: 1.0 });
        let mask = Mask { parts: vec![Part::picture(picture), linear()], found, ..Default::default() };
        let mut group = Mask { parts: vec![circle(0.5)], ..Default::default() };
        let mut other = mask.copied();
        assert!(other.found.is_none());
        other.invert();
        assert!(group.combine(How::Subtract, &other));
        let masks = Masks::new(vec![mask, other, group]);
        let all = |masks: &Masks| -> Vec<Arc<Pixels>> {
            let mut all = Vec::new();
            for mask in masks.iter() {
                for part in &mask.parts {
                    match &part.shape {
                        Shape::Picture(picture) => all.push(picture.pixels.clone()),
                        Shape::Group(group) => {
                            let Shape::Picture(picture) = &group.parts[0].shape else { panic!() };
                            all.push(picture.pixels.clone());
                        }
                        _ => {}
                    }
                }
            }
            all
        };
        let shared = |masks: &Masks| all(masks).windows(2).all(|two| Arc::ptr_eq(&two[0], &two[1]));
        assert!(all(&masks).len() == 3 && shared(&masks));
        let read: Masks = serde_json::from_str(&serde_json::to_string(&masks).unwrap()).unwrap();
        assert!(!shared(&read), "a file has them three times");
        assert!(shared(&read.sanitized()));
    }

    #[test]
    fn layers_lie_like_the_file() {
        let upright = draw(&[linear(), circle(0.8)], SIZE, Flips::default(), None);
        for orientation in 1..=8 {
            let flips = Flips::from_exif(orientation);
            let (w, h) = flips.display_size(SIZE[0], SIZE[1]);
            let stored = draw(&[linear(), circle(0.8)], [w, h], flips, None);
            for (x, y) in [(3, 5), (45, 30), (72, 40), (88, 1)] {
                let [u, v] = [(x as f32 + 0.5) / 90.0, (y as f32 + 0.5) / 60.0];
                let [u, v] = flips.upright_to_stored([u, v]);
                let (u, v) = ((u * w as f32) as usize, (v * h as f32) as usize);
                assert_eq!(stored[v * w as usize + u], at(&upright, x, y), "{orientation}");
            }
        }
    }

    /// From black to white, with a red and a blue square in it.
    fn scene() -> RgbImage {
        RgbImage::from_fn(SIZE[0], SIZE[1], |x, y| match (x, y) {
            (10..20, 10..20) => image::Rgb([180, 40, 40]),
            (60..70, 10..20) => image::Rgb([40, 60, 180]),
            _ => image::Rgb([(x * 255 / 89) as u8; 3]),
        })
    }

    fn around(x: f32, y: f32) -> [f32; 4] {
        [x / 90.0 - 0.01, y / 60.0 - 0.01, x / 90.0 + 0.01, y / 60.0 + 0.01]
    }

    #[test]
    fn ranges_find_brightnesses_and_colors() {
        let guide = Guide::new(scene());
        let show = |shape: Shape| draw(&[part(shape)], SIZE, Flips::default(), Some(&guide));
        let range = |from, to| Brightness { from, to, soft_below: 20.0, soft_above: 20.0 };
        let middle = show(Shape::Brightness(range(45.0, 55.0)));
        // Gray 119 is as bright as 50 of 100.
        assert_eq!([0, 15, 42, 80, 89].map(|x| at(&middle, x, 40)), [0, 0, 255, 0, 0]);
        let row = &middle[40 * 90..41 * 90];
        assert!(row[..42].is_sorted() && row[42..].iter().rev().is_sorted(), "{row:?}");
        let half = at(&middle, 31, 40);
        assert!((80..200).contains(&half), "35 of 100 is in the middle of the soft part: {half}");
        // Ranges up to the end have no edge there.
        let bright = show(Shape::Brightness(range(60.0, 100.0)));
        let dark = show(Shape::Brightness(range(0.0, 30.0)));
        assert_eq!([at(&bright, 89, 40), at(&bright, 5, 40)], [255, 0]);
        assert_eq!([at(&dark, 89, 40), at(&dark, 0, 40)], [0, 255]);
        let hard = Brightness { from: 50.0, to: 60.0, soft_below: 0.0, soft_above: 0.0 };
        let hard = show(Shape::Brightness(hard));
        assert!(hard.contains(&255) && at(&hard, 38, 40) == 0);

        let color = |samples: &[[f32; 4]], range| {
            let weights = show(Shape::Color(ColorRange { samples: samples.to_vec(), range }));
            [(15, 15), (65, 15), (40, 40)].map(|(x, y)| at(&weights, x, y))
        };
        let (red, blue) = (around(15.0, 15.0), around(65.0, 15.0));
        assert_eq!(color(&[red], 50.0), [255, 0, 0]);
        assert_eq!(color(&[red, blue], 50.0), [255, 255, 0]);
        assert_eq!(color(&[], 50.0), [0, 0, 0]);
        assert_eq!(color(&[red], 0.0), [255, 0, 0]);
        // Boxes that lie outside of the photo find what is at its edge.
        assert_eq!(color(&[[-5.0, -5.0, -4.0, 9.0]], 10.0)[0], 0);
        // Without a photo nothing is selected.
        let alone = part(Shape::Brightness(range(0.0, 100.0)));
        assert!(draw(&[alone], SIZE, Flips::default(), None).iter().all(|v| *v == 0));
    }

    #[test]
    fn ranges_lie_like_the_file() {
        let guide = Guide::new(scene());
        let samples = vec![around(15.0, 15.0)];
        let shapes = [
            Shape::Color(ColorRange { samples, range: 40.0 }),
            Shape::Brightness(Brightness { from: 60.0, to: 80.0, soft_below: 9.0, soft_above: 5.0 }),
        ];
        let parts = shapes.map(part);
        let upright = draw(&parts, SIZE, Flips::default(), Some(&guide));
        for orientation in 1..=8 {
            let flips = Flips::from_exif(orientation);
            let (w, h) = flips.display_size(SIZE[0], SIZE[1]);
            let stored = draw(&parts, [w, h], flips, Some(&guide));
            for (x, y) in [(15, 15), (15, 40), (60, 40), (65, 15), (88, 1)] {
                let [u, v] = [(x as f32 + 0.5) / 90.0, (y as f32 + 0.5) / 60.0];
                let [u, v] = flips.upright_to_stored([u, v]);
                let (u, v) = ((u * w as f32) as usize, (v * h as f32) as usize);
                assert_eq!(stored[v * w as usize + u], at(&upright, x, y), "{orientation}");
            }
        }
    }

    #[test]
    fn noise_leaves_no_speckles_and_edges_stay_sharp() {
        let mut seed = 1u32;
        let photo = RgbImage::from_fn(2048, 64, |x, _| {
            let clean = if x < 1024 { 100 } else { 180 };
            image::Rgb([0; 3].map(|_: u8| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                clean + (seed >> 24) as u8 % 17 - 8
            }))
        });
        let guide = Guide::new(photo);
        let spread = |from: usize, to: usize| {
            let row = (from..to).map(|x| f32::from(guide.pixels[30 * 2048 + x][0]));
            let mean = row.clone().sum::<f32>() / (to - from) as f32;
            (mean, (row.map(|v| (v - mean).powi(2)).sum::<f32>() / (to - from) as f32).sqrt())
        };
        let (left, right) = (spread(100, 1020), spread(1028, 2000));
        // The noise has a deviation of about 3 in brightness before.
        assert!(left.1 < 1.5 && right.1 < 1.5, "{left:?} {right:?}");
        assert!(spread(1021, 1024).0 < left.0 + 4.0 && spread(1024, 1027).0 > right.0 - 4.0);
    }

    #[test]
    fn the_photo_is_only_looked_at_while_a_mask_needs_it() {
        let asked = std::cell::Cell::new(0);
        let photo = || {
            asked.set(asked.get() + 1);
            scene()
        };
        let range = Brightness { from: 60.0, to: 100.0, soft_below: 20.0, soft_above: 20.0 };
        let mask = |shape| Mask { parts: vec![part(shape)], ..Default::default() };
        let mut masks = Masks::new(vec![mask(linear().shape)]);
        let mut weights = Weights::new(&masks, SIZE, Flips::default(), photo);
        assert_eq!((asked.get(), weights.guide.is_none()), (0, true));
        masks.edit().push(mask(Shape::Brightness(range)));
        for from in [60.0, 50.0, 40.0] {
            masks.edit()[1].parts[0].shape = Shape::Brightness(Brightness { from, ..range });
            masks.edit()[1].adjust.exposure = from;
            weights.update(&masks, Flips::default(), photo);
        }
        assert_eq!(asked.get(), 1);
        assert_eq!(weights.at(89, 40).strength.exposure, 40.0);
        masks.edit().pop();
        weights.update(&masks, Flips::default(), photo);
        assert!(weights.guide.is_none());
    }

    #[test]
    fn damaged_ranges_are_repaired_or_left_out() {
        let text = r#"[{"parts": [
            {"shape": {"Brightness": {"from": 70, "to": 20, "soft_below": -5, "soft_above": 900}}},
            {"shape": {"Brightness": {"from": 1e9, "to": 20, "soft_below": 5, "soft_above": 9}}},
            {"shape": {"Color": {"samples": [[0,0,1,1],[0,0,1,1],[0,0,1,1],[0,0,1,1],[0,0,1,1],[0,0,1,1]], "range": 400}}},
            {"shape": {"Color": {"samples": [[0,0,1e30,1]], "range": 40}}}
        ]}]"#;
        let masks = serde_json::from_str::<Masks>(text).unwrap().sanitized();
        let [Part { shape: Shape::Brightness(b), .. }, Part { shape: Shape::Color(c), .. }] =
            &masks[0].parts[..]
        else {
            panic!("{masks:?}")
        };
        assert_eq!([b.from, b.to, b.soft_below, b.soft_above], [70.0, 70.0, 0.0, 100.0]);
        assert_eq!((c.samples.len(), c.range), (MAX_SAMPLES, 100.0));
    }

    #[test]
    fn masks_survive_saving() {
        let pixels: Vec<u8> = (0..600).map(|i| (i % 251) as u8).collect();
        let picture = Picture {
            name: "Sky".into(),
            place: [0.0, 0.0, 1.0, 0.5],
            pixels: Arc::new(Pixels::new([30, 20], &pixels).unwrap()),
        };
        assert_eq!(picture.pixels.unpack().unwrap(), pixels);
        let stroke = Stroke {
            radius: 0.1,
            feather: 20.0,
            flow: 50.0,
            erase: true,
            dabs: Arc::new(vec![[0.5, 0.5]]),
        };
        let bright = Brightness { from: 60.0, to: 100.0, soft_below: 20.0, soft_above: 0.0 };
        let red = ColorRange { samples: vec![around(15.0, 15.0)], range: 50.0 };
        let shapes = [
            Shape::Picture(picture),
            Shape::Brush(vec![stroke]),
            Shape::Brightness(bright),
            Shape::Color(red),
        ];
        let parts = shapes.map(part);
        let mask = Mask { parts: parts.into(), ..Default::default() };
        let masks = Masks::new(vec![mask, Mask { on: false, ..Default::default() }]);
        let text = serde_json::to_string(&masks).unwrap();
        let again: Masks = serde_json::from_str(&text).unwrap();
        assert_eq!(again, masks);
        assert_eq!(again.sanitized(), masks);
        assert!(serde_json::from_str::<Pixels>("\"9999999x9999999:AAAA\"").unwrap().unpack().is_none());
        assert!(serde_json::from_str::<Pixels>("\"2x2\"").is_err());
    }
}

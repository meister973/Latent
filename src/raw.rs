//! Turns a raw file into something displayable. This is the only module that reads with `rawler`; [`crate::dng`]
//! writes with it.
//!
//! `rawler` still has `todo!()`/`panic!()` paths for unusual sensors, and raw files are untrusted
//! input, so every call into it goes through [`guarded`]: a bad file must become an error message. So does
//! [`crate::x3f`], which takes its place for Sigma's files.

use std::{
    io::Read,
    panic::{AssertUnwindSafe, catch_unwind},
    path::Path,
};

use anyhow::{Context, Result, anyhow, bail};
use half::f16;
use image::DynamicImage;
use rawler::{
    Orientation, RawImage, RawImageData,
    decoders::{Decoder, RawDecodeParams, RawMetadata, WellKnownIFD},
    imgop::{
        Dim2, Point, Rect,
        develop::{Intermediate, ProcessingStep, RawDevelop},
        sensor::{Demosaic, SensorType, xtrans::markesteijn::XTransMarkesteijnDemosaic},
        xyz::Illuminant,
    },
    pixarray::PixF32,
    rawimage::RawPhotometricInterpretation,
    formats::tiff::Value as TiffValue,
    rawsource::RawSource,
    tags::DngTag,
};
use rayon::prelude::*;

use crate::{
    dng,
    edits::Name,
    facts::{self, Facts},
    held,
    high_efficiency::HighEfficiency,
    lens::{Lenses, Shot},
    lens_maker,
    lightroom::Shape,
    look::{Edits, Look},
    mask::Weights,
    profile,
    regions::Surroundings,
    space::Space,
    versions,
    x3f::{self, X3f},
    xtrans,
};

/// A raw file that has been opened and identified, but not decoded.
pub struct RawFile {
    source: RawSource,
    decoder: Box<dyn Decoder>,
}

/// Opens files that are ordinary pictures whatever their extension says: phones and messengers
/// convert raws to JPEG and sometimes keep the raw name. `None` if it isn't a JPEG or PNG.
pub fn open_picture(path: &Path) -> Option<Result<DynamicImage>> {
    let path = &*versions::file(path);
    use image::{ImageDecoder, ImageFormat, ImageReader};
    let format = magic(path).filter(|format| matches!(format, ImageFormat::Jpeg | ImageFormat::Png))?;
    let mut reader = ImageReader::open(path).ok()?;
    reader.set_format(format);
    Some((|| {
        let mut decoder = reader.into_decoder()?;
        let orientation = decoder.orientation()?;
        let mut img = DynamicImage::from_decoder(decoder)?;
        img.apply_orientation(orientation);
        Ok(img)
    })())
}

/// Size and orientation of the stored photo, without decoding it.
pub fn shape(path: &Path) -> Result<Shape> {
    let path = &*versions::file(path);
    use image::{ImageDecoder, ImageReader};
    if matches!(magic(path), Some(image::ImageFormat::Jpeg | image::ImageFormat::Png)) {
        let mut decoder = ImageReader::open(path)?.with_guessed_format()?.into_decoder()?;
        let (w, h) = decoder.dimensions();
        return Ok(Shape {
            orientation: u16::from(decoder.orientation()?.to_exif()),
            size: [w as f32, h as f32],
            is_raw: false,
        });
    }
    RawFile::open(path)?.shape()
}

/// The XMP block inside of a photo.
pub fn xmp(path: &Path) -> Option<String> {
    let path = &*versions::file(path);
    use image::{ImageDecoder, ImageReader};
    let bytes = if matches!(magic(path)?, image::ImageFormat::Jpeg | image::ImageFormat::Png) {
        let reader = ImageReader::open(path).ok()?.with_guessed_format().ok()?;
        reader.into_decoder().ok()?.xmp_metadata().ok()??
    } else {
        match profile::xmp_in_tiff(std::fs::File::open(path).ok()?) {
            Ok(found) => found?,
            Err(_) => RawFile::open(path).ok()?.xmp()?,
        }
    };
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn magic(path: &Path) -> Option<image::ImageFormat> {
    let mut head = [0u8; 16];
    std::fs::File::open(path).ok()?.read_exact(&mut head).ok()?;
    image::guess_format(&head).ok()
}

/// Demosaiced, cropped, *linear camera-space* pixels plus what is needed to display them.
/// White balance and color stay out of the pixels so they can be changed on the GPU for free.
pub struct RawFrame {
    pub width: u32,
    pub height: u32,
    /// Row-major. Channel 3 is only meaningful for four-color sensors.
    pub pixels: Vec<[f16; 4]>,
    pub color: ColorParams,
    pub orientation: Flips,
    pub camera: String,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ColorParams {
    /// Per-channel gains, scaled so the smallest is 1: a clipped photosite then clips to white
    /// in every channel instead of turning magenta.
    pub wb: [f32; 4],
    /// Rows map white-balanced camera channels to linear sRGB.
    pub cam_to_srgb: [[f32; 4]; 3],
    /// What the camera sees of a color in XYZ, by candlelight and in daylight.
    pub from_xyz: Option<[[[f32; 3]; 3]; 2]>,
    /// Straight from a sensor, so it needs the default tone curve.
    pub scene_linear: bool,
    /// Maker and model, to find profiles for it.
    pub camera: Name,
    /// The exposure in stops that the file asks for, on top of what the sensor saw.
    pub baseline: Option<f32>,
    /// How many stops brighter than usual the photo has to be shown, because it goes on so much further than
    /// one from a sensor. For those that [`crate::merge`] made.
    pub headroom: f32,
}

/// Orientation as "flip the stored image, then transpose".
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Flips {
    pub transpose: bool,
    pub horizontal: bool,
    pub vertical: bool,
}

impl From<Orientation> for Flips {
    fn from(o: Orientation) -> Self {
        let (transpose, horizontal, vertical) = o.to_flips();
        Self {
            transpose,
            horizontal,
            vertical,
        }
    }
}

impl Flips {
    /// Displayed size of an image stored as `w` x `h`.
    pub fn display_size(self, w: u32, h: u32) -> (u32, u32) {
        if self.transpose { (h, w) } else { (w, h) }
    }

    /// From units of the upright image to units of the stored one.
    pub fn upright_to_stored(self, [x, y]: [f32; 2]) -> [f32; 2] {
        let [x, y] = if self.transpose { [y, x] } else { [x, y] };
        [
            if self.horizontal { 1.0 - x } else { x },
            if self.vertical { 1.0 - y } else { y },
        ]
    }

    /// The other way around.
    pub fn stored_to_upright(self, [x, y]: [f32; 2]) -> [f32; 2] {
        let x = if self.horizontal { 1.0 - x } else { x };
        let y = if self.vertical { 1.0 - y } else { y };
        if self.transpose { [y, x] } else { [x, y] }
    }

    pub fn is_mirrored(self) -> bool {
        self.transpose ^ self.horizontal ^ self.vertical
    }

    /// From an EXIF orientation, 1 to 8.
    pub fn from_exif(orientation: u16) -> Self {
        Orientation::from_u16(orientation).into()
    }

    fn apply(self, mut img: DynamicImage) -> DynamicImage {
        if self.horizontal {
            img = img.fliph();
        }
        if self.vertical {
            img = img.flipv();
        }
        // The image crate has no transpose; it equals a mirrored quarter turn.
        if self.transpose {
            img.rotate90().fliph()
        } else {
            img
        }
    }
}

impl RawFile {
    pub fn open(path: &Path) -> Result<Self> {
        let path = &*versions::file(path);
        let source =
            RawSource::new(path).with_context(|| format!("Can't read {}", path.display()))?;
        let own = |x3f| Box::new(x3f) as Box<dyn Decoder>;
        let is_x3f = x3f::is_x3f(source.buf());
        let decoder = guarded(|| if is_x3f { X3f::new(&source).map(own) } else { rawler::get_decoder(&source) })
            .context("Not a raw file Latent understands")?;
        Ok(Self { source, decoder })
    }

    /// The JPEG the camera embedded, upright. `None` if the format has none we can reach.
    pub fn preview(&self) -> Option<DynamicImage> {
        let (image, flips) = self.stored_preview()?;
        Some(flips.apply(image))
    }

    /// The same as it is in the file, and how to turn it. The graphics card does that for free.
    pub fn stored_preview(&self) -> Option<(DynamicImage, Flips)> {
        let params = RawDecodeParams::default();
        let image = guarded(|| self.decoder.preview_image(&self.source, &params))
            .ok()
            .flatten()
            .or_else(|| {
                guarded(|| self.decoder.thumbnail_image(&self.source, &params))
                    .ok()
                    .flatten()
            })?;
        Some((image, self.flips()))
    }

    /// How to turn what is in the file.
    pub fn flips(&self) -> Flips {
        self.orientation().unwrap_or(Orientation::Normal).into()
    }

    /// Which way the camera was held, if the file says so.
    fn orientation(&self) -> Option<Orientation> {
        if let Some(own) = held::read(self.source.buf()).orientation {
            return Some(Orientation::from_u16(own));
        }
        let params = RawDecodeParams::default();
        let metadata = guarded(|| self.decoder.raw_metadata(&self.source, &params)).ok()?;
        metadata.exif.orientation.map(Orientation::from_u16)
    }

    fn shape(&self) -> Result<Shape> {
        if let Some((shape, _)) = self.dng_head() {
            return Ok(shape);
        }
        let raw = self.image(true)?;
        let all = Rect::new(Point::new(0, 0), Dim2::new(raw.width, raw.height));
        let area = raw.crop_area.or(raw.active_area).unwrap_or(all);
        Ok(Shape {
            orientation: raw.orientation.to_u16(),
            size: [area.d.w as f32, area.d.h as f32],
            is_raw: true,
        })
    }

    fn xmp(&self) -> Option<Vec<u8>> {
        let params = RawDecodeParams::default();
        guarded(|| self.decoder.xpacket(&self.source, &params)).ok()?
    }

    /// Camera, lens, date and so on as an EXIF block for a JPEG that is already upright.
    pub fn exif(&self) -> Option<Vec<u8>> {
        use rawler::{
            formats::tiff::writer::{DirectoryWriter, TiffWriter},
            tags::ExifTag,
        };
        const SRGB: u16 = 1;
        guarded(|| {
            let params = RawDecodeParams::default();
            let mut metadata = to_write(self.decoder.raw_metadata(&self.source, &params)?);
            metadata.exif.orientation = Some(1);
            metadata.exif.color_space = Some(SRGB);

            let mut block = std::io::Cursor::new(Vec::new());
            let mut tiff = TiffWriter::new(&mut block)?;
            let (mut root, mut exif) = (DirectoryWriter::new(), DirectoryWriter::new());
            RawMetadata::write_exif_tags(&metadata, &mut tiff, &mut root, &mut exif)?;
            root.add_tag(ExifTag::Make, metadata.make.as_str());
            root.add_tag(ExifTag::Model, metadata.model.as_str());
            root.add_tag(ExifTag::Software, "Latent");
            let exif = exif.build(&mut tiff)?;
            root.add_tag(ExifTag::ExifOffset, exif);
            tiff.build(root)?;
            Ok(block.into_inner())
        })
        .ok()
    }

    /// About the photo as it is in this file, to write it into another.
    pub(crate) fn metadata(&self) -> Result<RawMetadata> {
        let params = RawDecodeParams::default();
        let mut metadata = to_write(guarded(|| self.decoder.raw_metadata(&self.source, &params))?);
        metadata.exif.orientation = Some(self.orientation().unwrap_or(Orientation::Normal).to_u16());
        Ok(metadata)
    }

    /// For files where [`crate::facts`] doesn't know the place.
    pub(crate) fn facts(&self) -> Facts {
        let params = RawDecodeParams::default();
        let Ok(metadata) = guarded(|| self.decoder.raw_metadata(&self.source, &params)) else {
            return Facts::default();
        };
        let exif = &metadata.exif;
        let taken = exif.date_time_original.as_ref().or(exif.create_date.as_ref()).or(exif.modify_date.as_ref());
        let lens = exif.lens_model.clone().or_else(|| metadata.lens.as_ref().map(|lens| lens.lens_name.clone()));
        Facts {
            taken: taken.and_then(|taken| facts::seconds(taken)).or_else(|| held::read(self.source.buf()).taken),
            camera: facts::camera(&metadata.make, &metadata.model),
            lens: lens.unwrap_or_default(),
        }
    }

    /// What is known about the lens and how it was used.
    pub fn lenses(&self) -> Lenses {
        const EXIF: u16 = 34665;
        const FOCAL_35: u16 = 41989;
        let params = RawDecodeParams::default();
        let Ok(metadata) = guarded(|| self.decoder.raw_metadata(&self.source, &params)) else {
            return Lenses::default();
        };
        let exif = &metadata.exif;
        let number = |v: Option<rawler::formats::tiff::Rational>| {
            v.map(|v| v.n as f32 / v.d as f32).filter(|v| v.is_finite()).unwrap_or(0.0)
        };
        let known = metadata.lens.as_ref().map(|lens| lens.lens_name.clone());
        let file = self.source.buf();
        let focal_35 = || {
            let root = profile::Tags::of_file(x3f::exif(file).unwrap_or(file))?;
            root.at(*root.integers(EXIF)?.first()?)?.integers(FOCAL_35)?.first().copied()
        };
        let mut lens: Vec<String> = exif.lens_model.iter().cloned().chain(known).collect();
        lens.dedup();
        let shot = Shot {
            make: metadata.make.clone(),
            model: metadata.model.clone(),
            lens,
            range: exif.lens_spec.map(|range| range.map(|v| number(Some(v)))),
            focal: number(exif.focal_length),
            focal_35: focal_35().unwrap_or(0) as f32,
            aperture: number(exif.fnumber),
            distance: number(exif.subject_distance),
            shutter: number(exif.exposure_time),
            // The old field ends at 65535, which then stands for more.
            iso: match exif.iso_speed_ratings {
                Some(iso) if (1..u16::MAX).contains(&iso) => iso.into(),
                _ => exif.recommended_exposure_index.or(exif.iso_speed).unwrap_or(0),
            },
        };
        Lenses::new(shot, lens_maker::read(file))
    }

    /// Decompress the sensor data. Split from [`Negative`] so the two can be timed separately.
    pub fn decode(&self) -> Result<RawImage> {
        self.image(false)
    }

    /// The colors of the photo, without decoding it.
    pub fn color(&self) -> Result<ColorParams> {
        match self.dng_head() {
            Some((_, color)) => Ok(color),
            None => Ok(ColorParams::from_raw(&self.image(true)?)),
        }
    }

    /// `rawler` decodes all of a DNG file even for `image(true)`, so this reads the tags.
    fn dng_head(&self) -> Option<(Shape, ColorParams)> {
        let ifd = |place| guarded(|| self.decoder.ifd(place)).ok()?;
        let (root, raw) = (ifd(WellKnownIFD::Root)?, ifd(WellKnownIFD::Raw)?);
        root.get_entry(DngTag::DNGVersion)?;
        let list = |tag: DngTag| {
            let value = &root.get_entry(tag)?.value;
            Some((0..value.count()).map(|i| value.force_f32(i)).collect::<Vec<_>>())
        };
        let size = &raw.get_entry(DngTag::DefaultCropSize)?.value;
        let params = RawDecodeParams::default();
        let metadata = guarded(|| self.decoder.raw_metadata(&self.source, &params)).ok()?;
        let shape = Shape {
            orientation: metadata.exif.orientation.unwrap_or(1),
            size: [size.force_f32(0), size.force_f32(1)],
            is_raw: true,
        };
        // The second is usually daylight, but not always.
        const CANDLES: f32 = 17.0;
        let first = list(DngTag::ColorMatrix1)?;
        let second = list(DngTag::ColorMatrix2).unwrap_or_else(|| first.clone());
        let is_candles = |tag| list(tag).is_some_and(|kind| kind.first() == Some(&CANDLES));
        let (candles, daylight) = if is_candles(DngTag::CalibrationIlluminant2) {
            (second, first)
        } else {
            (first, second)
        };
        let neutral = list(DngTag::AsShotNeutral).filter(|neutral| neutral.len() == 3)?;
        let color = ColorParams::from_parts(
            [1.0 / neutral[0], 1.0 / neutral[1], 1.0 / neutral[2], f32::NAN],
            &daylight,
            Some(&candles),
            root.get_entry(DngTag::AnalogBalance).map(|entry| &entry.value),
            Name::new(&format!("{} {}", metadata.make, metadata.model)),
            root.get_entry(DngTag::BaselineExposure).map(|entry| &entry.value),
        )
        .with_private(root.get_entry(DngTag::DNGPrivateData).map(|entry| &entry.value));
        (size.count() == 2).then_some((shape, color))
    }

    /// `empty` leaves out the pixels, which is much faster.
    fn image(&self, empty: bool) -> Result<RawImage> {
        let params = RawDecodeParams::default();
        let mut raw = match HighEfficiency::find(self.source.buf()) {
            Some(found) => high_efficiency(&found, empty),
            None => guarded(|| self.decoder.raw_image(&self.source, &params, empty)),
        }
        .context("Can't decode this raw file")?;
        // Most decoders leave this at "normal" and only report it in the metadata.
        if let Some(orientation) = self.orientation() {
            raw.orientation = orientation;
        }
        // These are left in the file, too.
        for (place, tag) in [
            (WellKnownIFD::Root, DngTag::BaselineExposure),
            (WellKnownIFD::Root, DngTag::AnalogBalance),
            (WellKnownIFD::Root, DngTag::DNGPrivateData),
            (WellKnownIFD::Raw, DngTag::OpcodeList2),
        ] {
            let value = guarded(|| {
                let ifd = self.decoder.ifd(place)?;
                Ok(ifd.and_then(|ifd| Some(ifd.get_entry(tag)?.value.clone())))
            });
            if let Ok(Some(value)) = value {
                raw.dng_tags.entry(tag as u16).or_insert(value);
            }
        }
        Ok(raw)
    }
}

/// `rawler` knows everything about these files except how to decode the sensor data.
fn high_efficiency(found: &HighEfficiency, empty: bool) -> Result<RawImage> {
    let head = RawSource::new_from_shared_vec(found.head().into());
    let mut raw = guarded(|| rawler::get_decoder(&head)?.raw_image(&head, &RawDecodeParams::default(), true))?;
    if !empty {
        raw.data = RawImageData::Integer(found.decode(raw.width, raw.height)?);
    }
    Ok(raw)
}

fn to_write(mut metadata: RawMetadata) -> RawMetadata {
    // The writer panics on empty values. Also drop what belongs to the camera, not the photo.
    metadata.exif.user_comment = None;
    if let Some(lens) = &metadata.lens {
        metadata.exif.lens_model.get_or_insert(lens.lens_name.clone());
    }
    metadata
}

/// Rows that are developed at a time. More is slightly faster but takes more memory.
pub(crate) const BAND_ROWS: usize = 256;
/// Extra rows around a band, so that demosaicing sees the same neighbors as in the whole photo.
const BORDER_ROWS: usize = 24;
/// 1 or 3. Three take twice as long for a difference that is hard to find.
const XTRANS_PASSES: usize = 1;
/// Bayer patterns repeat every 2 rows and X-Trans every 6. Bands have to start on a repeat.
const PATTERN_ROWS: usize = 12;

/// A decoded raw file, about to be demosaiced and cropped.
///
/// A demosaiced photo is several times as big as the sensor data, so it is made in bands that can
/// go straight to the graphics card. The whole of it never has to be in memory.
pub struct Negative {
    pub width: u32,
    pub height: u32,
    pub color: ColorParams,
    pub orientation: Flips,
    pub camera: String,
    raw: RawImage,
    /// The part of the sensor that `width` x `height` is.
    crop: Rect,
    levels: Levels,
    /// Early Fujifilm sensors are mounted at 45 degrees, which can't be undone in bands.
    whole: Option<Intermediate>,
}

/// Maps sensor values to 0..=1 between black and white level.
///
/// Replaces rawler's `Rescale` step, which clips everything below black to zero. Sensor noise is
/// symmetric around black, so clipping it brightens deep shadows, and white balance then turns
/// that into a purple cast. Negative values are kept; the display clamps them at the very end.
struct Levels {
    black: [f32; 4],
    gain: [f32; 4],
    /// Polynomials for each channel, the constant first. Empty ones do nothing.
    curves: [Vec<f32>; 4],
}

impl Levels {
    fn new(raw: &RawImage) -> Self {
        // Reduced-size Canon raws (sRAW/mRAW) are RGB with black already removed during decoding,
        // but rawler still reports the sensor's black level for them.
        let black_removed = raw.cpp == 3 && !is_cfa(raw) && raw.clean_make == "Canon";
        let (black, white) = if is_cfa(raw) {
            (
                raw.blacklevel.as_bayer_array(),
                raw.whitelevel.as_bayer_array(),
            )
        } else {
            let (b, w) = (raw.blacklevel.as_vec(), raw.whitelevel.as_vec());
            let at = |v: &[f32], i: usize, or: f32| v.get(i).or(v.first()).copied().unwrap_or(or);
            (
                std::array::from_fn(|i| if black_removed { 0.0 } else { at(&b, i, 0.0) }),
                std::array::from_fn(|i| at(&w, i, 65535.0)),
            )
        };
        Self {
            black,
            gain: std::array::from_fn(|i| 1.0 / (white[i] - black[i]).max(1e-6)),
            curves: match raw.dng_tags.get(&(DngTag::OpcodeList2 as u16)) {
                Some(TiffValue::Undefined(list) | TiffValue::Byte(list)) if !is_cfa(raw) => {
                    curves(list).unwrap_or_default()
                }
                _ => Default::default(),
            },
        }
    }

    /// One value of a sensor with a color pattern.
    fn at(&self, raw: &RawImage, x: usize, y: usize) -> f32 {
        let (i, c) = (y * raw.width + x, y % 2 * 2 + x % 2);
        let v = match &raw.data {
            RawImageData::Integer(data) => f32::from(data[i]),
            RawImageData::Float(data) => data[i],
        };
        (v - self.black[c]) * self.gain[c]
    }

    /// Rows `from..to` of the sensor. `from` has to be even.
    fn apply(&self, raw: &RawImage, from: usize, to: usize) -> Vec<f32> {
        let row_len = raw.width * raw.cpp;
        let range = from * row_len..to * row_len;
        let is_cfa = is_cfa(raw);
        let level = |i: usize, v: f32| {
            let (y, x) = (i / row_len, i % row_len);
            let c = if is_cfa {
                (y % 2) * 2 + x % 2
            } else {
                x % raw.cpp
            };
            let v = (v - self.black[c]) * self.gain[c];
            if self.curves[c].is_empty() {
                return v;
            }
            self.curves[c].iter().rev().fold(0.0, |sum, factor| sum * v + factor)
        };
        match &raw.data {
            RawImageData::Integer(data) => data[range]
                .par_iter()
                .enumerate()
                .map(|(i, v)| level(i, f32::from(*v)))
                .collect(),
            RawImageData::Float(data) => data[range]
                .par_iter()
                .enumerate()
                .map(|(i, v)| level(i, *v))
                .collect(),
        }
    }
}

/// What a DNG file wants done to linear values, as far as it is a curve for the whole photo. Lossy
/// DNG files need it: they store something like the square root of the light.
fn curves(list: &[u8]) -> Option<[Vec<f32>; 4]> {
    const MAP_POLYNOMIAL: usize = 8;
    let number = |at: usize| {
        let bytes = list.get(at..at.checked_add(4)?)?;
        Some(u32::from_be_bytes(bytes.try_into().ok()?) as usize)
    };
    let mut curves: [Vec<f32>; 4] = Default::default();
    let mut at = 4;
    for _ in 0..number(0)? {
        let (kind, size) = (number(at)?, number(at + 12)?);
        // Top, left, bottom, right, first channel, channels, row and column steps, degree.
        let [plane, planes, row_step, column_step, degree] =
            [4, 5, 6, 7, 8].map(|i| number(at + 16 + i * 4));
        if kind == MAP_POLYNOMIAL && (row_step?, column_step?) == (1, 1) && degree? <= 8 {
            let factor = |i: usize| {
                let from = at + 16 + 36 + i * 8;
                let bytes = list.get(from..from + 8)?;
                Some(f64::from_be_bytes(bytes.try_into().ok()?) as f32)
            };
            let factors: Vec<f32> = (0..=degree?).map(factor).collect::<Option<_>>()?;
            let range = plane?.min(4)..plane?.saturating_add(planes?).min(4);
            curves[range].iter_mut().for_each(|curve| curve.clone_from(&factors));
        }
        at = at.checked_add(size)?.checked_add(16)?;
    }
    Some(curves)
}

fn is_cfa(raw: &RawImage) -> bool {
    matches!(raw.photometric, RawPhotometricInterpretation::Cfa(_))
}

fn is_xtrans(raw: &RawImage) -> bool {
    matches!(&raw.photometric, RawPhotometricInterpretation::Cfa(config)
        if config.sensor == SensorType::Xtrans && config.cfa.is_rgb())
}

impl Negative {
    pub fn new(mut raw: RawImage) -> Result<Self> {
        if !(1..=4).contains(&raw.cpp) {
            bail!("Unexpected layout: {} values per pixel", raw.cpp);
        }
        let values = match &raw.data {
            RawImageData::Integer(data) => data.len(),
            RawImageData::Float(data) => data.len(),
        };
        if values < raw.width * raw.height * raw.cpp || values == 0 {
            bail!("The file contains an incomplete image");
        }
        let levels = Levels::new(&raw);
        let all = Rect::new(Point::new(0, 0), Dim2::new(raw.width, raw.height));
        let mut whole = None;
        let crop = if raw.fuji_rotation_width.is_some() {
            raw.data = RawImageData::Float(levels.apply(&raw, 0, raw.height));
            let steps = [
                ProcessingStep::Demosaic,
                ProcessingStep::FujiRotate,
                ProcessingStep::CropDefault,
            ];
            let turned = demosaic(&steps, &raw)?;
            let size = turned.dim();
            whole = Some(turned);
            Rect::new(Point::new(0, 0), size)
        } else {
            let area = raw.active_area.map_or(all, |area| overlap(area, all));
            overlap(raw.crop_area.unwrap_or(area), area)
        };
        if crop.d.w == 0 || crop.d.h == 0 {
            bail!("The file contains an empty image");
        }
        let color = if raw.cpp == 1 && !is_cfa(&raw) {
            ColorParams {
                scene_linear: true,
                ..ColorParams::PICTURE
            }
        } else {
            ColorParams::from_raw(&raw)
        };
        Ok(Self {
            width: crop.d.w as u32,
            height: crop.d.h as u32,
            color,
            orientation: raw.orientation.into(),
            camera: format!("{} {}", raw.clean_make, raw.clean_model),
            raw,
            crop,
            levels,
            whole,
        })
    }

    /// Demosaic from top to bottom. `each` gets the number of the first row and the pixels of one
    /// or more whole rows. The fourth channel is only meaningful for four-color sensors.
    pub fn develop(&self, each: impl FnMut(u32, &[[f16; 4]]) -> Result<()>) -> Result<()> {
        self.develop_in(BAND_ROWS, each)
    }

    fn develop_in(
        &self,
        band_rows: usize,
        mut each: impl FnMut(u32, &[[f16; 4]]) -> Result<()>,
    ) -> Result<()> {
        let raw = &self.raw;
        let area = raw.active_area.unwrap_or(Rect::new(
            Point::new(0, 0),
            Dim2::new(raw.width, raw.height),
        ));
        let area_end = (area.p.y + area.d.h).min(raw.height);
        // Everything about the sensor except its data, which each band has its own piece of.
        let mut band = RawImage {
            data: RawImageData::Integer(Vec::new()),
            dng_tags: Default::default(),
            crop_area: None,
            ..self.without_data()
        };
        for top in (0..self.crop.d.h).step_by(band_rows) {
            let rows = band_rows.min(self.crop.d.h - top);
            if let Some(whole) = &self.whole {
                each(top as u32, &pick(whole, 0, top, self.crop.d.w, rows)?)?;
                continue;
            }
            let first = self.crop.p.y + top;
            // What to look at, and from where to cut it so that the color pattern lines up.
            let from = first.saturating_sub(BORDER_ROWS).max(area.p.y);
            let to = (first + rows + BORDER_ROWS).min(area_end);
            let start = from / PATTERN_ROWS * PATTERN_ROWS;
            band.height = to - start;
            band.data = RawImageData::Float(self.levels.apply(raw, start, to));
            band.active_area = Some(Rect::new(
                Point::new(area.p.x, from - start),
                Dim2::new(area.d.w, to - from),
            ));
            let steps = [ProcessingStep::Demosaic, ProcessingStep::CropActiveArea];
            let developed = if is_xtrans(raw) {
                demosaic_xtrans(&mut band)?
            } else {
                demosaic(&steps, &band)?
            };
            // Only demosaicing cuts out the active area; other data comes back as it was.
            let origin = if is_cfa(raw) {
                (area.p.x, from)
            } else {
                (0, start)
            };
            let (x, y) = (self.crop.p.x - origin.0, first - origin.1);
            each(top as u32, &pick(&developed, x, y, self.crop.d.w, rows)?)?;
        }
        Ok(())
    }

    /// Whether [`Negative::develop`] makes ordinary red, green and blue, or gray.
    pub fn is_rgb(&self) -> bool {
        match &self.raw.photometric {
            RawPhotometricInterpretation::Cfa(config) => self.raw.cpp == 1 && config.cfa.is_rgb(),
            _ => matches!(self.raw.cpp, 1 | 3),
        }
    }

    /// A Bayer or X-Trans photo for tests: `size` values, of which those from `area[0]` to before `area[1]` see
    /// light, and the photo is from `crop[0]` to before `crop[1]`. Black is 100 and white 16100.
    #[cfg(test)]
    pub fn from_bayer(pattern: &str, size: [usize; 2], area: [[usize; 2]; 2], crop: [[usize; 2]; 2], data: Vec<u16>) -> Self {
        use rawler::{
            CFA,
            cfa::PlaneColor,
            rawimage::{BlackLevel, CFAConfig, WhiteLevel},
        };
        let rect = |[from, to]: [[usize; 2]; 2]| {
            Rect::new(Point::new(from[0], from[1]), Dim2::new(to[0] - from[0], to[1] - from[1]))
        };
        let mut raw = RawImage::new_with_data(
            rawler::decoders::Camera::new(),
            RawImageData::Integer(data),
            size[0],
            size[1],
            1,
            [2.0, 1.0, 1.5, f32::NAN],
            RawPhotometricInterpretation::Cfa(CFAConfig::new(&CFA::new(pattern), &PlaneColor::new("RGB"))),
            Some(BlackLevel::new(&[100u16; 4], 2, 2, 1)),
            Some(WhiteLevel::new(vec![16100])),
            false,
        );
        raw.active_area = Some(rect(area));
        raw.crop_area = Some(rect(crop));
        Self::new(raw).unwrap()
    }

    /// A photo that is demosaiced already, for tests.
    #[cfg(test)]
    pub fn from_rgb(width: usize, height: usize, data: Vec<f32>) -> Self {
        use rawler::rawimage::{BlackLevel, WhiteLevel};
        Self::new(RawImage::new_with_data(
            rawler::decoders::Camera::new(),
            RawImageData::Float(data),
            width * 3,
            height,
            3,
            [2.0, 1.0, 1.0 / 0.6, f32::NAN],
            RawPhotometricInterpretation::LinearRaw,
            Some(BlackLevel::zero(1, 1, 3)),
            Some(WhiteLevel::new([1; 3])),
            false,
        ))
        .unwrap()
    }

    /// The sensor data as it is in the file, if it is an upright Bayer or X-Trans pattern of red, green
    /// and blue.
    pub(crate) fn sensor(&self) -> Option<Sensor<'_>> {
        let raw = &self.raw;
        let is_xtrans = is_xtrans(raw) && raw.cpp == 1 && self.whole.is_none();
        if !is_xtrans {
            self.mosaic()?;
        }
        let (RawPhotometricInterpretation::Cfa(config), RawImageData::Integer(data)) = (&raw.photometric, &raw.data) else {
            return None;
        };
        let area = raw.active_area.map_or(self.crop, |area| {
            overlap(area, Rect::new(Point::new(0, 0), Dim2::new(raw.width, raw.height)))
        });
        // Then `develop` can say what is wrong.
        if overlap(self.crop, area) != self.crop {
            return None;
        }
        let xtrans = if is_xtrans {
            Some(xtrans::shift([area.d.w, area.d.h], |x, y| config.cfa.color_at(y, x))?)
        } else {
            None
        };
        Some(Sensor {
            data,
            stride: raw.width,
            first: [area.p.x, area.p.y],
            last: [area.p.x + area.d.w - 1, area.p.y + area.d.h - 1],
            crop: [self.crop.p.x, self.crop.p.y],
            black: self.levels.black,
            gain: self.levels.gain,
            colors: [0, 1, 2, 3].map(|i| config.cfa.color_at(i / 2, i % 2) as u32),
            xtrans,
        })
    }

    /// The sensor data, if it is an upright Bayer pattern of red, green and blue.
    pub fn mosaic(&self) -> Option<Mosaic<'_>> {
        let raw = &self.raw;
        let RawPhotometricInterpretation::Cfa(config) = &raw.photometric else {
            return None;
        };
        let cfa = &config.cfa;
        if raw.cpp != 1 || self.whole.is_some() || (cfa.width, cfa.height) != (2, 2) {
            return None;
        }
        // Blocks start at a red pixel.
        let block = |[x, y]: [usize; 2]| {
            [(0, 0), (1, 0), (0, 1), (1, 1)].map(|(dx, dy)| cfa.color_at(y + dy, x + dx))
        };
        let red = [[0, 0], [1, 0], [0, 1], [1, 1]]
            .into_iter()
            .find(|at| block(*at) == [0, 1, 1, 2])?;
        let (crop, area) = (self.crop, raw.active_area.unwrap_or(self.crop));
        // Then the first block may start one pixel before the photo.
        let offset = [(crop.p.x + red[0]) % 2, (crop.p.y + red[1]) % 2];
        let start = [
            crop.p.x as i64 - offset[0] as i64,
            crop.p.y as i64 - offset[1] as i64,
        ];
        let inside = |start: i64, first: usize, size: usize, all: usize| {
            let end = (first + size).min(all) as i64;
            // Rounds up, also for the -1 of a block that starts before the sensor.
            (
                (first as i64 - start + 1).div_euclid(2),
                (end - start).div_euclid(2),
            )
        };
        let mosaic = Mosaic {
            width: (crop.d.w + offset[0]).div_ceil(2),
            height: (crop.d.h + offset[1]).div_ceil(2),
            offset,
            negative: self,
            start,
            columns: inside(start[0], area.p.x, area.d.w, raw.width),
            rows: inside(start[1], area.p.y, area.d.h, raw.height),
        };
        let some = |(from, to): (i64, i64)| to > from;
        (some(mosaic.columns) && some(mosaic.rows)).then_some(mosaic)
    }

    fn without_data(&self) -> RawImage {
        let raw = &self.raw;
        RawImage {
            camera: raw.camera.clone(),
            make: raw.make.clone(),
            model: raw.model.clone(),
            clean_make: raw.clean_make.clone(),
            clean_model: raw.clean_model.clone(),
            whitelevel: raw.whitelevel.clone(),
            blacklevel: raw.blacklevel.clone(),
            photometric: raw.photometric.clone(),
            blackareas: Vec::new(),
            data: RawImageData::Integer(Vec::new()),
            color_matrix: raw.color_matrix.clone(),
            dng_tags: Default::default(),
            ..*raw
        }
    }

    /// All of it at once, for tests and the probe tool.
    pub fn frame(&self) -> Result<RawFrame> {
        let mut pixels = Vec::with_capacity(self.width as usize * self.height as usize);
        self.develop(|_, rows| {
            pixels.extend_from_slice(rows);
            Ok(())
        })?;
        Ok(RawFrame {
            width: self.width,
            height: self.height,
            pixels,
            color: self.color,
            orientation: self.orientation,
            camera: self.camera.clone(),
        })
    }
}

/// Where [`crate::demosaic`] and [`crate::xtrans`] find everything about a sensor.
pub(crate) struct Sensor<'a> {
    pub data: &'a [u16],
    /// Values per row.
    pub stride: usize,
    /// The part that sees light, both ends included.
    pub first: [usize; 2],
    pub last: [usize; 2],
    /// Where the photo starts.
    pub crop: [usize; 2],
    /// By place in the pattern: `x % 2 + y % 2 * 2`.
    pub black: [f32; 4],
    pub gain: [f32; 4],
    /// Only for Bayer.
    pub colors: [u32; 4],
    /// Only for X-Trans: where in the pattern the sensor starts.
    pub xtrans: Option<[usize; 2]>,
}

/// Sensor data in blocks of 2x2 pixels that start with red.
pub struct Mosaic<'a> {
    /// In blocks, to cover the whole photo.
    pub width: usize,
    pub height: usize,
    /// Where in the first block the photo starts, in pixels.
    pub offset: [usize; 2],
    negative: &'a Negative,
    /// Where on the sensor the first block starts.
    start: [i64; 2],
    /// Blocks that are completely on the sensor.
    columns: (i64, i64),
    rows: (i64, i64),
}

impl Mosaic<'_> {
    /// Red, green, green and blue of one block, with 0 for black and 1 for white. Around the
    /// sensor, its data continues mirrored.
    pub fn block(&self, x: i64, y: i64) -> [f32; 4] {
        let mirrored = |v: i64, (from, to): (i64, i64)| {
            let size = to - from;
            let v = (v - from).rem_euclid((size * 2 - 2).max(1));
            from + if v < size { v } else { size * 2 - 2 - v }
        };
        let x = (self.start[0] + mirrored(x, self.columns) * 2) as usize;
        let y = (self.start[1] + mirrored(y, self.rows) * 2) as usize;
        let Negative { levels, raw, .. } = self.negative;
        [(0, 0), (1, 0), (0, 1), (1, 1)].map(|(dx, dy)| levels.at(raw, x + dx, y + dy))
    }
}

fn overlap(a: Rect, b: Rect) -> Rect {
    let (x, y) = (a.p.x.max(b.p.x), a.p.y.max(b.p.y));
    let right = (a.p.x + a.d.w).min(b.p.x + b.d.w);
    let bottom = (a.p.y + a.d.h).min(b.p.y + b.d.h);
    let size = Dim2::new(right.saturating_sub(x), bottom.saturating_sub(y));
    Rect::new(Point::new(x, y), size)
}

fn demosaic(steps: &[ProcessingStep], raw: &RawImage) -> Result<Intermediate> {
    guarded(|| RawDevelop::new_with(steps).develop_intermediate(raw))
        .context("Can't demosaic this sensor type")
}

/// `rawler` has a good method for X-Trans, but its develop step uses the simplest one.
fn demosaic_xtrans(band: &mut RawImage) -> Result<Intermediate> {
    // It clips negative values, see [`Levels`]. It only compares and averages, so it can just as
    // well work on brighter values.
    const PEDESTAL: f32 = 0.05;
    let RawPhotometricInterpretation::Cfa(config) = &band.photometric else {
        bail!("Not an X-Trans sensor");
    };
    let RawImageData::Float(data) = &mut band.data else {
        bail!("Sensor data without levels");
    };
    // It also expects gray to be gray. Without white balance, edges get green fringes.
    let wb = normalize_wb(band.wb_coeffs);
    let mut data = std::mem::take(data);
    let rows = data.par_chunks_mut(band.width).enumerate();
    rows.for_each(|(y, row)| {
        for (x, v) in row.iter_mut().enumerate() {
            *v = *v * wb[config.cfa.color_at(y, x)] + PEDESTAL;
        }
    });
    let sensor = PixF32::new_with(data, band.width, band.height);
    let area = band.active_area.unwrap_or(sensor.rect());
    let method = XTransMarkesteijnDemosaic::new(XTRANS_PASSES);
    let mut rgb = guarded(|| Ok(method.demosaic(&sensor, &config.cfa, &config.colors, area)))
        .context("Can't demosaic this X-Trans photo")?;
    let pixels = rgb.data.par_iter_mut();
    pixels.for_each(|p| *p = std::array::from_fn(|c| (p[c] - PEDESTAL) / wb[c]));
    Ok(Intermediate::ThreeColor(rgb))
}

/// Cut out a piece and convert it to what the graphics card takes.
fn pick(from: &Intermediate, x: usize, y: usize, w: usize, h: usize) -> Result<Vec<[f16; 4]>> {
    let size = from.dim();
    if x + w > size.w || y + h > size.h {
        bail!("The file describes a larger image than it contains");
    }
    let f = f16::from_f32;
    let at = |i: usize| (y + i / w) * size.w + x + i % w;
    let all = (0..w * h).into_par_iter();
    Ok(match from {
        Intermediate::Monochrome(p) => all
            .map(|i| {
                let v = f(p.data[at(i)]);
                [v, v, v, f16::ZERO]
            })
            .collect(),
        Intermediate::ThreeColor(p) => all
            .map(|i| {
                let [r, g, b] = p.data[at(i)];
                [f(r), f(g), f(b), f16::ZERO]
            })
            .collect(),
        Intermediate::FourColor(p) => all.map(|i| p.data[at(i)].map(f)).collect(),
    })
}

/// [`Negative::frame`] in one step.
pub fn develop(raw: RawImage) -> Result<RawFrame> {
    Negative::new(raw)?.frame()
}

impl ColorParams {
    /// How strong light of 1 in other photos is in this one, for all that depends on it.
    pub fn unit(&self) -> f32 {
        (-self.headroom).exp2()
    }

    /// Finished sRGB pixels, only adjusted by the user.
    pub const PICTURE: Self = Self {
        wb: [1.0; 4],
        cam_to_srgb: [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
        ],
        from_xyz: None,
        scene_linear: false,
        camera: Name::EMPTY,
        baseline: None,
        headroom: 0.0,
    };

    fn from_raw(raw: &RawImage) -> Self {
        let matrix = raw
            .color_matrix_find_first([
                Illuminant::D65,
                Illuminant::Daylight,
                Illuminant::D55,
                Illuminant::D50,
                Illuminant::D75,
                Illuminant::Flash,
                Illuminant::A,
                Illuminant::B,
                Illuminant::C,
            ])
            .map(|(_, m)| m)
            .unwrap_or_default();
        let candles = raw.color_matrix_find_first([Illuminant::A]).map(|(_, matrix)| matrix);
        let tag = |tag: DngTag| raw.dng_tags.get(&(tag as u16));
        Self::from_parts(
            raw.wb_coeffs,
            &matrix,
            candles.as_deref(),
            tag(DngTag::AnalogBalance),
            Name::new(&format!("{} {}", raw.clean_make, raw.clean_model)),
            tag(DngTag::BaselineExposure),
        )
        .with_private(tag(DngTag::DNGPrivateData))
    }

    /// The matrices go from XYZ to the camera. The last two are from DNG files.
    fn from_parts(
        wb: [f32; 4],
        daylight: &[f32],
        candles: Option<&[f32]>,
        gains: Option<&TiffValue>,
        camera: Name,
        baseline: Option<&TiffValue>,
    ) -> Self {
        let baseline = baseline.map(|value| value.force_f32(0)).filter(|stops| stops.is_finite());
        Self {
            wb: normalize_wb(wb),
            cam_to_srgb: camera_to_srgb(daylight).unwrap_or(Self::PICTURE.cam_to_srgb),
            from_xyz: from_xyz(daylight, candles, gains),
            scene_linear: true,
            camera,
            baseline: baseline.map(|stops| stops.clamp(-5.0, 5.0)),
            headroom: 0.0,
        }
    }

    /// With what Latent writes into its own files.
    fn with_private(self, value: Option<&TiffValue>) -> Self {
        let (Some(TiffValue::Byte(bytes)) | Some(TiffValue::Undefined(bytes))) = value else { return self };
        match dng::read_headroom(bytes) {
            Some((headroom, baseline)) => Self { headroom, baseline, ..self },
            None => self,
        }
    }
}

/// For both lights. Some DNG files have gains of their own, like those from iPhones.
fn from_xyz(
    daylight: &[f32],
    candles: Option<&[f32]>,
    gains: Option<&TiffValue>,
) -> Option<[[[f32; 3]; 3]; 2]> {
    let gain = |channel| gains.map_or(1.0, |gains| gains.force_f32(channel));
    let matrix = |m: &[f32]| {
        let rows = m.as_chunks::<3>().0;
        let row = |i: usize| rows[i].map(|v| v * gain(i));
        (m.len() == 9).then(|| std::array::from_fn(row))
    };
    let daylight = matrix(daylight)?;
    Some([candles.and_then(matrix).unwrap_or(daylight), daylight])
}

/// Files may carry no white balance (NaN) or leave the unused fourth channel at zero.
fn normalize_wb(wb: [f32; 4]) -> [f32; 4] {
    let usable = |v: f32| v.is_finite() && v > 0.0;
    if !wb[..3].iter().all(|&v| usable(v)) {
        return [1.0; 4];
    }
    let fourth = if usable(wb[3]) { wb[3] } else { wb[1] };
    let all = [wb[0], wb[1], wb[2], fourth];
    let min = all.into_iter().fold(f32::INFINITY, f32::min);
    all.map(|v| v / min)
}

/// Invert a flat XYZ-to-camera matrix (3 or 4 rows of 3) into camera-to-linear-sRGB.
/// Rows are normalized first so that balanced camera white lands exactly on sRGB white.
fn camera_to_srgb(xyz_to_cam: &[f32]) -> Option<[[f32; 4]; 3]> {
    const SRGB_TO_XYZ: [[f32; 3]; 3] = [
        [0.4124564, 0.3575761, 0.1804375],
        [0.2126729, 0.7151522, 0.0721750],
        [0.0193339, 0.1191920, 0.9503041],
    ];
    if !matches!(xyz_to_cam.len(), 9 | 12) {
        return None;
    }
    let mut m = [[0.0f32; 3]; 4];
    for (row, src) in m.iter_mut().zip(xyz_to_cam.chunks_exact(3)) {
        for (j, v) in row.iter_mut().enumerate() {
            *v = (0..3).map(|k| src[k] * SRGB_TO_XYZ[k][j]).sum();
        }
        let sum: f32 = row.iter().sum();
        if sum.abs() < 1e-6 {
            return None;
        }
        row.iter_mut().for_each(|v| *v /= sum);
    }
    // Pseudo-inverse (MᵀM)⁻¹Mᵀ: the plain inverse for three channels, least squares for four.
    let mut n = [[0.0f32; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            n[i][j] = m.iter().map(|r| r[i] * r[j]).sum();
        }
    }
    let inv = invert(n)?;
    Some(std::array::from_fn(|i| {
        std::array::from_fn(|c| (0..3).map(|k| inv[i][k] * m[c][k]).sum())
    }))
}

pub(crate) fn invert(m: [[f32; 3]; 3]) -> Option<[[f32; 3]; 3]> {
    // Cyclic indices make each 2x2 minor carry the right sign already.
    let minor = |r: usize, c: usize| {
        let (r1, r2, c1, c2) = ((r + 1) % 3, (r + 2) % 3, (c + 1) % 3, (c + 2) % 3);
        m[r1][c1] * m[r2][c2] - m[r1][c2] * m[r2][c1]
    };
    let det: f32 = (0..3).map(|c| m[0][c] * minor(0, c)).sum();
    if !det.is_finite() || det.abs() < 1e-9 {
        return None;
    }
    Some(std::array::from_fn(|i| {
        std::array::from_fn(|j| minor(j, i) / det)
    }))
}

impl RawFrame {
    /// Upright 8-bit rendering on the CPU, for tests and the probe tool. Doesn't crop or sharpen.
    pub fn render(&self, max_edge: u32, edits: &Edits) -> image::RgbImage {
        self.render_in(max_edge, edits, Space::Srgb)
    }

    pub fn render_in(&self, max_edge: u32, edits: &Edits, space: Space) -> image::RgbImage {
        let mut look = Look::new(&self.color, edits);
        let display = space.display();
        if display.is_some() {
            look = look.open();
        }
        let (dw, dh) = self.orientation.display_size(self.width, self.height);
        let step = dw.max(dh).div_ceil(max_edge.max(1)).max(1);
        let size = [(dw / step).max(1), (dh / step).max(1)];
        let unedited = || self.render(max_edge, &Edits::as_recorded());
        let masks = Weights::new(&edits.masks, size, Flips::default(), unedited);
        let pixel = |i: usize| self.pixels[i].map(f16::to_f32);
        let around = look.looks_around().then(|| Surroundings::of([self.width, self.height], pixel, &self.color));
        image::RgbImage::from_fn(size[0], size[1], |ox, oy| {
            let mut sum = [0.0f32; 4];
            let mut count = 0.0;
            for y in (oy * step..(oy + 1) * step).filter(|&y| y < dh) {
                for x in (ox * step..(ox + 1) * step).filter(|&x| x < dw) {
                    let (mut sx, mut sy) = if self.orientation.transpose {
                        (y, x)
                    } else {
                        (x, y)
                    };
                    if self.orientation.horizontal {
                        sx = self.width - 1 - sx;
                    }
                    if self.orientation.vertical {
                        sy = self.height - 1 - sy;
                    }
                    let p = self.pixels[sy as usize * self.width as usize + sx as usize];
                    (0..4).for_each(|i| sum[i] += p[i].to_f32());
                    count += 1.0;
                }
            }
            let middle = [(ox as f32 + 0.5) * step as f32 / dw as f32, (oy as f32 + 0.5) * step as f32 / dh as f32];
            let line = around.as_ref().map(|around| around.at(self.orientation.upright_to_stored(middle)));
            let mut rgb = look.to_srgb_with(sum.map(|v| v / count), &masks.at(ox, oy).with(line));
            if let Some(display) = &display {
                rgb = display.show(rgb);
            }
            image::Rgb(rgb.map(|v| (v * 255.0 + 0.5) as u8))
        })
    }
}

fn guarded<T>(f: impl FnOnce() -> rawler::Result<T>) -> Result<T> {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(result) => result.map_err(|e| anyhow!("{e}")),
        Err(panic) => {
            let why = panic
                .downcast_ref::<String>()
                .map(String::as_str)
                .or_else(|| panic.downcast_ref::<&str>().copied())
                .unwrap_or("unknown reason");
            Err(anyhow!("the decoder gave up: {why}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // XYZ-to-camera matrix in the range real cameras use.
    const CAM: [f32; 9] = [0.75, -0.25, -0.07, -0.40, 1.20, 0.22, -0.05, 0.13, 0.65];

    #[test]
    fn camera_white_is_srgb_white() {
        let color = ColorParams {
            cam_to_srgb: camera_to_srgb(&CAM).unwrap(),
            ..ColorParams::PICTURE
        };
        for v in Look::new(&color, &Edits::default()).to_srgb([1.0, 1.0, 1.0, 0.0]) {
            assert!((v - 1.0).abs() < 1e-3, "{v}");
        }
    }

    #[test]
    fn clipped_sensor_is_white_not_magenta() {
        let color = ColorParams {
            wb: normalize_wb([2.4, 1.0, 1.6, f32::NAN]),
            cam_to_srgb: camera_to_srgb(&CAM).unwrap(),
            scene_linear: true,
            ..ColorParams::PICTURE
        };
        let [r, g, b] = Look::new(&color, &Edits::default()).to_srgb([1.0, 1.0, 1.0, 0.0]);
        assert!(r > 0.99 && g > 0.99 && b > 0.99, "{r} {g} {b}");
    }

    #[test]
    fn missing_white_balance_is_neutral() {
        assert_eq!(normalize_wb([f32::NAN; 4]), [1.0; 4]);
        assert_eq!(normalize_wb([0.0; 4]), [1.0; 4]);
    }

    #[test]
    fn unusable_matrix_is_rejected() {
        assert!(camera_to_srgb(&[]).is_none());
        assert!(camera_to_srgb(&[0.0; 9]).is_none());
    }

    #[test]
    fn rotate90_turns_clockwise_in_both_paths() {
        // Stored 2x1, red then green. Turned clockwise, red is on top.
        let (one, zero) = (f16::ONE, f16::ZERO);
        let flips = Flips::from(Orientation::Rotate90);
        let frame = RawFrame {
            width: 2,
            height: 1,
            pixels: vec![[one, zero, zero, zero], [zero, one, zero, zero]],
            color: ColorParams::PICTURE,
            orientation: flips,
            camera: String::new(),
        };
        let expected = vec![255, 0, 0, 0, 255, 0];
        let out = frame.render(10, &Edits::default());
        assert_eq!(
            (out.dimensions(), out.into_raw()),
            ((1, 2), expected.clone())
        );

        let stored = image::RgbImage::from_raw(2, 1, expected.clone()).unwrap();
        let out = flips.apply(stored.into()).to_rgb8();
        assert_eq!((out.dimensions(), out.into_raw()), ((1, 2), expected));
    }

    /// 8 x 6 sensor values that tell where they are: 0.01 per column and 0.1 per row.
    fn negative(pattern: &str) -> Negative {
        use rawler::{
            CFA,
            cfa::PlaneColor,
            rawimage::{BlackLevel, CFAConfig, WhiteLevel},
        };
        let config = CFAConfig::new(&CFA::new(pattern), &PlaneColor::new("RGB"));
        let mut raw = RawImage::new_with_data(
            rawler::decoders::Camera::new(),
            RawImageData::Integer((0..48).map(|i| i % 8 + i / 8 * 10).collect()),
            8,
            6,
            1,
            [1.0; 4],
            RawPhotometricInterpretation::Cfa(config),
            Some(BlackLevel::zero(2, 2, 1)),
            Some(WhiteLevel::new([100])),
            false,
        );
        raw.active_area = Some(Rect::new(Point::new(0, 0), Dim2::new(8, 6)));
        raw.crop_area = Some(Rect::new(Point::new(2, 2), Dim2::new(4, 2)));
        Negative::new(raw).unwrap()
    }

    #[test]
    fn blocks_start_with_red_and_continue_mirrored() {
        for (pattern, offset) in [
            ("RGGB", [0, 0]),
            ("GRBG", [1, 0]),
            ("GBRG", [0, 1]),
            ("BGGR", [1, 1]),
        ] {
            let negative = negative(pattern);
            let mosaic = negative.mosaic().unwrap();
            assert_eq!(mosaic.offset, offset, "{pattern}");
            assert_eq!(
                [mosaic.width, mosaic.height],
                [2 + offset[0], 1 + offset[1]]
            );
            let (x, y) = (4 - offset[0], 2 - offset[1]);
            let first = (x * 10 + y * 100) as f32 / 1000.0;
            let expected = [first, first + 0.01, first + 0.1, first + 0.11];
            for (value, expected) in mosaic.block(1, 0).iter().zip(expected) {
                assert!(
                    (value - expected).abs() < 1e-5,
                    "{pattern} {value} {expected}"
                );
            }
            let edge = mosaic.columns.0;
            assert_eq!(edge, offset[0] as i64 - 1);
            assert_eq!(mosaic.block(edge - 1, 0), mosaic.block(edge + 1, 0));
        }
        let xtrans = negative("GGRGGBGGBGGRBRGRBGGGBGGRGGRGGBRBGBRG");
        assert!(xtrans.mosaic().is_none());
    }

    /// An X-Trans photo of 90 x 150 pixels of fine detail on a slope, inside a larger sensor.
    fn xtrans() -> Negative {
        use rawler::{
            CFA,
            cfa::PlaneColor,
            rawimage::{BlackLevel, CFAConfig, WhiteLevel},
        };
        let pattern = CFA::new("GGRGGBGGBGGRBRGRBGGGBGGRGGRGGBRBGBRG");
        let config = CFAConfig::new(&pattern, &PlaneColor::new("RGB"));
        let (w, h) = (102, 168);
        let detail = |i: usize| (i.wrapping_mul(2654435761) >> 12) % 400;
        let data = (0..w * h).map(|i| (1000 + i / w * 8 + i % w * 5 + detail(i)) as u16);
        let mut raw = RawImage::new_with_data(
            rawler::decoders::Camera::new(),
            RawImageData::Integer(data.collect()),
            w,
            h,
            1,
            [1.0; 4],
            RawPhotometricInterpretation::Cfa(config),
            Some(BlackLevel::zero(6, 6, 1)),
            Some(WhiteLevel::new([4000])),
            false,
        );
        raw.active_area = Some(Rect::new(Point::new(3, 5), Dim2::new(96, 160)));
        raw.crop_area = Some(Rect::new(Point::new(6, 10), Dim2::new(90, 150)));
        Negative::new(raw).unwrap()
    }

    #[test]
    fn xtrans_bands_have_no_seams() {
        let negative = xtrans();
        assert!(is_xtrans(&negative.raw));
        let develop = |rows| {
            let mut all = Vec::new();
            let each = |top, pixels: &[[f16; 4]]| {
                assert_eq!(all.len(), top as usize * 90);
                all.extend_from_slice(pixels);
                Ok(())
            };
            negative.develop_in(rows, each).unwrap();
            all
        };
        let whole = develop(150);
        assert_eq!(whole.len(), 90 * 150);
        for rows in [32, 50] {
            let same = develop(rows).iter().zip(&whole).position(|(a, b)| a != b);
            assert_eq!(same.map(|i| (i % 90, i / 90)), None, "bands of {rows} rows");
        }
        // The slope is still there, and close to the average brightness.
        let mean = |rows: &[[f16; 4]]| {
            rows.iter().map(|p| p[1].to_f32()).sum::<f32>() / rows.len() as f32
        };
        let (top, bottom) = (mean(&whole[..90 * 20]), mean(&whole[90 * 130..]));
        assert!((top - 0.4).abs() < 0.03 && (bottom - 0.66).abs() < 0.03, "{top} {bottom}");
    }

    #[test]
    fn gray_edges_have_no_color_on_xtrans() {
        use rawler::{
            CFA,
            cfa::PlaneColor,
            rawimage::{BlackLevel, CFAConfig, WhiteLevel},
        };
        const SIZE: usize = 60;
        // What a camera with this white balance sees of soft, slanted white lines on dark gray.
        let wb = [2.0, 1.0, 1.6, f32::NAN];
        let gray = |x: usize, y: usize| 0.45 + 0.35 * ((x + 2 * y) as f32 * 0.4).sin();
        let cfa = CFA::new("GGRGGBGGBGGRBRGRBGGGBGGRGGRGGBRBGBRG");
        let data = (0..SIZE * SIZE)
            .map(|i| gray(i % SIZE, i / SIZE) / wb[cfa.color_at(i / SIZE, i % SIZE)])
            .collect();
        let config = CFAConfig::new(&cfa, &PlaneColor::new("RGB"));
        let raw = RawImage::new_with_data(
            rawler::decoders::Camera::new(),
            RawImageData::Float(data),
            SIZE,
            SIZE,
            1,
            wb,
            RawPhotometricInterpretation::Cfa(config),
            Some(BlackLevel::zero(1, 1, 1)),
            Some(WhiteLevel::new([1])),
            false,
        );
        let frame = develop(raw).unwrap();
        let mut color = 0.0;
        for y in 12..SIZE - 12 {
            for x in 12..SIZE - 12 {
                let [r, g, b, _] = frame.pixels[y * SIZE + x].map(f16::to_f32);
                color += (r * wb[0] - g).abs().max((b * wb[2] - g).abs());
            }
        }
        color /= ((SIZE - 24) * (SIZE - 24)) as f32;
        assert!(color < 0.02, "{color}");
    }

    #[test]
    fn library_panics_become_errors() {
        let err = guarded::<()>(|| todo!("odd sensor")).unwrap_err();
        assert!(err.to_string().contains("odd sensor"));
    }

    #[test]
    fn jpeg_named_arw_opens_as_a_picture() {
        let path = std::env::temp_dir().join(format!("latent-fake-{}.arw", std::process::id()));
        let img = image::RgbImage::from_pixel(8, 4, image::Rgb([200, 100, 50]));
        img.save_with_format(&path, image::ImageFormat::Jpeg)
            .unwrap();
        let picture = open_picture(&path);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(picture.unwrap().unwrap().width(), 8);
    }

    #[test]
    fn garbage_file_is_an_error() {
        let path = std::env::temp_dir().join(format!("latent-garbage-{}.arw", std::process::id()));
        std::fs::write(
            &path,
            [0x49, 0x49, 0x2a, 0, 0xff, 0xff, 0xff, 0x7f, 1, 2, 3],
        )
        .unwrap();
        let result = RawFile::open(&path).and_then(|f| f.decode().map(|_| ()));
        std::fs::remove_file(&path).unwrap();
        assert!(result.is_err());
    }

    #[test]
    fn curves_in_dng_files_are_found() {
        let mut list = 2u32.to_be_bytes().to_vec();
        for (kind, plane) in [(9u32, 0u32), (8, 1)] {
            let area = [0, 0, 4, 4, plane, 1, 1, 1, 1];
            let factors = [0.0f64, 0.5].map(f64::to_be_bytes).concat();
            let head = [kind, 0x0103_0000, 0, 36 + 16];
            list.extend(head.iter().chain(&area).flat_map(|v| v.to_be_bytes()));
            list.extend(factors);
        }
        let found = curves(&list).unwrap();
        assert_eq!(found, [vec![], vec![0.0, 0.5], vec![], vec![]]);
        for end in 0..list.len() {
            assert!(curves(&list[..end]).is_none());
        }
    }
}

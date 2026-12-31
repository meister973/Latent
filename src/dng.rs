//! Writes photos that Latent put together as DNG files, which other programs can open too: linear colors
//! of the camera, with everything the first photo knew about itself.

use std::{
    fs::File,
    io::{BufWriter, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use half::f16;
use rawler::{
    decoders::RawMetadata,
    formats::tiff::{
        Rational, SRational,
        writer::{DirectoryWriter, TiffWriter},
    },
    tags::{DngTag, ExifTag, TiffCommonTag},
};
use rayon::prelude::*;

use crate::{export::jpeg, lens::Curve, raw::ColorParams};

/// Both sides of the pieces that are packed on their own.
const TILE: usize = 512;
/// Starts what only Latent reads.
const MARK: &[u8] = b"Latent\0\x01";

pub struct Dng<'a> {
    pub size: [usize; 2],
    /// Colors of the camera, 1 where the photo ends.
    pub pixels: &'a [[f16; 3]],
    pub color: ColorParams,
    /// About the camera and the settings, from the photo that this one looks like. With its orientation.
    pub metadata: RawMetadata,
    /// What the camera says about its lens.
    pub lens: Option<Curve>,
    /// Turned like the pixels.
    pub preview: image::RgbImage,
}

/// What a file says about its extra range: how many stops, and the exposure the camera's own file asked for.
pub fn read_headroom(private: &[u8]) -> Option<(f32, Option<f32>)> {
    let (numbers, _) = private.strip_prefix(MARK)?.as_chunks::<4>();
    let &[headroom, baseline, ..] = numbers else { return None };
    let headroom = f32::from_le_bytes(headroom);
    let baseline = Some(f32::from_le_bytes(baseline)).filter(|v| v.is_finite());
    (0.0..=MOST_HEADROOM).contains(&headroom).then_some((headroom, baseline))
}

/// In stops. Enough for the sun and a dark room.
pub const MOST_HEADROOM: f32 = 16.0;

impl Dng<'_> {
    /// Makes a new file, and never one over another. Only a finished one gets its name.
    pub fn write(&self, to: &Path) -> Result<()> {
        let mut part = to.as_os_str().to_owned();
        part.push(".part");
        let part = PathBuf::from(part);
        let write = || {
            let mut file = BufWriter::new(File::create(&part)?);
            self.write_into(&mut file)?;
            file.flush()?;
            file.get_ref().sync_all()?;
            anyhow::ensure!(!to.exists(), "there is a file with this name already");
            std::fs::rename(&part, to)?;
            Ok(())
        };
        write().inspect_err(|_| drop(std::fs::remove_file(&part))).with_context(|| format!("Can't write {}", to.display()))
    }

    fn write_into(&self, file: impl Write + std::io::Seek) -> Result<()> {
        const LINEAR_RAW: u16 = 34892;
        const YCBCR: u16 = 6;
        const JPEG: u16 = 7;
        const DEFLATE: u16 = 8;
        const FLOAT_DIFFERENCES: u16 = 3;
        const FLOAT: u16 = 3;
        /// All three colors of a pixel next to each other.
        const PLANAR: u16 = 284;
        const SMALLER_COPY: u32 = 1;
        const CANDLES: u16 = 17;
        const DAYLIGHT: u16 = 21;

        let mut tiff = TiffWriter::new(file)?;
        let (mut root, mut exif, mut raw) = (DirectoryWriter::new(), DirectoryWriter::new(), DirectoryWriter::new());

        // The photo itself.
        let [width, height] = self.size;
        let across = width.div_ceil(TILE);
        let (mut places, mut lengths) = (Vec::new(), Vec::new());
        // A few at a time, so they don't have to be in memory together.
        for some in (0..across * height.div_ceil(TILE)).collect::<Vec<_>>().chunks(32) {
            let packed: Vec<Vec<u8>> = some.par_iter().map(|i| self.tile(i % across, i / across)).collect();
            for tile in packed {
                lengths.push(tile.len() as u32);
                places.push(tiff.write_data(&tile)?);
            }
        }
        raw.add_tag(TiffCommonTag::NewSubFileType, 0u32);
        raw.add_tag(TiffCommonTag::ImageWidth, width as u32);
        raw.add_tag(TiffCommonTag::ImageLength, height as u32);
        raw.add_tag(TiffCommonTag::BitsPerSample, [16u16; 3]);
        raw.add_tag(TiffCommonTag::SampleFormat, [FLOAT; 3]);
        raw.add_tag(TiffCommonTag::SamplesPerPixel, 3u16);
        raw.add_untyped_tag(PLANAR, 1u16);
        raw.add_tag(TiffCommonTag::PhotometricInt, LINEAR_RAW);
        raw.add_tag(TiffCommonTag::Compression, DEFLATE);
        raw.add_tag(TiffCommonTag::Predictor, FLOAT_DIFFERENCES);
        raw.add_tag(TiffCommonTag::TileWidth, TILE as u32);
        raw.add_tag(TiffCommonTag::TileLength, TILE as u32);
        raw.add_tag(TiffCommonTag::TileOffsets, &places);
        raw.add_tag(TiffCommonTag::TileByteCounts, &lengths);
        raw.add_tag(TiffCommonTag::WhiteLevel, [1u16; 3]);
        raw.add_tag(DngTag::DefaultCropOrigin, [0u32; 2]);
        raw.add_tag(DngTag::DefaultCropSize, [width as u32, height as u32]);
        if let Some(lens) = &self.lens {
            raw.add_tag_undefined(DngTag::OpcodeList3, instructions(lens));
        }
        let raw = raw.build(&mut tiff)?;

        // What is shown until the photo is ready, and by programs that can't read more.
        let preview = jpeg(&self.preview, 90, None)?;
        let place = tiff.write_data(&preview)?;
        root.add_tag(TiffCommonTag::NewSubFileType, SMALLER_COPY);
        root.add_tag(TiffCommonTag::ImageWidth, self.preview.width());
        root.add_tag(TiffCommonTag::ImageLength, self.preview.height());
        root.add_tag(TiffCommonTag::BitsPerSample, [8u16; 3]);
        root.add_tag(TiffCommonTag::SamplesPerPixel, 3u16);
        root.add_tag(TiffCommonTag::PhotometricInt, YCBCR);
        root.add_tag(TiffCommonTag::Compression, JPEG);
        root.add_tag(TiffCommonTag::RowsPerStrip, self.preview.height());
        root.add_tag(TiffCommonTag::StripOffsets, place);
        root.add_tag(TiffCommonTag::StripByteCounts, preview.len() as u32);
        root.add_tag(TiffCommonTag::SubIFDs, raw);

        // The camera and its colors.
        self.metadata.write_exif_tags(&mut tiff, &mut root, &mut exif)?;
        root.add_tag(ExifTag::Make, self.metadata.make.as_str());
        root.add_tag(ExifTag::Model, self.metadata.model.as_str());
        root.add_tag(ExifTag::Software, "Latent");
        root.add_tag(DngTag::DNGVersion, [1u8, 6, 0, 0]);
        // Floating point needs 1.4.
        root.add_tag(DngTag::DNGBackwardVersion, [1u8, 4, 0, 0]);
        root.add_tag(DngTag::UniqueCameraModel, self.color.camera.get());
        let [candles, daylight] = self.color.from_xyz.context("Nothing is known about the colors of this camera")?;
        let matrix = |m: [[f32; 3]; 3]| -> [SRational; 9] {
            std::array::from_fn(|i| SRational { n: (m[i / 3][i % 3] * 10_000.0).round() as i32, d: 10_000 })
        };
        root.add_tag(DngTag::CalibrationIlluminant1, CANDLES);
        root.add_tag(DngTag::ColorMatrix1, matrix(candles));
        root.add_tag(DngTag::CalibrationIlluminant2, DAYLIGHT);
        root.add_tag(DngTag::ColorMatrix2, matrix(daylight));
        let wb = self.color.wb;
        let neutral = |i: usize| Rational { n: (1e6 / wb[i]).round() as u32, d: 1_000_000 };
        root.add_tag(DngTag::AsShotNeutral, [neutral(0), neutral(1), neutral(2)]);
        let stops = self.color.baseline.unwrap_or(crate::look::USUAL_BASELINE) + self.color.headroom;
        root.add_tag(DngTag::BaselineExposure, SRational { n: (stops * 1000.0).round() as i32, d: 1000 });
        let own = [self.color.headroom, self.color.baseline.unwrap_or(f32::NAN)].map(f32::to_le_bytes);
        root.add_tag(DngTag::DNGPrivateData, [MARK, own.as_flattened()].concat().as_slice());

        let exif = exif.build(&mut tiff)?;
        root.add_tag(ExifTag::ExifOffset, exif);
        tiff.build(root)?;
        Ok(())
    }

    /// Of each row first the high bytes, then the low ones, each as the difference to the pixel before.
    /// Tiles at the edges repeat the last pixels.
    fn tile(&self, column: usize, row: usize) -> Vec<u8> {
        let [width, height] = self.size;
        let values = TILE * 3;
        let mut all = vec![0u8; TILE * values * 2];
        for (y, line) in all.chunks_exact_mut(values * 2).enumerate() {
            let from = (row * TILE + y).min(height - 1) * width;
            let (high, low) = line.split_at_mut(values);
            for x in 0..TILE {
                let pixel = self.pixels[from + (column * TILE + x).min(width - 1)];
                for c in 0..3 {
                    [high[x * 3 + c], low[x * 3 + c]] = pixel[c].to_be_bytes();
                }
            }
            for i in (3..line.len()).rev() {
                line[i] = line[i].wrapping_sub(line[i - 3]);
            }
        }
        miniz_oxide::deflate::compress_to_vec_zlib(&all, 3)
    }
}

/// The lens in the way of DNG files, see [`crate::lens_maker`].
fn instructions(lens: &Curve) -> Vec<u8> {
    const VIGNETTE: u32 = 3;
    const WARP: u32 = 1;
    let radii: Vec<f64> = (0..=100).map(|i| f64::from(i) / 100.0).collect();
    let center = lens.center.map(f64::from);
    let gain = fitted::<5>(&radii, |r| f64::from(lens.gain_at(r as f32)) - 1.0, 1);
    let mut warp: Vec<f64> = Vec::new();
    for c in 0..3 {
        warp.extend(fitted::<4>(&radii, |r| f64::from(lens.bend_at(r as f32)[c]), 0));
        warp.extend([0.0; 2]);
    }
    warp.extend(center);
    let mut list = 2u32.to_be_bytes().to_vec();
    let mut add = |kind: u32, start: &[u8], numbers: &[f64]| {
        // Since version 1.3, and it is fine to leave it out.
        list.extend([kind, 0x0103_0000, 1, (start.len() + numbers.len() * 8) as u32].map(u32::to_be_bytes).concat());
        list.extend(start);
        list.extend(numbers.iter().flat_map(|v| v.to_be_bytes()));
    };
    add(VIGNETTE, &[], &[&gain[..], &center].concat());
    add(WARP, &3u32.to_be_bytes(), &warp);
    list
}

/// The factors of r^(2 `from`), r^(2 `from` + 2) and so on that come closest to `curve`.
fn fitted<const N: usize>(radii: &[f64], curve: impl Fn(f64) -> f64, from: i32) -> [f64; N] {
    let mut sums = [[0.0; N]; N];
    let mut right = [0.0; N];
    for &r in radii {
        let powers: [f64; N] = std::array::from_fn(|i| r.powi(2 * (from + i as i32)));
        for i in 0..N {
            (0..N).for_each(|j| sums[i][j] += powers[i] * powers[j]);
            right[i] += powers[i] * curve(r);
        }
    }
    crate::merge::solve(sums, right).unwrap_or([0.0; N])
}

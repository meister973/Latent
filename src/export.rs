//! Writes finished JPEGs, PNGs and TIFFs.

use std::{
    collections::VecDeque,
    f32::consts::PI,
    fs::File,
    io::{BufWriter, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context, Result, ensure};
use eframe::wgpu;
use image::{
    ExtendedColorType, ImageBuffer, ImageDecoder, ImageEncoder, Rgb, RgbImage,
    codecs::{jpeg::JpegEncoder, png::PngEncoder},
};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::{
    denoise::{Denoiser, Model},
    gpu::Gpu,
    lens::Lenses,
    library,
    look::Edits,
    facts,
    raw::{self, Negative, RawFile},
    space::Space,
    versions,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    #[default]
    Jpeg,
    /// 8 bits per channel.
    Png,
    /// 16 bits per channel, not compressed.
    Tiff,
}

impl Format {
    pub const ALL: [Self; 3] = [Self::Jpeg, Self::Png, Self::Tiff];

    pub fn name(self) -> &'static str {
        match self {
            Self::Jpeg => "JPEG",
            Self::Png => "PNG",
            Self::Tiff => "TIFF",
        }
    }

    /// The first one is for new files.
    pub fn extensions(self) -> &'static [&'static str] {
        match self {
            Self::Jpeg => &["jpg", "jpeg"],
            Self::Png => &["png"],
            Self::Tiff => &["tif", "tiff"],
        }
    }
}

/// Shrinking softens a photo a little. This brings the fine detail back, for looking at it on a screen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Sharpening {
    #[default]
    Off,
    Standard,
    Strong,
}

impl Sharpening {
    pub const ALL: [Self; 3] = [Self::Off, Self::Standard, Self::Strong];

    pub fn name(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Standard => "Standard",
            Self::Strong => "Strong",
        }
    }

    fn amount(self) -> f32 {
        match self {
            Self::Off => 0.0,
            Self::Standard => 0.5,
            Self::Strong => 1.0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Options {
    pub format: Format,
    /// 1 to 100, for JPEGs. Not used with `max_kb`.
    pub quality: u8,
    /// Use the best quality that keeps a JPEG within this many KB of 1000 bytes. Some programs count
    /// 1024, so this fits either way.
    pub max_kb: Option<u32>,
    /// Shrink so that the longer side has this many pixels. Never enlarges.
    pub long_edge: Option<u32>,
    /// Only for photos that are shrunk.
    pub sharpening: Sharpening,
    pub space: Space,
    /// What the files are called, with the words of [`NAME_PARTS`] in it. Empty is like the photo.
    pub name: String,
    /// Say where the photo was taken, if the camera wrote it down.
    pub location: bool,
}

/// Options with a name, to be chosen again.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Preset {
    pub name: String,
    pub options: Options,
}

impl Preset {
    /// Those that are there in the beginning.
    pub fn usual() -> Vec<Self> {
        let web = Options {
            quality: 85,
            long_edge: Some(2048),
            sharpening: Sharpening::Standard,
            ..Default::default()
        };
        let editing = Options { format: Format::Tiff, ..Default::default() };
        [("Full size", Options::default()), ("For the web", web), ("For other programs", editing)]
            .map(|(name, options)| Self { name: name.to_owned(), options })
            .into()
    }
}

/// What can be in the name of an export, and what it is called in the dialog.
pub const NAME_PARTS: [(&str, &str); 4] =
    [("{name}", "Name"), ("{number}", "Number"), ("{date}", "Date"), ("{camera}", "Camera")];

impl Default for Options {
    fn default() -> Self {
        Self {
            format: Format::default(),
            quality: 92,
            max_kb: None,
            long_edge: None,
            sharpening: Sharpening::default(),
            space: Space::default(),
            name: String::new(),
            location: true,
        }
    }
}

impl Options {
    /// Within what the panel allows.
    pub fn sanitized(self) -> Self {
        Self {
            quality: self.quality.clamp(50, 100),
            max_kb: self.max_kb.map(|kb| kb.clamp(10, 100_000)),
            long_edge: self.long_edge.map(|edge| edge.clamp(16, 30_000)),
            ..self
        }
    }

    /// The file for `photo` in `folder`, which may be taken: see [`free_path`]. `number` counts the
    /// photos of this export from 1.
    pub fn path(&self, folder: &Path, photo: &Path, number: usize) -> PathBuf {
        let own = plain_stem(photo);
        let mut stem = self.name.replace("{number}", &format!("{number:03}"));
        if stem.contains("{date}") || stem.contains("{camera}") {
            let facts = facts::read(photo);
            let date = facts.taken.map(facts::date).map(|[y, m, d]| format!("{y}-{m:02}-{d:02}"));
            stem = stem.replace("{date}", &date.unwrap_or_else(|| "no date".into()));
            stem = stem.replace("{camera}", if facts.camera.is_empty() { "no camera" } else { &facts.camera });
        }
        // Last, because a photo may be called anything.
        stem = stem.replace("{name}", &own);
        let stem = stem.replace(|c: char| c.is_control() || r#"<>:"/\|?*"#.contains(c), "-");
        // Windows doesn't allow these at the end.
        let stem = stem.trim_start().trim_end_matches([' ', '.']);
        let stem = if stem.is_empty() { &own } else { stem };
        // Disks take 255 of whatever they count in, and something may be added.
        let fits = |(i, c): &(usize, char)| i + c.len_utf8() <= 200;
        let long = stem.char_indices().take(120).take_while(fits).last().map_or(0, |(i, c)| i + c.len_utf8());
        let stem = stem[..long].trim_end();
        let device = if is_device(stem) { "_" } else { "" };
        folder.join(format!("{device}{stem}.{}", self.format.extensions()[0]))
    }
}

/// Windows keeps these for itself, whatever comes after a dot.
fn is_device(stem: &str) -> bool {
    let name = stem.split('.').next().unwrap_or_default().trim_end().to_ascii_uppercase();
    let is_numbered = |kind: &str| name.strip_prefix(kind).is_some_and(|number| number.len() == 1 && number.bytes().all(|c| c.is_ascii_digit()));
    ["CON", "PRN", "AUX", "NUL"].contains(&&*name) || is_numbered("COM") || is_numbered("LPT")
}

/// Develop `photo` with `edits` and save it as `to`, replacing what is there. `denoiser` is loaded
/// when it is needed; keep it for the next photo.
///
/// [`crate::batch`] does the same steps for many photos, some of them at the same time.
pub fn export(
    gpu: &Gpu,
    denoiser: &mut Option<Denoiser>,
    photo: &Path,
    edits: &Edits,
    to: &Path,
    options: &Options,
) -> Result<()> {
    keep_original(photo, to)?;
    let job = Job { options, beside: to, wanted: &|| true };
    let loaded = job.load(photo)?;
    let drawn = job.draw(gpu, denoiser, loaded, edits)?;
    job.finish(drawn)?.keep(to)
}

/// An error if saving as `to` would replace the photo.
pub fn keep_original(photo: &Path, to: &Path) -> Result<()> {
    ensure!(
        !same_file(&versions::file(photo), to),
        "Choose another name: this would replace the original photo"
    );
    Ok(())
}

/// How to export one photo. The steps are `load` on the processor, `draw` on the graphics card and
/// `finish` on the processor again.
pub struct Job<'a> {
    pub options: &'a Options,
    /// The unfinished file gets a name like this one, in the same folder.
    pub beside: &'a Path,
    /// Every step ends with an error soon after this says no.
    pub wanted: &'a (dyn Fn() -> bool + Sync),
}

/// A photo in RAM, before the graphics card has it.
pub struct Loaded {
    source: Source,
    exif: Option<Vec<u8>>,
    /// The photo without noise, if the AI has made it already.
    pub clean: Option<wgpu::Texture>,
}

enum Source {
    Raw(Box<Negative>, Lenses),
    Picture(image::DynamicImage),
}

/// What came back from the graphics card.
pub struct Drawn {
    pixels: Pixels,
    exif: Option<Vec<u8>>,
}

enum Pixels {
    Rgb8(RgbImage),
    Rgb16(ImageBuffer<Rgb<u16>, Vec<u16>>),
    /// They are written already.
    Written(Draft),
}

impl Job<'_> {
    pub fn load(&self, photo: &Path) -> Result<Loaded> {
        self.go_on()?;
        if let Some(picture) = raw::open_picture(photo) {
            return Ok(Loaded { source: Source::Picture(picture?), exif: picture_exif(&versions::file(photo)), clean: None });
        }
        std::thread::scope(|scope| {
            let lenses = scope.spawn(|| {
                let lenses = RawFile::open(photo).map(|file| file.lenses()).unwrap_or_default();
                lenses.matching(); // so that nobody has to look for it later
                lenses
            });
            let file = RawFile::open(photo)?;
            let negative = Negative::new(file.decode()?)?;
            let exif = file.exif();
            drop(file);
            self.go_on()?;
            let lenses = lenses.join().unwrap_or_default().measured(&negative);
            Ok(Loaded { source: Source::Raw(Box::new(negative), lenses), exif, clean: None })
        })
    }

    /// Everything that needs the graphics card. One at a time, or it has to hold several photos.
    pub fn draw(&self, gpu: &Gpu, denoiser: &mut Option<Denoiser>, loaded: Loaded, edits: &Edits) -> Result<Drawn> {
        // Whatever goes wrong there, no file is made of it.
        gpu.checked(|| self.draw_checked(gpu, denoiser, loaded, edits))
    }

    fn draw_checked(&self, gpu: &Gpu, denoiser: &mut Option<Denoiser>, loaded: Loaded, edits: &Edits) -> Result<Drawn> {
        self.go_on()?;
        let Loaded { source, mut exif, clean } = loaded;
        let space = self.options.space;
        if let Some(exif) = &mut exif {
            if !self.options.location {
                remove_location(exif);
            }
            set_color_space(exif, space);
        }
        let image = match source {
            Source::Picture(picture) => gpu.upload_picture(picture)?,
            Source::Raw(negative, lenses) => {
                let mut image = gpu.upload_raw(&negative)?;
                image.lenses = Arc::new(lenses);
                if edits.ai_denoise > 0.0
                    && let Some(model) = Model::for_photo(&negative)
                {
                    let clean = clean.filter(|clean| [clean.width(), clean.height()] == [negative.width, negative.height]);
                    let clean = match clean {
                        Some(clean) => clean,
                        None => {
                            let denoiser = Denoiser::reuse(gpu, denoiser, model)?;
                            denoiser.run(&negative, &|_| (self.wanted)())?.context(STOPPED)?
                        }
                    };
                    image = gpu.with_denoised(&image, clean)?;
                }
                image
            }
        };
        self.go_on()?;
        let mut edits = edits.clone();
        edits.crop = edits.crop.fitted(image.size());
        if self.options.format != Format::Tiff {
            return Ok(Drawn { pixels: Pixels::Rgb8(gpu.render_in(&image, &edits, space)?), exif });
        }

        // 16 bits take twice the room, so never hold all of it at full size.
        let full = edits.crop.output_size(image.size());
        let Some(size) = shrunk(full, self.options.long_edge) else {
            let draft = Draft::write(self.beside, |file| {
                let mut tiff = Tiff::new(BufWriter::new(file), full, exif.as_deref(), space.icc())?;
                gpu.render_deep(&image, &edits, space, |rows| {
                    self.go_on()?;
                    tiff.write(rows)
                })?;
                tiff.finish()
            })?;
            return Ok(Drawn { pixels: Pixels::Written(draft), exif: None });
        };
        let mut shrinker = Shrinker::new(full, size, |v| v as u16);
        gpu.render_deep(&image, &edits, space, |rows| {
            self.go_on()?;
            shrinker.push(rows);
            Ok(())
        })?;
        let picture = ImageBuffer::from_raw(size[0], size[1], shrinker.done);
        Ok(Drawn { pixels: Pixels::Rgb16(picture.context("The export came out incomplete")?), exif })
    }

    /// Shrink, sharpen, compress and write.
    pub fn finish(&self, Drawn { pixels, exif }: Drawn) -> Result<Draft> {
        self.go_on()?;
        let options = self.options;
        let mut picture = match pixels {
            Pixels::Written(draft) => return Ok(draft),
            Pixels::Rgb16(mut picture) => {
                sharpen(&mut picture, options.sharpening, |v| v as u16);
                return Draft::write(self.beside, |file| {
                    let size = picture.dimensions().into();
                    let mut tiff = Tiff::new(BufWriter::new(file), size, exif.as_deref(), options.space.icc())?;
                    tiff.write(&picture)?;
                    tiff.finish()
                });
            }
            Pixels::Rgb8(picture) => picture,
        };
        let full = <[u32; 2]>::from(picture.dimensions());
        if let Some(size) = shrunk(full, options.long_edge) {
            let mut shrinker = Shrinker::new(full, size, |v| v as u8);
            for rows in picture.chunks(full[0] as usize * 3 * SHRUNK_ROWS) {
                self.go_on()?;
                shrinker.push(rows);
            }
            picture = RgbImage::from_raw(size[0], size[1], shrinker.done).context("The export came out incomplete")?;
            sharpen(&mut picture, options.sharpening, |v| v as u8);
        }
        if options.format == Format::Png {
            return Draft::write(self.beside, |file| {
                let mut file = self.stoppable(file);
                let mut encoder = PngEncoder::new(&mut file);
                if let Some(exif) = exif {
                    encoder.set_exif_metadata(exif)?;
                }
                if let Some(icc) = options.space.icc() {
                    encoder.set_icc_profile(icc)?;
                }
                let (w, h) = picture.dimensions();
                encoder.write_image(&picture, w, h, ExtendedColorType::Rgb8)?;
                Ok(file.flush()?)
            });
        }
        let encode = |quality| {
            let mut jpeg = Vec::new();
            write_jpeg(&mut jpeg, &picture, quality, exif.as_deref(), options.space.icc(), self.wanted)?;
            Ok(jpeg)
        };
        let jpeg = match options.max_kb {
            Some(kb) => {
                let sample = sample(&picture);
                let small = |quality| Ok(jpeg(&sample, quality, None)?.len());
                best_within(kb as usize * 1000, small, encode)?
            }
            None => encode(options.quality.clamp(1, 100))?,
        };
        drop(picture);
        Draft::write(self.beside, |mut file| Ok(file.write_all(&jpeg)?))
    }

    fn go_on(&self) -> Result<()> {
        ensure!((self.wanted)(), STOPPED);
        Ok(())
    }

    /// Compressing takes the longest. This ends it early.
    fn stoppable<W: Write>(&self, to: W) -> BufWriter<Stoppable<'_, W>> {
        BufWriter::with_capacity(1 << 16, Stoppable { to, wanted: self.wanted })
    }
}

const STOPPED: &str = "Stopped";

/// Refuses to write once nobody wants the file anymore.
struct Stoppable<'a, W> {
    to: W,
    wanted: &'a (dyn Fn() -> bool + Sync),
}

impl<W: Write> Write for Stoppable<'_, W> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if !(self.wanted)() {
            return Err(std::io::Error::other(STOPPED));
        }
        self.to.write(bytes)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.to.flush()
    }
}

/// A complete file that doesn't have its name yet. It goes away unless someone keeps it.
pub struct Draft(PathBuf);

impl Draft {
    fn write(beside: &Path, write: impl FnOnce(File) -> Result<()>) -> Result<Self> {
        let why = || format!("Can't write {}", beside.display());
        let (temporary, file) = library::temporary(beside).with_context(why)?;
        let draft = Self(temporary);
        write(file).with_context(why)?;
        Ok(draft)
    }

    /// Under the first free name like `wanted`. Another window may take one at the same time.
    pub fn keep_free(mut self, wanted: &Path, format: Format) -> Result<PathBuf> {
        loop {
            let to = free_path(wanted, format);
            match library::name_new(&self.0, &to) {
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e).with_context(|| format!("Can't write {}", to.display())),
                Ok(()) => {
                    self.0 = PathBuf::new();
                    return Ok(to);
                }
            }
        }
    }

    /// Replaces what is there.
    pub fn keep(mut self, to: &Path) -> Result<()> {
        std::fs::rename(&self.0, to).with_context(|| format!("Can't write {}", to.display()))?;
        self.0 = PathBuf::new();
        Ok(())
    }
}

impl Drop for Draft {
    fn drop(&mut self) {
        if !self.0.as_os_str().is_empty() {
            let _ = std::fs::remove_file(&self.0);
        }
    }
}

/// The size after shrinking, if there is something to shrink.
fn shrunk(size: [u32; 2], long_edge: Option<u32>) -> Option<[u32; 2]> {
    let longest = size[0].max(size[1]);
    let edge = long_edge.filter(|edge| longest > *edge)?;
    Some(size.map(|v| (v as f32 * edge as f32 / longest as f32).round().max(1.0) as u32))
}

pub(crate) fn jpeg(picture: &RgbImage, quality: u8, exif: Option<&[u8]>) -> Result<Vec<u8>> {
    let mut jpeg = Vec::new();
    write_jpeg(&mut jpeg, picture, quality, exif, None, &|| true)?;
    Ok(jpeg)
}

/// Rows of a JPEG that are compressed by one core. Whole blocks, whatever their size.
const STRIP: u32 = 64;

/// Every core compresses strips of the photo, which a JPEG allows with markers between them. The pixels are
/// the same as from one core.
fn write_jpeg(
    to: &mut impl Write,
    picture: &RgbImage,
    quality: u8,
    exif: Option<&[u8]>,
    icc: Option<Vec<u8>>,
    wanted: &(dyn Fn() -> bool + Sync),
) -> Result<()> {
    const WHY: &str = "Can't make a JPEG of this photo";
    let (w, h) = picture.dimensions();
    // The first one gets what belongs to the whole photo.
    let encode = |rows: &[u8], height: u32, is_first: bool| -> Result<Vec<u8>> {
        ensure!(wanted(), STOPPED);
        let mut jpeg = Vec::new();
        let mut encoder = JpegEncoder::new_with_quality(&mut jpeg, quality);
        if is_first {
            if let Some(exif) = exif {
                encoder.set_exif_metadata(exif.to_vec())?;
            }
            if let Some(icc) = &icc {
                encoder.set_icc_profile(icc.clone())?;
            }
        }
        encoder.write_image(rows, w, height, ExtendedColorType::Rgb8).context(WHY)?;
        Ok(jpeg)
    };
    let height = u16::try_from(h).context(WHY)?;
    // The markers can't count the blocks of wider ones.
    if h <= STRIP || w > 60_000 {
        return Ok(to.write_all(&encode(picture, h, true)?)?);
    }
    let row = w as usize * 3;
    let strips = picture.par_chunks(row * STRIP as usize).enumerate();
    let strips: Vec<_> = strips.map(|(i, rows)| encode(rows, (rows.len() / row) as u32, i == 0)).collect::<Result<_>>()?;
    to.write_all(&joined_head(&strips[0], w, height).context(WHY)?)?;
    for (i, strip) in strips.iter().enumerate() {
        ensure!(wanted(), STOPPED);
        let (_, _, data) = jpeg_parts(strip).context(WHY)?;
        to.write_all(strip.get(data..strip.len() - 2).context(WHY)?)?;
        let end = if i + 1 < strips.len() { 0xd0 + (i % 8) as u8 } else { 0xd9 };
        to.write_all(&[0xff, end])?;
    }
    Ok(())
}

/// Everything before the pixels, from the first strip. Says how high the photo is, and how many blocks come
/// before each marker.
fn joined_head(first: &[u8], width: u32, height: u16) -> Option<Vec<u8>> {
    let (size, scan, data) = jpeg_parts(first)?;
    // How many pixels the largest component takes for one of its blocks.
    let factors = (11..).step_by(3).take(usize::from(*first.get(size + 9)?)).map(|i| first.get(size + i).copied());
    let factors: Vec<u8> = factors.collect::<Option<_>>()?;
    let [across, down] = [4, 0].map(|shift| factors.iter().map(|both| u32::from(both >> shift & 15) * 8).max());
    let blocks = u16::try_from(width.div_ceil(across?) * (STRIP / down?)).ok()?;
    let mut head = first[..scan].to_vec();
    head[size + 5..size + 7].copy_from_slice(&height.to_be_bytes());
    head.extend([0xff, 0xdd, 0, 4]);
    head.extend(blocks.to_be_bytes());
    head.extend(&first[scan..data]);
    Some(head)
}

/// Where a JPEG says how large it is, where its scan starts, and where the data of that does.
fn jpeg_parts(jpeg: &[u8]) -> Option<(usize, usize, usize)> {
    let (mut at, mut size) = (2, None);
    loop {
        let [0xff, kind, high, low] = *jpeg.get(at..at + 4)? else { return None };
        let end = at + 2 + usize::from(u16::from_be_bytes([high, low]));
        match kind {
            0xc0 | 0xc1 => size = Some(at),
            0xda => return Some((size?, at, end)),
            _ => {}
        }
        at = end;
    }
}

/// Tiles from everywhere in the photo, about a megapixel of them. How its JPEGs grow with the
/// quality says how those of the whole photo do.
fn sample(picture: &RgbImage) -> RgbImage {
    const TILE: u32 = 64; // whole blocks of a JPEG
    let (w, h) = picture.dimensions();
    let step = (f64::from(w) * f64::from(h) / 1e6).sqrt().ceil().max(1.0) as u32;
    let side = |v: u32| if v < TILE * step { v.min(TILE) } else { v / (TILE * step) * TILE };
    let from = |v: u32| v / TILE * TILE * step + v % TILE;
    RgbImage::from_fn(side(w), side(h), |x, y| *picture.get_pixel(from(x), from(y)))
}

/// The JPEG with the highest quality that has at most `limit` bytes. A large one takes a second, so
/// look for the quality with `sample`, which tells the size of a small one, and then check it.
fn best_within(
    limit: usize,
    sample: impl Fn(u8) -> Result<usize>,
    encode: impl Fn(u8) -> Result<Vec<u8>>,
) -> Result<Vec<u8>> {
    let (mut low, mut high) = (0, 101); // the first fits, the second doesn't
    let mut best = None;
    let mut ratio = None;
    let mut known = [None; 101];
    let mut small = |quality: u8| -> Result<f64> {
        let known = &mut known[usize::from(quality)];
        if known.is_none() {
            *known = Some(sample(quality)? as f64);
        }
        Ok(known.unwrap_or_default())
    };
    for attempt in 0.. {
        let quality = match ratio {
            None => 85,
            // The sample is no help, for example if the limit is all EXIF.
            _ if attempt > 5 => low + (high - low) / 2,
            Some(ratio) => {
                let (mut fits, mut too_large) = (low, high);
                while too_large - fits > 1 {
                    let middle = fits + (too_large - fits) / 2;
                    if small(middle)? * ratio <= limit as f64 {
                        fits = middle;
                    } else {
                        too_large = middle;
                    }
                }
                fits.max(low + 1)
            }
        };
        let file = encode(quality)?;
        ratio = Some(file.len() as f64 / small(quality)?);
        if file.len() <= limit {
            (low, best) = (quality, Some(file));
        } else {
            high = quality;
        }
        if high - low <= 1 {
            break;
        }
    }
    best.context("This photo doesn't fit in so few KB. Choose a smaller size in pixels")
}

/// Add what a slight blur takes away. Works on the brightness, so that edges get no colors.
fn sharpen<T>(
    picture: &mut ImageBuffer<Rgb<T>, Vec<T>>,
    sharpening: Sharpening,
    from: impl Fn(f32) -> T, // rounds down and stays in range, like `as`
) where
    T: image::Primitive + Into<f32>,
    Rgb<T>: image::Pixel<Subpixel = T>,
{
    let amount = sharpening.amount();
    let (width, height) = picture.dimensions();
    if amount == 0.0 {
        return;
    }
    let luma = |picture: &ImageBuffer<Rgb<T>, Vec<T>>, y: u32| -> Vec<f32> {
        let row = (0..width).map(|x| picture.get_pixel(x, y).0.map(Into::<f32>::into));
        row.map(|[r, g, b]| 0.2126 * r + 0.7152 * g + 0.0722 * b).collect()
    };
    // The row above is changed already, so remember what it was.
    let mut middle = luma(picture, 0);
    let mut above = middle.clone();
    for y in 0..height {
        let below = luma(picture, (y + 1).min(height - 1));
        let column = |x: usize| (above[x] + 2.0 * middle[x] + below[x]) / 4.0;
        for (x, now) in middle.iter().enumerate() {
            let (left, right) = (x.saturating_sub(1), (x + 1).min(width as usize - 1));
            let blurred = (column(left) + 2.0 * column(x) + column(right)) / 4.0;
            let more = amount * (now - blurred);
            for value in &mut picture.get_pixel_mut(x as u32, y).0 {
                *value = from((*value).into() + more + 0.5);
            }
        }
        above = std::mem::replace(&mut middle, below);
    }
}

/// Which of the old pixels make up each new one: the first of them and how much each counts.
type Weights = Vec<(usize, Vec<f32>)>;

/// How many rows of the photo are shrunk at a time. They have to be in memory, but only as wide as the new one.
const SHRUNK_ROWS: usize = 256;

/// Shrinks photos some rows at a time, on all cores, with the same filter as `image::imageops::resize`. That one needs a copy
/// of the photo in 32 bits.
struct Shrinker<T> {
    /// Rounds down and stays in range, like `as`.
    from: fn(f32) -> T,
    /// How many values a row of the photo has.
    width: usize,
    across: Weights,
    down: Weights,
    /// The last rows, already narrower.
    rows: VecDeque<Vec<f32>>,
    /// How many rows came before those.
    dropped: usize,
    row: usize,
    done: Vec<T>,
}

impl<T: Copy + Into<f32> + Send + Sync> Shrinker<T> {
    fn new(old: [u32; 2], to: [u32; 2], from: fn(f32) -> T) -> Self {
        Self {
            from,
            width: old[0] as usize * 3,
            across: weights(old[0], to[0]),
            down: weights(old[1], to[1]),
            rows: VecDeque::new(),
            dropped: 0,
            row: 0,
            done: Vec::with_capacity(to[0] as usize * to[1] as usize * 3),
        }
    }

    /// Whole rows of the photo, as many as there are.
    fn push(&mut self, rows: &[T]) {
        let Self { from, width, across, down, rows: old, dropped, row: next, done } = self;
        let (across, down) = (&*across, &*down);
        let narrow = |row: &[T]| {
            let pixels = row.as_chunks::<3>().0;
            let mut narrow = Vec::with_capacity(across.len() * 3);
            for (first, weights) in across {
                let mut sum = [0.0; 3];
                for (pixel, weight) in pixels[*first..].iter().zip(weights) {
                    for (sum, v) in sum.iter_mut().zip(pixel) {
                        *sum += (*v).into() * weight;
                    }
                }
                narrow.extend(sum);
            }
            narrow
        };
        let new: Vec<_> = rows.par_chunks(*width).map(narrow).collect();
        old.extend(new);

        // Every new row whose old ones are all there.
        let there = *dropped + old.len();
        let ready = down[*next..].iter().take_while(|(first, weights)| first + weights.len() <= there).count();
        let ready = &down[*next..*next + ready];
        let line = across.len() * 3;
        let start = done.len();
        done.resize(start + ready.len() * line, from(0.0));
        done[start..].par_chunks_mut(line).zip(ready).for_each_init(
            || vec![0.0; line],
            |sum, (to, (first, weights))| {
                sum.fill(0.0);
                for (row, weight) in old.range(first - *dropped..).zip(weights) {
                    sum.iter_mut().zip(row).for_each(|(sum, v)| *sum += v * weight);
                }
                to.iter_mut().zip(sum).for_each(|(to, sum)| *to = from(*sum + 0.5));
            },
        );
        *next += ready.len();
        // What the next one doesn't need, no later one does.
        let needed = down.get(*next).map_or(there, |(first, _)| (*first).min(there));
        old.drain(..needed - *dropped);
        *dropped = needed;
    }
}

fn weights(from: u32, to: u32) -> Weights {
    let lanczos = |x: f32| match x.abs() {
        0.0 => 1.0,
        3.0.. => 0.0,
        _ => 3.0 * (PI * x).sin() * (PI * x / 3.0).sin() / (PI * x).powi(2),
    };
    let ratio = from as f32 / to as f32;
    (0..to)
        .map(|i| {
            let middle = (i as f32 + 0.5) * ratio;
            let first = (middle - 3.0 * ratio).floor().max(0.0) as usize;
            let end = ((middle + 3.0 * ratio).ceil() as usize).min(from as usize);
            let weight = |i: usize| lanczos((i as f32 + 0.5 - middle) / ratio);
            let mut weights: Vec<f32> = (first..end).map(weight).collect();
            let sum: f32 = weights.iter().sum();
            weights.iter_mut().for_each(|w| *w /= sum);
            (first, weights)
        })
        .collect()
}

/// Writes a TIFF as the rows come in. EXIF is a small TIFF without a picture, so the file starts with
/// it: that way all places it mentions stay right. The pixels follow, then the list of contents
/// with the entries of both.
struct Tiff<W> {
    to: W,
    size: [u32; 2],
    big_endian: bool,
    entries: Vec<Entry>,
    /// The profile of the colors.
    icc: Option<Vec<u8>>,
    /// Where the pixels start.
    start: u32,
    written: u64,
}

/// Tag, then the entry as it is in the file.
type Entry = (u16, [u8; 12]);

/// The type of a TIFF entry.
const SHORT: u16 = 3;
const LONG: u16 = 4;
const BYTES: u16 = 7;

/// The tag with the profile of the colors.
const ICC: u16 = 34675;

impl<W: Write> Tiff<W> {
    /// Programs read this many rows at a time.
    const STRIP: u32 = 64;

    fn new(to: W, size: [u32; 2], exif: Option<&[u8]>, icc: Option<Vec<u8>>) -> Result<Self> {
        const EMPTY: &[u8] = b"II*\0\0\0\0\0";
        let (exif, big_endian, mut entries) = exif
            .and_then(|exif| exif_entries(exif).map(|(big, entries)| (exif, big, entries)))
            .unwrap_or((EMPTY, false, Vec::new()));
        // What describes the pixels comes from us.
        const PIXELS: [u16; 14] =
            [254, 255, 256, 257, 258, 259, 262, 273, 277, 278, 279, 284, 330, ICC];
        entries.retain(|(tag, _)| !PIXELS.contains(tag));
        let start = (exif.len() as u32).next_multiple_of(4);
        // Everything has to be within reach of 32 bits.
        let bytes = u64::from(size[0]) * u64::from(size[1]) * 6 + (1 << 24);
        ensure!(bytes <= u64::from(u32::MAX), "This photo is too large for a TIFF");
        let mut tiff = Self { to, size, big_endian, entries, icc, start, written: 0 };
        let contents = tiff.place(start + tiff.length() as u32);
        tiff.to.write_all(&exif[..4])?;
        tiff.to.write_all(&contents)?;
        tiff.to.write_all(&exif[8..])?;
        tiff.to.write_all(&[0; 4][..start as usize - exif.len()])?;
        Ok(tiff)
    }

    fn length(&self) -> u64 {
        u64::from(self.size[0]) * u64::from(self.size[1]) * 6
    }

    fn short(&self, v: u16) -> [u8; 2] {
        if self.big_endian { v.to_be_bytes() } else { v.to_le_bytes() }
    }

    fn place(&self, v: u32) -> [u8; 4] {
        if self.big_endian { v.to_be_bytes() } else { v.to_le_bytes() }
    }

    fn write(&mut self, pixels: &[u16]) -> Result<()> {
        if self.big_endian {
            for v in pixels {
                self.to.write_all(&v.to_be_bytes())?;
            }
        } else if cfg!(target_endian = "little") {
            self.to.write_all(bytemuck::cast_slice(pixels))?;
        } else {
            for v in pixels {
                self.to.write_all(&v.to_le_bytes())?;
            }
        }
        self.written += pixels.len() as u64 * 2;
        Ok(())
    }

    fn add(&mut self, tag: u16, kind: u16, count: u32, value: [u8; 4]) {
        let mut entry = [0; 12];
        entry[..2].copy_from_slice(&self.short(tag));
        entry[2..4].copy_from_slice(&self.short(kind));
        entry[4..8].copy_from_slice(&self.place(count));
        entry[8..].copy_from_slice(&value);
        self.entries.push((tag, entry));
    }

    fn finish(mut self) -> Result<()> {
        ensure!(self.written == self.length(), "The export came out incomplete");
        let [width, height] = self.size;
        let row = width * 6;
        let strips = height.div_ceil(Self::STRIP);
        let starts = (0..strips).map(|i| self.start + i * Self::STRIP * row);
        let lengths = (0..strips).map(|i| (height - i * Self::STRIP).min(Self::STRIP) * row);
        let starts: Vec<u8> = starts.flat_map(|v| self.place(v)).collect();
        let lengths: Vec<u8> = lengths.flat_map(|v| self.place(v)).collect();

        let one = |tiff: &Self, v| {
            let [a, b] = tiff.short(v);
            [a, b, 0, 0]
        };
        let (rgb, plain) = (one(&self, 2), one(&self, 1));
        self.add(256, LONG, 1, self.place(width));
        self.add(257, LONG, 1, self.place(height));
        self.add(259, SHORT, 1, plain); // not compressed
        self.add(262, SHORT, 1, rgb);
        self.add(277, SHORT, 1, one(&self, 3));
        self.add(278, LONG, 1, self.place(Self::STRIP));
        self.add(284, SHORT, 1, plain); // red, green and blue next to each other

        // Longer values follow the list, which has 12 bytes for each entry.
        let contents = self.start + self.length() as u32;
        let icc = self.icc.take().unwrap_or_default();
        let still = 3 + u32::from(!icc.is_empty());
        let bits_at = contents + 2 + (self.entries.len() as u32 + still) * 12 + 4;
        let starts_at = bits_at + 6;
        let lengths_at = starts_at + starts.len() as u32;
        self.add(258, SHORT, 3, self.place(bits_at));
        let (first, second) = match strips {
            // A single value is written in place.
            1 => (self.place(self.start), self.place(height * row)),
            _ => (self.place(starts_at), self.place(lengths_at)),
        };
        self.add(273, LONG, strips, first);
        self.add(279, LONG, strips, second);
        if !icc.is_empty() {
            self.add(ICC, BYTES, icc.len() as u32, self.place(lengths_at + lengths.len() as u32));
        }

        self.entries.sort_by_key(|(tag, _)| *tag);
        self.to.write_all(&self.short(self.entries.len() as u16))?;
        for (_, entry) in &self.entries {
            self.to.write_all(entry)?;
        }
        self.to.write_all(&[0; 4])?; // no other picture
        for _ in 0..3 {
            self.to.write_all(&self.short(16))?;
        }
        self.to.write_all(&starts)?;
        self.to.write_all(&lengths)?;
        self.to.write_all(&icc)?;
        Ok(self.to.flush()?)
    }
}

/// What an EXIF block says about the colors has to fit the export, not the camera's own picture.
fn set_color_space(exif: &mut [u8], space: Space) {
    const EXIF: u16 = 34665;
    const COLOR_SPACE: u16 = 40961;
    let Some((big_endian, root)) = exif_entries(exif) else { return };
    let number = |bytes: [u8; 4]| if big_endian { u32::from_be_bytes(bytes) } else { u32::from_le_bytes(bytes) };
    let Some((_, entry)) = root.iter().find(|(tag, _)| *tag == EXIF) else { return };
    let start = number([entry[8], entry[9], entry[10], entry[11]]);
    let Some(entries) = entries_at(exif, big_endian, start as usize) else { return };
    if let Some(i) = entries.iter().position(|(tag, _)| *tag == COLOR_SPACE) {
        // Anything else than sRGB is "not calibrated", and the profile says the rest.
        let value = if space == Space::Srgb { 1u16 } else { 0xffff };
        let at = start as usize + 2 + i * 12 + 8;
        exif[at..at + 2].copy_from_slice(&if big_endian { value.to_be_bytes() } else { value.to_le_bytes() });
    }
}

/// Takes out where a photo was taken: the list with that, what it says, and that there is one. The block stays as
/// long as it is, because places in it are counted from its start.
fn remove_location(exif: &mut Vec<u8>) {
    const GPS: u16 = 34853;
    let Some((big_endian, root)) = exif_entries(exif) else { return };
    let number = |bytes: &[u8]| {
        let bytes = bytes.try_into().expect("four of them");
        (if big_endian { u32::from_be_bytes(bytes) } else { u32::from_le_bytes(bytes) }) as usize
    };
    let clear = |exif: &mut Vec<u8>, from: usize, size: usize| {
        let end = from.saturating_add(size).min(exif.len());
        if from < end {
            exif[from..end].fill(0);
        }
    };
    for (_, entry) in root.iter().filter(|(tag, _)| *tag == GPS) {
        let start = number(&entry[8..12]);
        let entries = entries_at(exif, big_endian, start).unwrap_or_default();
        for (_, entry) in &entries {
            let kind = if big_endian { entry[3] } else { entry[2] };
            let each = match kind {
                3 | 8 => 2,
                4 | 9 | 11 => 4,
                5 | 10 | 12 => 8,
                _ => 1,
            };
            let size = number(&entry[4..8]).saturating_mul(each);
            if size > 4 {
                clear(exif, number(&entry[8..12]), size);
            }
        }
        // The number of entries, all of them, and where the next list would be.
        clear(exif, start, 2 + entries.len() * 12 + 4);
    }
    // The rest moves up.
    let start = number(&exif[4..8]);
    let kept: Vec<u8> = root.iter().filter(|(tag, _)| *tag != GPS).flat_map(|(_, entry)| *entry).collect();
    let end = start + 2 + root.len() * 12;
    let next: Vec<u8> = exif.get(end..end + 4).map_or_else(|| vec![0; 4], <[u8]>::to_vec);
    if kept.len() == root.len() * 12 {
        return;
    }
    let count = (kept.len() / 12) as u16;
    exif[start..start + 2].copy_from_slice(&if big_endian { count.to_be_bytes() } else { count.to_le_bytes() });
    let all = [kept, next].concat();
    exif[start + 2..start + 2 + all.len()].copy_from_slice(&all);
}

/// The first list of contents in an EXIF block, and whether its numbers are big-endian. The values
/// that don't fit in an entry stay where they are.
fn exif_entries(exif: &[u8]) -> Option<(bool, Vec<Entry>)> {
    let big_endian = match exif.get(..4)? {
        b"II*\0" => false,
        b"MM\0*" => true,
        _ => return None,
    };
    let start: [u8; 4] = exif.get(4..8)?.try_into().ok()?;
    let start = if big_endian { u32::from_be_bytes(start) } else { u32::from_le_bytes(start) } as usize;
    Some((big_endian, entries_at(exif, big_endian, start)?))
}

/// The list of contents that starts at `start`.
fn entries_at(exif: &[u8], big_endian: bool, start: usize) -> Option<Vec<Entry>> {
    let short = |at: usize| {
        let bytes = exif.get(at..at.checked_add(2)?)?.try_into().ok()?;
        Some(if big_endian { u16::from_be_bytes(bytes) } else { u16::from_le_bytes(bytes) })
    };
    let entry = |i: usize| {
        let at = start + 2 + i * 12;
        Some((short(at)?, exif.get(at..at + 12)?.try_into().ok()?))
    };
    (0..usize::from(short(start)?)).map(entry).collect()
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false, // the target doesn't exist yet
    }
}

/// The EXIF block of an ordinary picture. Its pixels are turned upright on loading, so the
/// orientation has to go.
fn picture_exif(path: &Path) -> Option<Vec<u8>> {
    let reader = image::ImageReader::open(path).ok()?;
    let mut decoder = reader.with_guessed_format().ok()?.into_decoder().ok()?;
    let mut exif = decoder.exif_metadata().ok()??;
    let _ = image::metadata::Orientation::remove_from_exif_chunk(&mut exif);
    Some(exif)
}

/// `DSC1.ARW` → `DSC1`. The second version of a photo is `DSC1-2`.
fn plain_stem(photo: &Path) -> String {
    let mut name = versions::file(photo).file_stem().unwrap_or_default().to_string_lossy().into_owned();
    if let Some(number) = versions::number(photo) {
        name.push_str(&format!("-{number}"));
    }
    name
}

/// Where to save what the user typed into the dialog. It has asked already if a file with that name may
/// be replaced, but not if the extension has to change.
pub fn typed_path(typed: PathBuf, format: Format) -> PathBuf {
    let extension = typed.extension().unwrap_or_default();
    if format.extensions().iter().any(|e| extension.eq_ignore_ascii_case(e)) {
        return typed;
    }
    free_path(&typed, format)
}

/// `wanted` with an extension that fits the format, and with a number if that is taken.
pub fn free_path(wanted: &Path, format: Format) -> PathBuf {
    let extension = wanted.extension().unwrap_or_default().to_string_lossy().into_owned();
    let is = |format: Format| format.extensions().iter().any(|e| extension.eq_ignore_ascii_case(e));
    let (stem, extension) = if is(format) {
        (wanted.file_stem(), extension.as_str())
    } else if Format::ALL.into_iter().any(is) {
        (wanted.file_stem(), format.extensions()[0])
    } else {
        (wanted.file_name(), format.extensions()[0]) // the dot is part of the name
    };
    let stem = stem.unwrap_or_default().to_string_lossy();
    (1..)
        .map(|n| match n {
            1 => wanted.with_file_name(format!("{stem}.{extension}")),
            n => wanted.with_file_name(format!("{stem}-{n}.{extension}")),
        })
        .find(|path| !path.exists())
        .expect("there is always a free number")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{crop::Crop, edits::Vignette, profile::Tags};

    fn free_name(folder: &Path, photo: &Path, format: Format) -> PathBuf {
        free_path(&Options { format, ..Default::default() }.path(folder, photo, 1), format)
    }

    #[test]
    fn names_are_made_of_words_and_what_is_known_about_the_photo() {
        let folder = folder("words");
        let photo = folder.join("_MG_1.jpg");
        let plain = image::RgbImage::from_pixel(8, 8, image::Rgb([90; 3]));
        std::fs::write(&photo, jpeg(&plain, 90, None).unwrap()).unwrap();
        let name = |name: &str, photo: &Path, number| {
            let options = Options { name: name.into(), ..Default::default() };
            options.path(&folder, photo, number).file_name().unwrap().to_string_lossy().into_owned()
        };
        for (template, expected) in [
            ("", "_MG_1.jpg"),
            ("Anna & Ben {number}", "Anna & Ben 007.jpg"),
            ("{number}_{name}", "007__MG_1.jpg"),
            ("{date} {name}", "no date _MG_1.jpg"),
            ("a/b\\c:{name}?. ", "a-b-c-_MG_1-.jpg"),
            (" . ", "_MG_1.jpg"),
            ("con", "_con.jpg"),
            ("LPT1.a", "_LPT1.a.jpg"),
            ("COM10", "COM10.jpg"),
            ("1.5 {nothing}", "1.5 {nothing}.jpg"),
        ] {
            assert_eq!(name(template, &photo, 7), expected, "{template}");
        }
        assert_eq!(name("{name}", Path::new("{number}.ARW"), 1234), "{number}.jpg");
        assert_eq!(name("{number}", &photo, 1234), "1234.jpg");
        assert_eq!(name(&"ä".repeat(300), &photo, 1), format!("{}.jpg", "ä".repeat(100)));
        // With a date.
        let sample = Path::new(env!("CARGO_MANIFEST_DIR")).join("samples/Sony_ILCE-7M4_14bit-lossless.ARW");
        if sample.exists() {
            let made = name("{date} {camera}", &sample, 1);
            assert!(made.starts_with("20") && made.ends_with(" Sony ILCE-7M4.jpg"), "{made}");
        }
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn exports_with_the_same_name_do_not_replace_each_other() {
        let folder = folder("same");
        let wanted = folder.join("Print.jpg");
        // All at once, like several windows.
        std::thread::scope(|scope| {
            for i in 0..16u8 {
                let wanted = &wanted;
                scope.spawn(move || {
                    let draft = Draft::write(wanted, |mut file| Ok(file.write_all(&[i])?)).unwrap();
                    draft.keep_free(wanted, Format::Jpeg).unwrap();
                });
            }
        });
        let files = std::fs::read_dir(&folder).unwrap().map(|file| std::fs::read(file.unwrap().path()).unwrap());
        let mut all: Vec<_> = files.flatten().collect();
        all.sort();
        assert_eq!(all, (0..16).collect::<Vec<u8>>());
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn other_color_spaces_look_the_same_and_say_what_they_are() {
        let Ok(gpu) = Gpu::headless() else {
            eprintln!("skipped: no graphics card");
            return;
        };
        let folder = folder("spaces");
        let photo = folder.join("photo.jpg");
        let block = exif_block(true);
        let plain = image::RgbImage::from_pixel(40, 30, image::Rgb([200, 60, 40]));
        std::fs::write(&photo, jpeg(&plain, 100, Some(&block)).unwrap()).unwrap();
        let shown = image::open(&photo).unwrap().to_rgb8().get_pixel(20, 15).0.map(|v| f32::from(v) / 255.0);
        for space in Space::ALL {
            let expected = space.display().map_or(shown, |display| display.show(shown)).map(|v| v * 255.0);
            for format in Format::ALL {
                let to = folder.join(format!("{}.{}", space.name(), format.extensions()[0]));
                // Shrinking takes another way through TIFFs.
                for long_edge in [None, Some(20)] {
                    let options = Options { format, space, quality: 100, long_edge, ..Default::default() };
                    export(&gpu, &mut None, &photo, &Edits::default(), &to, &options).unwrap();
                    let (icc, pixel) = if format == Format::Tiff {
                        let file = std::fs::read(&to).unwrap();
                        let ([width, _], pixels) = tiff_pixels(&file);
                        let at = (width as usize * 8 + 8) * 3;
                        let pixel = [0, 1, 2].map(|i| f32::from(pixels[at + i]) / 257.0);
                        (Tags::parse(&file).unwrap().bytes(ICC).map(<[u8]>::to_vec), pixel)
                    } else {
                        let mut decoder = image::ImageReader::open(&to).unwrap().into_decoder().unwrap();
                        let pixel = image::open(&to).unwrap().to_rgb8().get_pixel(8, 8).0;
                        (decoder.icc_profile().unwrap(), pixel.map(f32::from))
                    };
                    assert!(icc == space.icc(), "{space:?} {format:?}");
                    let same = pixel.iter().zip(expected).all(|(a, b)| (a - b).abs() < 2.5);
                    assert!(same, "{space:?} {format:?} {pixel:?} {expected:?}");
                }
            }
        }
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn strips_of_a_jpeg_have_the_pixels_of_one_piece() {
        let mut seed = 1u32;
        for size in [[1, 1], [70, 64], [70, 65], [333, 700], [16, 1300]] {
            let picture = RgbImage::from_fn(size[0], size[1], |x, y| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                Rgb([(x * 3 % 256) as u8, (y % 256) as u8, (seed >> 24) as u8])
            });
            for quality in [10, 85, 100] {
                let mut whole = Vec::new();
                let encoder = JpegEncoder::new_with_quality(&mut whole, quality);
                encoder.write_image(&picture, size[0], size[1], ExtendedColorType::Rgb8).unwrap();
                let (exif, icc) = (exif_block(true), Space::P3.icc());
                let mut joined = Vec::new();
                write_jpeg(&mut joined, &picture, quality, Some(&exif), icc.clone(), &|| true).unwrap();
                let read = |jpeg: &[u8]| image::load_from_memory(jpeg).unwrap().into_rgb8();
                assert!(read(&whole) == read(&joined), "{size:?} {quality}");
                let mut decoder = image::codecs::jpeg::JpegDecoder::new(std::io::Cursor::new(&joined)).unwrap();
                assert_eq!((decoder.exif_metadata().unwrap(), decoder.icc_profile().unwrap()), (Some(exif), icc));
            }
        }
        let picture = RgbImage::new(100, 1000);
        assert!(write_jpeg(&mut Vec::new(), &picture, 90, None, None, &|| false).is_err(), "it can be stopped");
        assert!(write_jpeg(&mut Vec::new(), &RgbImage::new(1, 70_000), 90, None, None, &|| true).is_err());
    }

    /// `LATENT_PHOTOS="FILE|FILE"`, raws. Needs the AI models.
    #[test]
    #[ignore = "needs photos"]
    fn what_the_ai_has_done_is_not_done_again() {
        let gpu = Gpu::headless().unwrap();
        let folder = folder("clean");
        let options = Options::default();
        for photo in std::env::var("LATENT_PHOTOS").unwrap().split('|').map(Path::new) {
            let edits = Edits { ai_denoise: 80.0, exposure: 0.3, ..Default::default() };
            let run = |clean: Option<wgpu::Texture>| {
                let start = std::time::Instant::now();
                let job = Job { options: &options, beside: &folder.join("a.jpg"), wanted: &|| true };
                let mut loaded = job.load(photo).unwrap();
                loaded.clean = clean;
                let drawn = job.draw(&gpu, &mut None, loaded, &edits).unwrap();
                let draft = job.finish(drawn).unwrap();
                (std::fs::read(&draft.0).unwrap(), start.elapsed().as_secs_f32())
            };
            let negative = Negative::new(RawFile::open(photo).unwrap().decode().unwrap()).unwrap();
            let model = Model::for_photo(&negative).unwrap();
            let clean = Denoiser::load(&gpu, model).unwrap().run(&negative, &|_| true).unwrap().unwrap();
            let open = gpu.with_denoised(&gpu.upload_raw(&negative).unwrap(), clean).unwrap();
            let ((again, slow), (reused, quick)) = (run(None), run(open.clean_copy(&gpu).unwrap()));
            println!("{}: {slow:.1} s, now {quick:.2} s", photo.display());
            assert!(again == reused, "{}", photo.display());
        }
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn exif_says_which_colors() {
        for big_endian in [false, true] {
            let place = |v: u32| if big_endian { v.to_be_bytes() } else { v.to_le_bytes() };
            let short = |v: u16| if big_endian { v.to_be_bytes() } else { v.to_le_bytes() };
            let entry = |tag: u16, kind: u16, value: [u8; 4]| [&short(tag)[..], &short(kind), &place(1), &value].concat();
            let two = short(2);
            let exif = [
                if big_endian { b"MM\0*" } else { b"II*\0" }, &place(8)[..],
                &short(1), &entry(34665, 4, place(26)), &[0; 4],
                &short(1), &entry(40961, 3, [two[0], two[1], 0, 0]), &[0; 4],
            ].concat();
            for (space, expected) in [(Space::Srgb, 1), (Space::P3, 0xffff)] {
                let mut changed = exif.clone();
                set_color_space(&mut changed, space);
                assert_eq!(changed[36..38], short(expected));
                assert_eq!((&changed[..36], &changed[38..]), (&exif[..36], &exif[38..]));
            }
            // Nothing happens to a damaged one.
            for end in 0..exif.len() {
                set_color_space(&mut exif[..end].to_vec(), Space::P3);
            }
        }
    }

    fn folder(name: &str) -> PathBuf {
        let path =
            std::env::temp_dir().join(format!("latent-export-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn existing_exports_are_not_replaced() {
        let folder = folder("names");
        let photo = Path::new("DSC1.ARW");
        for expected in ["DSC1.jpg", "DSC1-2.jpg", "DSC1-3.jpg"] {
            let path = free_name(&folder, photo, Format::Jpeg);
            assert_eq!(path, folder.join(expected));
            std::fs::write(path, b"").unwrap();
        }
        assert_eq!(free_name(&folder, photo, Format::Png), folder.join("DSC1.png"));
        assert_eq!(free_name(&folder, photo, Format::Tiff), folder.join("DSC1.tif"));
        for (typed, format, expected) in [
            ("DSC1.jpg", Format::Jpeg, "DSC1-4.jpg"),
            ("DSC1.jpg", Format::Tiff, "DSC1.tif"),
            ("new.TIFF", Format::Tiff, "new.TIFF"),
            ("new", Format::Png, "new.png"),
            ("1.5 seconds", Format::Jpeg, "1.5 seconds.jpg"),
        ] {
            assert_eq!(free_path(&folder.join(typed), format), folder.join(expected));
        }
        let typed = |name: &str, format| typed_path(folder.join(name), format);
        assert_eq!(typed("DSC1.JPG", Format::Jpeg), folder.join("DSC1.JPG"), "the user said yes");
        std::fs::write(folder.join("DSC1.tif"), b"").unwrap();
        assert_eq!(typed("DSC1.jpg", Format::Tiff), folder.join("DSC1-2.tif"));
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn exports_the_crop_at_the_chosen_size_and_never_over_the_original() {
        let Ok(gpu) = Gpu::headless() else {
            eprintln!("skipped: no graphics card");
            return;
        };
        let folder = folder("size");
        let photo = folder.join("a.jpg");
        let pixels = image::RgbImage::from_pixel(400, 200, image::Rgb([200, 120, 40]));
        pixels.save(&photo).unwrap();
        let original = std::fs::read(&photo).unwrap();
        let edits = Edits {
            crop: Crop {
                rect: [0.0, 0.0, 0.5, 0.5],
                ..Default::default()
            },
            ..Default::default()
        };
        let options = Options {
            long_edge: Some(100),
            ..Default::default()
        };
        assert!(export(&gpu, &mut None, &photo, &edits, &photo, &options).is_err());
        let mut results = Vec::new();
        for format in Format::ALL {
            let to = free_name(&folder, &photo, format);
            export(&gpu, &mut None, &photo, &edits, &to, &Options { format, ..options.clone() }).unwrap();
            let file = std::fs::read(&to).unwrap();
            results.push(match format {
                Format::Tiff => {
                    let (size, pixels) = tiff_pixels(&file);
                    let pixels = pixels.iter().map(|v| (v / 257) as u8).collect();
                    RgbImage::from_raw(size[0], size[1], pixels).unwrap()
                }
                _ => image::load_from_memory(&file).unwrap().into_rgb8(),
            });
        }
        let untouched = std::fs::read(&photo).unwrap() == original;
        std::fs::remove_dir_all(&folder).unwrap();
        assert!(untouched);
        for result in results {
            assert_eq!(result.dimensions(), (100, 50));
            let middle = result.get_pixel(50, 25).0;
            assert!(
                middle
                    .iter()
                    .zip([200, 120, 40])
                    .all(|(a, b)| a.abs_diff(b) <= 3),
                "{middle:?}"
            );
        }
    }

    #[test]
    fn unwanted_photos_stop_in_the_middle_of_a_file() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let folder = folder("stop");
        let picture = detail(1500, 1000);
        // With one core for each strip of the photo, all of them have asked before the first is refused.
        let two = rayon::ThreadPoolBuilder::new().num_threads(2).build().unwrap();
        for format in [Format::Jpeg, Format::Png] {
            for max_kb in [None, Some(200)] {
                let asked = AtomicUsize::new(0);
                let wanted = || asked.fetch_add(1, Ordering::Relaxed) < 3;
                let options = Options { format, max_kb, ..Default::default() };
                let job = Job { options: &options, beside: &folder.join("a"), wanted: &wanted };
                let drawn = Drawn { pixels: Pixels::Rgb8(picture.clone()), exif: None };
                assert!(two.install(|| job.finish(drawn)).is_err());
                assert!(asked.into_inner() < 10, "it ends at once");
                assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0);
            }
        }
        std::fs::remove_dir_all(&folder).unwrap();
    }

    /// Size and pixels of one of our TIFFs.
    fn tiff_pixels(file: &[u8]) -> ([u32; 2], Vec<u16>) {
        let tags = Tags::parse(file).unwrap();
        let all = |tag| tags.integers(tag).unwrap();
        assert_eq!((all(258), all(259), all(262), all(277)), (vec![16; 3], vec![1], vec![2], vec![3]));
        assert!(tags.integers(330).is_none());
        let pixel = |bytes: &[u8]| match file[0] {
            b'I' => u16::from_le_bytes([bytes[0], bytes[1]]),
            _ => u16::from_be_bytes([bytes[0], bytes[1]]),
        };
        let strips = all(273).into_iter().zip(all(279));
        let pixels = strips.flat_map(|(at, length)| file[at..at + length].chunks(2).map(pixel));
        ([all(256)[0] as u32, all(257)[0] as u32], pixels.collect())
    }

    /// An EXIF block with a name that is too long for its entry, and an entry that TIFFs have, too.
    fn exif_block(big_endian: bool) -> Vec<u8> {
        let short = |v: u16| if big_endian { v.to_be_bytes() } else { v.to_le_bytes() };
        let long = |v: u32| if big_endian { v.to_be_bytes() } else { v.to_le_bytes() };
        let mut block = if big_endian { b"MM\0*".to_vec() } else { b"II*\0".to_vec() };
        block.extend(long(8));
        block.extend(short(2));
        for (tag, kind, count, value) in [(256, LONG, 1, 7), (271, 2, 11, 38)] {
            block.extend([short(tag), short(kind)].concat());
            block.extend([long(count), long(value)].concat());
        }
        block.extend(long(0));
        block.extend(b"Test Maker\0"); // an odd length
        block
    }

    #[test]
    fn nobody_learns_where_it_was() {
        for big_endian in [false, true] {
            let short = |v: u16| if big_endian { v.to_be_bytes() } else { v.to_le_bytes() }.to_vec();
            let long = |v: u32| if big_endian { v.to_be_bytes() } else { v.to_le_bytes() }.to_vec();
            let entry = |tag: u16, kind: u16, count: u32, value: Vec<u8>| [short(tag), short(kind), long(count), value].concat();
            // The maker, where the location is, and something after that. Then the list of the location.
            let root = [short(3), entry(271, 2, 11, long(50)), entry(34853, 4, 1, long(62)), entry(40000, 4, 1, long(7)), long(0)].concat();
            let location = [short(2), entry(1, 2, 2, b"N\0\0\0".to_vec()), entry(2, 5, 3, long(92)), long(0)].concat();
            let degrees = [47u32, 1, 22, 1, 987, 100].map(long).concat();
            let head = if big_endian { b"MM\0*" } else { b"II*\0" };
            let block = [&head[..], &long(8), &root, b"Test Maker\0\0", &location, &degrees].concat();
            assert_eq!(block.len(), 116);
            let mut changed = block.clone();
            remove_location(&mut changed);
            assert_eq!(changed.len(), block.len());
            let tags = Tags::parse(&changed).unwrap();
            assert_eq!(tags.bytes(271).unwrap(), b"Test Maker\0");
            assert_eq!(tags.integers(40000).unwrap(), [7]);
            assert!(tags.integers(34853).is_none());
            assert!(changed[62..].iter().all(|byte| *byte == 0), "{:?}", &changed[62..]);
            // Without one nothing changes, and broken files do no harm.
            let mut again = changed.clone();
            remove_location(&mut again);
            assert_eq!(again, changed);
            for end in 0..block.len() {
                remove_location(&mut block[..end].to_vec());
            }
        }
    }

    #[test]
    fn tiffs_keep_the_exif_and_every_row() {
        for exif in [None, Some(exif_block(false)), Some(exif_block(true)), Some(vec![1, 2, 3])] {
            for height in [1, 64, 65, 200] {
                let pixels: Vec<u16> = (0..5 * height * 3).map(|v| (v * 21) as u16).collect();
                let mut file = Vec::new();
                let mut tiff = Tiff::new(&mut file, [5, height], exif.as_deref(), None).unwrap();
                pixels.chunks(5 * 3 * 50).for_each(|rows| tiff.write(rows).unwrap());
                tiff.finish().unwrap();
                assert!(tiff_pixels(&file) == ([5, height], pixels));
                let maker = Tags::parse(&file).unwrap().bytes(271).map(<[u8]>::to_vec);
                let known = exif.as_ref().is_some_and(|exif| exif.len() > 3);
                assert_eq!(maker, known.then(|| b"Test Maker\0".to_vec()));
            }
        }
        let mut short = Tiff::new(Vec::new(), [5, 5], None, None).unwrap();
        short.write(&[0; 15]).unwrap();
        assert!(short.finish().is_err());
    }

    #[test]
    fn every_format_has_the_exif_and_the_same_colors_and_tiffs_have_finer_ones() {
        let Ok(gpu) = Gpu::headless() else {
            eprintln!("skipped: no graphics card");
            return;
        };
        let folder = folder("formats");
        let photo = folder.join("a.jpg");
        // Taller than two strips.
        let pixels = RgbImage::from_fn(300, 600, |x, _| Rgb([150, 60 + (x / 4) as u8, 90]));
        std::fs::write(&photo, jpeg(&pixels, 95, Some(&exif_block(true))).unwrap()).unwrap();
        let edits = Edits {
            vignette: Vignette { amount: -60.0, ..Default::default() },
            ..Default::default()
        };
        let files = Format::ALL.map(|format| {
            let to = free_name(&folder, &photo, format);
            let options = Options { format, quality: 100, ..Default::default() };
            export(&gpu, &mut None, &photo, &edits, &to, &options).unwrap();
            assert!(picture_exif(&to).is_some() || format == Format::Tiff);
            std::fs::read(&to).unwrap()
        });
        std::fs::remove_dir_all(&folder).unwrap();
        for file in &files {
            assert!(file.windows(10).any(|text| text == b"Test Maker"));
        }
        let [jpeg, png] = [&files[0], &files[1]]
            .map(|file| image::load_from_memory(file).unwrap().into_rgb8());
        let (size, deep) = tiff_pixels(&files[2]);
        assert_eq!((jpeg.dimensions(), png.dimensions(), size), ((300, 600), (300, 600), [300, 600]));
        let apart = |other: &RgbImage| {
            let apart = other.iter().zip(&deep).map(|(a, b)| (f32::from(*a) - f32::from(*b) / 257.0).abs());
            apart.fold(0.0, f32::max)
        };
        assert!(apart(&png) < 0.6, "{}", apart(&png));
        assert!(apart(&jpeg) < 12.0, "{}", apart(&jpeg));
        let mut reds: Vec<u16> = deep.iter().step_by(3).copied().collect();
        reds.sort_unstable();
        reds.dedup();
        assert!(reds.len() > 1000, "only {} levels", reds.len());
    }

    /// Fine detail that shrinks and compresses like a photo.
    fn detail(width: u32, height: u32) -> RgbImage {
        let mut seed = 1u32;
        RgbImage::from_fn(width, height, |x, y| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let wave = ((x as f32 / 9.0).sin() + (y as f32 / 23.0).cos()) * 50.0 + 120.0;
            Rgb([0, 10, 20].map(|v| (wave + v as f32 + (seed >> 28) as f32) as u8))
        })
    }

    #[test]
    fn shrinking_rows_is_the_same_as_shrinking_all_at_once() {
        let photo = image::DynamicImage::from(detail(301, 200)).into_rgb16();
        for size in [[150, 100], [299, 199], [40, 27], [1, 1]] {
            let filter = image::imageops::FilterType::Lanczos3;
            let expected = image::imageops::resize(&photo, size[0], size[1], filter);
            let mut shrinker = Shrinker::new([301, 200], size, |v| v as u16);
            photo.chunks(301 * 3 * 7).for_each(|rows| shrinker.push(rows));
            assert_eq!(shrinker.done.len(), expected.len());
            let apart = shrinker.done.iter().zip(expected.iter()).map(|(a, b)| a.abs_diff(*b));
            assert!(apart.max().unwrap() <= 2, "{size:?}");
        }
    }

    #[test]
    fn a_size_limit_gives_the_best_quality_that_fits_in_few_attempts() {
        let photo = detail(2400, 1300);
        let part = sample(&photo);
        assert!(part.width() * part.height() < 1_500_000);
        let small = |quality| Ok(jpeg(&part, quality, None)?.len());
        // Every quality takes a while, so do them at the same time.
        let sizes: Vec<usize> = {
            use rayon::prelude::*;
            (1..=100u8).into_par_iter().map(|q| jpeg(&photo, q, None).unwrap().len()).collect()
        };
        for limit in [sizes[0], sizes[4] + 1, sizes[40], sizes[60] - 1, sizes[88], sizes[98], 10_000_000] {
            let count = std::cell::Cell::new(0);
            let encode = |quality| {
                count.set(count.get() + 1);
                jpeg(&photo, quality, None)
            };
            let file = best_within(limit, small, encode).unwrap();
            let best = sizes.iter().filter(|size| **size <= limit).max().unwrap();
            assert_eq!(file.len(), *best, "at most {limit}");
            assert!(count.get() <= 5, "{} attempts for {limit}", count.get());
        }
        assert!(best_within(sizes[0] - 1, small, |quality| jpeg(&photo, quality, None)).is_err());
    }

    #[test]
    fn sharpening_only_changes_photos_that_were_shrunk() {
        let Ok(gpu) = Gpu::headless() else {
            eprintln!("skipped: no graphics card");
            return;
        };
        let folder = folder("sharp");
        let photo = folder.join("a.png");
        detail(600, 400).save(&photo).unwrap();
        for format in Format::ALL {
            let file = |long_edge, sharpening| {
                let to = free_name(&folder, &photo, format);
                let options = Options { format, long_edge, sharpening, ..Default::default() };
                export(&gpu, &mut None, &photo, &Edits::default(), &to, &options).unwrap();
                std::fs::read(&to).unwrap()
            };
            let full = file(None, Sharpening::Off);
            assert!(full == file(None, Sharpening::Strong));
            assert!(full == file(Some(600), Sharpening::Strong));
            let small = file(Some(300), Sharpening::Off);
            assert!(small != file(Some(300), Sharpening::Standard));
        }
        std::fs::remove_dir_all(&folder).unwrap();

        let flat = RgbImage::from_pixel(9, 9, Rgb([10, 200, 255]));
        let mut same = flat.clone();
        sharpen(&mut same, Sharpening::Strong, |v| v as u8);
        assert!(same == flat);
        // Edges become steeper, by the same amount in all colors, and nothing overflows.
        let edge = RgbImage::from_fn(9, 9, |x, _| if x < 4 { Rgb([20, 60, 70]) } else { Rgb([250, 160, 170]) });
        let [standard, strong] = [Sharpening::Standard, Sharpening::Strong].map(|sharpening| {
            let mut picture = edge.clone();
            sharpen(&mut picture, sharpening, |v| v as u8);
            let ([_, dark, blue], [red, bright, _]) = (picture[(3, 4)].0, picture[(4, 4)].0);
            assert!(blue - dark == 10 && red >= 250);
            bright - dark
        });
        assert!(100 < standard && standard < strong, "{standard} {strong}");
    }
}

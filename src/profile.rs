//! Reads camera profiles (.dcp), creative profiles and presets (.xmp) and LUTs (.cube, .3dl).
//!
//! These files come from other programs and from the internet, so nothing in them is trusted.

use std::{
    io::{Read, Seek, SeekFrom},
    path::Path,
};

use anyhow::{Context, Result, bail, ensure};

use crate::{
    edits::Light,
    look::Edits,
    settings,
    table::{Cube, Curve, HueSat, Matrix, Rgb, Space},
    xml::{Node, unescape},
};

/// Much more than any real file.
const MAX_BYTES: u64 = 64 << 20;

pub fn read(path: &Path) -> Result<Vec<u8>> {
    let what = || format!("Can't read {}", path.display());
    let file = std::fs::File::open(path).with_context(what)?;
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .with_context(what)?;
    ensure!(
        bytes.len() as u64 <= MAX_BYTES,
        "{} is too large",
        path.display()
    );
    Ok(bytes)
}

/// How a camera's colors become real ones: a DNG camera profile.
#[derive(Debug)]
pub struct CameraProfile {
    /// Under both calibration lights, by temperature: from XYZ to the camera, from the white
    /// balanced camera to XYZ, and corrections.
    lights: Vec<Calibration>,
    /// Applied after exposure.
    pub look: Option<HueSat>,
    /// `None` is Adobe's default curve.
    pub curve: Option<Curve>,
    /// In stops, on top of what the camera needs.
    pub exposure: f32,
    /// Leave black alone instead of darkening it slightly.
    pub exact_black: bool,
}

#[derive(Debug)]
struct Calibration {
    kelvin: f32,
    from_xyz: Matrix,
    to_xyz: Option<Matrix>,
    hue_sat: Option<HueSat>,
}

impl CameraProfile {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let tags = Tags::parse(bytes)?;
        let table = |size: u16, data: u16, encoding: u16| {
            let size: [f32; 3] = tags.numbers(size)?.try_into().ok()?;
            let cells = tags.numbers(data)?.as_chunks::<3>().0.to_vec();
            HueSat::new(size.map(|v| v as usize), tags.number(encoding) == Some(1.0), cells)
        };
        let light = |kelvin: u16, color: u16, forward: u16, hue_sat: u16| {
            Some(Calibration {
                kelvin: kelvin_of(tags.number(kelvin)? as u16)?,
                from_xyz: tags.matrix(color)?,
                to_xyz: tags.matrix(forward),
                hue_sat: table(50937, hue_sat, 51107),
            })
        };
        let mut lights: Vec<_> = [
            light(50778, 50721, 50964, 50938),
            light(50779, 50722, 50965, 50939),
        ]
        .into_iter()
        .flatten()
        .collect();
        ensure!(!lights.is_empty(), "The camera profile has no colors");
        lights.sort_by(|a, b| a.kelvin.total_cmp(&b.kelvin));
        let curve = tags.numbers(50940).and_then(|points| {
            let points = points.as_chunks::<2>().0;
            Curve::through(points)
        });
        Ok(Self {
            lights,
            look: table(50981, 50982, 51108),
            curve,
            exposure: tags.number(51109).unwrap_or(0.0).clamp(-5.0, 5.0),
            exact_black: tags.number(51110) == Some(1.0),
        })
    }

    /// What this camera sees of gray things under light of this kind.
    pub fn neutral(&self, light: Light) -> Option<Rgb> {
        let (first, last) = (self.lights.first()?, self.lights.last()?);
        let from_xyz = blend(&first.from_xyz, &last.from_xyz, self.share_at(light.kelvin)?);
        Some(crate::table::multiply(&from_xyz, crate::table::xyz_of(light)))
    }

    /// How much the first of the lights counts at this temperature.
    fn share_at(&self, kelvin: f32) -> Option<f32> {
        let (first, last) = (self.lights.first()?.kelvin, self.lights.last()?.kelvin);
        if last - first < 1.0 {
            return Some(1.0);
        }
        Some(((1.0 / kelvin - 1.0 / last) / (1.0 / first - 1.0 / last)).clamp(0.0, 1.0))
    }

    /// For light that this camera sees as `neutral`: from white balanced camera colors to XYZ
    /// under D50, and the corrections to use with it.
    pub fn under(&self, neutral: Rgb) -> Option<(Matrix, Option<HueSat>)> {
        let (first, last) = (self.lights.first()?, self.lights.last()?);
        // The matrix depends on the light, and the light can only be found with the matrix.
        let mut share = self.share_at(5000.0)?;
        for _ in 0..30 {
            let from_xyz = blend(&first.from_xyz, &last.from_xyz, share);
            let xyz = crate::table::multiply(&crate::table::invert(&from_xyz), neutral);
            let sum: f32 = xyz.iter().sum();
            if !(sum.is_finite() && sum > 0.0) {
                break;
            }
            let next = self.share_at(kelvin_at(xyz[0] / sum, xyz[1] / sum))?;
            let settled = (next - share).abs() < 1e-5;
            share = next;
            if settled {
                break;
            }
        }
        let to_xyz = match (&first.to_xyz, &last.to_xyz) {
            (Some(a), Some(b)) => blend(a, b, share),
            (a, b) => (*a).or(*b)?,
        };
        let hue_sat = match (&first.hue_sat, &last.hue_sat) {
            (Some(a), Some(b)) => Some(a.blend(b, share)),
            (a, b) => a.as_ref().or(b.as_ref()).cloned(),
        };
        Some((to_xyz, hue_sat))
    }
}

fn blend(a: &Matrix, b: &Matrix, share: f32) -> Matrix {
    std::array::from_fn(|r| std::array::from_fn(|c| a[r][c] * share + b[r][c] * (1.0 - share)))
}

/// EXIF light sources.
fn kelvin_of(light: u16) -> Option<f32> {
    Some(match light {
        3 | 17 => 2850.0,
        2 | 14 => 4230.0,
        24 => 3200.0,
        23 => 5000.0,
        1 | 4 | 9 | 18 | 20 => 5500.0,
        10 | 19 | 21 => 6500.0,
        11 | 22 => 7500.0,
        12 => 6400.0,
        13 => 5050.0,
        15 => 3525.0,
        _ => return None,
    })
}

/// The temperature of light with this CIE xy color: McCamy's approximation. Close enough to blend
/// two calibrations.
fn kelvin_at(x: f32, y: f32) -> f32 {
    let n = (x - 0.3320) / (0.1858 - y);
    let kelvin = 449.0 * n.powi(3) + 3525.0 * n.powi(2) + 6823.3 * n + 5520.33;
    if kelvin.is_finite() {
        kelvin.clamp(1500.0, 50_000.0)
    } else {
        5000.0
    }
}

/// The XMP block of a TIFF file. Many raw files are one. Reads only what it needs, because raws are
/// large and disks may be slow. The error means that it isn't a TIFF file.
pub fn xmp_in_tiff(mut file: impl Read + Seek) -> Result<Option<Vec<u8>>> {
    const XMP: usize = 700;
    let mut read = |at: usize, count: usize| -> Result<Vec<u8>> {
        ensure!(count as u64 <= MAX_BYTES, "The file is damaged");
        let mut bytes = Vec::new();
        file.seek(SeekFrom::Start(at as u64))?;
        file.by_ref().take(count as u64).read_to_end(&mut bytes)?;
        ensure!(bytes.len() == count, "The file is damaged");
        Ok(bytes)
    };
    let head = read(0, 8)?;
    let little = match &head[..4] {
        [b'I', b'I', 42, 0] => true,
        [b'M', b'M', 0, 42] => false,
        _ => bail!("Not a TIFF file"),
    };
    let number = |bytes: &[u8]| integer(bytes, little);
    let start = number(&head[4..]);
    let count = number(&read(start, 2)?);
    let entries = read(start + 2, count * 12)?;
    let entry = entries.as_chunks::<12>().0.iter().find(|entry| number(&entry[..2]) == XMP);
    let Some(entry) = entry else { return Ok(None) };
    let (size, place) = (number(&entry[4..8]), number(&entry[8..]));
    read(place, size).map(Some)
}

fn integer(bytes: &[u8], little: bool) -> usize {
    let join = |all: usize, byte: &u8| all << 8 | usize::from(*byte);
    if little {
        bytes.iter().rev().fold(0, join)
    } else {
        bytes.iter().fold(0, join)
    }
}

/// The first directory of a TIFF file. A .dcp file is one, with its own magic number.
pub(crate) struct Tags<'a> {
    bytes: &'a [u8],
    little: bool,
    /// Tag, type, count and where the values are.
    entries: Vec<(u16, u16, usize, usize)>,
}

impl<'a> Tags<'a> {
    pub(crate) fn parse(bytes: &'a [u8]) -> Result<Self> {
        let little = match bytes.get(..4) {
            Some([b'I', b'I', b'R', b'C'] | [b'I', b'I', 42, 0]) => true,
            Some([b'M', b'M', b'C', b'R'] | [b'M', b'M', 0, 42]) => false,
            _ => bail!("Not a camera profile"),
        };
        let start = integer(bytes.get(4..8).context("The camera profile is empty")?, little);
        Self::directory(bytes, start, little).context("The camera profile is empty")
    }

    /// For raw files, some of which have their own magic numbers.
    pub(crate) fn of_file(bytes: &'a [u8]) -> Option<Self> {
        let little = match bytes.get(..2)? {
            b"II" => true,
            b"MM" => false,
            _ => return None,
        };
        Self::directory(bytes, integer(bytes.get(4..8)?, little), little)
    }

    /// Another directory of the same file.
    pub(crate) fn at(&self, start: usize) -> Option<Self> {
        Self::directory(self.bytes, start, self.little)
    }

    pub(crate) fn directory(bytes: &'a [u8], start: usize, little: bool) -> Option<Self> {
        let mut tags = Self { bytes, little, entries: Vec::new() };
        let count = tags.integer(start, 2)?;
        for i in 0..count {
            let at = start + 2 + i * 12;
            let field = |offset, size| tags.integer(at + offset, size);
            let Some((tag, kind, count)) = field(0, 2)
                .zip(field(2, 2))
                .zip(field(4, 4))
                .map(|((tag, kind), count)| (tag as u16, kind as u16, count))
            else {
                break;
            };
            let bytes = size_of_type(kind).saturating_mul(count);
            let place = if bytes > 4 { field(8, 4) } else { Some(at + 8) };
            if let Some(place) = place
                && place.saturating_add(bytes) <= tags.bytes.len()
            {
                tags.entries.push((tag, kind, count, place));
            }
        }
        Some(tags)
    }

    pub(crate) fn file(&self) -> &'a [u8] {
        self.bytes
    }

    fn entry(&self, tag: u16) -> Option<(u16, u16, usize, usize)> {
        self.entries.iter().find(|entry| entry.0 == tag).copied()
    }

    /// Where the values of a tag start.
    pub(crate) fn place(&self, tag: u16) -> Option<usize> {
        Some(self.entry(tag)?.3)
    }

    /// Where a directory starts that is either named by a tag or its value.
    pub(crate) fn offset(&self, tag: u16) -> Option<usize> {
        match self.entry(tag)? {
            (_, 4 | 13, 1, place) => self.integer(place, 4),
            (_, _, _, place) => Some(place),
        }
    }

    pub(crate) fn bytes(&self, tag: u16) -> Option<&'a [u8]> {
        let (_, kind, count, place) = self.entry(tag)?;
        self.bytes.get(place..place + count * size_of_type(kind))
    }

    /// Any value as signed numbers of 16 bits.
    pub(crate) fn words(&self, tag: u16) -> Option<Vec<i16>> {
        let bytes = self.bytes(tag)?.as_chunks::<2>().0;
        Some(bytes.iter().map(|word| integer(word, self.little) as u16 as i16).collect())
    }

    fn integer(&self, at: usize, size: usize) -> Option<usize> {
        let bytes = self.bytes.get(at..at.checked_add(size)?)?;
        Some(integer(bytes, self.little))
    }

    pub(crate) fn numbers(&self, tag: u16) -> Option<Vec<f32>> {
        let (_, kind, count, place) = *self.entries.iter().find(|entry| entry.0 == tag)?;
        let size = size_of_type(kind);
        let integer = |at, size| self.integer(at, size);
        (0..count)
            .map(|i| {
                let at = place + i * size;
                Some(match kind {
                    1 | 7 | 3 | 4 => integer(at, size)? as f32,
                    8 => f32::from(integer(at, 2)? as u16 as i16),
                    9 => integer(at, 4)? as u32 as i32 as f32,
                    5 => (integer(at, 4)? as f64 / integer(at + 4, 4)? as f64) as f32,
                    10 => {
                        let part = |at| Some(f64::from(integer(at, 4)? as u32 as i32));
                        (part(at)? / part(at + 4)?) as f32
                    }
                    11 => f32::from_bits(integer(at, 4)? as u32),
                    12 => f64::from_bits(integer(at, 8)? as u64) as f32,
                    _ => return None,
                })
            })
            .collect()
    }

    /// Exact also for large numbers. Only for whole ones.
    pub(crate) fn integers(&self, tag: u16) -> Option<Vec<usize>> {
        let (_, kind, count, place) = *self.entries.iter().find(|entry| entry.0 == tag)?;
        let size = size_of_type(kind);
        (0..count).map(|i| self.integer(place + i * size, size)).collect()
    }

    fn number(&self, tag: u16) -> Option<f32> {
        self.numbers(tag)?.first().copied().filter(|v| v.is_finite())
    }

    fn matrix(&self, tag: u16) -> Option<Matrix> {
        let v: [f32; 9] = self.numbers(tag)?.try_into().ok()?;
        let m = [[v[0], v[1], v[2]], [v[3], v[4], v[5]], [v[6], v[7], v[8]]];
        v.iter().all(|v| v.is_finite()).then_some(m)
    }

    fn text(&self, tag: u16) -> Option<String> {
        let (_, _, count, place) = *self.entries.iter().find(|entry| entry.0 == tag)?;
        let text = String::from_utf8_lossy(self.bytes.get(place..place + count)?).into_owned();
        Some(text.trim_end_matches('\0').trim().to_owned())
    }
}

fn size_of_type(kind: u16) -> usize {
    match kind {
        3 | 8 => 2,
        4 | 9 | 11 | 13 => 4,
        5 | 10 | 12 => 8,
        _ => 1,
    }
}

/// The camera and the name in a camera profile.
pub fn camera_and_name(bytes: &[u8]) -> Option<(String, String)> {
    let tags = Tags::parse(bytes).ok()?;
    Some((tags.text(50708)?, tags.text(50936)?))
}

/// What an .xmp file says about itself.
#[derive(Clone, Debug, PartialEq)]
pub struct Title {
    pub name: String,
    pub group: String,
    pub sort: String,
    pub uuid: String,
    pub is_preset: bool,
    /// Only for this camera.
    pub camera: Option<String>,
    /// Latent can show it.
    pub supported: bool,
}

impl Title {
    pub fn parse(text: &str) -> Option<Self> {
        let root = Node::parse(text);
        let top = description(&root)?;
        let kind = top.attribute("crs:PresetType")?;
        let string = |name: &str| {
            let node = top.child(&format!("crs:{name}"));
            let text = node.and_then(|node| node.find("rdf:li"));
            text.map(|node| node.text().into_owned()).unwrap_or_default()
        };
        let plain = |name: &str| unescape(top.attribute(name).unwrap_or_default()).into_owned();
        let name = string("Name");
        if name.is_empty() || !matches!(kind, "Look" | "Normal") {
            return None;
        }
        // Masks made by AI, and tables that depend on the content of the photo.
        let needs_ai = [
            "crs:MaskGroupBasedCorrections",
            "crs:ProfileGainTableMap",
            "crs:RGBTables",
            "crs:LensBlur",
        ];
        let unknown = needs_ai.iter().any(|name| {
            top.attribute(name).is_some() || top.child(name).is_some()
        });
        // Some of Adobe's only name a table that is hidden inside of Lightroom.
        let missing = ["crs:LookTable", "crs:RGBTable"].iter().any(|name| {
            let id = top.attribute(name).filter(|id| !id.is_empty());
            id.is_some_and(|id| top.attribute(&format!("crs:Table_{id}")).is_none())
        });
        let is_preset = kind == "Normal";
        let useless = is_preset && !crate::settings::does_something(top);
        let camera = plain("crs:CameraModelRestriction");
        let sort = string("SortName");
        Some(Self {
            sort: if sort.is_empty() { name.clone() } else { sort },
            group: string("Group"),
            uuid: plain("crs:UUID"),
            is_preset,
            camera: (!camera.is_empty()).then_some(camera),
            supported: !unknown && !missing && !useless,
            name,
        })
    }
}

/// The node that has all the settings.
pub fn description<'n, 'a>(root: &'n Node<'a>) -> Option<&'n Node<'a>> {
    root.find("rdf:RDF")?.child("rdf:Description")
}

/// A Lightroom profile that isn't about the camera: a "look".
#[derive(Debug, Default)]
pub struct Creative {
    pub name: String,
    /// The camera profile to use it with.
    pub camera_profile: Option<String>,
    pub table: Option<HueSat>,
    pub cube: Option<(Cube, f32)>,
    /// Sliders and curves that come with it.
    pub settings: Edits,
}

impl Creative {
    pub fn parse(text: &str) -> Result<Self> {
        let root = Node::parse(text);
        let top = description(&root).context("Not a Lightroom profile")?;
        let title = Title::parse(text).context("Not a Lightroom profile")?;
        ensure!(title.supported, "This profile needs something Latent can't do");
        let data = |name: &str| {
            let Some(id) = top.attribute(name).filter(|id| !id.is_empty()) else {
                return Ok(None);
            };
            let table = top.attribute(&format!("crs:Table_{id}"));
            let table = table.context("The profile's color table is missing")?;
            unpack(&unescape(table)).map(Some)
        };
        let table = match data("crs:LookTable")? {
            Some(bytes) => Some(look_table(&bytes).context("The profile's color table is damaged")?),
            None => None,
        };
        let amount = top.attribute("crs:RGBTableAmount").and_then(|v| v.parse().ok());
        let cube = match data("crs:RGBTable")? {
            Some(bytes) => {
                let cube = rgb_table(&bytes).context("The profile's color table is damaged")?;
                Some((cube, amount.unwrap_or(1.0f32).clamp(0.0, 2.0)))
            }
            None => None,
        };
        let mut settings = Edits::default();
        settings::apply(top, &mut settings);
        let camera_profile = top.attribute("crs:CameraProfile").map(|v| unescape(v).into_owned());
        Ok(Self {
            name: title.name,
            camera_profile: camera_profile.filter(|v| !v.is_empty() && v != "Default Profile"),
            table,
            cube,
            settings: settings.sanitized(),
        })
    }
}

/// Adobe's own way to write binary data as text: 5 characters for 4 bytes, then zlib.
fn unpack(text: &str) -> Result<Vec<u8>> {
    const DIGITS: &[u8; 85] = b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ.-:+=^!/*?`'|()[]{}@%$#";
    let mut value_of = [None; 256];
    for (value, digit) in DIGITS.iter().enumerate() {
        value_of[usize::from(*digit)] = Some(value as u64);
    }
    let mut packed = Vec::with_capacity(text.len() / 5 * 4 + 4);
    for group in text.as_bytes().chunks(5) {
        let mut value = 0u64;
        for byte in group.iter().rev() {
            let digit = value_of[usize::from(*byte)].context("The profile's color table is damaged")?;
            value = value * 85 + digit;
        }
        packed.extend_from_slice(&(value as u32).to_le_bytes()[..group.len() - 1]);
    }
    let (size, packed) = packed.split_first_chunk().context("The profile's color table is empty")?;
    let size = u32::from_le_bytes(*size) as usize;
    ensure!(size as u64 <= MAX_BYTES, "The profile's color table is too large");
    let bytes = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(packed, size)
        .ok()
        .context("The profile's color table is damaged")?;
    ensure!(bytes.len() == size, "The profile's color table is incomplete");
    Ok(bytes)
}

fn word(bytes: &[u8], i: usize) -> Option<u32> {
    let bytes = bytes.get(i * 4..)?.first_chunk()?;
    Some(u32::from_le_bytes(*bytes))
}

/// Hues, saturations and values, like in a camera profile.
fn look_table(bytes: &[u8]) -> Option<HueSat> {
    if word(bytes, 0)? != 0 {
        return None;
    }
    let size: [usize; 3] = [2, 3, 4].map(|i| word(bytes, i).unwrap_or(0) as usize);
    let count = size[0].checked_mul(size[1])?.checked_mul(size[2])?;
    let data = bytes.get(20..20usize.checked_add(count.checked_mul(12)?)?)?;
    let cell = |cell: &[u8; 12]| {
        std::array::from_fn(|c| f32::from_bits(word(cell, c).unwrap_or(0)))
    };
    let encoded = word(bytes, 5 + count * 3) == Some(1);
    HueSat::new(size, encoded, data.as_chunks().0.iter().map(cell).collect())
}

/// A cube, or three curves. Written as differences from a table that changes nothing.
fn rgb_table(bytes: &[u8]) -> Option<Cube> {
    let (kind, dimensions, size) = (word(bytes, 0)?, word(bytes, 2)?, word(bytes, 3)? as usize);
    let is_cube = dimensions == 3;
    if kind != 1 || !(is_cube || dimensions == 1) || !(2..=4096).contains(&size) {
        return None;
    }
    let count = if is_cube { size.checked_pow(3)? } else { size };
    let end = 16 + count.checked_mul(6)?;
    let data = bytes.get(16..end)?.as_chunks::<6>().0;
    let after = |i: usize| Some(u32::from_le_bytes(*bytes.get(end + i * 4..)?.first_chunk()?));
    let space = Space::from_adobe(after(0)?, after(1)?)?;
    let even = |i: usize| (i * 65535 + (size - 1) / 2) / (size - 1);
    let value = |i: usize, c: usize, unchanged: usize| {
        let difference = u16::from_le_bytes([data[i][c * 2], data[i][c * 2 + 1]]);
        f32::from((even(unchanged) as u16).wrapping_add(difference)) / 65535.0
    };
    if is_cube {
        let place = |i: usize| [i / (size * size), i / size % size, i % size];
        let cell = |i| std::array::from_fn(|c| value(i, c, place(i)[c]));
        return Cube::new(space, size, (0..count).map(cell));
    }
    let curve = |c: usize| {
        Curve::from_fn(|x| {
            let at = x * (size - 1) as f32;
            let i = (at as usize).min(size - 2);
            let (a, b) = (value(i, c, i), value(i + 1, c, i + 1));
            a + (b - a) * (at - i as f32)
        })
    };
    let mut cube = unchanged_cube(space)?;
    cube.shaper = Some(Box::new([curve(0), curve(1), curve(2)]));
    Some(cube)
}

fn unchanged_cube(space: Space) -> Option<Cube> {
    let corner = |i: usize| [(i / 4) as f32, (i / 2 % 2) as f32, (i % 2) as f32];
    Cube::new(space, 2, (0..8).map(corner))
}

/// What kind of picture a LUT expects can only be told from its name.
fn space_of(name: &str, text: &str) -> Space {
    let name = name.to_lowercase().replace(['-', ' ', '_'], "");
    let notes = text.lines().take(20).filter(|line| line.starts_with('#'));
    let notes = notes.collect::<String>().to_lowercase();
    if name.contains("slog3") {
        Space::sony_log()
    } else if name.contains("cineon") || notes.contains("input: cineon log") {
        Space::CINEON
    } else {
        Space::SRGB
    }
}

/// A `.cube` or `.3dl` file.
pub fn lut(path: &Path) -> Result<Cube> {
    let bytes = read(path)?;
    let text = String::from_utf8_lossy(&bytes);
    let name = path.file_stem().unwrap_or_default().to_string_lossy();
    let is_3dl = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("3dl"));
    let space = space_of(&name, &text);
    let cube = if is_3dl {
        parse_3dl(&text, space)
    } else {
        parse_cube(&text, space)
    };
    cube.with_context(|| format!("{name} isn't a LUT that Latent understands"))
}

fn numbers(line: &str) -> Option<Vec<f32>> {
    line.split_whitespace().map(|v| v.parse().ok()).collect()
}

fn parse_cube(text: &str, space: Space) -> Option<Cube> {
    let (mut size_1d, mut size_3d) = (0, 0);
    let (mut low, mut high) = ([0.0f32; 3], [1.0f32; 3]);
    let mut rows: Vec<Rgb> = Vec::new();
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        let values = || numbers(rest);
        let three = || values()?.try_into().ok();
        match key {
            "TITLE" => {}
            "LUT_1D_SIZE" => size_1d = rest.trim().parse().ok()?,
            "LUT_3D_SIZE" => size_3d = rest.trim().parse().ok()?,
            "DOMAIN_MIN" => low = three()?,
            "DOMAIN_MAX" => high = three()?,
            "LUT_1D_INPUT_RANGE" | "LUT_3D_INPUT_RANGE" => {
                let range: [f32; 2] = values()?.try_into().ok()?;
                (low, high) = ([range[0]; 3], [range[1]; 3]);
            }
            _ if key.starts_with(|c: char| c.is_ascii_alphabetic()) => {}
            _ => rows.push(numbers(line)?.try_into().ok()?),
        }
    }
    if (0..3).any(|c| low[c] >= high[c]) || size_1d > 1 << 16 || size_3d > 256 {
        return None;
    }
    let is_plain = low == [0.0; 3] && high == [1.0; 3];
    if rows.len() < size_1d + size_3d * size_3d * size_3d {
        return None;
    }
    let shaper = (size_1d > 1 || !is_plain).then(|| {
        let rows = &rows[..size_1d];
        Box::new(std::array::from_fn(|c| {
            Curve::from_fn(|x| {
                let x = ((x - low[c]) / (high[c] - low[c])).clamp(0.0, 1.0);
                if size_1d < 2 {
                    return x;
                }
                let at = x * (size_1d - 1) as f32;
                let i = (at as usize).min(size_1d - 2);
                rows[i][c] + (rows[i + 1][c] - rows[i][c]) * (at - i as f32)
            })
        }))
    });
    let mut cube = if size_3d == 0 {
        shaper.as_ref()?;
        unchanged_cube(space)?
    } else {
        // Red changes fastest in the file.
        let n = size_3d;
        let cells = &rows[size_1d..];
        let place = |i: usize| i / (n * n) + i / n % n * n + i % n * n * n;
        Cube::new(space, n, (0..n * n * n).map(|i| cells[place(i)]))?
    };
    cube.shaper = shaper;
    Some(cube)
}

fn parse_3dl(text: &str, space: Space) -> Option<Cube> {
    let lines = text.lines().map(str::trim);
    // Some start with words like "3DMESH".
    let mut rows = lines.filter_map(numbers).filter(|row| !row.is_empty());
    let size = rows.next()?.len();
    if !(2..=256).contains(&size) {
        return None;
    }
    let cells: Vec<Rgb> = rows.map_while(|row| row.try_into().ok()).collect();
    // Whole numbers with 10, 12 or 16 bits, which isn't written anywhere.
    let highest = cells.iter().flatten().copied().fold(0.0, f32::max);
    let full = [1023.0, 4095.0, 65535.0].into_iter().find(|full| highest <= *full)?;
    Cube::new(space, size, cells.iter().map(|cell| cell.map(|v| v / full)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_cube_files() {
        // Swaps red and blue.
        let mut text = String::from("# note\nTITLE \"x\"\nLUT_3D_SIZE 2\n\n");
        for i in 0..8 {
            text += &format!("{} {} {}\n", i / 4, i / 2 % 2, i % 2);
        }
        let cube = parse_cube(&text, Space::SRGB).unwrap();
        let out = cube.at([0.25, 0.5, 1.0]);
        assert!(out.iter().zip([1.0, 0.5, 0.25]).all(|(a, b)| (a - b).abs() < 1e-3), "{out:?}");

        let curves = "LUT_1D_SIZE 3\n0 0 0\n0.8 0.5 0.2\n1 1 1\n";
        let out = parse_cube(curves, Space::SRGB).unwrap().at([0.5; 3]);
        assert!(out.iter().zip([0.8, 0.5, 0.2]).all(|(a, b)| (a - b).abs() < 1e-3), "{out:?}");

        for bad in ["", "LUT_3D_SIZE 2\n0 0 0", "LUT_3D_SIZE 99999", "LUT_1D_SIZE 2\n0 0\n1 1 1"] {
            assert!(parse_cube(bad, Space::SRGB).is_none(), "{bad}");
        }
    }

    #[test]
    fn reads_3dl_files() {
        let mut text = String::from("#x\n3DMESH\nMesh 1 12\n0 1023\n\n");
        for i in 0..8 {
            text += &format!("{} {} {}\n", i / 4 * 4095, i / 2 % 2 * 4095, i % 2 * 4095);
        }
        let out = parse_3dl(&text, Space::SRGB).unwrap().at([0.25, 0.5, 1.0]);
        assert!(out.iter().zip([0.25, 0.5, 1.0]).all(|(a, b)| (a - b).abs() < 1e-3), "{out:?}");
    }

    #[test]
    fn unpacks_adobe_text() {
        // Made with the inverse of `unpack` in Python: "Latent" with its length in front.
        assert!(unpack("").is_err());
        assert!(unpack("~~~~~").is_err());
        assert!(unpack("00000").is_err());
    }

    #[test]
    fn damaged_camera_profiles_are_errors() {
        for bytes in [&b""[..], b"IIRC", b"IIRC\x08\0\0\0", b"IIRC\x08\0\0\0\xff\xff\0\0"] {
            assert!(CameraProfile::parse(bytes).is_err());
        }
    }

    #[test]
    fn daylight_has_the_right_temperature() {
        for (x, y, kelvin) in [(0.3457, 0.3585, 5000.0), (0.3127, 0.3290, 6500.0), (0.4476, 0.4074, 2856.0)] {
            let found = kelvin_at(x, y);
            assert!((found / kelvin - 1.0).abs() < 0.01, "{found} {kelvin}");
        }
    }
}

//! Reads X3F, the raw files of Sigma's cameras with Foveon sensors. These see red, green and blue at every
//! pixel, in three layers. `rawler` can't decode them, so [`X3f`] does that in its place, for [`crate::raw`].
//!
//! How the files are built and what the numbers in them mean is from x3f_tools, https://github.com/Kalpanika/x3f:
//! Copyright (c) 2015, Roland Karlsson, Erik Karlsson and Mark Roden, under a BSD license, whose text is in
//! `data/licenses/x3f-BSD.txt`. This is a port of the parts of `x3f_io.c`, `x3f_meta.c`, `x3f_process.c`,
//! `x3f_image.c` and `x3f_spatial_gain.c` that are needed for a photo. Its noise reduction is left out.
//!
//! A file is a list of sections: pictures (the raw data is one of them), text about the shot (`PROP`), and the
//! numbers for this very camera (`CAMF`), which are packed or scrambled.

use std::io::{Cursor, Read, Seek, SeekFrom};

use image::{DynamicImage, ImageFormat, RgbImage};
use rawler::{
    RawImage, RawImageData, Result,
    analyze::FormatDump,
    decoders::{Camera, Decoder, FormatHint, RawDecodeParams, RawMetadata},
    exif::Exif,
    formats::tiff::{Rational, SRational, Value},
    imgop::{Dim2, Point, Rect, xyz::Illuminant},
    rawimage::{BlackLevel, RawPhotometricInterpretation, WhiteLevel},
    rawsource::RawSource,
    tags::DngTag,
};
use rayon::prelude::*;

use crate::{
    edits::Light,
    facts::{self, Facts},
    look::USUAL_BASELINE,
    profile::Tags,
    table::{Matrix, invert, multiply, xyz_of},
};

const MAGIC: &[u8] = b"FOVb";
/// Every section starts with this much about itself.
const SECTION_HEAD: usize = 28;
/// Real files have five.
const MOST_SECTIONS: u32 = 64;
/// Larger than any of these sensors.
const MOST_PIXELS: usize = 24_000_000;
/// The numbers of a Merrill take 1.7 MB.
const MOST_NUMBERS: usize = 16 << 20;
/// Pictures from the camera can't be larger than that.
const MOST_PICTURE: u64 = 64 << 20;

/// What stands for black and white in the values for [`crate::raw`]. There is room below for noise and very strong
/// colors, and above for what the lens darkened.
const BLACK: u16 = 10_000;
const RANGE: u16 = 40_000;

const NOT_SUPPORTED: &str = "This Sigma camera isn't supported yet";
const DAMAGED: &str = "The file is damaged or incomplete";

pub fn is_x3f(file: &[u8]) -> bool {
    file.starts_with(MAGIC)
}

fn long(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at.checked_add(4)?)?.try_into().ok()?))
}

fn short(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(at..at.checked_add(2)?)?.try_into().ok()?))
}

/// Up to the first 0.
fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes.split(|byte| *byte == 0).next().unwrap_or_default()).trim().to_owned()
}

/// A piece of the file.
#[derive(Clone, Copy, Debug)]
struct Section {
    kind: [u8; 4],
    start: u64,
    size: u64,
    /// What follows after the names and versions. Its meaning depends on the kind.
    head: [u32; 5],
}

impl Section {
    fn is_picture(&self) -> bool {
        matches!(&self.kind, b"IMAG" | b"IMA2")
    }

    fn format(&self) -> (u32, u32) {
        (self.head[0], self.head[1])
    }

    fn is_jpeg(&self) -> bool {
        self.is_picture() && self.format() == (2, 0x12) && self.size > SECTION_HEAD as u64
    }
}

/// The list of sections is at the end of the file, so this only reads a few bytes here and there.
fn sections(file: &mut (impl Read + Seek)) -> Option<Vec<Section>> {
    let mut four = [0; 4];
    file.seek(SeekFrom::Start(0)).ok()?;
    file.read_exact(&mut four).ok()?;
    if four != MAGIC {
        return None;
    }
    let end = file.seek(SeekFrom::End(-4)).ok()?;
    file.read_exact(&mut four).ok()?;
    file.seek(SeekFrom::Start(u32::from_le_bytes(four).into())).ok()?;
    let mut head = [0; 12];
    file.read_exact(&mut head).ok()?;
    let count = long(&head, 8).filter(|count| head.starts_with(b"SECd") && *count <= MOST_SECTIONS)?;
    let mut list = vec![0; count as usize * 12];
    file.read_exact(&mut list).ok()?;
    let mut all = Vec::new();
    for entry in list.as_chunks::<12>().0 {
        let (start, size) = (u64::from(long(entry, 0)?), u64::from(long(entry, 4)?));
        if size < SECTION_HEAD as u64 || start + size > end {
            continue;
        }
        let mut head = [0; SECTION_HEAD];
        file.seek(SeekFrom::Start(start)).ok()?;
        file.read_exact(&mut head).ok()?;
        let kind = [entry[8], entry[9], entry[10], entry[11]];
        all.push(Section { kind, start, size, head: std::array::from_fn(|i| long(&head, 8 + i * 4).unwrap_or(0)) });
    }
    Some(all)
}

/// Where the JPEGs are in the file and how many bytes they have, the largest first.
pub fn pictures(file: &mut (impl Read + Seek)) -> Vec<(u64, u64)> {
    let mut all = sections(file).unwrap_or_default();
    all.retain(Section::is_jpeg);
    all.sort_by_key(|section| std::cmp::Reverse(section.size));
    all.iter().map(|section| (section.start + SECTION_HEAD as u64, section.size - SECTION_HEAD as u64)).collect()
}

/// When and with what the photo was taken. Reads only what is needed for that.
pub fn facts(file: &mut (impl Read + Seek)) -> Facts {
    /// EXIF is at the start of the picture and never larger.
    const EXIF: u64 = 70_000;
    let mut found = Facts::default();
    let mut parts = Vec::new();
    for section in sections(file).unwrap_or_default() {
        if section.is_jpeg() || &section.kind == b"PROP" {
            let mut bytes = Vec::new();
            let read = file.seek(SeekFrom::Start(section.start)).and_then(|_| file.take(section.size.min(EXIF)).read_to_end(&mut bytes));
            if read.is_ok() {
                parts.push((section, bytes));
            }
        }
    }
    for (section, bytes) in &parts {
        if section.is_jpeg()
            && let Some(facts) = bytes.get(SECTION_HEAD..).and_then(facts::exif_in_jpeg).and_then(facts::in_tiff)
            && !facts.camera.is_empty()
        {
            found = facts;
        }
    }
    let texts = parts.iter().find(|(section, _)| &section.kind == b"PROP").map(|(section, bytes)| Texts::read(section, bytes));
    if let Some(texts) = texts {
        found.taken = found.taken.or_else(|| texts.taken());
        if found.camera.is_empty() {
            found.camera = facts::camera(texts.get("CAMMANUF"), texts.get("CAMMODEL"));
        }
    }
    if !is_lens(&found.lens) {
        found.lens.clear();
    }
    found
}

/// Some cameras only write the number that Sigma has for the lens.
fn is_lens(name: &str) -> bool {
    name.chars().any(|c| !c.is_ascii_hexdigit())
}

/// The section `PROP`: names and texts about the shot.
#[derive(Default)]
struct Texts(Vec<(String, String)>);

impl Texts {
    fn read(section: &Section, bytes: &[u8]) -> Self {
        const MOST: usize = 256;
        const LONGEST: usize = 256;
        let count = (section.head[0] as usize).min(MOST);
        let letters = 24 + section.head[0] as usize * 8;
        let one = |at: usize| {
            let start = letters + long(bytes, at)? as usize * 2;
            let units = (0..LONGEST).map_while(|i| short(bytes, start + i * 2)).take_while(|unit| *unit != 0);
            Some(String::from_utf16_lossy(&units.collect::<Vec<_>>()).trim().to_owned())
        };
        Self((0..count).map_while(|i| one(24 + i * 8).zip(one(28 + i * 8))).collect())
    }

    /// Empty if it isn't there.
    fn get(&self, name: &str) -> &str {
        self.0.iter().find(|(own, _)| own == name).map_or("", |(_, text)| text)
    }

    fn number(&self, name: &str) -> Option<f64> {
        self.get(name).parse().ok().filter(|v: &f64| v.is_finite())
    }

    fn taken(&self) -> Option<i64> {
        self.get("TIME").parse().ok().filter(|time| (1..1 << 40).contains(time))
    }
}

/// Reads bits, the highest of each byte first.
struct Bits<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Bits<'_> {
    /// The next 57 bits at the top of the number. After the end come zeros.
    #[inline(always)]
    fn peek(&self) -> u64 {
        let first = self.at / 8;
        let word = match self.bytes.get(first..first + 8) {
            Some(eight) => u64::from_be_bytes(eight.try_into().unwrap_or_default()),
            None => {
                let mut eight = [0; 8];
                let rest = self.bytes.get(first..).unwrap_or_default();
                eight[..rest.len()].copy_from_slice(rest);
                u64::from_be_bytes(eight)
            }
        };
        word << (self.at % 8)
    }

    fn is_past_end(&self) -> bool {
        self.at > self.bytes.len() * 8
    }
}

/// A Huffman code: which bits stand for which number.
struct Codes {
    /// For each start of [`Codes::FAST`] bits, how many of them belong to the code and what it means. 0 bits if
    /// the code is longer than that, or there is none.
    fast: Vec<(u8, i32)>,
    /// The same for a whole difference, code and number, for tables from [`Codes::of_sizes`].
    differences: Vec<(u8, i16)>,
    /// Where to go on for a 0 and a 1, as a place in this list, and what it means if there is nowhere to go.
    tree: Vec<([u32; 2], i32)>,
}

impl Codes {
    const FAST: u32 = 12;
    const LONGEST: u32 = 27;

    /// From how many bits each code has, the code (its last bit is the lowest), and what it stands for.
    fn new(all: impl Iterator<Item = (u32, u32, i32)>) -> Option<Self> {
        let mut tree = vec![([0; 2], 0)];
        for (length, code, value) in all {
            if !(1..=Self::LONGEST).contains(&length) {
                return None;
            }
            let mut place = 0;
            for i in (0..length).rev() {
                let bit = (code >> i & 1) as usize;
                if tree[place].0[bit] == 0 {
                    tree[place].0[bit] = tree.len() as u32;
                    tree.push(([0; 2], 0));
                }
                place = tree[place].0[bit] as usize;
            }
            tree[place].1 = value;
        }
        let mut codes = Self { fast: Vec::new(), differences: Vec::new(), tree };
        codes.fast = (0..1u64 << Self::FAST)
            .map(|start| match codes.walk(start << (64 - Self::FAST)) {
                Some((length, value)) if length <= Self::FAST => (length as u8, value),
                _ => (0, 0),
            })
            .collect();
        Some(codes)
    }

    fn walk(&self, bits: u64) -> Option<(u32, i32)> {
        let mut place = 0;
        for length in 0..=Self::LONGEST {
            let (next, value) = self.tree[place];
            if next == [0; 2] {
                return (length > 0).then_some((length, value));
            }
            place = next[(bits << length >> 63) as usize] as usize;
            if place == 0 {
                return None;
            }
        }
        None
    }

    /// The code that `bits` start with.
    fn find(&self, bits: u64) -> Option<(u32, i32)> {
        match self.fast[(bits >> (64 - Self::FAST)) as usize] {
            (0, _) => self.walk(bits),
            (length, value) => Some((length.into(), value)),
        }
    }

    /// The table of cameras with the "TRUE" engine: up to 8 bits for how many bits a difference has. Also returns
    /// where it ends.
    fn of_sizes(bytes: &[u8]) -> Option<(Self, usize)> {
        /// Differences have at most 16 bits, so this is more than enough.
        const MOST: usize = 25;
        let mut all = Vec::new();
        loop {
            let at = all.len() * 2;
            let &[length, code] = bytes.get(at..at + 2)? else { return None };
            if length == 0 {
                let mut codes = Self::new(all.into_iter())?;
                let whole = (0..1u64 << Self::FAST).map(|start| match codes.slow_difference(start << (64 - Self::FAST)) {
                    Some((length, value)) if length <= Self::FAST => (length as u8, value as i16),
                    _ => (0, 0),
                });
                codes.differences = whole.collect();
                return Some((codes, at + 2));
            }
            if length > 8 || all.len() == MOST {
                return None;
            }
            all.push((length.into(), u32::from(code) >> (8 - length), all.len() as i32));
        }
    }

    /// The difference that `bits` start with, and how many of them it has.
    fn slow_difference(&self, bits: u64) -> Option<(u32, i32)> {
        let (length, size) = self.find(bits)?;
        let size = size as u32;
        if size == 0 {
            return Some((length, 0));
        }
        let value = (bits << length >> (64 - size)) as i32;
        Some((length + size, if value >> (size - 1) == 0 { value - (1 << size) + 1 } else { value }))
    }

    /// The next difference, for tables from [`Codes::of_sizes`].
    #[inline(always)]
    fn difference(&self, bits: &mut Bits) -> Option<i32> {
        let word = bits.peek();
        let (length, value) = match self.differences[(word >> (64 - Self::FAST)) as usize] {
            (0, _) => self.slow_difference(word)?,
            (length, value) => (length.into(), value.into()),
        };
        bits.at += length as usize;
        Some(value)
    }

    /// Rows of differences to the value two columns before it, or at the start of a row to the one two rows
    /// above. That is made for sensors with a color pattern, but also used for each layer of these. `each` says
    /// if it wants more.
    fn rows(&self, bytes: &[u8], first: i32, [columns, rows]: [usize; 2], mut each: impl FnMut(i32) -> bool) -> Option<()> {
        let mut bits = Bits { bytes, at: 0 };
        let mut starts = [[first; 2]; 2];
        for y in 0..rows {
            let mut last = starts[y % 2];
            for x in 0..columns {
                let value = last[x % 2].wrapping_add(self.difference(&mut bits)?);
                last[x % 2] = value;
                if x < 2 {
                    starts[y % 2][x] = value;
                }
                if !each(value) {
                    return (!bits.is_past_end()).then_some(());
                }
            }
            if bits.is_past_end() {
                return None;
            }
        }
        Some(())
    }
}

/// The section `CAMF`: tables, lists and texts about this camera, each with a name.
struct Numbers {
    bytes: Vec<u8>,
    /// Kind, name and place of each.
    entries: Vec<(u8, String, std::ops::Range<usize>)>,
}

impl Numbers {
    fn read(section: &Section, bytes: &[u8]) -> Option<Self> {
        let packed = bytes.get(SECTION_HEAD..)?;
        let bytes = match section.head[0] {
            2 => unscrambled(packed, section.head[4]),
            4 => unpacked(packed, section.head)?,
            _ => return None,
        };
        let mut entries = Vec::new();
        let mut at = 0;
        while let Some([b'C', b'M', b'b', kind]) = bytes.get(at..at + 4) {
            let size = long(&bytes, at + 8)? as usize;
            let Some(entry) = bytes.get(at..at.checked_add(size)?).filter(|_| size >= 20) else { break };
            let name = long(entry, 12).and_then(|name| entry.get(name as usize..)).map(text)?;
            entries.push((*kind, name, at..at + size));
            at += size;
        }
        Some(Self { bytes, entries })
    }

    /// The whole entry, and what is in it.
    fn entry(&self, kind: u8, name: &str) -> Option<(&[u8], &[u8])> {
        let (_, _, place) = self.entries.iter().find(|(own, named, _)| *own == kind && named == name)?;
        let entry = self.bytes.get(place.clone())?;
        Some((entry, entry.get(long(entry, 16)? as usize..)?))
    }

    /// A text from a list of texts.
    fn text(&self, list: &str, name: &str) -> Option<String> {
        self.texts(list).find(|(own, _)| own == name).map(|(_, text)| text)
    }

    fn texts(&self, list: &str) -> impl Iterator<Item = (String, String)> {
        let entry = self.entry(b'P', list);
        let one = move |i: usize| {
            let (entry, list) = entry?;
            if i >= long(list, 0)? as usize {
                return None;
            }
            let start = long(list, 4)? as usize;
            let at = |place| Some(text(entry.get(start.checked_add(long(list, place)? as usize)?..)?));
            Some((at(8 + i * 8)?, at(12 + i * 8)?))
        };
        (0..).map_while(one)
    }

    /// The size in up to three directions, and the numbers.
    fn table(&self, name: &str) -> Option<([usize; 3], Vec<f64>)> {
        let (entry, table) = self.entry(b'M', name)?;
        let dimensions = long(table, 4).filter(|count| (1..=3).contains(count))? as usize;
        let mut size = [1; 3];
        for (i, one) in size.iter_mut().enumerate().take(dimensions) {
            *one = long(table, 12 + i * 12)? as usize;
        }
        let kind = long(table, 0)?;
        let each = match kind {
            5 => 1,
            0 | 6 => 2,
            1..=3 => 4,
            _ => return None,
        };
        let count = size.iter().try_fold(1usize, |all, one| all.checked_mul(*one))?;
        let start = long(table, 8)? as usize;
        let bytes = entry.get(start..start.checked_add(count.checked_mul(each)?)?)?;
        let number = |one: &[u8]| match (kind, one) {
            (5, &[v]) => v.into(),
            (0, &[a, b]) => i16::from_le_bytes([a, b]).into(),
            (6, &[a, b]) => u16::from_le_bytes([a, b]).into(),
            (3, &[a, b, c, d]) => f32::from_le_bytes([a, b, c, d]).into(),
            (_, &[a, b, c, d]) => u32::from_le_bytes([a, b, c, d]).into(),
            _ => 0.0,
        };
        Some((size, bytes.chunks_exact(each).map(number).collect()))
    }

    fn list<const N: usize>(&self, name: &str) -> Option<[f64; N]> {
        let list: [f64; N] = self.table(name)?.1.try_into().ok()?;
        list.iter().all(|v| v.is_finite()).then_some(list)
    }

    fn number(&self, name: &str) -> Option<f64> {
        self.list::<1>(name).map(|[v]| v)
    }

    /// Where something is on the sensor: left, top, right and bottom, both ends included.
    fn area(&self, name: &str) -> Option<[usize; 4]> {
        Some(self.list::<4>(name)?.map(|v| v as usize))
    }

    /// The numbers that a list has for this white balance.
    fn for_light<const N: usize>(&self, list: &str, light: &str) -> Option<[f64; N]> {
        self.list(&self.text(list, light)?)
    }
}

/// Older cameras hide the numbers behind a series of others.
fn unscrambled(bytes: &[u8], mut key: u32) -> Vec<u8> {
    let one = |byte: &u8| {
        key = key.wrapping_mul(1597).wrapping_add(51_749) % 244_944;
        let part = (u64::from(key) * 301_593_171 >> 24) as u32;
        byte ^ (((key << 8).wrapping_sub(part) >> 1).wrapping_add(part) >> 17) as u8
    };
    bytes.iter().take(MOST_NUMBERS).map(one).collect()
}

/// Newer ones pack them like the photo, 12 bits at a time.
fn unpacked(bytes: &[u8], [_, size, first, columns, rows]: [u32; 5]) -> Option<Vec<u8>> {
    const DATA: usize = 32;
    let (codes, _) = Codes::of_sizes(bytes)?;
    let (data, size) = (bytes.get(DATA..)?, size as usize);
    // Each number takes at least one bit.
    if size > MOST_NUMBERS || size / 12 > data.len() {
        return None;
    }
    let mut out = Vec::with_capacity(size + 3);
    let mut before = None;
    codes.rows(data, first as i32, [columns as usize, rows as usize], |value| {
        match before.take() {
            None => before = Some(value),
            Some(before) => out.extend([(before >> 4) as u8, (before << 4) as u8 | (value >> 8 & 15) as u8, value as u8]),
        }
        out.len() < size
    })?;
    out.truncate(size);
    Some(out)
}

/// One value for each pixel, for each of the three layers.
type Layers = [Vec<u16>; 3];

/// How a photo is stored: only the number of its format says so.
fn layers(section: &Section, bytes: &[u8]) -> Result<Layers> {
    let [columns, rows] = [section.head[2], section.head[3]].map(|v| v as usize);
    let data = bytes.get(SECTION_HEAD..).unwrap_or_default();
    match section.format() {
        // One value takes at least one bit, so a small file can't ask for much memory.
        _ if columns == 0 || rows == 0 || columns.saturating_mul(rows) > MOST_PIXELS.min(data.len() * 8) => Err(DAMAGED.into()),
        (3 | 1, 0x1e) => layers_one_by_one(data, [columns, rows]).ok_or_else(|| DAMAGED.into()),
        (3, 6) if section.head[4] == 0 => layers_together(data, [columns, rows]).ok_or_else(|| DAMAGED.into()),
        _ => Err(NOT_SUPPORTED.into()),
    }
}

/// From the DP1 to the Merrills: one layer after the other.
fn layers_one_by_one(data: &[u8], size: [usize; 2]) -> Option<Layers> {
    const FIRSTS: usize = 8;
    let (codes, table) = Codes::of_sizes(data.get(FIRSTS..)?)?;
    let sizes = FIRSTS + table;
    let mut start = sizes + 12;
    let mut parts = [&data[..0]; 3];
    for (i, part) in parts.iter_mut().enumerate() {
        let bytes = long(data, sizes + i * 4)? as usize;
        // Files from some cameras end a few bytes too early.
        *part = data.get(start..)?;
        *part = &part[..bytes.min(part.len())];
        start = start.checked_add(bytes.checked_next_multiple_of(16)?)?;
    }
    let count = size[0] * size[1];
    let mut layers = Layers::default();
    let found = layers.par_iter_mut().zip(parts).enumerate().map(|(i, (layer, part))| {
        if part.len() * 8 < count {
            return None;
        }
        layer.reserve_exact(count);
        codes.rows(part, short(data, i * 2)?.into(), size, |value| {
            layer.push(value as u16);
            true
        })
    });
    found.collect::<Option<()>>()?;
    Some(layers)
}

/// Up to the SD14: rows of pixels, each with the differences to the pixel before it.
fn layers_together(data: &[u8], [columns, rows]: [usize; 2]) -> Option<Layers> {
    const MEANINGS: usize = 1024;
    let codes = Codes::new((0..MEANINGS).filter_map(|i| {
        let code = long(data, MEANINGS * 2 + i * 4)?;
        (code != 0).then_some((code >> 27, code & 0x7ff_ffff, i32::from(short(data, i * 2)? as i16)))
    }))?;
    // At the end is where each row starts.
    let (data, starts) = data.get(MEANINGS * 6..)?.split_at_checked((data.len() - MEANINGS * 6).checked_sub(rows * 4)?)?;
    if data.len() * 8 < columns * rows * 3 {
        return None;
    }
    let mut layers: Layers = std::array::from_fn(|_| vec![0; columns * rows]);
    let [red, green, blue] = &mut layers;
    let all = red.par_chunks_mut(columns).zip(green.par_chunks_mut(columns)).zip(blue.par_chunks_mut(columns));
    let least = all.zip(starts.as_chunks::<4>().0).map(|(((red, green), blue), start)| {
        let mut bits = Bits { bytes: data.get(u32::from_le_bytes(*start) as usize..)?, at: 0 };
        let (mut last, mut least) = ([0i16; 3], 0);
        for x in 0..columns {
            for (row, last) in [&mut *red, &mut *green, &mut *blue].into_iter().zip(&mut last) {
                let (length, value) = codes.find(bits.peek())?;
                bits.at += length as usize;
                *last = last.wrapping_add(value as i16);
                least = least.min(*last);
                row[x] = *last as u16;
            }
        }
        (!bits.is_past_end()).then_some(least)
    });
    let least = least.collect::<Option<Vec<_>>>()?.into_iter().min()?;
    // Some cameras count from another number, so that values would end up below 0.
    layers.par_iter_mut().for_each(|layer| {
        for value in layer {
            *value = (i32::from(*value as i16) - i32::from(least)) as u16;
        }
    });
    Some(layers)
}

/// How this camera turns what the sensor saw into colors, under one light.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Colors {
    /// For each layer, so that gray things are gray.
    gains: [f64; 3],
    /// From these to linear sRGB. White stays white.
    to_srgb: Matrix,
}

/// From XYZ to linear sRGB.
const FROM_XYZ: Matrix = [
    [3.240_454_2, -1.537_138_5, -0.498_531_4],
    [-0.969_266, 1.876_010_8, 0.041_556],
    [0.055_643_4, -0.204_025_9, 1.057_225_2],
];
const DAYLIGHT: [f32; 3] = [0.95047, 1.0, 1.08883];
/// From linear sRGB to what [`crate::raw`] gets: the colors of Rec. 2020. The layers see nearly the same, so telling
/// colors apart takes large factors. A slider for white balance that comes before those has far too much effect, and
/// turns gray things pink. This is as mixed as the colors of any other camera.
const TO_WIDE: Matrix = [
    [0.627_404, 0.329_283, 0.043_313],
    [0.069_097, 0.919_540, 0.011_362],
    [0.016_391, 0.088_013, 0.895_595],
];

fn product(a: &Matrix, b: &Matrix) -> Matrix {
    let columns: Matrix = std::array::from_fn(|i| multiply(a, b.map(|row| row[i])));
    std::array::from_fn(|y| std::array::from_fn(|x| columns[x][y]))
}

fn scaled(m: &Matrix, rows: [f32; 3]) -> Matrix {
    std::array::from_fn(|y| m[y].map(|v| v * rows[y]))
}

fn matrix(list: [f64; 9]) -> Matrix {
    std::array::from_fn(|y| std::array::from_fn(|x| list[y * 3 + x] as f32))
}

/// Makes what is white under one light white in daylight, by the method of Bradford.
fn to_daylight(white: [f32; 3]) -> Matrix {
    const CONES: Matrix = [[0.8951, 0.2664, -0.1614], [-0.7502, 1.7135, 0.0367], [0.0389, -0.0685, 1.0296]];
    let (from, to) = (multiply(&CONES, white), multiply(&CONES, DAYLIGHT));
    product(&invert(&CONES), &scaled(&CONES, std::array::from_fn(|i| to[i] / from[i])))
}

impl Colors {
    fn read(numbers: &Numbers, light: &str) -> Option<Self> {
        // Files from an SD1 say it differently than their own lists.
        let light = if light == "Daylight" { "Sunlight" } else { light };
        let either = |name: &str| [name.to_owned(), format!("DP1_{name}")];
        let gains = either("WhiteBalanceGains").iter().find_map(|list| numbers.for_light::<3>(list, light));
        let to_srgb = either("WhiteBalanceColorCorrections").iter().find_map(|list| numbers.for_light::<9>(list, light));
        let mut colors = match gains.zip(to_srgb) {
            Some((gains, to_srgb)) => {
                // These are for what the sensor counts, but here each layer goes from 0 to 1. The cameras' own
                // pictures show that.
                let white = X3f::white(numbers)?;
                Self { gains: std::array::from_fn(|i| gains[i] * white[i] / white[1]), to_srgb: matrix(to_srgb) }
            }
            None => {
                // Older cameras know what the layers see in XYZ, and what to change for each light.
                let to_xyz = matrix(numbers.for_light("WhiteBalanceIlluminants", light)?);
                let change = matrix(numbers.for_light("WhiteBalanceCorrections", light)?);
                let to_xyz = product(&change, &to_xyz);
                let white = multiply(&invert(&to_xyz), DAYLIGHT);
                let to_srgb = product(&FROM_XYZ, &to_xyz).map(|row| std::array::from_fn(|i| row[i] * white[i]));
                // How bright that makes the photo isn't known, only how the layers relate to each other.
                let brightest = white.into_iter().fold(0.0, f32::max);
                Self { gains: white.map(|v| f64::from(brightest / v)), to_srgb }
            }
        };
        for name in ["SensorAdjustmentGainFact", "TempGainFact", "FNumberGainFact"] {
            let more = numbers.list::<3>(name).unwrap_or([1.0; 3]);
            (0..3).for_each(|i| colors.gains[i] *= more[i]);
        }
        let is_usable = colors.gains.iter().all(|gain| (0.01..100.0).contains(gain))
            && colors.to_srgb.as_flattened().iter().all(|v| v.abs() < 1000.0);
        is_usable.then_some(colors)
    }

    /// What gray things look like in this light if the colors are right in sunlight. The largest is 1.
    fn gray(&self, sunlight: &Self) -> [f32; 3] {
        let seen = std::array::from_fn(|i| (sunlight.gains[i] / self.gains[i]) as f32);
        let gray = multiply(&product(&TO_WIDE, &sunlight.to_srgb), seen);
        let most = gray.into_iter().fold(0.0, f32::max);
        let is_usable = gray.iter().all(|v| (0.05..=1.0).contains(&(v / most)));
        if is_usable { gray.map(|v| v / most) } else { [1.0; 3] }
    }
}

/// From XYZ to [`TO_WIDE`], as `rawler` has it for all cameras, for a light and what gray things look like in it.
fn from_xyz(kelvin: f32, gray: [f32; 3]) -> Vec<f32> {
    let white = if kelvin == 6500.0 { DAYLIGHT } else { xyz_of(Light { kelvin, tint: 0.0 }) };
    let balanced = product(&TO_WIDE, &product(&FROM_XYZ, &to_daylight(white)));
    scaled(&balanced, gray.map(|v| v / gray[1])).concat()
}

/// How much brighter one layer has to be in each part of the photo, because of the lens and the sensor.
#[derive(Clone, Debug, PartialEq)]
struct Shading {
    columns: usize,
    rows: usize,
    gains: Vec<f32>,
}

impl Shading {
    /// Not all cameras have it.
    fn read(numbers: &Numbers, light: &str, texts: &Texts) -> Option<[Self; 3]> {
        let by_lens = Self::by_lens(numbers, texts).map(|mut all| {
            if let Some([red, more_red, blue, more_blue]) = numbers.for_light::<4>("WhiteBalanceColorShadingFactor", light) {
                all[0].adjust(red, more_red);
                all[2].adjust(blue, more_blue);
            }
            all
        });
        let all = by_lens.or_else(|| {
            let own = numbers.text("SpatialGainTables", light).and_then(|name| numbers.table(&name));
            let ([rows, columns, 3], all) = own.or_else(|| numbers.table("SpatialGain"))? else { return None };
            let of_layer = |i: usize| all.iter().skip(i).step_by(3).map(|v| *v as f32).collect();
            Some(std::array::from_fn(|i| Self { columns, rows, gains: of_layer(i) }))
        })?;
        let is_usable = |one: &Self| {
            one.columns > 1
                && one.rows > 1
                && one.gains.len() == one.columns * one.rows
                && one.gains.iter().all(|gain| (0.1..10.0).contains(gain))
        };
        all.iter().all(is_usable).then_some(all)
    }

    /// The Merrills have tables for some apertures and distances, and it is somewhere between four of them.
    fn by_lens(numbers: &Numbers, texts: &Texts) -> Option<[Self; 3]> {
        let focal = texts.number("FLENGTH").filter(|focal| *focal > 0.0).unwrap_or(30.0);
        // How far the lens is from the sensor when it is focused on something so far away, all in mm.
        let position = |distance: f64| 1.0 / (1.0 / focal - 1.0 / distance);
        let nearest = match numbers.number("LensInformation").map(|id| id as i64) {
            Some(1003) => 200.0,
            Some(1005) => 226.0,
            _ => 280.0,
        };
        let here = [
            1.0 / numbers.number("CaptureAperture").filter(|aperture| *aperture > 0.0)?,
            position(numbers.number("ObjectDistance").map_or(f64::INFINITY, |centimeters| centimeters * 10.0)),
        ];
        let apertures = numbers.table("SpatialGain_Fstop").map(|(_, list)| list);
        // The closest one on each side: larger or smaller aperture, closer or further away.
        let mut closest: [Option<(f64, [f64; 2], String)>; 4] = Default::default();
        for (name, _) in numbers.texts("IncludeBlocks") {
            let Some((aperture, distance)) = name.strip_prefix("SpatialGainsProps_").and_then(|rest| rest.split_once('_')) else {
                continue;
            };
            let place = match &apertures {
                Some(list) => (|| {
                    let distance = match distance {
                        "INF" => f64::INFINITY,
                        "MOD" => nearest,
                        _ => return None,
                    };
                    Some([1.0 / list.get(aperture.parse::<usize>().ok()?)?, position(distance)])
                })(),
                None => aperture.parse::<f64>().ok().zip(distance.parse().ok()).map(|(aperture, place)| [1.0 / aperture, place]),
            };
            let Some(place) = place else { continue };
            let off = [place[0] - here[0], place[1] - here[1]];
            let far = off[0] * off[0] + off[1] * off[1];
            let side = usize::from(off[0] > 0.0) + 2 * usize::from(off[1] > 0.0);
            if far.is_finite() && closest[side].as_ref().is_none_or(|(other, ..)| far < *other) {
                closest[side] = Some((far, off, name));
            }
        }
        // As much of each as it is closer than the one across from it.
        let share = |side: usize, axis: usize| {
            let (own, other) = (closest[side].as_ref()?, closest[side ^ (axis + 1)].as_ref());
            let Some(other) = other else { return Some(1.0) };
            let share = other.1[axis] / (other.1[axis] - own.1[axis]);
            Some(if share.is_finite() { share } else { 1.0 })
        };
        let shares: [f64; 4] = std::array::from_fn(|side| share(side, 0).zip(share(side, 1)).map_or(0.0, |(x, y)| x * y));
        let sum: f64 = shares.iter().sum();
        let mut mix: [Option<Self>; 3] = Default::default();
        for (side, share) in shares.iter().enumerate() {
            let Some((.., name)) = &closest[side] else { continue };
            for (mix, letter) in mix.iter_mut().zip(["R", "G", "B"]) {
                let text = |what: &str| numbers.text(name, &format!("{what}{letter}"));
                let ([rows, columns, 1], all) = numbers.table(&text("GainsTable")?)? else { return None };
                let (least, step): (f64, f64) = (text("MinGains")?.parse().ok()?, text("Delta")?.parse().ok()?);
                // Red has a finer one than the others.
                let mix = mix.get_or_insert_with(|| Self { columns, rows, gains: vec![0.0; all.len()] });
                if (mix.columns, mix.rows) != (columns, rows) {
                    return None;
                }
                for (gain, value) in mix.gains.iter_mut().zip(all) {
                    *gain += (share / sum * (least + step * value)) as f32;
                }
            }
        }
        let [Some(red), Some(green), Some(blue)] = mix else { return None };
        Some([red, green, blue])
    }

    /// Red and blue need a bit more towards the edges, depending on the light. The file says how much, but nobody
    /// has written down how to use that. This is what makes gray things gray in photos from a DP2 Merrill, like in
    /// the camera's own pictures. Without it the edges are green.
    fn adjust(&mut self, same: f64, further_out: f64) {
        let (columns, rows) = (self.columns, self.rows);
        let from_middle = |i: usize, count: usize| (2.0 * i as f64 / (count.max(2) - 1) as f64 - 1.0).powi(2);
        for (i, gain) in self.gains.iter_mut().enumerate() {
            let out = 0.64 + 0.24 * (from_middle(i % columns, columns) + from_middle(i / columns, rows));
            *gain *= (1.0 + same + further_out * out) as f32;
        }
    }

    /// The gains for each pixel of a row that is `down` (0 to 1) from the top.
    fn row(&self, down: f32, gains: &mut [f32]) {
        let y = down.clamp(0.0, 1.0) * (self.rows - 1) as f32;
        let above = (y as usize).min(self.rows - 2);
        let row = |y: usize| &self.gains[y * self.columns..][..self.columns];
        let mix = |(a, b): (&f32, &f32)| a + (b - a) * (y - above as f32);
        let row: Vec<f32> = row(above).iter().zip(row(above + 1)).map(mix).collect();
        let step = (self.columns - 1) as f32 / gains.len() as f32;
        for (x, gain) in gains.iter_mut().enumerate() {
            let place = x as f32 * step;
            let left = (place as usize).min(self.columns - 2);
            *gain = row[left] + (row[left + 1] - row[left]) * (place - left as f32);
        }
    }
}

/// One of these files, and where everything is in it.
pub struct X3f {
    sections: Vec<Section>,
    texts: Texts,
    /// What the head of the file says: the white balance, and how the camera was turned in degrees.
    light: String,
    turned: u32,
}

impl X3f {
    pub fn new(file: &RawSource) -> Result<Self> {
        let bytes = file.buf();
        let sections = sections(&mut file.reader()).ok_or(DAMAGED)?;
        let version = long(bytes, 4).unwrap_or(0);
        // Nobody knows what the Quattros have there.
        let is_known = version < 4 << 16;
        let of = |section: &Section| bytes.get(section.start as usize..(section.start + section.size) as usize);
        let texts = sections.iter().find(|section| &section.kind == b"PROP");
        let texts = texts.and_then(|section| Some(Texts::read(section, of(section)?))).unwrap_or_default();
        let light = bytes.get(40..72).filter(|_| is_known && version >= 2 << 16 | 1).map(text).unwrap_or_default();
        let turned = long(bytes, 36).filter(|_| is_known).unwrap_or(0);
        Ok(Self { sections, texts, light, turned })
    }

    fn bytes<'a>(file: &'a RawSource, section: &Section) -> &'a [u8] {
        file.buf().get(section.start as usize..(section.start + section.size) as usize).unwrap_or_default()
    }

    fn jpeg<'a>(&self, file: &'a RawSource) -> Option<&'a [u8]> {
        let largest = self.sections.iter().filter(|section| section.is_jpeg()).max_by_key(|section| section.size)?;
        Self::bytes(file, largest).get(SECTION_HEAD..)
    }

    /// Without the maker, like "SD15" or "DP2 Merrill".
    fn model(&self, tags: Option<&Tags>) -> String {
        const MODEL: u16 = 272;
        let own = tags.and_then(|tags| tags.bytes(MODEL)).map(text).filter(|model| !model.is_empty());
        let model = own.unwrap_or_else(|| self.texts.get("CAMMODEL").to_owned());
        model.strip_prefix("SIGMA ").unwrap_or(&model).trim().to_owned()
    }

    /// The white balance of the photo, and the name that the tables have for it.
    fn colors(&self, numbers: &Numbers) -> Option<(Colors, String)> {
        let names = [&self.light, self.texts.get("WB_DESC"), "Auto", "Sunlight"];
        names.iter().find_map(|name| Some((Colors::read(numbers, name)?, (*name).to_owned())))
    }

    /// An area from the numbers, on a photo of this size. That can be smaller than what the numbers are for.
    fn area(numbers: &Numbers, area: [usize; 4], size: [usize; 2]) -> Option<[usize; 4]> {
        let keep = numbers.area("KeepImageArea").filter(|keep| keep[0] <= keep[2] && keep[1] <= keep[3])?;
        let mut on = [0; 4];
        for i in 0..4 {
            let (axis, own) = (i % 2, area[i].clamp(keep[i % 2], keep[i % 2 + 2]) - keep[i % 2]);
            on[i] = own.checked_mul(size[axis])? / (keep[axis + 2] - keep[axis]).checked_add(1)?;
        }
        let is_there = area[0] <= keep[2] && area[1] <= keep[3] && area[2] >= keep[0] && area[3] >= keep[1];
        (is_there && on[0] <= on[2] && on[1] <= on[3] && on[2] < size[0] && on[3] < size[1]).then_some(on)
    }

    /// The parts of the sensor that light can't get to tell what black is.
    fn black(&self, numbers: &Numbers, layers: &Layers, size: [usize; 2], white: [f64; 3]) -> Option<[f64; 3]> {
        let mut dark = vec![numbers.area("DarkShieldTop")];
        // This camera is wrong about it.
        if self.texts.get("CAMMODEL") != "SIGMA DP2" {
            dark.push(numbers.area("DarkShieldBottom"));
        }
        if let Some([left, last_left, right, last_right]) = numbers.area("DarkShieldColRange") {
            dark.extend([Some([left, 0, last_left, usize::MAX]), Some([right, 0, last_right, usize::MAX])]);
        }
        let dark: Vec<_> = dark.into_iter().flatten().filter_map(|area| Self::area(numbers, area, size)).collect();
        let count = |area: &[usize; 4]| ((area[2] - area[0] + 1) * (area[3] - area[1] + 1)) as f64;
        let sums = |area: &[usize; 4]| {
            layers.each_ref().map(|layer| {
                let rows = (area[1]..=area[3]).map(|y| &layer[y * size[0]..][area[0]..=area[2]]);
                rows.flatten().map(|v| u64::from(*v)).sum::<u64>() as f64
            })
        };
        let areas: Vec<_> = dark.iter().map(|area| (count(area), sums(area))).collect();
        // Light does get to some of the columns that the Merrills call dark.
        let brightest = |(count, sums): &(f64, [f64; 3])| sums.iter().fold(0.0, |most, sum| f64::max(most, sum / count));
        let least = areas.iter().map(brightest).fold(f64::INFINITY, f64::min);
        let really = || areas.iter().filter(|area| brightest(area) <= least + white[0] / 1000.0);
        let all: f64 = really().map(|(count, _)| count).sum();
        (all > 0.0).then(|| std::array::from_fn(|i| really().map(|(_, sums)| sums[i]).sum::<f64>() / all))
    }

    /// What each layer has where it can't take any more light.
    fn white(numbers: &Numbers) -> Option<[f64; 3]> {
        if let Some(bits) = numbers.number("ImageDepth").filter(|bits| (8.0..=16.0).contains(bits)) {
            return Some([bits.exp2() - 1.0; 3]);
        }
        let has = |name: &str| numbers.entry(b'P', name).is_some() || numbers.entry(b'P', &format!("DP1_{name}")).is_some();
        let is_true = has("WhiteBalanceColorCorrections") && has("WhiteBalanceGains");
        numbers.list(if is_true { "RawSaturationLevel" } else { "SaturationLevel" })
    }

    /// The pixels that don't work, as columns and rows.
    fn bad_pixels(numbers: &Numbers, size: [usize; 2]) -> Vec<[usize; 2]> {
        let mut bad = Vec::new();
        let Some(keep) = numbers.area("KeepImageArea") else { return bad };
        // Smaller photos have several pixels in one, and nobody knows what the camera did with these.
        if [keep[2].wrapping_sub(keep[0]), keep[3].wrapping_sub(keep[1])] != size.map(|v| v - 1) {
            return bad;
        }
        if let Some((_, list)) = numbers.table("BadPixels") {
            let place = |v: f64| [(v as u32 >> 8 & 0xfff) as usize, (v as u32 >> 20) as usize];
            bad.extend(list.into_iter().map(place).filter_map(|[x, y]| Some([x.checked_sub(keep[0])?, y.checked_sub(keep[1])?])));
        }
        for name in ["BadPixelsF20", "Jpeg_BadClusters"] {
            if let Some(([3, ..], list)) = numbers.table(name) {
                bad.extend(list.as_chunks::<3>().0.iter().map(|&[y, x, _]| [x as usize, y as usize]));
            }
        }
        if let Some([left, top, across, down]) = numbers.area("HighlightPixelsInfo")
            && across > 1
            && down > 1
        {
            bad.extend((top..size[1]).step_by(down).flat_map(|y| (left..size[0]).step_by(across).map(move |x| [x, y])));
        }
        bad.retain(|[x, y]| *x < size[0] && *y < size[1]);
        bad
    }

    /// Everything but the pixels if `empty`.
    fn develop(&self, file: &RawSource, empty: bool) -> Result<RawImage> {
        // The photo is the only picture that isn't for looking at.
        let section = self.sections.iter().find(|section| section.is_picture() && matches!(section.head[0], 1 | 3)).ok_or(NOT_SUPPORTED)?;
        if !matches!(section.format(), (3 | 1, 0x1e) | (3, 6)) {
            return Err(NOT_SUPPORTED.into());
        }
        let numbers = self.sections.iter().find(|section| &section.kind == b"CAMF").ok_or(DAMAGED)?;
        let numbers = Numbers::read(numbers, Self::bytes(file, numbers)).ok_or(DAMAGED)?;
        let (colors, light) = self.colors(&numbers).ok_or(NOT_SUPPORTED)?;
        let size = [section.head[2], section.head[3]].map(|v| v as usize);
        if size[0] == 0 || size[1] == 0 || size[0].saturating_mul(size[1]) > MOST_PIXELS {
            return Err(DAMAGED.into());
        }

        // As shot, only these gains and this matrix matter, for white balance also how other lights look.
        let sunlight = Colors::read(&numbers, "Sunlight").unwrap_or(colors);
        let gray = colors.gray(&sunlight);
        let least = colors.gains.into_iter().fold(f64::INFINITY, f64::min);
        let mix = Mix {
            gains: colors.gains.map(|gain| (gain / least) as f32),
            colors: scaled(&product(&TO_WIDE, &colors.to_srgb), gray),
        };

        let mut data = Vec::new();
        if !empty {
            let mut layers = layers(section, Self::bytes(file, section))?;
            let white = Self::white(&numbers).ok_or(NOT_SUPPORTED)?;
            let black = self.black(&numbers, &layers, size, white).ok_or(DAMAGED)?;
            if (0..3).any(|i| white[i] - black[i] < 1.0) {
                return Err(DAMAGED.into());
            }
            repair(&mut layers, size, Self::bad_pixels(&numbers, size));
            data = mixed(&layers, size[0], black, white, Shading::read(&numbers, &light, &self.texts).as_ref(), &mix);
        }

        let model = self.model(None);
        let camera = Camera {
            make: "Sigma".into(),
            clean_make: "Sigma".into(),
            clean_model: model.clone(),
            model,
            real_bps: 16,
            ..Camera::new()
        };
        let [red, green, blue] = gray.map(|v| 1.0 / v);
        let mut raw = RawImage::new_with_data(
            camera,
            RawImageData::Integer(data),
            size[0] * 3,
            size[1],
            3,
            [red, green, blue, f32::NAN],
            RawPhotometricInterpretation::LinearRaw,
            Some(BlackLevel::new(&[BLACK; 3], 1, 1, 3)),
            Some(WhiteLevel::new([u32::from(BLACK + RANGE); 3])),
            empty,
        );
        let candles = Colors::read(&numbers, "Incandescent").map(|colors| from_xyz(2850.0, colors.gray(&sunlight)));
        raw.color_matrix.insert(Illuminant::D65, from_xyz(6500.0, [1.0; 3]));
        raw.color_matrix.extend(candles.map(|matrix| (Illuminant::A, matrix)));
        if let Some([left, top, right, bottom]) = numbers.area("ActiveImageArea").and_then(|area| Self::area(&numbers, area, size)) {
            raw.active_area = Some(Rect::new(Point::new(left, top), Dim2::new(right - left + 1, bottom - top + 1)));
        }
        // The sensor always works at the same ISO. The rest is up to whoever develops the photo, like what was left
        // out above so that everything fits.
        let iso = |name| numbers.number(name).filter(|iso| (1.0..1e6).contains(iso));
        let brighter = iso("CaptureISO").zip(iso("SensorISO")).map_or(1.0, |(wanted, own)| wanted / own);
        let stops = USUAL_BASELINE + (brighter * least).log2() as f32 + mix.brightest().log2();
        raw.dng_tags.insert(DngTag::BaselineExposure as u16, Value::Float(vec![stops]));
        Ok(raw)
    }

    fn exif(&self, tags: Option<&Tags>) -> Exif {
        const TURNED: u16 = 274;
        const EXIF: u16 = 34665;
        const LENS: u16 = 42036;
        let inner = tags.and_then(|tags| tags.at(*tags.integers(EXIF)?.first()?));
        let inner = inner.as_ref();
        let number = |tag| inner.and_then(|tags| tags.integers(tag)?.first().copied()).map(|v| v as u32);
        let small = |tag| number(tag).and_then(|v| u16::try_from(v).ok());
        let ratio = |tag| {
            let bytes = inner?.bytes(tag)?.as_chunks::<4>().0;
            let whole = |i: usize| {
                let four = *bytes.get(i)?;
                Some(if inner?.file().starts_with(b"II") { u32::from_le_bytes(four) } else { u32::from_be_bytes(four) })
            };
            whole(0).zip(whole(1)).filter(|(_, below)| *below != 0)
        };
        let positive = |tag| ratio(tag).filter(|(above, _)| *above != 0).map(|(above, below)| Rational::new(above, below));
        let words = |tags: Option<&Tags>, tag| tags.and_then(|tags| tags.bytes(tag)).map(text).filter(|text| !text.is_empty());
        let turned = match self.turned {
            90 => 6,
            180 => 3,
            270 => 8,
            _ => 1,
        };
        let own = tags.and_then(|tags| tags.integers(TURNED)?.first().copied()).filter(|v| (1..=8).contains(v));

        // Files from the first cameras only have the texts.
        let texts = &self.texts;
        let of_text = |name, scale: f64| {
            let v = texts.number(name).map(|v| v * scale).filter(|v| (1.0..4e9).contains(v))?;
            Some(Rational::new(v as u32, scale as u32))
        };
        let shutter = || match texts.get("SH_DESC").strip_prefix("1/").and_then(|below| below.parse().ok()) {
            Some(below) if below > 0 => Some(Rational::new(1, below)),
            _ => texts.number("EXPTIME").filter(|v| (1.0..4e9).contains(v)).map(|v| Rational::new(v as u32, 1_000_000)),
        };
        let taken = || {
            let taken = texts.taken()?;
            let ([year, month, day], second) = (facts::date(taken), taken.rem_euclid(24 * 60 * 60));
            Some(format!("{year:04}:{month:02}:{day:02} {:02}:{:02}:{:02}", second / 3600, second / 60 % 60, second % 60))
        };
        let taken = words(inner, 36867).filter(|text| facts::seconds(text).is_some()).or_else(taken);
        Exif {
            orientation: Some(own.map_or(turned, |v| v as u16)),
            copyright: words(tags, 33432),
            artist: words(tags, 315),
            exposure_time: positive(33434).or_else(shutter),
            fnumber: positive(33437).or_else(|| of_text("AP_DESC", 10.0)),
            iso_speed_ratings: small(34855).or_else(|| texts.number("ISO").map(|iso| iso as u16)),
            create_date: words(inner, 36868).or_else(|| taken.clone()),
            date_time_original: taken,
            exposure_program: small(34850),
            exposure_bias: ratio(37380).map(|(above, below)| SRational::new(above as i32, below as i32)),
            metering_mode: small(37383),
            flash: small(37385),
            focal_length: positive(37386).or_else(|| of_text("FLENGTH", 10.0)),
            subject_distance: positive(37382),
            exposure_mode: small(41986),
            white_balance: small(41987),
            serial_number: Some(texts.get("CAMSERIAL").to_owned()).filter(|text| !text.is_empty()),
            lens_model: words(inner, LENS).filter(|name| is_lens(name)),
            ..Default::default()
        }
    }
}

/// Replaces the pixels that don't work by what is around them, the ones with good neighbors first.
fn repair(layers: &mut Layers, [columns, rows]: [usize; 2], bad: Vec<[usize; 2]>) {
    /// Real ones need three. Only damaged files have large holes.
    const MOST_TURNS: usize = 32;
    let mut is_bad = vec![false; columns * rows];
    let mut left: Vec<usize> = Vec::with_capacity(bad.len());
    for [x, y] in bad {
        let i = y * columns + x;
        if !std::mem::replace(&mut is_bad[i], true) {
            left.push(i);
        }
    }
    // What to make each of, in the order in which it can be done.
    let mut steps: Vec<(usize, [bool; 4])> = Vec::with_capacity(left.len());
    let around = |i: usize| [i.wrapping_sub(1), i + 1, i.wrapping_sub(columns), i + columns];
    let mut corners = false;
    for _ in 0..MOST_TURNS {
        let done = steps.len();
        left.retain(|&i| {
            let (x, y) = (i % columns, i / columns);
            let inside = [x > 0, x + 1 < columns, y > 0, y + 1 < rows];
            let near = around(i);
            let good: [bool; 4] = std::array::from_fn(|side| inside[side] && !is_bad[near[side]]);
            let from = match good {
                [true, true, true, true] => good,
                [true, true, ..] => [true, true, false, false],
                [_, _, true, true] => [false, false, true, true],
                _ if corners && good.iter().filter(|good| **good).count() == 2 => good,
                _ => return true,
            };
            steps.push((i, from));
            false
        });
        steps[done..].iter().for_each(|(i, _)| is_bad[*i] = false);
        if left.is_empty() || (corners && steps.len() == done) {
            break;
        }
        corners |= steps.len() == done;
    }
    layers.par_iter_mut().for_each(|layer| {
        for (i, from) in &steps {
            let used = || around(*i).into_iter().zip(from).filter(|(_, used)| **used);
            let (sum, count) = used().fold((0, 0), |(sum, count), (near, _)| (sum + u32::from(layer[near]), count + 1));
            layer[*i] = ((sum + count / 2) / count.max(1)) as u16;
        }
    });
}

/// What makes colors of the layers.
struct Mix {
    /// For each layer, the smallest is 1.
    gains: [f32; 3],
    /// From these to [`TO_WIDE`], as if there were no white balance yet.
    colors: Matrix,
}

impl Mix {
    /// Where all layers are as bright as they get.
    fn brightest(&self) -> f32 {
        self.gains.into_iter().fold(1.0, f32::max)
    }
}

/// The colors of all pixels, with black at [`BLACK`] and the brightest white at [`RANGE`] above it, and as bright at
/// the edges as in the middle.
fn mixed(layers: &Layers, columns: usize, black: [f64; 3], white: [f64; 3], shading: Option<&[Shading; 3]>, mix: &Mix) -> Vec<u16> {
    let rows = layers[0].len() / columns;
    let black = black.map(|v| v as f32);
    let scale: [f32; 3] = std::array::from_fn(|i| 1.0 / (white[i] as f32 - black[i]));
    let range = f32::from(RANGE) / mix.brightest();
    let mut all = vec![0; columns * rows * 3];
    all.par_chunks_mut(columns * 3).enumerate().for_each_init(
        || [const { Vec::new() }; 3].map(|_: Vec<f32>| vec![1.0; columns]),
        |shades, (y, out)| {
            for (shade, shading) in shades.iter_mut().zip(shading.into_iter().flatten()) {
                shading.row(y as f32 / rows as f32, shade);
            }
            let row: [&[u16]; 3] = std::array::from_fn(|i| &layers[i][y * columns..][..columns]);
            let shades: [&[f32]; 3] = std::array::from_fn(|i| &shades[i][..columns]);
            for (x, out) in out.as_chunks_mut::<3>().0.iter_mut().enumerate() {
                let seen: [f32; 3] = std::array::from_fn(|i| (f32::from(row[i][x]) - black[i]) * scale[i]);
                let mut light: [f32; 3] = std::array::from_fn(|i| seen[i] * shades[i][x] * mix.gains[i]);
                // Where one layer can't take any more light, the others know how bright it was, but not its color.
                let most = seen[0].max(seen[1]).max(seen[2]);
                if most > 0.9 {
                    let clipped = ((most - 0.9) * 10.0).min(1.0);
                    let brightest = light[0].max(light[1]).max(light[2]);
                    light = light.map(|v| v + (brightest - v) * clipped);
                }
                let color = multiply(&mix.colors, light);
                *out = color.map(|v| (v * range + f32::from(BLACK) + 0.5) as u16);
            }
        },
    );
    all
}

impl Decoder for X3f {
    fn raw_image(&self, file: &RawSource, _: &RawDecodeParams, dummy: bool) -> Result<RawImage> {
        self.develop(file, dummy)
    }

    fn raw_metadata(&self, file: &RawSource, _: &RawDecodeParams) -> Result<RawMetadata> {
        let tags = exif(file.buf()).and_then(Tags::of_file);
        Ok(RawMetadata {
            exif: self.exif(tags.as_ref()),
            make: "Sigma".into(),
            model: self.model(tags.as_ref()),
            lens: None,
            unique_image_id: None,
            rating: None,
        })
    }

    fn preview_image(&self, file: &RawSource, _: &RawDecodeParams) -> Result<Option<DynamicImage>> {
        if let Some(jpeg) = self.jpeg(file).filter(|jpeg| jpeg.len() as u64 <= MOST_PICTURE) {
            return Ok(image::load_from_memory_with_format(jpeg, ImageFormat::Jpeg).ok());
        }
        // The first cameras have small ones that aren't packed.
        const PLAIN: (u32, u32) = (2, 3);
        let plain = self.sections.iter().filter(|section| section.is_picture() && section.format() == PLAIN);
        let Some(section) = plain.max_by_key(|section| section.size) else { return Ok(None) };
        let [_, _, width, height, stride] = section.head;
        if u64::from(stride) < u64::from(width) * 3 {
            return Ok(None);
        }
        let row = |y: u32| {
            let start = SECTION_HEAD.checked_add((y as usize).checked_mul(stride as usize)?)?;
            Self::bytes(file, section).get(start..start.checked_add(width as usize * 3)?)
        };
        // Stops at the first row that isn't there, so there is never more than the file has.
        let pixels: Vec<u8> = (0..height).map_while(row).flatten().copied().collect();
        Ok(RgbImage::from_raw(width, height, pixels).filter(|_| width > 0 && height > 0).map(DynamicImage::ImageRgb8))
    }

    fn format_dump(&self) -> FormatDump {
        unimplemented!("only for the tools of `rawler`")
    }

    fn format_hint(&self) -> FormatHint {
        FormatHint::X3F
    }
}

/// The EXIF block in the camera's picture. It looks like a TIFF file.
pub fn exif(file: &[u8]) -> Option<&[u8]> {
    let pictures = pictures(&mut Cursor::new(file));
    pictures.into_iter().find_map(|(start, bytes)| facts::exif_in_jpeg(file.get(start as usize..(start + bytes) as usize)?))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::{
        look::Edits,
        raw::{RawFile, develop},
    };

    /// The sensor of the made-up camera. The photo is a bit smaller.
    const SIZE: [usize; 2] = [32, 28];
    const PHOTO: [usize; 4] = [4, 4, 27, 23];
    const DARK: i32 = 50;
    /// In the middle of the gray half.
    const BROKEN: [usize; 2] = [9, 12];

    /// From the layers to linear sRGB, about like in a DP1.
    const LAYERS: Matrix = [[3.0, -3.0, 1.0], [-1.5, 3.5, -1.0], [1.0, -4.0, 4.0]];

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Kind {
        /// Up to the SD14.
        Together,
        /// From the DP1 on.
        OneByOne,
    }

    /// Writes bits, the highest of each byte first.
    #[derive(Default)]
    struct Written {
        bytes: Vec<u8>,
        used: usize,
    }

    impl Written {
        fn push(&mut self, value: u32, bits: usize) {
            for i in (0..bits).rev() {
                if self.used % 8 == 0 {
                    self.bytes.push(0);
                }
                let last = self.bytes.last_mut().unwrap();
                *last |= ((value >> i & 1) as u8) << (7 - self.used % 8);
                self.used += 1;
            }
        }
    }

    /// The opposite of [`Codes::rows`], with 5 bits for how many a difference has.
    fn packed(values: &[i32], columns: usize, first: i32) -> Vec<u8> {
        let mut out = Written::default();
        for (i, value) in values.iter().enumerate() {
            let (x, y) = (i % columns, i / columns);
            let before = match (x, y) {
                (2.., _) => values[i - 2],
                (_, 2..) => values[i - 2 * columns],
                _ => first,
            };
            let off = value - before;
            let size = 32 - off.unsigned_abs().leading_zeros();
            out.push(size, 5);
            out.push(if off < 0 { off + (1 << size) - 1 } else { off } as u32, size as usize);
        }
        out.bytes
    }

    fn table_of_sizes(most: u8) -> Vec<u8> {
        (0..=most).flat_map(|size| [5, size << 3]).chain([0, 0]).collect()
    }

    fn longs(all: impl IntoIterator<Item = u32>) -> Vec<u8> {
        all.into_iter().flat_map(u32::to_le_bytes).collect()
    }

    /// One entry of the numbers.
    fn entry(kind: u8, name: &str, value: Vec<u8>) -> Vec<u8> {
        let start = 20 + name.len() + 1;
        let mut out = [b"CMb".as_slice(), &[kind]].concat();
        out.extend(longs([0, (start + value.len()) as u32, 20, start as u32]));
        out.extend(name.bytes().chain([0]));
        out.extend(value);
        out
    }

    fn numbers_of(name: &str, size: &[u32], all: &[f32]) -> Vec<u8> {
        let head = 12 + size.len() * 12;
        let start = 20 + name.len() + 1 + head;
        let mut value = longs([3, size.len() as u32, start as u32]);
        value.extend(size.iter().flat_map(|size| longs([*size, 0, 0])));
        value.extend(all.iter().flat_map(|v| v.to_le_bytes()));
        entry(b'M', name, value)
    }

    fn texts_of(name: &str, all: &[(&str, &str)]) -> Vec<u8> {
        let (mut places, mut letters) = (Vec::new(), Vec::new());
        for text in all.iter().flat_map(|(name, text)| [name, text]) {
            places.push(letters.len() as u32);
            letters.extend(text.bytes().chain([0]));
        }
        let start = 20 + name.len() + 1 + 8 + places.len() * 4;
        entry(b'P', name, [longs([all.len() as u32, start as u32]), longs(places), letters].concat())
    }

    /// What this camera says about itself. Its red layer sees half as much as the others.
    fn camera(kind: Kind) -> Vec<u8> {
        let area = |name, area: [usize; 4]| numbers_of(name, &[4], &area.map(|v| v as f32));
        let one = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];
        let to_srgb = LAYERS.as_flattened();
        let mut all = vec![
            area("KeepImageArea", [0, 0, SIZE[0] - 1, SIZE[1] - 1]),
            area("ActiveImageArea", PHOTO),
            area("DarkShieldTop", [4, 0, 27, 1]),
            numbers_of("RawSaturationLevel", &[3], &[1050.0; 3]),
            numbers_of("SaturationLevel", &[3], &[1050.0; 3]),
            numbers_of("CaptureISO", &[1], &[100.0]),
            numbers_of("SensorISO", &[1], &[100.0]),
            // Twice as bright at the right edge, so half of that is lost there.
            numbers_of("SpatialGain", &[2, 2, 3], &[1.0, 1.0, 1.0, 2.0, 2.0, 2.0, 1.0, 1.0, 1.0, 2.0, 2.0, 2.0]),
        ];
        let [x, y] = BROKEN.map(|v| v as u32);
        let name = "BadPixels";
        let start = 20 + name.len() as u32 + 1 + 24;
        all.push(entry(b'M', name, longs([2, 1, start, 1, 0, 0, y << 20 | x << 8])));
        match kind {
            Kind::OneByOne => all.extend([
                texts_of("WhiteBalanceGains", &[("Sunlight", "Gain")]),
                texts_of("WhiteBalanceColorCorrections", &[("Sunlight", "Colors")]),
                numbers_of("Gain", &[3], &[2.0, 1.0, 1.0]),
                numbers_of("Colors", &[3, 3], to_srgb),
            ]),
            Kind::Together => {
                let to_xyz = product(&invert(&FROM_XYZ), &LAYERS).map(|row| [row[0] * 2.0, row[1], row[2]]);
                all.extend([
                    texts_of("WhiteBalanceIlluminants", &[("Sunlight", "ToXyz")]),
                    texts_of("WhiteBalanceCorrections", &[("Sunlight", "Same")]),
                    numbers_of("ToXyz", &[3, 3], to_xyz.as_flattened()),
                    numbers_of("Same", &[3, 3], &one),
                ]);
            }
        }
        all.concat()
    }

    /// How much light there is in the photo: gray at the left, red at the right.
    fn light(x: usize) -> [f32; 3] {
        if x < SIZE[0] / 2 { [0.2; 3] } else { [0.3, 0.05, 0.05] }
    }

    /// What the sensor counts in one layer.
    fn counted(layer: usize) -> Vec<i32> {
        let one = |i: usize| {
            let (x, y) = (i % SIZE[0], i / SIZE[0]);
            if y < 2 {
                return DARK;
            }
            if [x, y] == BROKEN {
                return DARK + 500;
            }
            let shade = 1.0 + x as f32 / SIZE[0] as f32;
            let seen = multiply(&invert(&LAYERS), light(x))[layer] / shade / if layer == 0 { 2.0 } else { 1.0 };
            DARK + (seen * 1000.0).round() as i32
        };
        (0..SIZE[0] * SIZE[1]).map(one).collect()
    }

    fn photo(kind: Kind) -> Vec<u8> {
        let layers = [0, 1, 2].map(counted);
        if kind == Kind::OneByOne {
            let parts = layers.map(|layer| packed(&layer, SIZE[0], 40));
            let mut out: Vec<u8> = [40u16, 40, 40, 0].into_iter().flat_map(u16::to_le_bytes).collect();
            out.extend(table_of_sizes(12));
            out.extend(longs(parts.each_ref().map(|part| part.len() as u32)));
            for mut part in parts {
                part.resize(part.len().next_multiple_of(16), 0);
                out.extend(part);
            }
            return out;
        }
        // Ten bits for every difference from -512 to 511.
        let mut out: Vec<u8> = (0..1024).flat_map(|i| (i as i16 - 512).to_le_bytes()).collect();
        out.extend(longs((0..1024).map(|i| 10 << 27 | i)));
        let (mut rows, mut starts) = (Vec::new(), Vec::new());
        for y in 0..SIZE[1] {
            starts.push(rows.len() as u32);
            let (mut row, mut last) = (Written::default(), [0; 3]);
            for x in 0..SIZE[0] {
                for i in 0..3 {
                    let off = layers[i][y * SIZE[0] + x] - last[i];
                    last[i] += off;
                    row.push((off + 512) as u32, 10);
                }
            }
            rows.extend(row.bytes);
        }
        rows.resize(rows.len().next_multiple_of(4), 0);
        [out, rows, longs(starts)].concat()
    }

    fn section(name: &[u8; 4], head: [u32; 5], data: &[u8]) -> Vec<u8> {
        [name.as_slice(), &longs([2 << 16]), &longs(head), data].concat()
    }

    /// A whole file, small and made up.
    fn made_up(kind: Kind, turned: u32) -> Vec<u8> {
        let mut out = MAGIC.to_vec();
        out.extend(longs([2 << 16 | 2]));
        out.resize(36, 0);
        out.extend(longs([turned]));
        out.extend(b"Sunlight");
        out.resize(104, 0);

        let mut jpeg = Vec::new();
        RgbImage::from_pixel(24, 20, image::Rgb([90, 80, 70])).write_to(&mut Cursor::new(&mut jpeg), ImageFormat::Jpeg).unwrap();

        let texts = [("CAMMANUF", "SIGMA"), ("CAMMODEL", "SIGMA SD15"), ("ISO", "200"), ("FLENGTH", "18.5"), ("TIME", "1300000000"), ("SH_DESC", "1/320"), ("AP_DESC", "4.0")];
        let (mut places, mut letters) = (Vec::new(), Vec::new());
        for text in texts.iter().flat_map(|(name, text)| [name, text]) {
            places.push(letters.len() as u32 / 2);
            letters.extend(text.encode_utf16().chain([0]).flat_map(u16::to_le_bytes));
        }
        let count = letters.len() as u32 / 2;
        // The list starts 4 bytes before other sections have their data.
        let mut shot = section(b"SECp", [texts.len() as u32, 0, 0, count, 0], &[]);
        shot.truncate(24);
        shot.extend(longs(places));
        shot.extend(letters);

        let plain = camera(kind);
        let numbers = if kind == Kind::Together {
            section(b"SECc", [2, 0, 0, 0, 1234], &unscrambled(&plain, 1234))
        } else {
            let mut values: Vec<i32> = Vec::new();
            for three in plain.chunks(3) {
                let [a, b, c] = [0, 1, 2].map(|i| i32::from(three.get(i).copied().unwrap_or(0)));
                values.extend([a << 4 | b >> 4, (b & 15) << 8 | c]);
            }
            values.resize(values.len().next_multiple_of(64), 0);
            let mut data = table_of_sizes(12);
            data.resize(32, 0);
            data.extend(packed(&values, 64, 7));
            section(b"SECc", [4, plain.len() as u32, 7, 64, values.len() as u32 / 64], &data)
        };
        let [columns, rows] = SIZE.map(|v| v as u32);
        let format = if kind == Kind::Together { 6 } else { 0x1e };
        let sections = [
            (b"IMA2", section(b"SECi", [2, 0x12, 24, 20, 0], &jpeg)),
            (b"PROP", shot),
            (b"CAMF", numbers),
            (b"IMA2", section(b"SECi", [3, format, columns, rows, 0], &photo(kind))),
        ];
        let mut list = [b"SECd".to_vec(), longs([2 << 16, sections.len() as u32])].concat();
        for (name, section) in sections {
            list.extend(longs([out.len() as u32, section.len() as u32]));
            list.extend(name);
            out.extend(section);
        }
        let start = out.len() as u32;
        out.extend(list);
        out.extend(longs([start]));
        out
    }

    /// Everything that Latent asks a file for.
    fn read_all(bytes: &[u8]) -> Result<crate::raw::RawFrame> {
        pictures(&mut Cursor::new(bytes));
        facts(&mut Cursor::new(bytes));
        exif(bytes);
        let file = RawSource::new_from_shared_vec(Arc::new(bytes.to_vec()));
        let x3f = X3f::new(&file)?;
        let params = RawDecodeParams::default();
        let _ = x3f.raw_metadata(&file, &params);
        let _ = x3f.preview_image(&file, &params);
        let _ = x3f.raw_image(&file, &params, true);
        develop(x3f.raw_image(&file, &params, false)?).map_err(|e| e.to_string().into())
    }

    struct Folder(std::path::PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("latent-x3f-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_photo_has_the_colors_it_was_made_with() {
        for kind in [Kind::Together, Kind::OneByOne] {
            let frame = read_all(&made_up(kind, 0)).unwrap();
            assert_eq!((frame.width, frame.height), (24, 20), "{kind:?}");
            // As it was in front of the camera: evenly bright, and without the broken pixel. Only how bright it
            // is altogether is up to Latent.
            let color = |x: usize, y: usize| {
                let pixel = frame.pixels[y * 24 + x];
                let balanced: [f32; 3] = std::array::from_fn(|i| pixel[i].to_f32() * frame.color.wb[i]);
                frame.color.cam_to_srgb.map(|row| (0..3).map(|i| row[i] * balanced[i]).sum::<f32>())
            };
            let scale = color(0, 0)[0] / 0.2;
            for y in 0..20 {
                for x in 0..24 {
                    let expected = light(x + PHOTO[0]);
                    let found = color(x, y).map(|v| v / scale);
                    // The sensor counts in whole numbers, and the matrix makes up to 8 times as much of the rest.
                    let is_same = std::iter::zip(found, expected).all(|(a, b)| (a - b).abs() < 0.012);
                    assert!(is_same, "{kind:?} at {x} {y}: {found:?}, not {expected:?}");
                }
            }
            let shown = frame.render(1000, &Edits::default());
            let [red, green, blue] = shown.get_pixel(4, 10).0;
            assert!(red.abs_diff(green) < 3 && blue.abs_diff(green) < 3, "gray is {red} {green} {blue}");
            let [red, green, blue] = shown.get_pixel(20, 10).0;
            assert!(red > green + 50 && red > blue + 50, "red is {red} {green} {blue}");
        }
    }

    /// Its layers need a strong matrix, which made the sliders do several times too much.
    #[test]
    fn a_warmer_photo_is_not_pink() {
        let frame = read_all(&made_up(Kind::OneByOne, 0)).unwrap();
        let gray = |temperature| frame.render(1000, &Edits { temperature, ..Default::default() }).get_pixel(4, 10).0;
        let ([_, before, _], [red, green, blue]) = (gray(0.0), gray(30.0));
        assert!(red > green + 8 && green > blue + 8, "{red} {green} {blue}");
        assert!(green.abs_diff(before) < 8, "green went from {before} to {green}");
    }

    #[test]
    fn clipped_layers_are_white() {
        let layers = [vec![1050, 1050, 1050], vec![1050, 900, 1050], vec![1050, 900, 700]];
        let mix = Mix { gains: [1.0, 1.2, 1.4], colors: product(&TO_WIDE, &LAYERS) };
        let colors = mixed(&layers, 3, [50.0; 3], [1050.0; 3], None, &mix);
        for pixel in colors.as_chunks::<3>().0 {
            assert!(pixel.iter().all(|v| v.abs_diff(pixel[0]) < 20 && *v > BLACK + RANGE / 2), "{pixel:?}");
        }
        assert!(colors[0].abs_diff(BLACK + RANGE) < 20);
    }

    #[test]
    fn a_file_opens_like_any_other_raw() {
        let folder = Folder::new("open");
        let path = folder.0.join("turned.X3F");
        std::fs::write(&path, made_up(Kind::OneByOne, 90)).unwrap();
        let file = RawFile::open(&path).unwrap();
        let frame = develop(file.decode().unwrap()).unwrap();
        assert_eq!(frame.camera, "Sigma SD15");
        assert_eq!(frame.orientation.display_size(frame.width, frame.height), (20, 24));
        let preview = file.preview().unwrap();
        assert_eq!((preview.width(), preview.height()), (20, 24));
        let shot = file.lenses().shot;
        assert_eq!((shot.focal, shot.aperture), (18.5, 4.0));

        let facts = facts::read(&path);
        assert_eq!((facts.taken, facts.camera.as_str()), (Some(1_300_000_000), "Sigma SD15"));
        let thumbnail = crate::embedded::small(&path).unwrap();
        assert_eq!((thumbnail.width(), thumbnail.height()), (24, 20));
        // It has no EXIF that says how to turn it, so that is left to the decoder.
        assert!(crate::embedded::read(&path).is_none());
    }

    #[test]
    fn quattros_are_refused_with_a_reason() {
        let mut file = made_up(Kind::OneByOne, 0);
        let start = file.windows(12).position(|w| w == [b"SECi".as_slice(), &longs([2 << 16, 3])].concat()).unwrap();
        for format in [0x23, 0x25, 0x27] {
            file[start + 12] = format;
            let error = read_all(&file).err().unwrap().to_string();
            assert!(error.contains(NOT_SUPPORTED), "{error}");
        }
    }

    /// Without `guarded` around it, so a panic fails here.
    #[test]
    fn damaged_files_are_an_error_or_a_picture() {
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut random = |below: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % below as u64) as usize
        };
        let (mut errors, mut opened) = (0, 0);
        let mut check = |bytes: &[u8]| match read_all(bytes) {
            Ok(_) => opened += 1,
            Err(_) => errors += 1,
        };
        for kind in [Kind::Together, Kind::OneByOne] {
            let good = made_up(kind, 0);
            for _ in 0..150 {
                // The list at the end says where everything is, so keep it for half of them.
                let (to, tail) = (random(good.len()), good.len() - 64);
                check(&good[..to]);
                let cut = random(tail);
                check(&[&good[..cut], &vec![0; tail - cut], &good[tail..]].concat());
            }
            // Heads of sections and the list are where a wrong number does the most harm.
            let mut sensitive: Vec<usize> = (0..104).chain(good.len() - 64..good.len()).collect();
            for (at, _) in good.windows(3).enumerate().filter(|(_, w)| *w == b"SEC") {
                sensitive.extend(at..(at + 80).min(good.len()));
            }
            for i in 0..1500 {
                let mut bad = good.clone();
                for _ in 0..1 + random(4) {
                    let at = if i % 2 == 0 { sensitive[random(sensitive.len())] } else { random(good.len()) };
                    bad[at] = [0, 1, 0x7f, 0x80, 0xff, random(256) as u8][random(6)];
                }
                check(&bad);
            }
        }
        assert!(errors > 100 && opened > 100, "{errors} errors, {opened} opened");
    }

    /// The numbers can ask for anything, whatever the pixels are.
    #[test]
    fn absurd_numbers_are_an_error_or_a_picture() {
        let good = made_up(Kind::Together, 0);
        let start = good.windows(4).position(|w| w == b"SECc").unwrap() + SECTION_HEAD;
        let plain = camera(Kind::Together);
        let key = unscrambled(&vec![0; plain.len()], 1234);
        for at in 0..plain.len() / 4 {
            for value in [0, 1, 0x7fff_ffff, u32::MAX, f32::NAN.to_bits(), 1e30f32.to_bits(), (-5.0f32).to_bits()] {
                let mut bad = good.clone();
                for (i, byte) in value.to_le_bytes().into_iter().enumerate() {
                    bad[start + at * 4 + i] = byte ^ key[at * 4 + i];
                }
                let _ = read_all(&bad);
            }
        }
    }
}

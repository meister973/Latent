//! The camera's own picture in a raw file, without reading the rest of that. For thumbnails: a folder of raws
//! has gigabytes, and these pictures are a small part of it. Only for formats where its place is known; for
//! all others, and whatever looks odd, `rawler` finds it.

use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
};

use image::{DynamicImage, ImageFormat, metadata::Orientation};

use crate::{facts, profile::Tags, versions, x3f};

/// The start of a file, where the place of the picture is.
const HEAD: u64 = 128 * 1024;
/// Larger than any camera makes them.
const LARGEST: u64 = 64 << 20;
const MAKE: u16 = 271;
const ORIENTATION: u16 = 274;
const PICTURE: u16 = 513;
const PICTURE_BYTES: u16 = 514;

/// Nikon and Samsung say it further back.
const LARGE_HEAD: u64 = 512 * 1024;
/// Sharp enough for the window until the photo is there.
const SHARP: u32 = 1000;
/// Takes about 40 ms to decode. The largest have ten times as many pixels.
const QUICK: u32 = 2600;

/// A picture for the first moments: the smallest that looks sharp in the window, or else the best of the tiny
/// ones. As it is in the file, so it may have to be turned. `None` if there is none that is quick.
pub fn small(path: &Path) -> Option<DynamicImage> {
    let mut file = File::open(versions::file(path)).ok()?;
    let mut head = Vec::new();
    (&mut file).take(LARGE_HEAD).read_to_end(&mut head).ok()?;
    let mut all: Vec<(Place, [u32; 2])> = Vec::new();
    let own = if x3f::is_x3f(&head) { in_x3f(&mut file) } else { places(&head) };
    for place in own {
        if let Some(size) = size_at(&mut file, place.start) {
            all.push((place, size));
        }
    }
    let edge = |(_, size): &&(Place, [u32; 2])| size[0].max(size[1]);
    let sharp = all.iter().filter(|one| (SHARP..=QUICK).contains(&edge(one))).min_by_key(edge);
    // `rawler` knows of a better one there, which is quick as well.
    let is_pentax = || Tags::of_file(&head).and_then(|root| root.bytes(MAKE)).is_some_and(|make| [&b"PENTAX"[..], b"RICOH"].iter().any(|name| make.starts_with(name)));
    if sharp.is_none() && is_pentax() {
        return None;
    }
    let (place, [width, height]) = sharp.or_else(|| all.iter().filter(|one| edge(one) < SHARP).max_by_key(edge))?;
    // The large ones have the shape of the photo. In tiny ones, there can be bars above and below.
    let [w, h] = place.size.or_else(|| all.iter().max_by_key(edge).map(|(_, size)| *size))?;
    if place.bytes > LARGEST {
        return None;
    }
    file.seek(SeekFrom::Start(place.start)).ok()?;
    let mut jpeg = Vec::new();
    file.take(place.bytes).read_to_end(&mut jpeg).ok()?;
    let picture = image::load_from_memory_with_format(&jpeg, ImageFormat::Jpeg).ok()?;
    let fitting = |side: u32, wanted: f64| if (f64::from(side) - wanted) > 0.01 * f64::from(side) { wanted.round() as u32 } else { side };
    let shape = f64::from(w) / f64::from(h);
    let (inside_w, inside_h) = (fitting(*width, f64::from(*height) * shape).max(1), fitting(*height, f64::from(*width) / shape).max(1));
    if (inside_w, inside_h) == (*width, *height) {
        return Some(picture);
    }
    Some(picture.crop_imm((width - inside_w) / 2, (height - inside_h) / 2, inside_w, inside_h))
}

/// All pictures that the start of a file knows about.
fn places(head: &[u8]) -> Vec<Place> {
    let mut all: Vec<Place> = place(head).into_iter().collect();
    let within = |start: usize, bytes: usize| Place { start: start as u64, bytes: bytes as u64, orientation: None, size: None };
    if let Some(large) = all.first().filter(|_| head.starts_with(b"FUJIFILMCCD-RAW")) {
        // Its own EXIF has a tiny one.
        let start = large.start as usize;
        if let Some(exif) = head.get(start..).and_then(facts::exif_in_jpeg) {
            let before = exif.as_ptr() as usize - head.as_ptr() as usize;
            all.extend(in_directories(exif, |at, bytes| within(before + at, bytes)));
        }
    } else if all.is_empty() || head.starts_with(b"II") || head.starts_with(b"MM") {
        all = in_directories(head, within);
    }
    all
}

/// The pictures in one of Sigma's files, the largest first.
fn in_x3f(file: &mut File) -> Vec<Place> {
    let all = x3f::pictures(file).into_iter();
    all.map(|(start, bytes)| Place { start, bytes, orientation: None, size: None }).collect()
}

/// The pictures in the directories of a TIFF file, which most raws are.
fn in_directories(head: &[u8], within: impl Fn(usize, usize) -> Place) -> Vec<Place> {
    const KIND: u16 = 254;
    const COMPRESSION: u16 = 259;
    const STRIP: u16 = 273;
    const STRIP_BYTES: u16 = 279;
    const INSIDE: u16 = 330;
    /// Files can be broken, and go in circles.
    const MOST: usize = 24;
    let (Some(order), Some(first)) = (head.get(..2), head.get(4..8)) else { return Vec::new() };
    let little = order == b"II";
    if !little && order != b"MM" {
        return Vec::new();
    }
    let number = |bytes: &[u8]| bytes.iter().enumerate().fold(0, |sum, (i, byte)| {
        sum | usize::from(*byte) << (8 * if little { i } else { bytes.len() - 1 - i })
    });
    let mut found = Vec::new();
    let mut waiting = vec![number(first)];
    let mut seen = 0;
    while let Some(start) = waiting.pop().filter(|_| seen < MOST) {
        seen += 1;
        let (Some(tags), Some(count)) = (Tags::directory(head, start, little), head.get(start..start + 2)) else { continue };
        let after = start + 2 + number(count) * 12;
        waiting.extend(head.get(after..after + 4).map(number).filter(|next| *next > 0));
        let list = |tag| tags.integers(tag).unwrap_or_default().into_iter().map(|v| v as usize).collect::<Vec<_>>();
        waiting.extend(list(INSIDE));
        let one = |tag| match list(tag)[..] {
            [one] => Some(one),
            _ => None,
        };
        let own = one(PICTURE).zip(one(PICTURE_BYTES));
        // The photo itself can be a JPEG, too. It says that it isn't a smaller copy, or nothing.
        let strip = || match (one(KIND), one(COMPRESSION)) {
            (Some(1), Some(6 | 7)) | (None, Some(6)) => one(STRIP).zip(one(STRIP_BYTES)),
            _ => None,
        };
        if let Some((at, bytes)) = own.or_else(strip) {
            found.push(within(at, bytes));
        }
    }
    found
}

/// How many pixels a JPEG has. `None` for kinds that only hold data of a sensor.
fn size_at(file: &mut File, start: u64) -> Option<[u32; 2]> {
    let mut at = start + 2;
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut two = [0; 2];
    file.read_exact(&mut two).ok()?;
    if two != [0xff, 0xd8] {
        return None;
    }
    for _ in 0..64 {
        let mut part = [0; 9];
        file.seek(SeekFrom::Start(at)).ok()?;
        file.read_exact(&mut part).ok()?;
        let short = |i: usize| u32::from(u16::from_be_bytes([part[i], part[i + 1]]));
        match part[..2] {
            [0xff, 0xc0..=0xc2] => return Some([short(7), short(5)]).filter(|size| size[0] > 0 && size[1] > 0),
            [0xff, 0xda | 0xc3] => return None,
            [0xff, _] => at += 2 + u64::from(short(2)),
            _ => return None,
        }
    }
    None
}

/// Where a picture is, and what is known about it.
#[derive(Clone, Debug, PartialEq)]
struct Place {
    start: u64,
    bytes: u64,
    /// How the camera was held, as in EXIF. In the picture's own EXIF if there is nothing here.
    orientation: Option<u16>,
    /// What the whole photo looks like, if this one could have bars around it.
    size: Option<[u32; 2]>,
}

/// Upright. `None` if it takes more to find it.
pub fn read(path: &Path) -> Option<DynamicImage> {
    let mut file = File::open(versions::file(path)).ok()?;
    let mut head = Vec::new();
    (&mut file).take(HEAD).read_to_end(&mut head).ok()?;
    let place = if x3f::is_x3f(&head) { in_x3f(&mut file).into_iter().next()? } else { place(&head)? };
    if place.bytes > LARGEST {
        return None;
    }
    file.seek(SeekFrom::Start(place.start)).ok()?;
    let mut jpeg = Vec::new();
    file.take(place.bytes).read_to_end(&mut jpeg).ok()?;
    if jpeg.len() as u64 != place.bytes {
        return None; // half a file
    }
    let orientation = place.orientation.or_else(|| {
        let exif = Tags::of_file(facts::exif_in_jpeg(&jpeg)?)?;
        turned(&exif)
    });
    let mut picture = image::load_from_memory_with_format(&jpeg, ImageFormat::Jpeg).ok()?;
    let shape = |[width, height]: [u32; 2]| f64::from(width) / f64::from(height);
    if place.size.is_some_and(|size| (shape(size) / shape([picture.width(), picture.height()]) - 1.0).abs() > 0.01) {
        return None;
    }
    picture.apply_orientation(Orientation::from_exif(u8::try_from(orientation?).ok()?)?);
    Some(picture)
}

fn place(head: &[u8]) -> Option<Place> {
    let long = |at: usize| Some(u32::from_be_bytes(head.get(at..at + 4)?.try_into().ok()?));
    if head.starts_with(b"FUJIFILMCCD-RAW") {
        return Some(Place { start: long(84)?.into(), bytes: long(88)?.into(), orientation: None, size: None });
    }
    if head.get(4..12) == Some(b"ftypcrx ") {
        let find = |name: &[u8; 4]| head.windows(4).position(|four| four == name);
        let preview = find(b"PRVW")?;
        let short = |at: usize| Some(u32::from(u16::from_be_bytes(head.get(at..at + 2)?.try_into().ok()?)));
        // The first track has the large picture.
        let large = find(b"CRAW")? + 28;
        return Some(Place {
            start: preview as u64 + 20,
            bytes: long(preview + 16)?.into(),
            orientation: Some(turned(&Tags::of_file(head.get(find(b"CMT1")? + 4..)?)?)?),
            size: Some([short(large)?, short(large + 2)?]),
        });
    }
    // Others have it elsewhere, or a tiny one here.
    let root = Tags::of_file(head).filter(|root| root.bytes(MAKE).is_some_and(|make| make.starts_with(b"SONY")))?;
    let one = |tag| root.integers(tag)?.first().map(|value| *value as u64);
    Some(Place { start: one(PICTURE)?, bytes: one(PICTURE_BYTES)?, orientation: Some(turned(&root)?), size: None })
}

fn turned(tags: &Tags) -> Option<u16> {
    u16::try_from(*tags.integers(ORIENTATION)?.first()?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raw::RawFile;

    /// Copies or originals, they are only read: `LATENT_PHOTOS="FILE|FILE"`, or a folder.
    #[test]
    #[ignore = "needs photos"]
    fn pictures_are_the_same_as_the_decoder_finds() {
        let what = std::env::var("LATENT_PHOTOS").unwrap();
        let folder = Path::new(&what).read_dir();
        let photos: Vec<std::path::PathBuf> = match folder {
            Ok(all) => all.flatten().map(|entry| entry.path()).collect(),
            Err(_) => what.split('|').map(Into::into).collect(),
        };
        let small = |picture: DynamicImage| picture.thumbnail(256, 256).into_rgb8();
        let mut quick = 0;
        for photo in photos {
            let name = photo.file_name().unwrap().to_string_lossy().into_owned();
            let Some(found) = read(&photo).map(small) else {
                println!("{name}: by the decoder");
                continue;
            };
            quick += 1;
            let expected = small(RawFile::open(&photo).unwrap().preview().unwrap());
            assert_eq!(found.dimensions(), expected.dimensions(), "{name}");
            let differences = found.iter().zip(expected.iter()).map(|(a, b)| f64::from(a.abs_diff(*b)).powi(2));
            let typical = (differences.sum::<f64>() / found.len() as f64).sqrt();
            println!("{name}: differs by {typical:.2} of 255");
            assert!(typical < 5.0, "{name}");
        }
        assert!(quick > 0);
    }

    /// Red on the left, blue on the right.
    fn jpeg(exif: Option<&[u8]>) -> Vec<u8> {
        let picture = image::RgbImage::from_fn(64, 32, |x, _| image::Rgb(if x < 32 { [255, 0, 0] } else { [0, 0, 255] }));
        crate::export::jpeg(&picture, 95, exif).unwrap()
    }

    #[test]
    fn the_first_picture_is_a_small_one_without_bars() {
        let path = std::env::temp_dir().join(format!("latent-small-{}", std::process::id()));
        let small = |file: &[u8]| {
            std::fs::write(&path, file).unwrap();
            super::small(&path).map(|picture| (picture.width(), picture.height()))
        };
        let picture = |width, height| crate::export::jpeg(&image::RgbImage::new(width, height), 80, None).unwrap();
        // One directory after the other, each with a picture.
        let file = |pictures: &[Vec<u8>]| {
            let mut bytes = b"II*\0\x08\0\0\0".to_vec();
            let mut start = 8 + pictures.len() as u32 * 30;
            for (i, picture) in pictures.iter().enumerate() {
                bytes.extend(2u16.to_le_bytes());
                for (tag, value) in [(PICTURE, start), (PICTURE_BYTES, picture.len() as u32)] {
                    bytes.extend([tag.to_le_bytes(), 4u16.to_le_bytes()].concat());
                    bytes.extend([1u32, value].map(u32::to_le_bytes).concat());
                }
                let next = if i + 1 < pictures.len() { bytes.len() as u32 + 4 } else { 0 };
                bytes.extend(next.to_le_bytes());
                start += picture.len() as u32;
            }
            [bytes, pictures.concat()].concat()
        };
        let (tiny, sharp, large) = (picture(160, 120), picture(1620, 1080), picture(3000, 2000));
        assert_eq!(small(&file(&[tiny.clone(), large.clone(), sharp.clone()])), Some((1620, 1080)));
        assert_eq!(small(&file(&[large.clone(), tiny.clone()])), Some((160, 107)), "the bars are gone");
        assert_eq!(small(&file(&[tiny])), Some((160, 120)));
        assert_eq!(small(&file(&[large])), None);
        let whole = file(&[sharp]);
        for end in (0..whole.len()).step_by(97) {
            small(&whole[..end]); // doesn't panic
        }
        // In circles.
        let mut circle = file(&[picture(160, 120)]);
        circle[34..38].copy_from_slice(&8u32.to_le_bytes());
        assert_eq!(small(&circle), Some((160, 120)));
        assert_eq!(small(b""), None);
        std::fs::remove_file(&path).unwrap();
    }

    /// Entries with one number each.
    fn tiff(entries: &[(u16, u32)]) -> Vec<u8> {
        let mut bytes = b"II*\0\x08\0\0\0".to_vec();
        bytes.extend((entries.len() as u16 + 1).to_le_bytes());
        for (tag, value) in entries {
            bytes.extend([tag.to_le_bytes(), 4u16.to_le_bytes()].concat());
            bytes.extend([1u32, *value].map(u32::to_le_bytes).concat());
        }
        let text = bytes.len() as u32 + 16;
        bytes.extend([MAKE.to_le_bytes(), 2u16.to_le_bytes()].concat());
        bytes.extend([5u32, text].map(u32::to_le_bytes).concat());
        bytes.extend([0; 4]);
        bytes.extend(b"SONY\0");
        bytes
    }

    fn sony(orientation: u32) -> Vec<u8> {
        let picture = jpeg(None);
        let entries = |start| [(ORIENTATION, orientation), (PICTURE, start), (PICTURE_BYTES, picture.len() as u32)];
        let start = tiff(&entries(0)).len() as u32;
        [tiff(&entries(start)), picture.clone()].concat()
    }

    fn fuji() -> Vec<u8> {
        let picture = jpeg(Some(&tiff(&[(ORIENTATION, 8)])));
        let mut file = b"FUJIFILMCCD-RAW ".to_vec();
        file.resize(84, 0);
        file.extend([92, picture.len() as u32].map(u32::to_be_bytes).concat());
        file.extend(picture);
        file
    }

    fn canon(size: [u16; 2]) -> Vec<u8> {
        let picture = jpeg(None);
        let mut file = b"\0\0\0\x18ftypcrx ".to_vec();
        file.extend(b"CMT1");
        file.extend(tiff(&[(ORIENTATION, 3)]));
        file.extend(b"CRAW");
        file.extend([0; 24]);
        file.extend(size.map(u16::to_be_bytes).concat());
        file.extend(b"PRVW");
        file.extend([0; 12]);
        file.extend((picture.len() as u32).to_be_bytes());
        file.extend(picture);
        file
    }

    #[test]
    fn pictures_are_found_without_the_rest_and_upright() {
        let path = std::env::temp_dir().join(format!("latent-embedded-{}", std::process::id()));
        let read = |file: &[u8]| {
            std::fs::write(&path, file).unwrap();
            let picture = read(&path)?.into_rgb8();
            let first = picture.get_pixel(2, 2).0;
            Some((picture.dimensions(), first[0] > 200, first[2] > 200))
        };
        let (red, blue) = ((true, false), (false, true));
        let with = |size, (r, b): (bool, bool)| Some((size, r, b));
        assert_eq!(read(&sony(1)), with((64, 32), red));
        assert_eq!(read(&sony(3)), with((64, 32), blue));
        assert_eq!(read(&sony(6)), with((32, 64), red));
        assert_eq!(read(&fuji()), with((32, 64), blue), "from the picture itself");
        assert_eq!(read(&canon([6000, 3000])), with((64, 32), blue));
        assert_eq!(read(&canon([4000, 4000])), None, "it has bars");
        for file in [sony(1), fuji(), canon([6000, 3000])] {
            for end in (0..file.len()).step_by(7) {
                assert_eq!(read(&file[..end]), None, "{end}");
            }
        }
        assert_eq!(read(b"II*\0\x08\0\0\0\0\0"), None);
        std::fs::remove_file(&path).unwrap();
    }
}

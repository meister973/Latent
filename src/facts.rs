//! When a photo was taken, and with what. Reads only the start of the file, because a library has to do
//! that for tens of thousands of photos, maybe over a cable.

use std::{fs::File, io::Read, path::Path};

use crate::{profile::Tags, raw, versions, x3f};

/// Enough for nearly all files.
const HEAD: u64 = 128 * 1024;
/// For those that have a larger picture before it.
const LARGE_HEAD: u64 = 2 * 1024 * 1024;

const MAKE: u16 = 271;
const MODEL: u16 = 272;
const CHANGED: u16 = 306;
const EXIF: u16 = 34665;
const TAKEN: u16 = 36867;
const LENS: u16 = 42036;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Facts {
    /// Seconds since the start of 1970, by the camera's clock.
    pub taken: Option<i64>,
    /// Empty if unknown.
    pub camera: String,
    pub lens: String,
}

/// What can't be read is empty.
pub fn read(path: &Path) -> Facts {
    let path = &*versions::file(path);
    let head = |size| {
        let mut head = Vec::new();
        File::open(path).ok()?.take(size).read_to_end(&mut head).ok()?;
        Some(head)
    };
    let Some(start) = head(HEAD) else { return Facts::default() };
    if x3f::is_x3f(&start) {
        return File::open(path).map(|mut file| x3f::facts(&mut file)).unwrap_or_default();
    }
    let is_complete = |facts: &Facts| facts.taken.is_some() && !facts.camera.is_empty();
    let mut facts = in_head(&start).unwrap_or_default();
    let is_picture = start.starts_with(&[0xff, 0xd8]) || start.starts_with(b"\x89PNG");
    if !is_complete(&facts) && start.len() as u64 == HEAD {
        facts = head(LARGE_HEAD).and_then(|head| in_head(&head)).unwrap_or(facts);
    }
    if !is_complete(&facts) && !is_picture {
        facts = raw::RawFile::open(path).map(|file| file.facts()).unwrap_or(facts);
    }
    facts
}

fn in_head(head: &[u8]) -> Option<Facts> {
    if head.starts_with(&[0xff, 0xd8]) {
        return in_tiff(exif_in_jpeg(head)?);
    }
    if head.starts_with(b"\x89PNG") {
        return in_tiff(chunk(head.get(8..)?, b"eXIf")?);
    }
    if head.starts_with(b"FUJIFILMCCD-RAW") {
        let picture = u32::from_be_bytes(head.get(84..88)?.try_into().ok()?) as usize;
        return in_tiff(exif_in_jpeg(head.get(picture..)?)?);
    }
    if head.get(4..12) == Some(b"ftypcrx ") {
        // Canon splits it into several blocks.
        let block = |name: &[u8; 4]| {
            let at = head.windows(4).position(|four| four == name)?;
            in_tiff(head.get(at + 4..)?)
        };
        let (camera, shot) = (block(b"CMT1")?, block(b"CMT2").unwrap_or_default());
        return Some(Facts { taken: shot.taken.or(camera.taken), lens: shot.lens, ..camera });
    }
    in_tiff(head)
}

pub(crate) fn in_tiff(bytes: &[u8]) -> Option<Facts> {
    let root = Tags::of_file(bytes)?;
    let exif = root.integers(EXIF).and_then(|at| root.at(*at.first()?));
    let text = |tags: &Tags, tag| {
        let text = String::from_utf8_lossy(tags.bytes(tag)?);
        let text = text.split('\0').next()?.trim().to_owned();
        (!text.is_empty()).then_some(text)
    };
    // Canon has the second half in a block of its own.
    let shot = exif.as_ref().unwrap_or(&root);
    let taken = text(shot, TAKEN).and_then(|text| seconds(&text));
    Some(Facts {
        taken: taken.or_else(|| seconds(&text(&root, CHANGED)?)),
        camera: camera(&text(&root, MAKE).unwrap_or_default(), &text(&root, MODEL).unwrap_or_default()),
        // Cameras write this when they don't know.
        lens: text(shot, LENS).filter(|lens| lens.chars().any(char::is_alphanumeric)).unwrap_or_default(),
    })
}

pub(crate) fn exif_in_jpeg(jpeg: &[u8]) -> Option<&[u8]> {
    let mut at = 2;
    loop {
        let &[0xff, kind, high, low] = jpeg.get(at..at + 4)? else { return None };
        let end = at + 2 + usize::from(u16::from_be_bytes([high, low]));
        // The picture starts here.
        if kind == 0xda || end < at + 4 {
            return None;
        }
        let content = &jpeg[at + 4..end.min(jpeg.len())];
        if let (0xe1, Some(exif)) = (kind, content.strip_prefix(b"Exif\0\0")) {
            return Some(exif);
        }
        at = end;
    }
}

fn chunk<'a>(mut png: &'a [u8], name: &[u8; 4]) -> Option<&'a [u8]> {
    loop {
        let size = u32::from_be_bytes(png.get(..4)?.try_into().ok()?) as usize;
        if png.get(4..8)? == name {
            return png.get(8..8 + size);
        }
        png = png.get(size.checked_add(12)?..)?;
    }
}

/// "SONY" and "ILCE-7M4" as "Sony ILCE-7M4", "NIKON CORPORATION" and "NIKON Z 6" as "Nikon Z 6".
pub(crate) fn camera(make: &str, model: &str) -> String {
    let brand = make.split_whitespace().next().unwrap_or_default();
    let is_loud = brand.len() > 2 && brand.chars().all(|c| !c.is_lowercase());
    let brand = match brand.chars().next() {
        Some(first) if is_loud => first.to_string() + &brand[first.len_utf8()..].to_lowercase(),
        _ => brand.to_owned(),
    };
    let model = model.trim();
    let has_brand = model.get(..brand.len()).is_some_and(|start| start.eq_ignore_ascii_case(&brand));
    let model = if has_brand { model[brand.len()..].trim() } else { model };
    format!("{brand} {model}").trim().to_owned()
}

/// Of "2026:10:31 18:05:59".
pub(crate) fn seconds(text: &str) -> Option<i64> {
    let mut numbers = text.split(|c: char| !c.is_ascii_digit()).map(|part| part.parse::<i64>().ok());
    let mut next = |least, most| numbers.next()?.filter(|v| (least..=most).contains(v));
    let day = days([next(1800, 9999)?, next(1, 12)?, next(1, 31)?]);
    let [hour, minute, second] = [next(0, 23)?, next(0, 59)?, next(0, 60)?];
    Some(((day * 24 + hour) * 60 + minute) * 60 + second)
}

/// Since the start of 1970, of a year, month and day.
/// From https://howardhinnant.github.io/date_algorithms.html.
pub fn days([year, month, day]: [i64; 3]) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let in_era = year.rem_euclid(400);
    let in_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    era * 146_097 + in_era * 365 + in_era / 4 - in_era / 100 + in_year - 719_468
}

/// The other way around: the year, month and day of some seconds since the start of 1970.
pub fn date(seconds: i64) -> [i64; 3] {
    let days = seconds.div_euclid(24 * 60 * 60) + 719_468;
    let (era, in_era) = (days.div_euclid(146_097), days.rem_euclid(146_097));
    let years = (in_era - in_era / 1460 + in_era / 36_524 - in_era / 146_096) / 365;
    let in_year = in_era - (365 * years + years / 4 - years / 100);
    let shifted = (5 * in_year + 2) / 153;
    let month = if shifted < 10 { shifted + 3 } else { shifted - 9 };
    [era * 400 + years + i64::from(month <= 2), month, in_year - (153 * shifted + 2) / 5 + 1]
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A small one that says when it was taken.
    pub fn jpeg(taken: &str) -> Vec<u8> {
        // One directory with the camera, and one with the date.
        let mut tiff = b"II*\0\x08\0\0\0\x02\0".to_vec();
        let entry = |tag: u16, kind: u16, count: u32, value: u32| {
            [&tag.to_le_bytes()[..], &kind.to_le_bytes(), &count.to_le_bytes(), &value.to_le_bytes()].concat()
        };
        tiff.extend(entry(272, 2, 8, 200));
        tiff.extend(entry(34665, 4, 1, 100));
        tiff.resize(100, 0);
        tiff.extend([1, 0]);
        tiff.extend(entry(36867, 2, 20, 150));
        tiff.resize(150, 0);
        tiff.extend(format!("{taken}\0").bytes());
        tiff.resize(200, 0);
        tiff.extend(b"Testcam\0");
        let content = [b"Exif\0\0", &tiff[..]].concat();
        let size = (content.len() as u16 + 2).to_be_bytes();
        [&[0xff, 0xd8, 0xff, 0xe1][..], &size, &content, &[0xff, 0xd9]].concat()
    }

    #[test]
    fn dates_go_there_and_back() {
        assert_eq!(seconds("1970:01:01 00:00:00"), Some(0));
        assert_eq!(seconds("2026:10:31 18:05:59"), Some(1_793_469_959));
        assert_eq!(seconds("2026-10-31T18:05:59.12+01:00"), Some(1_793_469_959));
        for day in (-60_000..80_000).step_by(17) {
            assert_eq!(days(date(day * 86_400 + 5)), day);
        }
        // Cameras whose clock was never set.
        for wrong in ["", "0000:00:00 00:00:00", "    :  :     :  :  ", "2026:13:01 00:00:00", "2026:10:31"] {
            assert_eq!(seconds(wrong), None, "{wrong}");
        }
    }

    #[test]
    fn cameras_have_their_brand_once() {
        assert_eq!(camera("SONY", "ILCE-7M4"), "Sony ILCE-7M4");
        assert_eq!(camera("NIKON CORPORATION", "NIKON Z 6"), "Nikon Z 6");
        assert_eq!(camera("Canon", "Canon EOS R50"), "Canon EOS R50");
        assert_eq!(camera("Leica Camera AG", "LEICA M10"), "Leica M10");
        assert_eq!(camera("", ""), "");
    }

    #[test]
    fn broken_files_have_no_facts() {
        let jpeg = [&[0xff, 0xd8, 0xff, 0xe1, 0, 40][..], b"Exif\0\0II*\0\x08\0\0\0\xff\xff"].concat();
        for bytes in [&b""[..], b"II", b"II*\0\xff\xff\xff\xff", &jpeg, &[0xff, 0xd8, 0xff, 0xe0, 0, 0], b"\x89PNG\r\n\x1a\n\xff\xff\xff\xffIDAT", b"FUJIFILMCCD-RAW"] {
            assert!(in_head(bytes).is_none_or(|facts| facts == Facts::default()));
        }
    }

    /// `cargo test --release --lib facts_of_samples -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn facts_of_samples() {
        for photo in crate::folder::list(Path::new("samples")).photos {
            let start = std::time::Instant::now();
            let facts = read(&photo);
            let own = start.elapsed();
            let rawler = raw::RawFile::open(&photo).map(|file| file.facts()).unwrap_or_default();
            let mark = if facts == rawler { "same" } else { "    " };
            println!("{mark} {:6.2} ms {} {facts:?} {:?}", own.as_secs_f32() * 1000.0, crate::folder::name(&photo), rawler);
        }
    }
}

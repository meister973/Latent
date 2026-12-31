//! What cameras write into raw files about their own lenses, for the exact zoom, aperture and
//! distance. Each maker has its own way; what the numbers mean was found out by exiftool and
//! darktable, and checked here against the pictures the cameras made of the same photos.

use crate::{lens::Curve, profile::Tags};

/// Reads a TIFF-like file. `None` if it says nothing about the lens, or in an unknown way.
pub fn read(file: &[u8]) -> Option<Curve> {
    if file.starts_with(b"FUJIFILM") {
        return fujifilm(file);
    }
    let root = Tags::of_file(file)?;
    let is_panasonic = file.starts_with(b"IIU\0");
    if is_panasonic {
        return panasonic(&root);
    }
    if let Some(curve) = olympus(&root) {
        return Some(curve);
    }
    let below = root.integers(SUB_IFDS).unwrap_or_default();
    let below = below.into_iter().take(8).filter_map(|place| root.at(place));
    std::iter::once(sony(&root)).chain(below.map(|tags| sony(&tags).or_else(|| dng(&tags)))).flatten().next()
}

const SUB_IFDS: u16 = 330;

/// Straight lines between points, which are in order. Goes on in the same direction after the last.
fn between(points: &[[f32; 2]], x: f32) -> f32 {
    let i = points.partition_point(|p| p[0] < x).clamp(1, points.len() - 1);
    let ([x0, y0], [x1, y1]) = (points[i - 1], points[i]);
    if x < x0 { y0 } else { y0 + (y1 - y0) * (x - x0) / (x1 - x0).max(1e-6) }
}

fn sony(tags: &Tags) -> Option<Curve> {
    // The first number says how many follow.
    let list = |tag: u16, times: usize| {
        let all = tags.numbers(tag)?;
        let count = *all.first()? as usize;
        let points = count / times;
        (count.is_multiple_of(times) && (2..=16).contains(&points) && all.len() > count)
            .then(|| all[1..=count].to_vec())
    };
    let (dark, bent) = (list(0x7032, 1)?, list(0x7037, 1)?);
    let apart = list(0x7035, 2).filter(|apart| apart.len() == bent.len() * 2);
    let count = bent.len();
    let points = |values: &[f32]| -> Vec<[f32; 2]> {
        let radius = |i: usize| (i as f32 + 0.5) / (count - 1) as f32;
        values.iter().enumerate().map(|(i, v)| [radius(i), *v]).collect()
    };
    let bent = points(&bent.iter().map(|v| v / 16384.0).collect::<Vec<_>>());
    let apart = apart.unwrap_or_else(|| vec![0.0; count * 2]);
    let apart: Vec<f32> = apart.iter().map(|v| v / 2_097_152.0).collect();
    let (red, blue) = (points(&apart[..count]), points(&apart[count..]));
    let light = |v: &f32| 2f32.powf(0.5 - 2f32.powf(v / 8192.0 - 1.0)).powi(2);
    (dark.len() == count).then(|| {
        let light = points(&dark.iter().map(light).collect::<Vec<_>>());
        Curve::new(
            |r| {
                let bend = 1.0 + between(&bent, r);
                [bend * (1.0 + between(&red, r)), bend, bend * (1.0 + between(&blue, r))]
            },
            |r| 1.0 / between(&light, r).max(0.05),
        )
    })
}

fn fujifilm(file: &[u8]) -> Option<Curve> {
    let start = u32::from_be_bytes(file.get(100..104)?.try_into().ok()?) as usize;
    let file = file.get(start..)?;
    let root = Tags::of_file(file)?;
    let tags = root.at(*root.integers(0xf000)?.first()?)?;
    let (bent, apart, dark) = (tags.numbers(0xf00b)?, tags.numbers(0xf00f), tags.numbers(0xf010)?);
    // One number, the radii, then a value for each of them.
    let count = (bent.len() - 1) / 2;
    if !(2..=16).contains(&count) || dark.len() != bent.len() {
        return None;
    }
    let points = |all: &[f32], values: usize| -> Vec<[f32; 2]> {
        (0..count).map(|i| [all[1 + i], all[values + i]]).collect()
    };
    let is_sorted = |points: &[[f32; 2]]| points.is_sorted_by(|a, b| a[0] < b[0]);
    let mut bent = points(&bent, 1 + count);
    let mut dark = points(&dark, 1 + count);
    // Newer cameras leave out the middle, where nothing happens.
    for (points, nothing) in [(&mut bent, 0.0), (&mut dark, 100.0)] {
        if points[0][0] > 0.0 {
            points.insert(0, [0.0, nothing]);
        }
    }
    if !is_sorted(&bent) || !is_sorted(&dark) {
        return None;
    }
    // Here the middle is always left out.
    let colors = apart.and_then(|all| {
        let count = (all.len() - 1) / 3;
        let part = |n: usize| -> Vec<[f32; 2]> {
            let points = (0..count).map(|i| [all[1 + i], all[1 + count * n + i]]);
            std::iter::once([0.0, 0.0]).chain(points).collect()
        };
        let (red, blue) = (part(1), part(2));
        (count >= 2 && is_sorted(&red)).then_some((red, blue))
    });
    // These are by recorded radius. Look for the one that ends up where it should.
    let recorded = |r: f32| {
        let mut from = r;
        for _ in 0..12 {
            from = r * (1.0 + between(&bent, from) / 100.0);
        }
        from
    };
    Some(Curve::new(
        |r| {
            let from = recorded(r);
            let bend = 1.0 + between(&bent, from) / 100.0;
            let (red, blue) = colors.as_ref().map_or((0.0, 0.0), |(red, blue)| {
                (between(red, from), between(blue, from))
            });
            [bend * (1.0 + red), bend, bend * (1.0 + blue)]
        },
        |r| 100.0 / between(&dark, r).max(5.0),
    ))
}

fn panasonic(root: &Tags) -> Option<Curve> {
    let v = root.words(0x0119)?;
    let v: [i16; 16] = v.try_into().ok()?;
    let number = |i: usize| f32::from(v[i]) / 32768.0;
    // The camera didn't use them either.
    if v[7] & 15 == 0 {
        return None;
    }
    let scale = 1.0 / (1.0 + number(5));
    let (a, b, c) = (number(8), number(4), number(11));
    let bend = move |r: f32| {
        let mut from = r;
        for _ in 0..12 {
            let q = from * from;
            from = r / (1.0 + scale * q * (a + q * (b + q * c))).max(0.2);
        }
        if r > 0.0 { from / r } else { 1.0 }
    };
    Some(Curve::new(move |r| [bend(r); 3], |_| 1.0))
}

fn olympus(root: &Tags) -> Option<Curve> {
    const EXIF: u16 = 34665;
    const NOTES: u16 = 37500;
    const PROCESSING: u16 = 0x2040;
    let exif = root.at(*root.integers(EXIF)?.first()?)?;
    let notes = exif.bytes(NOTES)?;
    // The directory follows a name of the maker, and its places count from the start of the notes.
    let start = match notes {
        [b'O', b'L', b'Y', b'M', b'P', b'U', b'S', 0, ..] => 12,
        [b'O', b'M', b' ', b'S', b'Y', b'S', b'T', b'E', b'M', 0, ..] => 16,
        _ => return None,
    };
    let from = exif.place(NOTES)?;
    let notes = Tags::directory(root.file().get(from..)?, start, true)?;
    let tags = notes.at(notes.offset(PROCESSING)?)?;
    let [k2, k4, k6, k0]: [f32; 4] = tags.numbers(0x150a)?.try_into().ok()?;
    let apart: Option<[f32; 6]> = tags.numbers(0x150c).and_then(|v| v.try_into().ok());
    if !(0.5..2.0).contains(&k0) {
        return None;
    }
    let [r0, r2, r4, b0, b2, b4] = apart.unwrap_or_default();
    Some(Curve::new(
        |r| {
            let q = (r * k0).powi(2);
            let bend = k0 * (1.0 + q * (k2 + q * (k4 + q * k6)));
            let q = (r * bend).powi(2);
            let apart = |c0: f32, c2: f32, c4: f32| bend * (1.0 + c0 + q * (c2 + q * c4));
            [apart(r0, r2, r4), bend, apart(b0, b2, b4)]
        },
        |_| 1.0,
    ))
}

/// Instructions that DNG files have for the finished colors.
fn dng(tags: &Tags) -> Option<Curve> {
    const OPCODES: u16 = 51022;
    const WARP: u32 = 1;
    const VIGNETTE: u32 = 3;
    let list = tags.bytes(OPCODES)?;
    let word = |at: usize| Some(u32::from_be_bytes(list.get(at..at + 4)?.try_into().ok()?));
    let number = |at: usize| Some(f64::from_be_bytes(list.get(at..at + 8)?.try_into().ok()?) as f32);
    let mut warp: Option<([[f32; 4]; 3], [f32; 2])> = None;
    let mut light: Option<[f32; 5]> = None;
    let mut at = 4;
    for _ in 0..word(0)?.min(64) {
        let (kind, size) = (word(at)?, word(at + 12)? as usize);
        let from = at + 16;
        if kind == WARP && warp.is_none() {
            let planes = word(from)? as usize;
            if planes == 1 || planes == 3 {
                let mut numbers = [[0.0; 4]; 3];
                for (plane, numbers) in numbers.iter_mut().enumerate() {
                    for (i, v) in numbers.iter_mut().enumerate() {
                        // Two more for lenses that aren't centered, which hardly matter.
                        *v = number(from + 4 + (plane % planes * 6 + i) * 8)?;
                    }
                }
                let center = from + 4 + planes * 48;
                warp = Some((numbers, [number(center)?, number(center + 8)?]));
            }
        } else if kind == VIGNETTE && light.is_none() {
            let mut numbers = [0.0; 5];
            for (i, v) in numbers.iter_mut().enumerate() {
                *v = number(from + i * 8)?;
            }
            light = Some(numbers);
        }
        at = from.checked_add(size)?;
    }
    if warp.is_none() && light.is_none() {
        return None;
    }
    let (planes, center) = warp.unwrap_or(([[1.0, 0.0, 0.0, 0.0]; 3], [0.5; 2]));
    let light = light.unwrap_or_default();
    let curve = Curve::new(
        |r| planes.map(|k| k.iter().rev().fold(0.0, |sum, k| sum * r * r + k)),
        |r| 1.0 + light.iter().rev().fold(0.0, |sum, k| (sum + k) * r * r),
    );
    let is_middle = center.iter().all(|v| (0.3..0.7).contains(v));
    is_middle.then(|| curve.around(center))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A TIFF file with one directory of signed 16-bit lists.
    fn tiff(tags: &[(u16, &[i16])]) -> Vec<u8> {
        let mut file = b"II*\0\x08\0\0\0".to_vec();
        file.extend((tags.len() as u16).to_le_bytes());
        let mut place = 8 + 2 + tags.len() * 12 + 4;
        let mut values = Vec::new();
        for (tag, list) in tags {
            file.extend(tag.to_le_bytes());
            file.extend(8u16.to_le_bytes());
            file.extend((list.len() as u32).to_le_bytes());
            file.extend((place as u32).to_le_bytes());
            place += list.len() * 2;
            values.extend(list.iter().flat_map(|v| v.to_le_bytes()));
        }
        file.extend([0; 4]);
        file.extend(values);
        file
    }

    #[test]
    fn sony_writes_down_what_its_lens_does() {
        // From an A7 IV with a zoom at 28 mm.
        let dark = [4, 0, 1024, 4096, 8192];
        let bent = [4, 0, -164, -328, -492];
        let apart = [8, 0, 0, 0, 0, 0, 2097, 2097, 2097];
        let curve = read(&tiff(&[(0x7032, &dark), (0x7035, &apart), (0x7037, &bent)])).unwrap();
        let [red, green, blue] = curve.bend_at(0.5);
        assert!((green - (1.0 - 164.0 / 16384.0)).abs() < 1e-4, "{green}");
        assert!((red - green).abs() < 1e-6 && (blue / green - 1.001).abs() < 1e-5);
        assert!((curve.gain_at(0.0) - 1.0).abs() < 1e-5);
        // 2^(0.5 - 2^-0.5), squared.
        assert!((1.0 / curve.gain_at(2.5 / 3.0) - 0.7502).abs() < 2e-3, "{}", curve.gain_at(2.5 / 3.0));
    }

    #[test]
    fn damaged_files_are_no_lens() {
        let file = tiff(&[(0x7032, &[4, 0]), (0x7037, &[900, 1, 2])]);
        for end in 0..file.len() {
            assert_eq!(read(&file[..end]), None);
        }
        assert_eq!(read(b"FUJIFILMCCD-RAW 0201"), None);
    }

    #[test]
    fn dng_files_have_instructions() {
        let mut list = 2u32.to_be_bytes().to_vec();
        let mut add = |kind: u32, start: &[u8], numbers: &[f64]| {
            list.extend([kind, 0x0103_0000, 1, (start.len() + numbers.len() * 8) as u32].map(u32::to_be_bytes).concat());
            list.extend(start);
            list.extend(numbers.iter().flat_map(|v| v.to_be_bytes()));
        };
        add(1, &1u32.to_be_bytes(), &[0.97, 0.05, 0.0, 0.0, 0.0, 0.0, 0.49, 0.5]);
        add(3, &[], &[0.5, 0.0, 0.0, 0.0, 0.0, 0.5, 0.5]);
        // As bytes, which the reader for tags doesn't mind.
        let words: Vec<i16> = list.as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes(*b)).collect();
        let file = tiff(&[(51022, &words)]);
        let curve = dng(&Tags::of_file(&file).unwrap()).unwrap();
        assert_eq!(curve.center, [0.49, 0.5]);
        assert!((curve.bend_at(1.0)[0] - 1.02).abs() < 1e-4 && (curve.gain_at(1.0) - 1.5).abs() < 1e-3);
    }
}

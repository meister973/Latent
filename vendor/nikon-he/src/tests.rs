use super::*;
use crate::{bits::Bits, gamma::Gamma, header::Header, slice::predicted, wavelet::Columns};

/// Always the same numbers that look random.
struct Dice(u64);

impl Dice {
    fn roll(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, end: usize) -> usize {
        (self.roll() % end as u64) as usize
    }
}

/// Bits one after the other, the highest first.
#[derive(Default)]
struct Writer {
    bytes: Vec<u8>,
    bits: usize,
}

impl Writer {
    fn put(&mut self, value: u64, count: u32) {
        for i in (0..count).rev() {
            if self.bits.is_multiple_of(8) {
                self.bytes.push(0);
            }
            *self.bytes.last_mut().unwrap() |= ((value >> i & 1) as u8) << (7 - self.bits % 8);
            self.bits += 1;
        }
    }
}

const WEIGHTS: usize = 25;

/// The header of a photo with `width` x `height` pixels, like a Zf writes it.
fn header(width: u16, height: u16) -> Vec<u8> {
    let mut file = vec![0xff, 0x10, 0xff, 0x50, 0, 34];
    file.extend(b"CONTACT_INTOPIX_");
    file.extend([0xef, 0xc0]);
    file.extend([0; 14]);
    file.extend([0xff, 0x12, 0, 39, 0, 0, 0, 0, 0, 0, 0, 0]);
    file.extend(width.to_be_bytes());
    file.extend(height.to_be_bytes());
    file.extend([0, 0, 0, 16, 4, 4, 8, 18, 0x44, 0x10, 0x51, 0x14]);
    file.extend([0x50, 0x88, 0x70, 0x83, 0xf0, 0x15, 0x23, 0xd1, 0x49, 0xcd, 0x3f, 0x7f, 0x07]);
    file.extend([0xff, 0x13, 0, 14, 14, 0x11, 0x51, 14, 0x11, 0x51, 14, 0x11, 0, 14, 0x11, 0x51]);
    file.extend([0xff, 0x14, 0, 2 + 2 * WEIGHTS as u8]);
    file.extend((0..WEIGHTS as u8).flat_map(|i| [i % 4, i]));
    file
}

/// A photo with random values, written like a camera does but without any wish to be small.
fn photo(width: u16, height: u16, seed: u64) -> Vec<u8> {
    let mut file = header(width, height);
    let (header, start) = Header::read(&file).unwrap();
    assert_eq!(start, file.len());
    let mut dice = Dice(seed);
    for row in (0..header.rows).step_by(2) {
        if row % header.slice_rows == 0 {
            file.extend([0xff, 0x20, 0, 4]);
            file.extend(((row / header.slice_rows) as u16).to_be_bytes());
        }
        let mut body = Writer::default();
        let roundness = 5;
        body.put(roundness, 8);
        body.put(12, 8);
        // Only marked or not. Nothing is predicted, so the numbers of bits can be chosen here.
        let is_marked: Vec<bool> = (0..WEIGHTS).map(|_| dice.below(2) == 0).collect();
        for is_marked in &is_marked {
            body.put(u64::from(*is_marked) << 1, 2);
        }
        body.bytes.resize(header.precinct_header - 3, 0);
        let mut body = body.bytes;
        for bands in &header.packets {
            let [mut marks, mut counts, mut values, mut signs]: [Writer; 4] = Default::default();
            for band in &header.bands[bands.clone()] {
                for first in (0..band.groups).step_by(8) {
                    let groups = 8.min(band.groups - first);
                    if is_marked[band.weight] {
                        let is_empty = dice.below(2) == 0;
                        marks.put(is_empty.into(), 1);
                        if is_empty {
                            continue;
                        }
                    }
                    for _ in 0..groups {
                        let bits = dice.below(9) as u32;
                        counts.put((1 << (bits + 1)) - 2, bits + 1);
                        let sizes: [u64; 4] = std::array::from_fn(|_| dice.roll() & ((1 << bits) - 1));
                        for bit in (0..bits).rev() {
                            sizes.iter().for_each(|size| values.put(size >> bit & 1, 1));
                        }
                        sizes.iter().filter(|size| **size > 0).for_each(|_| signs.put(dice.roll() & 1, 1));
                    }
                }
            }
            let mut head = Writer::default();
            head.put(0, 1);
            for (part, bits) in [(&values, 20), (&counts, 20), (&signs, 15)] {
                head.put(part.bytes.len() as u64, bits);
            }
            [head, marks, counts, values, signs].iter().for_each(|part| body.extend(&part.bytes));
        }
        let length = 3 + body.len() - header.precinct_header;
        file.extend(&(length as u32).to_be_bytes()[1..]);
        file.extend(body);
    }
    file
}

#[test]
fn bits_come_back_as_they_were_written() {
    let mut dice = Dice(1);
    let parts: Vec<(u64, u32)> = (0..2000)
        .map(|_| {
            let count = 1 + dice.below(Bits::MOST as usize) as u32;
            (dice.roll() >> (64 - count), count)
        })
        .collect();
    let mut writer = Writer::default();
    parts.iter().for_each(|(value, count)| writer.put(*value, *count));
    let mut bits = Bits::new(&writer.bytes);
    for (value, count) in parts {
        assert!(!bits.finish() || writer.bits < 8);
        assert_eq!(bits.read(count), value);
    }
    assert!(bits.finish());
    assert_eq!(bits.read(56), 0, "after the end there is nothing");
    assert!(!bits.finish(), "and that is noticed");
}

#[test]
fn ones_are_counted_up_to_the_next_zero() {
    let mut bits = Bits::new(&[0b0101_1011, 0b1111_1111, 0b1110_0000]);
    assert_eq!([(); 5].map(|_| bits.ones()), [0, 1, 2, 13, 0]);
    let mut bits = Bits::new(&[0xff; 20]);
    assert_eq!([(); 3].map(|_| bits.ones()), [40; 3], "damaged data doesn't count forever");
}

#[test]
fn bits_are_predicted_in_both_directions_as_far_as_possible() {
    // Three above what is left out: up to three down, every second code.
    assert_eq!([0, 1, 2, 3, 4, 5, 6, 7, 8].map(|code| predicted(code, 5, 2)), [5, 4, 6, 3, 7, 2, 8, 9, 10]);
    assert_eq!([0, 1, 2].map(|code| predicted(code, 1, 4)), [4, 5, 6], "never less than what is left out");
}

/// The other direction of `widen`, rounded so that it comes back exactly.
fn narrow(row: &[i32]) -> [Vec<i32>; 2] {
    let at = |i: usize| row[if i < row.len() { i } else { row.len() - 2 }];
    let differences: Vec<i32> = (1..row.len()).step_by(2).map(|i| row[i] - ((row[i - 1] + at(i + 1)) >> 1)).collect();
    let averages = (0..row.len()).step_by(2).map(|i| {
        let (left, right) = (i.checked_sub(1).map(|i| i / 2), Some(i / 2).filter(|i| *i < differences.len()));
        let (left, right) = (left.or(right).unwrap(), right.or(left).unwrap());
        row[i] + ((differences[left] + differences[right] + 2) >> 2)
    });
    [averages.collect(), differences]
}

#[test]
fn a_wavelet_along_a_row_comes_back() {
    let mut dice = Dice(2);
    for size in 2..40 {
        let row: Vec<i32> = (0..size).map(|_| dice.below(1 << 19) as i32 - (1 << 18)).collect();
        let [averages, differences] = narrow(&row);
        let (mut spare, mut out) = (vec![0; size], vec![0; size]);
        wavelet::widen(&averages, &differences, &mut spare, &mut out);
        assert_eq!(out, row, "{size} values");
    }
}

#[test]
fn a_slice_in_the_middle_continues_the_columns() {
    let mut dice = Dice(3);
    let rows: Vec<[i32; 2]> = (0..12).map(|_| [0; 2].map(|_| dice.below(1 << 16) as i32 - (1 << 15))).collect();
    let run = |from: usize| {
        let mut columns = Columns::new(1);
        let mut out = Vec::new();
        for (i, [average, difference]) in rows.iter().enumerate().skip(from) {
            let (mut upper, mut lower) = ([0], [0]);
            match i {
                0 => columns.start(&[*average], &[*difference]),
                _ if i == from => columns.join(&[*difference]),
                _ => {
                    columns.next(&[*average], &[*difference], [&mut upper, &mut lower]);
                    out.extend([upper[0], lower[0]]);
                }
            }
        }
        let (mut upper, mut lower) = ([0], [0]);
        columns.end([&mut upper, &mut lower]);
        out.extend([upper[0], lower[0]]);
        out
    };
    let all = run(0);
    assert_eq!(all.len(), 24);
    assert_eq!(run(5)[2..], all[12..], "all but the first two rows");
}

#[test]
fn the_curve_only_rises_and_reaches_both_ends() {
    let (header, _) = Header::read(&header(128, 128)).unwrap();
    assert!(matches!(header.gamma, Gamma::Mirrored { .. }), "{:?}", header.gamma);
    let table = gamma::table(&header);
    assert!(table.is_sorted());
    assert_eq!((table[0], table.last()), (0, Some(&0x3fff)));
    // A square root: half as much stored is much less than half the light.
    assert!((2000..6000).contains(&table[0x8000]), "{}", table[0x8000]);
}

#[test]
fn other_curves_are_known_too() {
    let straight = Gamma::Straight { offset: 256, factor: 0x10000, added: 10 };
    assert_eq!([0, 4, 1024].map(|value| straight.light(value)), [10, 11, 266]);
    assert_eq!(straight.light(1024 + 0x8000), 10 + 256 + 0x4000);
    assert_eq!(Gamma::None.light(1234), 1234);
}

#[test]
fn a_plain_photo_is_plain() {
    // Without any values, everything is in the middle of what can be stored.
    let mut file = header(128, 72);
    let (header, _) = Header::read(&file).unwrap();
    for row in (0..header.rows).step_by(2) {
        if row % header.slice_rows == 0 {
            file.extend([0xff, 0x20, 0, 4, 0, (row / header.slice_rows) as u8]);
        }
        let mut body = vec![0; header.precinct_header - 3];
        for bands in &header.packets {
            let groups: usize = header.bands[bands.clone()].iter().map(|band| band.groups).sum();
            let mut head = Writer::default();
            head.put(0, 21);
            head.put(groups.div_ceil(8) as u64, 20);
            head.put(0, 15);
            body.extend(head.bytes);
            body.extend(vec![0; groups.div_ceil(8)]);
        }
        file.extend(&((3 + body.len() - header.precinct_header) as u32).to_be_bytes()[1..]);
        file.extend(body);
    }
    let values = decode(&file, 128, 72).unwrap();
    assert_eq!(values.len(), 128 * 72);
    assert!(values.iter().all(|value| *value == gamma::table(&header)[0x8000]));
}

/// A number that changes with every value.
fn mark(values: &[u16]) -> u64 {
    values.iter().fold(0xcbf2_9ce4_8422_2325, |mark, value| (mark ^ u64::from(*value)).wrapping_mul(0x100_0000_01b3))
}

#[test]
fn slices_fit_together_in_any_size() {
    // A photo with fewer rows has the same first ones, apart from those next to its end.
    let tall = decode(&photo(130, 264, 4), 130, 264).unwrap();
    for height in [6, 8, 62, 64, 66, 68, 70, 72, 130, 134, 262] {
        let part = decode(&photo(130, height, 4), 130, height.into()).unwrap();
        assert_eq!(part.len(), 130 * usize::from(height));
        // Two rows of a precinct each reach two blocks further down.
        let same = 130 * usize::from(height).saturating_sub(12);
        assert_eq!(part[..same], tall[..same], "{height} rows");
    }
    // The threads may take the slices in any order.
    let one = rayon::ThreadPoolBuilder::new().num_threads(1).build().unwrap();
    let file = photo(130, 264, 4);
    assert_eq!(mark(&one.install(|| decode(&file, 130, 264)).unwrap()), mark(&tall));
}

#[test]
fn data_that_ends_early_is_an_error() {
    let file = photo(130, 200, 5);
    decode(&file, 130, 200).unwrap();
    let (_, start) = Header::read(&file).unwrap();
    for end in (0..start + 200).chain((start..file.len()).step_by(97)).chain([file.len() - 1]) {
        assert!(decode(&file[..end], 130, 200).is_err(), "{end} of {}", file.len());
    }
}

#[test]
fn damaged_data_never_panics() {
    let file = photo(130, 100, 6);
    let (_, start) = Header::read(&file).unwrap();
    let mut dice = Dice(7);
    let mut errors = 0;
    for i in 0..4000 {
        let mut damaged = file.clone();
        // The header is small, so damage it more often than by chance.
        let range = if i % 2 == 0 { start } else { file.len() };
        for _ in 0..1 + dice.below(4) {
            damaged[dice.below(range)] = dice.roll() as u8;
        }
        errors += usize::from(decode(&damaged, 130, 100).is_err());
    }
    // A changed value isn't noticed, but most of the rest is.
    assert!(errors > 2000, "{errors}");
    let noise: Vec<u8> = (0..5000).map(|_| dice.roll() as u8).collect();
    assert!(decode(&noise, 130, 100).is_err());
    assert!(decode(&[], 0, 0).is_err());
}

#[test]
fn another_size_than_expected_is_an_error() {
    let file = photo(130, 100, 8);
    for (width, height) in [(130, 102), (128, 100), (0, 0), (usize::MAX, usize::MAX)] {
        assert!(matches!(decode(&file, width, height), Err(Error::Damaged(_))));
    }
    // 60000 x 60000 pixels are refused before anything is made for them.
    assert!(matches!(decode(&header(60000, 60000), 60000, 60000), Err(Error::Unsupported("too large"))));
}

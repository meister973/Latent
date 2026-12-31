// Ported to Rust from src/decoders/nikonhe.cpp of LibRaw, snapshot 202611, and changed: see README.md.
// Copyright (C) 2024 Alexey Danilchenko
// Copyright (C) 2024-2026 Alex Tutubalin, LibRaw LLC
//
// Free software: you can redistribute it and/or modify it under the terms of one of two licenses as you choose,
// the GNU Lesser General Public License version 2.1 (LICENSE.LGPL) or the Common Development and Distribution
// License version 1.0 (LICENSE.CDDL).

//! What the data says about itself before the first slice.

use std::ops::Range;

use crate::{Error, Result, bits::Bits, gamma::Gamma};

/// Each block of 2x2 pixels is stored as its green, its red, how its greens differ, and its blue.
pub const PLANES: usize = 4;
/// How the greens differ. The only one without wavelets.
pub const DIFFER: usize = 2;

/// Steps of the wavelet along a row of averages. A row of differences has one.
pub const STEPS: usize = 5;
/// Values that share a number of bits.
pub const GROUP: usize = 4;
/// Groups that share a sign of being empty.
pub const RUN: usize = 8;

/// The values of one plane in one row of a precinct that belong to the same step of the wavelet.
#[derive(Clone, Debug)]
pub struct Band {
    pub plane: usize,
    /// 0 has the averages of two rows, 1 the differences.
    pub line: usize,
    pub groups: usize,
    /// The first of its groups among those of the precinct.
    pub first_group: usize,
    /// Its first value among those of the same line.
    pub first_value: usize,
    /// Its place in [`Header::weights`]. The two rows of `DIFFER` share one.
    pub weight: usize,
    /// The band above it, whose numbers of bits predict its own. Most are above themselves, in the precinct before.
    pub above: usize,
}

impl Band {
    pub fn all_groups(&self) -> Range<usize> {
        self.first_group..self.first_group + self.groups
    }
}

#[derive(Clone, Debug)]
pub struct Header {
    /// In blocks of 2x2 pixels.
    pub width: usize,
    /// The same, an even number.
    pub rows: usize,
    /// The last row may only be there to make it even.
    pub real_rows: usize,
    /// Even, too.
    pub slice_rows: usize,
    pub gamma: Gamma,
    /// How values are rounded.
    pub is_uniform: bool,
    pub has_separate_signs: bool,
    /// Groups without bits are zero, instead of having as many bits as the ones above.
    pub empty_is_zero: bool,
    pub bands: Vec<Band>,
    /// For each packet of a precinct the bands in it. The first half is line 0, the others line 1.
    pub packets: Vec<Range<usize>>,
    /// How many bits less each band leaves out, and which of them get one more first.
    pub weights: Vec<[u8; 2]>,
    /// The size of the part before the packets.
    pub precinct_header: usize,
}

const CUT: Error = Error::Damaged("it ends too early");

/// Reads the bytes one after the other.
struct Bytes<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Bytes<'a> {
    fn take(&mut self, count: usize) -> Result<&'a [u8]> {
        let bytes = self.data.get(self.at..self.at + count).ok_or(CUT)?;
        self.at += count;
        Ok(bytes)
    }

    fn number(&mut self) -> Result<usize> {
        let bytes = self.take(2)?;
        Ok(usize::from(bytes[0]) << 8 | usize::from(bytes[1]))
    }

    /// The content of the next segment, which has to be of this kind.
    fn segment(&mut self, marker: usize) -> Result<&'a [u8]> {
        if self.number()? != marker {
            return Err(Error::Damaged("the header is in disorder"));
        }
        let length = self.number()?;
        self.take(length.checked_sub(2).ok_or(Error::Damaged("the header is in disorder"))?)
    }
}

/// Complains about everything that is different from the cameras that are known.
fn expect(is_so: bool, what: &'static str) -> Result<()> {
    if is_so { Ok(()) } else { Err(Error::Unsupported(what)) }
}

impl Header {
    /// Of what the sensor saw.
    pub const BITS: u32 = 14;
    /// Of what is stored.
    pub const STORED_BITS: u32 = 16;
    /// Behind the point, while the wavelets are undone.
    pub const FRACTION: u32 = 4;

    /// Also says where the first slice starts.
    pub fn read(data: &[u8]) -> Result<(Self, usize)> {
        let mut bytes = Bytes { data, at: 0 };
        if bytes.number()? != 0xff10 {
            return Err(Error::Damaged("it doesn't start like it should"));
        }
        // What of intoPIX's additions is in use.
        let additions = bytes.segment(0xff50)?;
        expect(additions.len() >= 32 && additions.starts_with(b"CONTACT_INTOPIX_"), "not made for sensors")?;
        expect(additions[17] & 0x3f == 0 && additions[18..].iter().all(|byte| *byte == 0), "unknown additions")?;
        let uses = |bit: usize| additions[16 + bit / 8] >> (bit % 8) & 1 == 1;
        let [bayer, gamma, _, gains, frames, _, raw_groups, long, levels, colors] =
            [0, 1, 2, 3, 4, 5, 6, 7, 14, 15].map(uses);
        expect(!frames, "several photos")?;

        let picture = bytes.segment(0xff12)?;
        let (picture, more) = picture.split_at_checked(24).ok_or(CUT)?;
        let number = |at: usize| usize::from(picture[at]) << 8 | usize::from(picture[at + 1]);
        let (width, height) = (number(8), number(10));
        let slice_rows = number(14) * 2;
        expect(number(12) == 0 && picture[17..19] == [4, 8], "another arrangement")?;
        expect(usize::from(picture[16]) == PLANES, "not four colors")?;
        expect(picture[20] == (4 << 4 | Self::FRACTION as u8), "another precision")?;
        expect(picture[21] & 0x8e == 0, "another arrangement")?;
        let one_plane_per_packet = match picture[21] >> 4 {
            1 => true,
            3 => false,
            _ => return Err(Error::Unsupported("another order")),
        };
        expect(picture[22] == ((STEPS as u8) << 4 | 1), "other wavelets")?;
        expect(picture[23] >> 4 <= 1 && picture[23] & 0b1010 == 0, "another way to round")?;

        let mut bits = Bits::new(more);
        if long {
            bits.read(2);
        }
        if raw_groups {
            bits.read(2);
        }
        if gains {
            bits.read(1);
        }
        expect(gamma, "no curve")?;
        let (gamma, is_scaled) = read_gamma(&mut bits)?;
        // The same three additions once more, whether they are really in use.
        let in_use = [bayer, colors, levels].map(|there| there && bits.flag());
        expect(in_use == [true; 3], "not made for sensors")?;
        if !bits.finish() {
            return Err(Error::Damaged("the header has another length"));
        }
        let precision = u32::from(picture[19]) - if is_scaled { 2.min(u32::from(picture[19])) } else { 0 };
        expect(precision == Self::STORED_BITS, "another precision")?;

        let planes = bytes.segment(0xff13)?;
        let with = |steps: u8| [Self::BITS as u8, 0x11, steps];
        let all = [with(0x51), with(0x51), with(0), with(0x51)];
        expect(planes == all.as_flattened(), "other colors")?;

        expect(width % 2 == 0 && height % 2 == 0, "an odd size")?;
        let (width, real_rows) = (width / 2, height / 2);
        expect(width >= 1 << STEPS && real_rows > 2, "too small")?;
        expect((2..=64).contains(&slice_rows), "another height of slices")?;

        let (bands, packets) = arrange(width, one_plane_per_packet);
        let weights = bytes.segment(0xff14)?.as_chunks::<2>();
        let count = bands.iter().map(|band| band.weight + 1).max().unwrap_or(0);
        if weights.0.len() != count || !weights.1.is_empty() {
            return Err(Error::Damaged("the header has another length"));
        }
        while data.get(bytes.at..bytes.at + 2) == Some(&[0xff, 0x15]) {
            bytes.segment(0xff15)?; // a comment
        }
        let header = Self {
            width,
            rows: real_rows.next_multiple_of(2),
            real_rows,
            slice_rows,
            gamma,
            is_uniform: picture[23] >> 4 == 1,
            has_separate_signs: picture[23] >> 2 & 1 == 1,
            empty_is_zero: picture[23] & 1 == 1,
            bands,
            packets,
            weights: weights.0.to_vec(),
            precinct_header: 5 + (2 * count).div_ceil(8),
        };
        Ok((header, bytes.at))
    }
}

/// Also says whether the precision in the header is two bits too high.
fn read_gamma(bits: &mut Bits) -> Result<(Gamma, bool)> {
    let mut read = |count| bits.read(count) as i64;
    let (is_on, kind) = (read(4), read(4));
    let (from_bits, to_bits) = (read(8), read(8));
    let (offset, mode) = (read(13), read(2));
    let (factor, mirrored, from) = (read(18), read(18), read(16));
    let is_scaled = read(1) == 0;
    read(4);
    if is_on == 0 {
        return Ok((Gamma::None, is_scaled));
    }
    expect(is_on == 1 && matches!(kind, 1 | 2), "another curve")?;
    expect(to_bits == i64::from(Header::STORED_BITS) && (1..=to_bits).contains(&from_bits), "another precision")?;
    let step = to_bits - from_bits;
    let offset = offset >> step << step;
    let gamma = match mode {
        0 => Gamma::Straight { offset: 0, factor, added: 0 },
        1 => Gamma::Mirrored { offset, from, factor: mirrored },
        2 => Gamma::Straight { offset, factor, added: 0 },
        _ => Gamma::Straight { offset: 0, factor: 0x10000, added: offset },
    };
    Ok((gamma, is_scaled))
}

/// The bands of a precinct in the order in which they are stored, and which are together.
fn arrange(width: usize, one_plane_per_packet: bool) -> (Vec<Band>, Vec<Range<usize>>) {
    let mut bands: Vec<Band> = Vec::new();
    let mut packets = Vec::new();
    let (mut first_group, mut weights) = (0, 0);
    for line in 0..2 {
        let (first_band, mut first_value) = (bands.len(), 0);
        for plane in 0..PLANES {
            let start = bands.len();
            for values in band_sizes(width, plane, line) {
                let (groups, index) = (values.div_ceil(GROUP), bands.len());
                let mut band = Band { plane, line, groups, first_group, first_value, weight: weights, above: index };
                // Without a wavelet down the columns, both rows of `DIFFER` are of the same kind.
                let twin = bands.iter_mut().enumerate().find(|(_, other)| plane == DIFFER && other.plane == plane);
                if let Some((place, other)) = twin {
                    (band.weight, band.above, other.above) = (other.weight, place, index);
                } else {
                    weights += 1;
                }
                bands.push(band);
                first_group += groups;
                first_value += groups * GROUP;
            }
            if one_plane_per_packet {
                packets.push(start..bands.len());
            }
        }
        if !one_plane_per_packet {
            packets.push(first_band..bands.len());
        }
    }
    (bands, packets)
}

/// How many values there are for each step of the wavelet, the averages of all of them first.
pub fn band_sizes(width: usize, plane: usize, line: usize) -> Vec<usize> {
    let steps = match (plane, line) {
        (DIFFER, _) => 0,
        (_, 0) => STEPS,
        _ => 1,
    };
    let mut averages = width;
    let mut sizes = Vec::new();
    for _ in 0..steps {
        sizes.push(averages / 2);
        averages = averages.div_ceil(2);
    }
    sizes.push(averages);
    sizes.reverse();
    sizes
}

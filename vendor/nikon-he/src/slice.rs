// Ported to Rust from src/decoders/nikonhe.cpp of LibRaw, snapshot 202611, and changed: see README.md.
// Copyright (C) 2024 Alexey Danilchenko
// Copyright (C) 2024-2026 Alex Tutubalin, LibRaw LLC
//
// Free software: you can redistribute it and/or modify it under the terms of one of two licenses as you choose,
// the GNU Lesser General Public License version 2.1 (LICENSE.LGPL) or the Common Development and Distribution
// License version 1.0 (LICENSE.CDDL).

//! Decodes one slice from its bits to rows of the sensor.
//!
//! LibRaw goes over the whole photo three times and keeps everything in between. Here each slice goes all the way
//! on its own, with only the last few rows in memory. For the rows at its lower end it also reads the first three
//! precincts of the next slice.

use std::ops::Range;

use crate::{
    Error, Result,
    bits::Bits,
    header::{Band, DIFFER, GROUP, Header, PLANES, RUN, band_sizes},
    wavelet::{self, Columns},
};

/// Rows of the photo that a slice starts late, because the one before it does them.
const LATE: usize = 3;
/// Rows that are kept. The oldest one in use is six before the newest.
const KEPT: usize = 8;
/// The most bits a value can have. More would overflow the numbers in `wavelet.rs`.
const MOST_BITS: u8 = 15;

/// The rows that become ready with the slice that starts at row `first`.
pub fn finished_rows(header: &Header, first: usize) -> Range<usize> {
    let from = if first == 0 { 0 } else { (first + LATE).min(header.real_rows) };
    from..(first + header.slice_rows + LATE).min(header.real_rows)
}

/// Everything one thread needs, so that it isn't made for each slice again.
pub struct Worker<'a> {
    header: &'a Header,
    levels: &'a [u16],
    /// Bits of each group of values in the last precinct.
    groups: Vec<u8>,
    /// Whether all values of a band were zero.
    is_empty: Vec<bool>,
    /// Of one line, band after band.
    values: Vec<i32>,
    spare: [Vec<i32>; 3],
    averages: [Vec<i32>; PLANES],
    columns: Vec<Columns>,
    /// Row `y` is at `y % KEPT`.
    planes: [[Vec<i32>; KEPT]; PLANES],
    even: [Vec<i32>; KEPT],
    first: [Vec<i32>; KEPT],
    second: [Vec<i32>; KEPT],
}

/// What a precinct says before its packets.
struct Precinct<'a> {
    /// Bits that are left out, for each band.
    cut: Vec<u8>,
    is_marked: Vec<bool>,
    is_predicted: Vec<bool>,
    packets: Vec<Packet<'a>>,
}

struct Packet<'a> {
    is_raw: bool,
    /// One for each run of groups: whether it is empty.
    marks: &'a [u8],
    /// How many bits each group has.
    counts: &'a [u8],
    values: &'a [u8],
    signs: &'a [u8],
}

const CUT: Error = Error::Damaged("a packet ends too early");

fn read_precinct<'a>(header: &Header, data: &'a [u8]) -> Result<Precinct<'a>> {
    let mut bits = Bits::new(data.get(3..header.precinct_header).ok_or(CUT)?);
    let (roundness, refined) = (bits.read(8) as i32, bits.read(8) as u8);
    let mut flags = Vec::with_capacity(header.weights.len());
    flags.extend(header.weights.iter().map(|_| [bits.flag(), bits.flag()]));
    let cut = |band: &Band| {
        let [gain, order] = header.weights[band.weight];
        let cut = roundness - i32::from(gain);
        if cut > 0 { (cut - i32::from(order < refined)).min(15) as u8 } else { 0 }
    };
    let mut precinct = Precinct {
        cut: header.bands.iter().map(cut).collect(),
        is_marked: header.bands.iter().map(|band| flags[band.weight][0]).collect(),
        is_predicted: header.bands.iter().map(|band| flags[band.weight][1]).collect(),
        packets: Vec::with_capacity(header.packets.len()),
    };
    let mut rest = &data[header.precinct_header..];
    let mut take = |count: usize| {
        let (taken, others) = rest.split_at_checked(count).ok_or(CUT)?;
        rest = others;
        Ok(taken)
    };
    for bands in &header.packets {
        let mut bits = Bits::new(take(7)?);
        let is_raw = bits.flag();
        let [values, counts, signs] = [20, 20, 15].map(|count| bits.read(count) as usize);
        let marked = bands.clone().filter(|band| precinct.is_marked[*band] && !is_raw);
        let marks: usize = marked.map(|band| header.bands[band].groups.div_ceil(RUN)).sum();
        precinct.packets.push(Packet {
            is_raw,
            marks: take(marks.div_ceil(8))?,
            counts: take(counts)?,
            values: take(values)?,
            signs: take(signs)?,
        });
    }
    Ok(precinct)
}

/// The bits of a group, predicted from the one above it. `cut` are left out, and `code` says how it differs: up to
/// where both directions are possible, every second one is down.
#[inline(always)]
pub fn predicted(code: u8, above: u8, cut: u8) -> u8 {
    let base = above.max(cut);
    let down = base - cut;
    if code > 2 * down {
        base + (code - down)
    } else if code % 2 == 1 {
        base - code.div_ceil(2)
    } else {
        base + code / 2
    }
}

/// Every fourth bit, starting with the highest of `count` times four.
#[inline(always)]
fn untangle(bits: u64) -> [u32; GROUP] {
    let mut parts = [bits >> 3, bits >> 2, bits >> 1, bits];
    for part in &mut parts {
        *part &= 0x1111_1111_1111_1111;
        *part = (*part | *part >> 3) & 0x0303_0303_0303_0303;
        *part = (*part | *part >> 6) & 0x000f_000f_000f_000f;
        *part = (*part | *part >> 12) & 0x0000_00ff_0000_00ff;
        *part = (*part | *part >> 24) & 0xffff;
    }
    parts.map(|part| part as u32)
}

/// About 2^16 / (2^bits - 1) for each number of bits: spreads what was rounded evenly over all values.
const SPREAD: [u32; 15] = [
    0x15555, 0x12492, 0x11111, 0x10842, 0x10410, 0x10204, 0x10101, 0x10080, 0x10040, 0x10020, 0x10010, 0x10008, 0x10004,
    0x10002, 0x10001,
];

impl<'a> Worker<'a> {
    pub fn new(header: &'a Header, levels: &'a [u16]) -> Self {
        let row = || vec![0; header.width];
        let rows = || std::array::from_fn(|_| row());
        let end = |line: usize| {
            let bands = header.bands.iter().filter(move |band| band.line == line);
            bands.map(|band| band.first_value + band.groups * GROUP).max().unwrap_or(0)
        };
        Self {
            header,
            levels,
            groups: vec![0; header.bands.iter().map(|band| band.groups).sum()],
            is_empty: vec![false; header.bands.len()],
            values: vec![0; end(0).max(end(1))],
            spare: std::array::from_fn(|_| row()),
            averages: std::array::from_fn(|_| row()),
            columns: (0..PLANES).map(|_| Columns::new(header.width)).collect(),
            planes: std::array::from_fn(|_| rows()),
            even: rows(),
            first: rows(),
            second: rows(),
        }
    }

    /// Decodes the slice that starts at row `start` and writes [`finished_rows`] of it to `out`.
    pub fn decode(
        &mut self,
        data: &[u8],
        precincts: &[Range<usize>],
        start: usize,
        rows: Range<usize>,
        out: &mut [u16],
    ) -> Result<()> {
        let header = self.header;
        let mut out = out.chunks_exact_mut(header.width * 4);
        let mut cut_before = vec![0; header.bands.len()];
        // The first row that has all planes, and the next one to make.
        let begin = if start == 0 { 0 } else { start + 2 };
        let mut next = begin;
        // The last row needs the one after it, and the wavelet two more.
        let end = (rows.end + 3).next_multiple_of(2).min(header.rows);
        for row in (start..end).step_by(2) {
            let place = precincts.get(row / 2).and_then(|place| data.get(place.clone()));
            let precinct = read_precinct(header, place.ok_or(CUT)?)?;
            let is_first = row % header.slice_rows == 0;
            for line in 0..2 {
                let packets = header.packets.len() / 2;
                for packet in packets * line..packets * (line + 1) {
                    self.read_packet(&precinct, &cut_before, packet, is_first)?;
                }
                self.undo_wavelets(line, row, start);
            }
            cut_before = precinct.cut;
            // Now everything up to here is known.
            let ready = if row + 2 >= header.rows { row + 2 } else { row };
            while next < ready {
                self.add_row(next, begin, &rows, &mut out);
                next += 1;
            }
        }
        if next == header.rows {
            self.add_last_row(next - 1, &rows, &mut out);
        }
        Ok(())
    }

    /// The numbers of bits and then the values of all bands in a packet.
    fn read_packet(&mut self, precinct: &Precinct, cut_before: &[u8], index: usize, is_first: bool) -> Result<()> {
        let header = self.header;
        let packet = &precinct.packets[index];
        let mut marks = Bits::new(packet.marks);
        let mut counts = Bits::new(packet.counts);
        let mut values = Bits::new(packet.values);
        let mut signs = Bits::new(packet.signs);
        for index in header.packets[index].clone() {
            let band = &header.bands[index];
            let cut = precinct.cut[index];
            let above = band.above;
            let is_predicted = precinct.is_predicted[index] && !(is_first && above >= index);
            if packet.is_raw {
                for group in &mut self.groups[band.all_groups()] {
                    *group = cut.max(counts.read(4) as u8);
                }
            } else if is_predicted {
                if above != index {
                    let from = header.bands[above].all_groups();
                    self.groups.copy_within(from, band.first_group);
                }
                let cut_above = if index > above { cut } else { cut_before[above] };
                // The other row of `DIFFER` may say that there is nothing to predict from.
                let from_nothing = above != index && self.is_empty[above] && cut_above <= cut;
                for run in self.groups[band.all_groups()].chunks_mut(RUN) {
                    if precinct.is_marked[index] {
                        if marks.flag() {
                            for group in run {
                                *group = if header.empty_is_zero || from_nothing { cut } else { cut.max(*group) };
                            }
                            continue;
                        }
                        if from_nothing {
                            run.fill(0);
                        }
                    }
                    for group in run {
                        *group = predicted(counts.ones(), *group, cut);
                    }
                }
            } else {
                for run in self.groups[band.all_groups()].chunks_mut(RUN) {
                    let is_empty = precinct.is_marked[index] && marks.flag();
                    for group in run {
                        *group = if is_empty { cut } else { cut + counts.ones() };
                    }
                }
            }
            let groups = &self.groups[band.all_groups()];
            if groups.iter().fold(0, |most, bits| most.max(*bits)) > MOST_BITS {
                return Err(Error::Damaged("a value has too many bits"));
            }
            let place = &mut self.values[band.first_value..][..band.groups * GROUP];
            self.is_empty[index] = match (header.is_uniform, header.has_separate_signs) {
                (true, true) => read_values::<true, true>(groups, cut, &mut values, &mut signs, place),
                (true, false) => read_values::<true, false>(groups, cut, &mut values, &mut signs, place),
                (false, true) => read_values::<false, true>(groups, cut, &mut values, &mut signs, place),
                (false, false) => read_values::<false, false>(groups, cut, &mut values, &mut signs, place),
            };
        }
        if [marks, counts, values, signs].iter().all(Bits::finish) {
            Ok(())
        } else {
            Err(Error::Damaged("a packet has another length"))
        }
    }

    /// Goes from the values of a line to rows of all planes, as far as they are known now: those of `DIFFER` in
    /// this precinct, and the two rows of the others above it.
    fn undo_wavelets(&mut self, line: usize, row: usize, start: usize) {
        let header = self.header;
        for plane in 0..PLANES {
            let bands = header.bands.iter().filter(|band| (band.plane, band.line) == (plane, line));
            let [spare, now, next] = &mut self.spare;
            let mut size = 0;
            for (band, values) in bands.zip(band_sizes(header.width, plane, line)) {
                let read = &self.values[band.first_value..][..values];
                if size == 0 {
                    now[..values].copy_from_slice(read);
                } else {
                    wavelet::widen(&now[..size], read, spare, &mut next[..size + values]);
                    std::mem::swap(now, next);
                }
                size += values;
            }
            if plane == DIFFER {
                self.planes[plane][(row + line) % KEPT].copy_from_slice(now);
            } else if line == 0 {
                self.averages[plane].copy_from_slice(now);
            } else {
                let (columns, averages) = (&mut self.columns[plane], &self.averages[plane]);
                if row > start {
                    columns.next(averages, now, two_rows(&mut self.planes[plane], row - 2));
                } else if start == 0 {
                    columns.start(averages, now);
                } else {
                    columns.join(now);
                }
                if row + 2 >= header.rows {
                    columns.end(two_rows(&mut self.planes[plane], row));
                }
            }
        }
    }

    /// Does everything that is possible now that row `y` of all planes is known: its own greens next to red, the
    /// greens next to blue in the row above, and with them the colors there.
    fn add_row(&mut self, y: usize, begin: usize, rows: &Range<usize>, out: &mut Rows) {
        let [green, red, differ, blue] = &self.planes;
        let (at, above) = (y % KEPT, y.saturating_sub(1) % KEPT);
        wavelet::even_green(&green[at], &differ[at], &differ[above], &mut self.even[at]);
        // In the first row of a slice this is wrong, because the blue above isn't known. That row isn't used.
        wavelet::first_green(&self.even[at], &red[at], &blue[at], &blue[above], &mut self.first[at]);
        if y > begin {
            self.finish_row(y - 1, at, rows, out);
        }
    }

    /// There is no other row below it.
    fn add_last_row(&mut self, y: usize, rows: &Range<usize>, out: &mut Rows) {
        self.finish_row(y, y % KEPT, rows, out);
    }

    /// `below` is the place of the next row, or its own.
    fn finish_row(&mut self, y: usize, below: usize, rows: &Range<usize>, out: &mut Rows) {
        let [_, red, differ, blue] = &self.planes;
        let (at, above) = (y % KEPT, y.saturating_sub(1) % KEPT);
        let even = [&self.even[at][..], &self.even[below]];
        wavelet::second_green(even, &differ[at], [&red[at], &red[below]], &blue[at], &mut self.second[at]);
        if rows.contains(&y)
            && let Some(out) = out.next()
        {
            let first = [&self.first[at][..], &self.first[below]];
            let second = [&self.second[at][..], &self.second[above]];
            wavelet::mosaic(first, second, &red[at], &blue[at], MIDDLE, self.levels, out);
        }
    }
}

type Rows<'a> = std::slice::ChunksExactMut<'a, u16>;

/// Stored values are as far above zero as below.
const MIDDLE: i32 = 1 << (Header::STORED_BITS - 1);

fn two_rows(rows: &mut [Vec<i32>; KEPT], y: usize) -> [&mut [i32]; 2] {
    // `y` is even and so is `KEPT`.
    let [upper, lower] = &mut rows.as_chunks_mut::<2>().0[y % KEPT / 2];
    [upper, lower]
}

/// Reads the values of one band. Also says whether all of them are zero.
fn read_values<const UNIFORM: bool, const SEPARATE: bool>(
    groups: &[u8],
    cut: u8,
    values: &mut Bits,
    signs: &mut Bits,
    out: &mut [i32],
) -> bool {
    let mut is_empty = true;
    for (bits, out) in groups.iter().zip(out.as_chunks_mut::<GROUP>().0) {
        if *bits <= cut {
            *out = [0; GROUP];
            continue;
        }
        is_empty = false;
        let count = u32::from(bits - cut);
        let mut below_zero = if SEPARATE { 0 } else { values.read(GROUP as u32) << (64 - GROUP) };
        let tangled = if count * 4 <= Bits::MOST {
            values.read(count * 4)
        } else {
            values.read(32) << (count * 4 - 32) | values.read(count * 4 - 32)
        };
        let sizes = untangle(tangled).map(|part| {
            let size = if UNIFORM {
                (part * SPREAD[count as usize - 1]) >> (16 - cut)
            } else {
                // The middle of what was rounded to it.
                (part << cut) | if part != 0 { 1 << cut >> 1 } else { 0 }
            };
            size << Header::FRACTION
        });
        if SEPARATE {
            let there = sizes.iter().filter(|size| **size != 0).count() as u32;
            if there > 0 {
                below_zero = signs.read(there) << (64 - there);
            }
        }
        for (out, size) in out.iter_mut().zip(sizes) {
            let has_sign = !SEPARATE || size != 0;
            let sign = if has_sign { (below_zero >> 63) as i32 } else { 0 };
            below_zero <<= u32::from(has_sign);
            *out = (size as i32 ^ -sign) + sign;
        }
    }
    is_empty
}

// Ported to Rust from src/decoders/nikonhe.cpp of LibRaw, snapshot 202611, and changed: see README.md.
// Copyright (C) 2024 Alexey Danilchenko
// Copyright (C) 2024-2026 Alex Tutubalin, LibRaw LLC
//
// Free software: you can redistribute it and/or modify it under the terms of one of two licenses as you choose,
// the GNU Lesser General Public License version 2.1 (LICENSE.LGPL) or the Common Development and Distribution
// License version 1.0 (LICENSE.CDDL).

//! Decodes the sensor data of Nikon raws with High Efficiency compression (HE and HE*). It is made like JPEG XS,
//! with additions by intoPIX ("TicoRAW").
//!
//! Every block of 2x2 pixels is one value for the brightness of its greens, one for how they differ, and one each
//! for red and blue. All but the second went through a wavelet: five times along the rows and once down the
//! columns. Two rows of these blocks are a *precinct*, and a *slice* is some precincts that can be read without
//! those before them.

#![forbid(unsafe_code)]

mod bits;
mod gamma;
mod header;
mod slice;
mod wavelet;

use std::{fmt, ops::Range};

use rayon::prelude::*;

/// Why it can't be decoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// Something that no known camera writes.
    Unsupported(&'static str),
    Damaged(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::Unsupported(what) => write!(f, "Unknown kind of High Efficiency data: {what}"),
            Self::Damaged(what) => write!(f, "The High Efficiency data is damaged: {what}"),
        }
    }
}

impl std::error::Error for Error {}

type Result<T> = std::result::Result<T, Error>;

/// More than twice as many as any camera that writes this.
const MAX_PIXELS: usize = 120_000_000;

/// Whether this is the beginning of such data.
pub fn is_high_efficiency(data: &[u8]) -> bool {
    data.starts_with(&[0xff, 0x10, 0xff, 0x50])
}

/// Makes `width` x `height` sensor values of 14 bits, row by row. `width` and `height` have to be those in the data.
///
/// Uses all threads of the current `rayon` pool, and about 1 MB for each besides the values.
pub fn decode(data: &[u8], width: usize, height: usize) -> Result<Vec<u16>> {
    let (header, start) = header::Header::read(data)?;
    if [width, height] != [header.width * 2, header.real_rows * 2] {
        return Err(Error::Damaged("its size isn't that of the photo"));
    }
    if width.saturating_mul(height) > MAX_PIXELS {
        return Err(Error::Unsupported("too large"));
    }
    // This looks at the whole length, so nothing large is made for a file that ends early.
    let precincts = precincts(data, start, &header)?;
    let levels = gamma::table(&header);
    let mut values = vec![0; width * height];
    let mut slices = Vec::new();
    let mut rest = &mut values[..];
    for first in (0..header.rows).step_by(header.slice_rows) {
        let rows = slice::finished_rows(&header, first);
        let (part, others) = rest.split_at_mut(rows.len() * width * 2);
        rest = others;
        if !rows.is_empty() {
            slices.push((first, rows, part));
        }
    }
    slices.into_par_iter().try_for_each_init(
        || slice::Worker::new(&header, &levels),
        |worker, (first, rows, part)| worker.decode(data, &precincts, first, rows, part),
    )?;
    Ok(values)
}

/// Where each precinct is.
fn precincts(data: &[u8], start: usize, header: &header::Header) -> Result<Vec<Range<usize>>> {
    const CUT: Error = Error::Damaged("it ends too early");
    let mut found = Vec::new();
    let mut at = start;
    for row in (0..header.rows).step_by(2) {
        if row % header.slice_rows == 0 {
            let index = ((row / header.slice_rows) as u16).to_be_bytes();
            let expected = [0xff, 0x20, 0, 4, index[0], index[1]];
            if *data.get(at..at + expected.len()).ok_or(CUT)? != expected {
                return Err(Error::Damaged("a slice isn't where it should be"));
            }
            at += expected.len();
        }
        let length = data.get(at..at + 3).ok_or(CUT)?;
        let length = usize::from(length[0]) << 16 | usize::from(length[1]) << 8 | usize::from(length[2]);
        let end = at + header.precinct_header + length;
        if end > data.len() {
            return Err(CUT);
        }
        found.push(at..end);
        at = end;
    }
    Ok(found)
}

#[cfg(test)]
mod tests;

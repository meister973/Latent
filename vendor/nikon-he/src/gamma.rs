// Ported to Rust from src/decoders/nikonhe.cpp of LibRaw, snapshot 202611, and changed: see README.md.
// Copyright (C) 2024 Alexey Danilchenko
// Copyright (C) 2024-2026 Alex Tutubalin, LibRaw LLC
//
// Free software: you can redistribute it and/or modify it under the terms of one of two licenses as you choose,
// the GNU Lesser General Public License version 2.1 (LICENSE.LGPL) or the Common Development and Distribution
// License version 1.0 (LICENSE.CDDL).

//! From the values after the wavelets to those of the sensor. They are stored as something like the square root of
//! the light.

use crate::header::Header;

/// How the light was changed before it was stored.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Gamma {
    /// It wasn't.
    None,
    /// A square root that is mirrored below `from`.
    Mirrored { offset: i64, from: i64, factor: i64 },
    /// A straight line up to `4 * offset`, then a square root.
    Straight { offset: i64, factor: i64, added: i64 },
}

/// The highest value plus one.
const ALL: i64 = 0x10000;

impl Gamma {
    /// From what is stored to 16 bits of light.
    pub fn light(self, value: i64) -> i64 {
        match self {
            Self::None => value,
            Self::Mirrored { offset, from, .. } if value <= from => offset - (((from - value).pow(2) + 0x8000) >> 16),
            Self::Mirrored { offset, from, factor } => {
                let root = (factor * (value.min(ALL - 1) - from) + 0x8000) >> 16;
                (((root * root + 0x8000) >> 16) + offset).min(ALL - 1)
            }
            Self::Straight { offset, added, .. } if value <= 4 * offset => added + (value >> 2),
            Self::Straight { offset, factor, added } => {
                let root = (factor * (value.min(ALL - 1) - 4 * offset) + 0x8000) >> 16;
                added + (((root * root) >> 16) + offset).min(ALL - 1)
            }
        }
    }

    /// After this many, all values are the same.
    fn len(self) -> i64 {
        ALL + 1
            + match self {
                Self::None => 0,
                Self::Mirrored { from, .. } => from,
                Self::Straight { offset, .. } => 4 * offset,
            }
    }
}

/// What the sensor saw, for everything that can be stored. Less is like the first and more like the last.
pub fn table(header: &Header) -> Vec<u16> {
    let shift = Header::STORED_BITS - Header::BITS;
    let highest = (1 << Header::BITS) - 1;
    let sensor = |light: i64| ((light + (1 << shift >> 1)) >> shift).clamp(0, highest) as u16;
    (0..header.gamma.len()).map(|value| sensor(header.gamma.light(value))).collect()
}

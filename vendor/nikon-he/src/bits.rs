// Ported to Rust from src/decoders/nikonhe.cpp of LibRaw, snapshot 202611, and changed: see README.md.
// Copyright (C) 2024 Alexey Danilchenko
// Copyright (C) 2024-2026 Alex Tutubalin, LibRaw LLC
//
// Free software: you can redistribute it and/or modify it under the terms of one of two licenses as you choose,
// the GNU Lesser General Public License version 2.1 (LICENSE.LGPL) or the Common Development and Distribution
// License version 1.0 (LICENSE.CDDL).

//! Reads bits, the highest of each byte first.

pub struct Bits<'a> {
    data: &'a [u8],
    /// The byte after those in `word`.
    next: usize,
    /// The bits to read next, from the top.
    word: u64,
    /// How many of them count. At least [`Bits::MOST`] between two calls.
    left: u32,
}

impl<'a> Bits<'a> {
    /// That many can be read at once.
    pub const MOST: u32 = 56;

    pub fn new(data: &'a [u8]) -> Self {
        let mut bits = Self { data, next: 0, word: 0, left: 0 };
        bits.fill();
        bits
    }

    /// After the end there are only zeros. [`Bits::finish`] notices.
    #[inline(always)]
    fn fill(&mut self) {
        if let Some(bytes) = self.data.get(self.next..).and_then(|rest| rest.first_chunk::<8>()) {
            // What doesn't fit completely is read again the next time, and is the same then.
            self.word |= u64::from_be_bytes(*bytes) >> self.left;
            self.next += ((63 - self.left) >> 3) as usize;
            self.left |= 56;
        } else {
            while self.left <= 56 {
                let byte = self.data.get(self.next).copied().unwrap_or(0);
                self.word |= u64::from(byte) << (56 - self.left);
                self.next += 1;
                self.left += 8;
            }
        }
    }

    /// Goes on by `count` bits, at most [`Bits::MOST`].
    #[inline(always)]
    fn skip(&mut self, count: u32) {
        debug_assert!(count <= Self::MOST);
        self.word <<= count;
        self.left -= count;
        self.fill();
    }

    /// The next `count` bits, 1 to [`Bits::MOST`].
    #[inline(always)]
    pub fn read(&mut self, count: u32) -> u64 {
        let value = self.word >> (64 - count);
        self.skip(count);
        value
    }

    #[inline(always)]
    pub fn flag(&mut self) -> bool {
        self.read(1) == 1
    }

    /// How many ones there are before a zero, which is read as well. Anything above 40 is as wrong as 40.
    #[inline(always)]
    pub fn ones(&mut self) -> u8 {
        let count = self.word.leading_ones().min(40);
        self.skip(count + 1);
        count as u8
    }

    /// Whether everything was read and nothing more, except for what fills the last byte.
    pub fn finish(&self) -> bool {
        (self.next * 8 - self.left as usize).div_ceil(8) == self.data.len()
    }
}

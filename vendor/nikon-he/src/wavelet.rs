// Ported to Rust from src/decoders/nikonhe.cpp of LibRaw, snapshot 202611, and changed: see README.md.
// Copyright (C) 2024 Alexey Danilchenko
// Copyright (C) 2024-2026 Alex Tutubalin, LibRaw LLC
//
// Free software: you can redistribute it and/or modify it under the terms of one of two licenses as you choose,
// the GNU Lesser General Public License version 2.1 (LICENSE.LGPL) or the Common Development and Distribution
// License version 1.0 (LICENSE.CDDL).

//! The wavelet and the changes of color, one row at a time. They have to round exactly like this.
//!
//! Nothing can overflow: what is read is below 2^19, see `slice.rs`. The five steps along the rows make it at most
//! 8.5 times as large, the one down the columns 100 times, and the colors some times more.

/// One step along a row: makes `out.len()` values from half as many averages and half as many differences.
/// `averages` has the one more if it is odd. `out` has at least two.
pub fn widen(averages: &[i32], differences: &[i32], spare: &mut [i32], out: &mut [i32]) {
    let (pairs, evens) = (out.len() / 2, out.len().div_ceil(2));
    let (averages, differences, even) = (&averages[..evens], &differences[..pairs], &mut spare[..evens]);
    even[0] = averages[0] - ((differences[0] + 1) >> 1);
    for (((even, average), a), b) in even[1..].iter_mut().zip(&averages[1..]).zip(differences).zip(&differences[1..]) {
        *even = average - ((a + b + 2) >> 2);
    }
    if evens > pairs {
        even[pairs] = averages[pairs] - ((differences[pairs - 1] + 1) >> 1);
    }
    for (((out, a), b), difference) in out.chunks_exact_mut(2).zip(&*even).zip(&even[1..]).zip(differences) {
        out[0] = *a;
        out[1] = ((a + b) >> 1) + difference;
    }
    if evens > pairs {
        out[pairs * 2] = even[pairs];
    } else {
        out[pairs * 2 - 2] = even[pairs - 1];
        out[pairs * 2 - 1] = even[pairs - 1] + differences[pairs - 1];
    }
}

/// The step down the columns. Each pair of rows of averages and differences finishes the two rows before it.
pub struct Columns {
    /// The last even row that is known, and the differences below it.
    even: Vec<i32>,
    differences: Vec<i32>,
}

impl Columns {
    pub fn new(width: usize) -> Self {
        Self { even: vec![0; width], differences: vec![0; width] }
    }

    /// At the top of the photo.
    pub fn start(&mut self, averages: &[i32], differences: &[i32]) {
        for ((even, average), difference) in self.even.iter_mut().zip(averages).zip(differences) {
            *even = (4 * average - 2 * difference + 1) >> 2;
        }
        self.differences.copy_from_slice(differences);
    }

    /// Anywhere else. The two rows that [`Columns::next`] makes after this are wrong, those after them right.
    pub fn join(&mut self, differences: &[i32]) {
        self.differences.copy_from_slice(differences);
    }

    pub fn next(&mut self, averages: &[i32], differences: &[i32], out: [&mut [i32]; 2]) {
        let [upper, lower] = out;
        let known = self.even.iter_mut().zip(&mut self.differences);
        let read = averages.iter().zip(differences);
        for (((even, above), (average, below)), (upper, lower)) in known.zip(read).zip(upper.iter_mut().zip(lower)) {
            let next = (4 * average - *above - below + 1) >> 2;
            *upper = *even;
            *lower = (*even + 2 * *above + next) >> 1;
            (*even, *above) = (next, *below);
        }
    }

    /// The last two rows of the photo.
    pub fn end(&self, out: [&mut [i32]; 2]) {
        let [upper, lower] = out;
        upper.copy_from_slice(&self.even);
        for ((lower, even), difference) in lower.iter_mut().zip(&self.even).zip(&self.differences) {
            *lower = even + difference;
        }
    }
}

/// Calls `each` with every column and those left and right of it, which are itself at the edges.
#[inline(always)]
fn columns(width: usize, mut each: impl FnMut(usize, usize, usize)) {
    each(0, 0, 1);
    for x in 1..width - 1 {
        each(x, x - 1, x + 1);
    }
    each(width - 1, width - 2, width - 1);
}

/// The brightness of the greens, without what they differ by. `above` is the row above, or the same at the top.
pub fn even_green(green: &[i32], differ: &[i32], differ_above: &[i32], out: &mut [i32]) {
    let width = out.len();
    let (green, differ, above) = (&green[..width], &differ[..width], &differ_above[..width]);
    columns(width, |x, _, right| {
        out[x] = green[x] - ((above[x] + above[right] + differ[x] + differ[right]) >> 3);
    });
}

/// The greens next to red.
pub fn first_green(even: &[i32], red: &[i32], blue: &[i32], blue_above: &[i32], out: &mut [i32]) {
    let width = out.len();
    let (even, red, blue, above) = (&even[..width], &red[..width], &blue[..width], &blue_above[..width]);
    columns(width, |x, _, right| {
        out[x] = even[x] - ((blue[x] + above[x] + red[x] + red[right]) >> 3);
    });
}

/// The greens next to blue. The second of each pair is the row below, or the same at the bottom.
pub fn second_green(even: [&[i32]; 2], differ: &[i32], red: [&[i32]; 2], blue: &[i32], out: &mut [i32]) {
    let width = out.len();
    let ([even, even_below], [red, red_below]) = (even.map(|row| &row[..width]), red.map(|row| &row[..width]));
    let (differ, blue) = (&differ[..width], &blue[..width]);
    columns(width, |x, left, _| {
        out[x] = ((even_below[x] + even[x] + even_below[left] + even[left]) >> 2) + differ[x]
            - ((blue[left] + blue[x] + red[x] + red_below[x]) >> 3);
    });
}

/// Two rows of the sensor. `first` are the greens next to red in this row and the one below, `second` those next to
/// blue in this row and the one above.
pub fn mosaic(
    first: [&[i32]; 2],
    second: [&[i32]; 2],
    red: &[i32],
    blue: &[i32],
    middle: i32,
    levels: &[u16],
    out: &mut [u16],
) {
    let width = red.len();
    let ([first, first_below], [second, second_above]) = (first.map(|row| &row[..width]), second.map(|row| &row[..width]));
    let blue = &blue[..width];
    let (upper, lower) = out.split_at_mut(width * 2);
    let (upper, lower) = (upper.as_chunks_mut::<2>().0, lower.as_chunks_mut::<2>().0);
    let (upper, lower) = (&mut upper[..width], &mut lower[..width]);
    let last = levels.len() as i32 - 1;
    let level = |value: i32| levels[(value + middle).clamp(0, last) as usize];
    columns(width, |x, left, right| {
        let red = ((second[x] + first[x] + first[left] + second_above[x]) >> 2) + red[x];
        let blue = ((second[x] + first[x] + second[right] + first_below[x]) >> 2) + blue[x];
        upper[x] = [level(red), level(first[x])];
        lower[x] = [level(second[x]), level(blue)];
    });
}

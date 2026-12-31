//! Compares with what LibRaw makes of the same files. `REFERENCE` has the width and the height as 32 bit numbers and
//! then all sensor values as 16 bit ones, without anything between the rows. All numbers are little-endian.
//!
//! Usage: cargo run --release --example compare -- FILE REFERENCE [FILE REFERENCE ...]

use std::time::Instant;

fn main() {
    let files: Vec<String> = std::env::args().skip(1).collect();
    let mut failed = false;
    for [file, reference] in files.as_chunks::<2>().0 {
        let bytes = std::fs::read(file).unwrap();
        let reference = std::fs::read(reference).unwrap();
        let (size, reference) = reference.split_at(8);
        let [width, height] = [0, 4].map(|at| u32::from_le_bytes(size[at..at + 4].try_into().unwrap()) as usize);
        let start = bytes.windows(4).position(nikon_he::is_high_efficiency).unwrap();
        // Only one result at a time is in memory, so that its peak can be watched.
        let mut best = f64::MAX;
        let mut decode = || {
            let begin = Instant::now();
            let values = nikon_he::decode(&bytes[start..], width, height);
            best = best.min(begin.elapsed().as_secs_f64() * 1000.0);
            values
        };
        (0..4).for_each(|_| drop(decode()));
        let values = decode();
        match values {
            Err(error) => {
                println!("{file}: {error}");
                failed = true;
            }
            Ok(values) => {
                let expected = reference.as_chunks::<2>().0.iter().map(|value| u16::from_le_bytes(*value));
                let wrong: Vec<usize> =
                    values.iter().zip(expected).enumerate().filter(|(_, (a, b))| **a != *b).map(|(i, _)| i).collect();
                let is_same = wrong.is_empty() && values.len() * 2 == reference.len();
                failed |= !is_same;
                println!("{file}: {width}x{height}, {} values differ, {best:.0} ms", wrong.len());
                if let Some(first) = wrong.first() {
                    println!("  the first at column {}, row {}", first % width, first / width);
                }
            }
        }
    }
    std::process::exit(failed.into());
}

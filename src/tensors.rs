//! Reads the numbers of a neural network from a `.safetensors` file, one list at a time.

use std::{
    collections::HashMap,
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
};

use anyhow::{Context, Result, ensure};
use half::{f16, slice::HalfFloatSliceExt};
use rayon::prelude::*;
use serde::Deserialize;

/// The list of contents of the files in use has a few hundred kB.
const LONGEST_LIST: u64 = 16 << 20;

pub struct Tensors {
    file: File,
    /// Where the numbers start.
    start: u64,
    places: HashMap<String, Place>,
}

#[derive(Deserialize)]
struct Place {
    dtype: String,
    data_offsets: [u64; 2],
}

impl Tensors {
    pub fn open(path: &Path) -> Result<Self> {
        let mut file =
            File::open(path).with_context(|| format!("Can't read {}", path.display()))?;
        let size = file.metadata()?.len();
        let mut bytes = [0; 8];
        file.read_exact(&mut bytes)?;
        let length = u64::from_le_bytes(bytes);
        ensure!(length <= LONGEST_LIST && 8 + length <= size, "The AI model is damaged");
        let mut list = vec![0; length as usize];
        file.read_exact(&mut list)?;
        let mut list: HashMap<String, serde_json::Value> = serde_json::from_slice(&list)?;
        list.remove("__metadata__");
        let start = 8 + length;
        let place = |(name, value)| -> Result<_> {
            let place: Place = serde_json::from_value(value)?;
            let [from, to] = place.data_offsets;
            ensure!(from <= to && to <= size - start, "The AI model is damaged");
            Ok((name, place))
        };
        let places = list.into_iter().map(place).collect::<Result<_>>()?;
        Ok(Self { file, start, places })
    }

    /// Half as many 16-bit numbers as they are in the file. `from` is the number to start with.
    pub fn read_raw(&mut self, name: &str, from: usize, to: &mut [u8]) -> Result<()> {
        let place = self.places.get(name);
        let place = place.with_context(|| format!("The AI model has no {name}"))?;
        ensure!(place.dtype == "F16", "The AI model has other numbers than expected");
        let [start, end] = place.data_offsets;
        let from = start + from as u64 * 2;
        ensure!(from + to.len() as u64 <= end, "{name} is smaller than expected");
        self.file.seek(SeekFrom::Start(self.start + from))?;
        Ok(self.file.read_exact(to)?)
    }

    /// Some of the numbers of a list.
    pub fn read_part(&mut self, name: &str, from: usize, count: usize) -> Result<Vec<f32>> {
        let mut raw = vec![f16::ZERO; count];
        self.read_raw(name, from, bytemuck::cast_slice_mut(&mut raw))?;
        let mut numbers = vec![0.0; count];
        raw.convert_to_f32_slice(&mut numbers);
        Ok(numbers)
    }

    /// All numbers of a list that has this many.
    pub fn read(&mut self, name: &str, count: usize) -> Result<Vec<f32>> {
        let bytes =
            self.places.get(name).map(|place| place.data_offsets[1] - place.data_offsets[0]);
        ensure!(bytes.is_none_or(|bytes| bytes == count as u64 * 2), "{name} has another size");
        self.read_part(name, 0, count)
    }
}

/// One fully connected layer, for the processor.
pub struct Linear {
    weight: Vec<f16>,
    bias: Vec<f32>,
    from: usize,
}

impl Linear {
    pub fn read(tensors: &mut Tensors, name: &str, from: usize, to: usize) -> Result<Self> {
        Self::read_named(tensors, &format!("{name}.weight"), &format!("{name}.bias"), from, to)
    }

    pub fn read_named(
        tensors: &mut Tensors,
        weight: &str,
        bias: &str,
        from: usize,
        to: usize,
    ) -> Result<Self> {
        let mut numbers = vec![f16::ZERO; from * to];
        tensors.read_raw(weight, 0, bytemuck::cast_slice_mut(&mut numbers))?;
        Ok(Self { weight: numbers, bias: tensors.read(bias, to)?, from })
    }

    pub fn weight(&self) -> &[f16] {
        &self.weight
    }

    pub fn bias(&self) -> &[f32] {
        &self.bias
    }

    /// `tokens` has `from` numbers for each token, and the result has `to`.
    pub fn apply(&self, tokens: &[f32]) -> Vec<f32> {
        let (from, to) = (self.from, self.bias.len());
        let count = tokens.len() / from;
        if count > to {
            let mut rows = vec![0.0; self.weight.len()];
            self.weight.convert_to_f32_slice(&mut rows);
            let mut results = vec![0.0; count * to];
            let tokens = tokens.par_chunks_exact(from).with_min_len(64);
            results.par_chunks_exact_mut(to).zip(tokens).for_each(|(results, token)| {
                for ((result, row), bias) in
                    results.iter_mut().zip(rows.chunks_exact(from)).zip(&self.bias)
                {
                    *result = bias + dot(row, token);
                }
            });
            return results;
        }
        // Large layers have few tokens: each row of weights is unpacked once, for all of them.
        const ROWS: usize = 32;
        let mut turned = vec![0.0; count * to];
        turned.par_chunks_mut(count * ROWS).enumerate().for_each(|(chunk, results)| {
            let mut row = vec![0.0; from];
            for (o, results) in results.chunks_mut(count).enumerate() {
                let o = chunk * ROWS + o;
                self.weight[o * from..][..from].convert_to_f32_slice(&mut row);
                for (result, token) in results.iter_mut().zip(tokens.chunks_exact(from)) {
                    *result = self.bias[o] + dot(&row, token);
                }
            }
        });
        let mut results = vec![0.0; count * to];
        results.par_chunks_mut(to).enumerate().for_each(|(token, result)| {
            for (o, result) in result.iter_mut().enumerate() {
                *result = turned[o * count + token];
            }
        });
        results
    }
}

pub fn dot(a: &[f32], b: &[f32]) -> f32 {
    let (a, a_rest) = a.as_chunks::<16>();
    let (b, b_rest) = b.as_chunks::<16>();
    let mut sums = [0.0; 16];
    for (a, b) in a.iter().zip(b) {
        for i in 0..16 {
            sums[i] += a[i] * b[i];
        }
    }
    let rest: f32 = a_rest.iter().zip(b_rest).map(|(a, b)| a * b).sum();
    sums.iter().sum::<f32>() + rest
}

/// Scales and offsets to normalize tokens with.
pub struct Norm {
    scale: Vec<f32>,
    offset: Vec<f32>,
}

impl Norm {
    pub fn read(tensors: &mut Tensors, name: &str, size: usize) -> Result<Self> {
        let mut read = |part| tensors.read(&format!("{name}.{part}"), size);
        Ok(Self { scale: read("weight")?, offset: read("bias")? })
    }

    pub fn apply(&self, tokens: &[f32]) -> Vec<f32> {
        let size = self.scale.len();
        let mut tokens = tokens.to_vec();
        for token in tokens.chunks_exact_mut(size) {
            let mean = token.iter().sum::<f32>() / size as f32;
            let spread = token.iter().map(|v| (v - mean) * (v - mean)).sum::<f32>() / size as f32;
            let scale = 1.0 / (spread + 1e-5).sqrt();
            for ((v, s), o) in token.iter_mut().zip(&self.scale).zip(&self.offset) {
                *v = (*v - mean) * scale * s + o;
            }
        }
        tokens
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A file with these lists.
    pub fn file(lists: &[(&str, &[f32])]) -> Vec<u8> {
        let (mut names, mut numbers) = (serde_json::Map::new(), Vec::new());
        for (name, values) in lists {
            let from = numbers.len();
            numbers.extend(values.iter().flat_map(|v| f16::from_f32(*v).to_le_bytes()));
            let place = serde_json::json!({
                "dtype": "F16", "shape": [values.len()], "data_offsets": [from, numbers.len()],
            });
            names.insert(name.to_string(), place);
        }
        let list = serde_json::to_vec(&names).unwrap();
        [&(list.len() as u64).to_le_bytes()[..], &list, &numbers].concat()
    }

    #[test]
    fn numbers_are_read_and_multiplied() {
        let path = std::env::temp_dir().join(format!("latent-{}.safetensors", std::process::id()));
        let bytes =
            file(&[("a.weight", &[1.0, 2.0, 3.0, -1.0, 0.5, 0.0]), ("a.bias", &[10.0, 20.0])]);
        std::fs::write(&path, &bytes).unwrap();
        let mut tensors = Tensors::open(&path).unwrap();
        let layer = Linear::read(&mut tensors, "a", 3, 2).unwrap();
        assert_eq!(layer.apply(&[1.0, 1.0, 1.0, 0.0, 2.0, 0.0]), [16.0, 19.5, 14.0, 21.0]);
        // Many tokens are done in another way.
        assert_eq!(layer.apply(&[1.0; 9]), [16.0, 19.5].repeat(3));
        assert_eq!(tensors.read_part("a.weight", 2, 2).unwrap(), [3.0, -1.0]);
        assert!(tensors.read("a.bias", 3).is_err());
        assert!(tensors.read("b", 1).is_err());

        // Cut short, or nonsense.
        std::fs::write(&path, &bytes[..bytes.len() - 1]).unwrap();
        assert!(Tensors::open(&path).is_err());
        std::fs::write(&path, [255; 100]).unwrap();
        assert!(Tensors::open(&path).is_err());
        std::fs::remove_file(path).unwrap();
    }
}

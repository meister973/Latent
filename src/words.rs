//! Turns words into the numbers SAM 3 understands: cuts them into pieces like CLIP does, and runs
//! its text network on the processor. That one is large but has little to do for a few words, so it
//! is read from the file layer by layer and never kept.

use std::{collections::HashMap, path::Path, sync::mpsc};

use anyhow::{Context, Result, anyhow, ensure};

use crate::tensors::{Linear, Norm, Tensors, dot};

/// Pieces per question, with the marks for start and end.
const LONGEST: usize = 32;
const START: usize = 49406;
const END: usize = 49407;
/// Pairs of pieces that belong together. The list has more, but CLIP uses only these.
const PAIRS: usize = 48894;

const CHANNELS: usize = 1024;
const HEADS: usize = 16;
const LAYERS: usize = 24;
/// Each one holds a layer of 29 MB.
const READERS: usize = 3;
const TEXT: &str = "detector.backbone.language_backbone.encoder";

/// Knows how words are cut into pieces.
pub struct Pieces {
    /// Which pair to join first. Their place is also the number of the piece they become.
    ranks: HashMap<(String, String), usize>,
}

impl Pieces {
    /// Reads CLIP's list of pairs.
    pub fn read(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("Can't read {}", path.display()))?;
        let pairs = text.lines().skip(1).take(PAIRS).enumerate();
        let pair = |(i, line): (usize, &str)| {
            let (a, b) = line.split_once(' ')?;
            Some(((a.to_owned(), b.to_owned()), i))
        };
        let ranks: HashMap<_, _> = pairs.filter_map(pair).collect();
        ensure!(ranks.len() == PAIRS, "The list of words is damaged");
        Ok(Self { ranks })
    }

    /// The numbers of the pieces of a text.
    fn cut(&self, text: &str) -> Vec<usize> {
        let mut numbers = vec![START];
        for word in split(&text.to_lowercase()) {
            let mut pieces: Vec<(String, usize)> = word.bytes().map(piece).collect();
            if let Some((last, number)) = pieces.last_mut() {
                last.push_str("</w>");
                *number += 256;
            }
            loop {
                let rank = |pair: &[(String, usize)]| {
                    self.ranks.get(&(pair[0].0.clone(), pair[1].0.clone()))
                };
                let ranks =
                    pieces.windows(2).enumerate().filter_map(|(i, pair)| Some((*rank(pair)?, i)));
                let Some((rank, i)) = ranks.min() else { break };
                let (second, _) = pieces.remove(i + 1);
                pieces[i].0 += &second;
                pieces[i].1 = 512 + rank;
            }
            numbers.extend(pieces.iter().map(|(_, number)| number));
        }
        numbers.truncate(LONGEST - 1);
        numbers.push(END);
        numbers
    }

    /// 256 numbers for each piece of the text.
    pub fn understand(&self, model: &Path, text: &str) -> Result<Vec<f32>> {
        let tensors = &mut Tensors::open(model)?;
        let numbers = self.cut(text);
        let mut tokens = tensors.read_part(
            &format!("{TEXT}.positional_embedding"),
            0,
            numbers.len() * CHANNELS,
        )?;
        for (token, number) in tokens.chunks_exact_mut(CHANNELS).zip(&numbers) {
            let meaning = tensors.read_part(
                &format!("{TEXT}.token_embedding.weight"),
                number * CHANNELS,
                CHANNELS,
            )?;
            token.iter_mut().zip(meaning).for_each(|(v, m)| *v += m);
        }
        let add = |tokens: &mut [f32], more: Vec<f32>| {
            tokens.iter_mut().zip(more).for_each(|(v, m)| *v += m)
        };
        std::thread::scope(|scope| -> Result<()> {
            // Reading takes longer than the rest, so a few layers are read at once.
            let read = |first: usize| {
                let (sender, receiver) = mpsc::sync_channel(0);
                scope.spawn(move || {
                    let mut tensors = Tensors::open(model);
                    for layer in (first..LAYERS).step_by(READERS) {
                        let read = match &mut tensors {
                            Ok(tensors) => Layer::read(tensors, layer),
                            Err(_) => Err(anyhow!("Can't read the AI model")),
                        };
                        if sender.send(read).is_err() {
                            return; // Nobody waits for it any more.
                        }
                    }
                });
                receiver
            };
            let readers: Vec<_> = (0..READERS).map(read).collect();
            for layer in 0..LAYERS {
                let layer =
                    readers[layer % READERS].recv().context("Reading the AI model stopped")??;
                let mixed = attend(&layer.split.apply(&layer.norms[0].apply(&tokens)));
                add(&mut tokens, layer.join.apply(&mixed));
                let mut wide = layer.widen.apply(&layer.norms[1].apply(&tokens));
                wide.iter_mut().for_each(|v| *v = gelu(*v));
                add(&mut tokens, layer.narrow.apply(&wide));
            }
            Ok(())
        })?;
        let tokens = Norm::read(tensors, &format!("{TEXT}.ln_final"), CHANNELS)?.apply(&tokens);
        let resize = "detector.backbone.language_backbone.resizer";
        Ok(Linear::read(tensors, resize, CHANNELS, 256)?.apply(&tokens))
    }
}

/// One of the layers of the text network.
struct Layer {
    norms: [Norm; 2],
    split: Linear,
    join: Linear,
    widen: Linear,
    narrow: Linear,
}

impl Layer {
    fn read(tensors: &mut Tensors, layer: usize) -> Result<Self> {
        let name = |part: &str| format!("{TEXT}.transformer.resblocks.{layer}.{part}");
        let (weight, bias) = (name("attn.in_proj_weight"), name("attn.in_proj_bias"));
        Ok(Self {
            norms: [
                Norm::read(tensors, &name("ln_1"), CHANNELS)?,
                Norm::read(tensors, &name("ln_2"), CHANNELS)?,
            ],
            split: Linear::read_named(tensors, &weight, &bias, CHANNELS, CHANNELS * 3)?,
            join: Linear::read(tensors, &name("attn.out_proj"), CHANNELS, CHANNELS)?,
            widen: Linear::read(tensors, &name("mlp.c_fc"), CHANNELS, CHANNELS * 4)?,
            narrow: Linear::read(tensors, &name("mlp.c_proj"), CHANNELS * 4, CHANNELS)?,
        })
    }
}

/// Every token looks at itself and those before it. `split` has the query, key and value of each.
fn attend(split: &[f32]) -> Vec<f32> {
    let size = CHANNELS / HEADS;
    let part = |token: usize, kind: usize, head: usize| {
        &split[token * CHANNELS * 3 + kind * CHANNELS + head * size..][..size]
    };
    let count = split.len() / (CHANNELS * 3);
    let mut mixed = vec![0.0; count * CHANNELS];
    for (i, result) in mixed.chunks_exact_mut(size).enumerate() {
        let (token, head) = (i / HEADS, i % HEADS);
        let fit = |key| dot(part(token, 0, head), part(key, 1, head)) / (size as f32).sqrt();
        let fits: Vec<f32> = (0..=token).map(fit).collect();
        let most = fits.iter().copied().fold(f32::MIN, f32::max);
        let shares: Vec<f32> = fits.iter().map(|fit| (fit - most).exp()).collect();
        let total: f32 = shares.iter().sum();
        for (key, share) in shares.iter().enumerate() {
            let value = part(key, 2, head);
            result.iter_mut().zip(value).for_each(|(r, v)| *r += v * share / total);
        }
    }
    mixed
}

fn gelu(x: f32) -> f32 {
    // The error function, Abramowitz and Stegun 7.1.26, like in sam.wgsl.
    let z = x.abs() * std::f32::consts::FRAC_1_SQRT_2;
    let t = 1.0 / (1.0 + 0.327_591_1 * z);
    let p = ((((1.061_405_4 * t - 1.453_152_1) * t + 1.421_413_8) * t - 0.284_496_72) * t
        + 0.254_829_6)
        * t;
    0.5 * x * (1.0 + x.signum() * (1.0 - p * (-z * z).exp()))
}

/// The letter that stands for a byte in the list of pairs, and its number: bytes that can be seen
/// come first and stand for themselves.
fn piece(byte: u8) -> (String, usize) {
    let is_seen = |b: u8| matches!(b, b'!'..=b'~' | 0xa1..=0xac | 0xae..);
    let before = (0..byte).filter(|b| is_seen(*b) == is_seen(byte)).count();
    if is_seen(byte) {
        return (char::from(byte).into(), before);
    }
    let seen = (0..=255).filter(|b| is_seen(*b)).count();
    (char::from_u32(256 + before as u32).unwrap_or(' ').into(), seen + before)
}

/// Runs of letters, single digits, runs of anything else, and English endings like 's.
fn split(text: &str) -> Vec<&str> {
    let mut words = Vec::new();
    let mut rest = text.trim_start();
    while let Some(first) = rest.chars().next() {
        let endings = ["'s", "'t", "'re", "'ve", "'m", "'ll", "'d"];
        let is_other = |c: char| !c.is_whitespace() && !c.is_alphabetic() && !c.is_numeric();
        let run = |belongs: &dyn Fn(char) -> bool| rest.find(|c| !belongs(c)).unwrap_or(rest.len());
        let length = if let Some(ending) = endings.iter().find(|e| rest.starts_with(**e)) {
            ending.len()
        } else if first.is_alphabetic() {
            run(&char::is_alphabetic)
        } else if first.is_numeric() {
            first.len_utf8()
        } else {
            run(&is_other)
        };
        let (word, after) = rest.split_at(length);
        words.push(word);
        rest = after.trim_start();
    }
    words
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_is_split_like_clip_does_it() {
        assert_eq!(
            split("a rabbit's 12 ears!? caf\u{e9}"),
            ["a", "rabbit", "'s", "1", "2", "ears", "!?", "caf\u{e9}"]
        );
        assert!(split("  ").is_empty());
        assert_eq!(piece(b'!').1, 0);
        assert_eq!(piece(b'a'), ("a".into(), 64));
        assert_eq!(piece(b' '), ("\u{120}".into(), 220));
        assert_eq!(piece(255).1, 187);
    }

    #[test]
    fn pairs_are_joined_in_order() {
        let pairs = [("a", "b</w>"), ("c", "a"), ("ca", "b</w>")];
        let ranks = pairs.iter().enumerate().map(|(i, (a, b))| ((a.to_string(), b.to_string()), i));
        let pieces = Pieces { ranks: ranks.collect() };
        // "a b" comes first, so "ca" never happens.
        assert_eq!(pieces.cut("CAB"), [START, piece(b'c').1, 512, END]);
        assert_eq!(pieces.cut(""), [START, END]);
        assert_eq!(pieces.cut(&"x ".repeat(99)).len(), LONGEST);
    }
}

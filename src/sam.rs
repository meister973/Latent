//! Finds things in a photo by their name, with Meta's SAM 3.1 on the graphics card.
//!
//! The network has three parts. A large one looks at the photo: its 890 MB are read from the file
//! while it runs, one of 32 blocks after the other, so that it needs little video memory. A second
//! one reads the words, see words.rs. A small one brings both together and stays loaded, because it
//! runs again for each question.
//!
//! The layout follows Meta's, as written down in ComfyUI (comfy/ldm/sam3), whose code is GPL-3.0. The
//! model itself is under Meta's SAM license. sam.wgsl has the steps.

use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::mpsc,
};

use anyhow::{Context, Result, ensure};
use eframe::wgpu;
use half::f16;
use image::{RgbImage, imageops::FilterType};
use rayon::prelude::*;

use crate::{
    gpu::Gpu,
    neural::{self, to_bytes},
    tensors::{Linear, Norm, Tensors},
    words::Pieces,
};

/// The photo is squeezed into a square of this many pixels, and cut into patches.
pub const EDGE: usize = 1008;
const PATCH: usize = 14;
/// Patches per row, and in all.
const GRID: usize = EDGE / PATCH;
const TOKENS: usize = GRID * GRID;
/// Masks have this many pixels per row.
pub const MASK: usize = GRID * 4;

/// The part that looks at the photo.
const WIDE: usize = 1024;
const WIDE_HEADS: usize = 16;
const HIDDEN: usize = 4736;
const BLOCKS: usize = 32;
/// Most blocks only look at a window of 24 x 24 patches at a time, but each 8th at everything.
const WINDOW: usize = 24;
const EVERYWHERE: usize = 8;
const TRUNK: &str = "detector.backbone.vision_backbone.trunk";

/// The part that brings photo and words together.
const SLIM: usize = 256;
const SLIM_HEADS: usize = 8;
const SLIM_HIDDEN: usize = 2048;
/// It makes this many guesses about where something could be. In front of them is a token for whether
/// the thing is there at all.
const GUESSES: usize = 200;
const QUERIES: usize = (GUESSES + 1).next_multiple_of(8);
/// Room for the pieces of a text and one more.
const PROMPT: usize = 40;

const TAU: f32 = std::f32::consts::TAU;

/// One thing in the photo.
pub struct Thing {
    pub score: f32,
    /// [`MASK`] x [`MASK`] numbers, above 0 where the thing is.
    pub mask: Vec<f32>,
}

/// The answer to one question.
pub struct Found {
    /// How sure it is that the photo has something like that, from 0 to 1.
    pub presence: f32,
    /// The best first.
    pub things: Vec<Thing>,
}

pub struct Sam {
    card: Card,
    model: PathBuf,
    tensors: Tensors,
    pieces: Pieces,
    scratch: Scratch,
    decoder: Decoder,
    seen: Option<Seen>,
}

/// What the network saw in a photo.
struct Seen {
    /// 288 and 144 pixels wide.
    details: [Part; 2],
    patches: Part,
    /// A summary of the photo that is added to the words.
    summary: Vec<f32>,
}

impl Sam {
    /// `model` is the file with SAM 3.1, `pairs` CLIP's list of pairs of letters.
    pub fn load(gpu: &Gpu, model: &Path, pairs: &Path) -> Result<Self> {
        let mut tensors = Tensors::open(model)?;
        let card = Card::new(&gpu.device, &gpu.queue);
        Ok(Self {
            scratch: Scratch::new(&card, SLIM, SLIM_HIDDEN),
            decoder: Decoder::read(&mut tensors)?,
            pieces: Pieces::read(pairs)?,
            card,
            model: model.to_owned(),
            tensors,
            seen: None,
        })
    }

    /// Look at a photo. All questions are about the last one.
    pub fn look(&mut self, photo: &RgbImage) -> Result<()> {
        self.seen = None;
        let seen = self.trunk(photo)?;
        let details = [self.level(0, &seen)?, self.level(1, &seen)?];
        let patches = self.level(2, &seen)?;
        let (card, mut steps) = (&mut self.card, Vec::new());
        let places = card.numbers(&places());
        let placed = card.blank(TOKENS * SLIM);
        let sum = [(2, &patches), (4, &places), (3, &placed)];
        card.step(&mut steps, "add", Sizes::default(), [TOKENS * SLIM / 4, 1], &sum);
        card.run(&steps)?;
        let summary = self.summary(&patches, &placed)?;
        self.seen = Some(Seen { details, patches, summary });
        Ok(())
    }

    /// The large network. Returns 1024 numbers for each patch, window by window.
    fn trunk(&mut self, photo: &RgbImage) -> Result<Part> {
        let (card, tensors) = (&mut self.card, &mut self.tensors);
        let scratch = &Scratch::new(card, WIDE, HIDDEN);
        let mut steps = Vec::new();

        let image = card.blank(TOKENS * WIDE);
        let pixels = card.numbers(&patches(photo));
        let kernel =
            tensors.read(&format!("{TRUNK}.patch_embed.proj.weight"), WIDE * 3 * PATCH * PATCH)?;
        let (kernel, bias) = (card.numbers(&kernel), card.numbers(&vec![0.0; WIDE]));
        let sizes = Sizes { input: 3 * PATCH * PATCH, output: WIDE, ..Default::default() };
        let bindings = [(0, &kernel), (1, &bias), (2, &pixels), (3, &scratch.mixed)];
        card.step(&mut steps, "linear", sizes, sizes.count(TOKENS), &bindings);
        // Learned on smaller photos of 24 x 24 patches, and repeated for each window.
        let places =
            tensors.read_part(&format!("{TRUNK}.pos_embed"), WIDE, WINDOW * WINDOW * WIDE)?;
        let places = card.numbers(&places);
        let bindings = [(2, &scratch.mixed), (4, &places), (3, &scratch.normal)];
        card.step(&mut steps, "add", Sizes::default(), [TOKENS * WIDE / 4, 1], &bindings);
        let norm = card.norm(tensors, &format!("{TRUNK}.ln_pre"), WIDE)?;
        card.normalize(&mut steps, &norm, WIDE, TOKENS, &scratch.normal, &image);
        card.run(&steps)?;

        // All blocks have the same layout, so they use the same place on the graphics card in turn.
        let shapes: [(&str, usize); 12] = [
            ("norm1.weight", WIDE),
            ("norm1.bias", WIDE),
            ("attn.qkv.weight", WIDE * WIDE * 3),
            ("attn.qkv.bias", WIDE * 3),
            ("attn.proj.weight", WIDE * WIDE),
            ("attn.proj.bias", WIDE),
            ("norm2.weight", WIDE),
            ("norm2.bias", WIDE),
            ("mlp.fc1.weight", WIDE * HIDDEN),
            ("mlp.fc1.bias", HIDDEN),
            ("mlp.fc2.weight", WIDE * HIDDEN),
            ("mlp.fc2.bias", WIDE),
        ];
        let mut starts = Vec::new();
        let mut size = 0;
        for (_, count) in shapes {
            starts.push(size);
            size += count.next_multiple_of(ALIGNED);
        }
        let weights = card.blank(size);
        let part = |i: usize| card.part(&weights, starts[i], shapes[i].1);
        let layer = |i: usize| Layer { kernel: part(i), bias: part(i + 1) };
        let split = |i: usize| Layer {
            kernel: card.part(&weights, starts[2] + i * WIDE * WIDE, WIDE * WIDE),
            bias: card.part(&weights, starts[3] + i * WIDE, WIDE),
        };
        let attention = [split(0), split(1), split(2), layer(4)];
        let (norms, layers) = ([layer(0), layer(6)], [layer(8), layer(10)]);
        let mut blocks = Vec::new();
        for (across, scale) in [(WINDOW, 1.0), (GRID, WINDOW as f32 / GRID as f32)] {
            let mut steps = Vec::new();
            let turns = card.floats(&turns(across, scale));
            card.normalize(&mut steps, &norms[0], WIDE, TOKENS, &image, &scratch.normal);
            let keys = across * across;
            let attend = Attend {
                from: [&scratch.normal; 3],
                queries: TOKENS,
                keys,
                real_keys: keys,
                span: if across == GRID { TOKENS } else { keys },
                channels: WIDE,
                heads: WIDE_HEADS,
                turns: Some(&turns),
                boxes: None,
            };
            card.attend(&mut steps, scratch, &attention, attend, &image);
            card.normalize(&mut steps, &norms[1], WIDE, TOKENS, &image, &scratch.normal);
            let sizes = [WIDE, HIDDEN];
            card.widen(
                &mut steps,
                scratch,
                &layers,
                sizes,
                Then::Gelu,
                TOKENS,
                &scratch.normal,
                &image,
            );
            blocks.push(steps);
        }

        let model = &self.model;
        std::thread::scope(|scope| -> Result<()> {
            // Reads ahead while the graphics card is busy.
            let (sender, receiver) = mpsc::sync_channel(1);
            let half = card.half;
            scope.spawn(move || {
                let read = |tensors: &mut Tensors, block: usize| -> Result<Vec<u8>> {
                    let mut raw = vec![0; size * 2];
                    for ((name, count), start) in shapes.iter().zip(&starts) {
                        let name = format!("{TRUNK}.blocks.{block}.{name}");
                        tensors.read_raw(&name, 0, &mut raw[start * 2..][..count * 2])?;
                    }
                    Ok(raw)
                };
                match Tensors::open(model) {
                    Ok(mut tensors) => {
                        for block in 0..BLOCKS {
                            if sender.send(read(&mut tensors, block)).is_err() {
                                return; // Nobody waits for it any more.
                            }
                        }
                    }
                    Err(e) => drop(sender.send(Err(e))),
                }
            });
            let mut running = VecDeque::new();
            for block in 0..BLOCKS {
                let raw = receiver.recv().context("Reading the AI model stopped")??;
                card.write_raw(&weights, &raw, half);
                let everywhere = block % EVERYWHERE == EVERYWHERE - 1;
                running.push_back(card.submit(&blocks[usize::from(everywhere)]));
                // Not too many at once: their weights wait in memory.
                if running.len() > 1 {
                    card.wait(running.pop_front())?;
                }
            }
            card.wait(running.pop_back())
        })?;
        Ok(image)
    }

    /// What the network saw, in one of three sizes: 288, 144 and 72 pixels wide.
    fn level(&mut self, level: usize, seen: &Part) -> Result<Part> {
        let (card, tensors) = (&mut self.card, &mut self.tensors);
        let mut steps = Vec::new();
        let name = |part: &str| format!("detector.backbone.vision_backbone.convs.{level}.{part}");
        // Each of these turns one pixel into 2 x 2. Those stay next to each other for now.
        let doublings: &[(&str, Then)] = match level {
            0 => &[("dconv_2x2_0", Then::Gelu), ("dconv_2x2_1", Then::Nothing)],
            1 => &[("dconv_2x2", Then::Nothing)],
            _ => &[],
        };
        let (mut image, mut tokens, mut channels) = (seen.clone(), TOKENS, WIDE);
        for (part, then) in doublings {
            let next = channels / 2;
            // Ordered by input, output, place in the 2 x 2.
            let kernel = tensors.read(&name(&format!("{part}.weight")), channels * next * 4)?;
            let mut rows = vec![0.0; kernel.len()];
            rows.par_chunks_mut(channels).enumerate().for_each(|(row, weights)| {
                let (corner, o) = (row / next, row % next);
                for (i, weight) in weights.iter_mut().enumerate() {
                    *weight = kernel[(i * next + o) * 4 + corner];
                }
            });
            let bias = tensors.read(&name(&format!("{part}.bias")), next)?.repeat(4);
            let layer = Layer { kernel: card.numbers(&rows), bias: card.numbers(&bias) };
            let larger = card.blank(tokens * 4 * next);
            card.linear(&mut steps, &layer, [channels, next * 4], *then, tokens, &image, &larger);
            (image, tokens, channels) = (larger, tokens * 4, next);
        }
        let layer = card.layer(tensors, &name("conv_1x1"), channels, SLIM)?;
        let slim = card.blank(tokens * SLIM);
        card.linear(&mut steps, &layer, [channels, SLIM], Then::Nothing, tokens, &image, &slim);

        // From now on in reading order.
        let side = GRID << doublings.len();
        let order: Vec<u32> = (0..side * side)
            .map(|i| {
                let (mut x, mut y, mut corners, mut size) = (i % side, i / side, 0, 1);
                while size < side / GRID {
                    corners += (y % 2 * 2 + x % 2) * size * size;
                    (x, y, size) = (x / 2, y / 2, size * 2);
                }
                (by_window(x, y) * size * size + corners) as u32
            })
            .collect();
        let order = card.bytes(bytemuck::cast_slice(&order));
        let arranged = card.blank(tokens * SLIM);
        let sizes = Sizes { input: SLIM, ..Default::default() };
        let bindings = [(2, &slim), (8, &order), (3, &arranged)];
        card.step(&mut steps, "arrange", sizes, [tokens * SLIM / 4, 1], &bindings);

        let kernel = card.kernel(tensors, &name("conv_3x3"))?;
        let result = card.blank(tokens * SLIM);
        card.convolve(&mut steps, &kernel, side, &arranged, &result);
        card.run(&steps)?;
        Ok(result)
    }

    /// One token that has looked at the whole photo.
    fn summary(&mut self, patches: &Part, placed: &Part) -> Result<Vec<f32>> {
        let (card, scratch, tensors) = (&mut self.card, &self.scratch, &mut self.tensors);
        let name = |part: &str| format!("detector.geometry_encoder.{part}");
        let start = tensors.read(&name("cls_embed.weight"), SLIM)?;
        let start = Linear::read(tensors, &name("final_proj"), SLIM, SLIM)?.apply(&start);
        let mut start = Norm::read(tensors, &name("norm"), SLIM)?.apply(&start);
        start.resize(8 * SLIM, 0.0);
        let token = card.numbers(&start);
        let mut steps = Vec::new();
        for layer in 0..3 {
            let name = |part: &str| name(&format!("encode.{layer}.{part}"));
            card.look_around(
                &mut steps,
                tensors,
                scratch,
                &name,
                &token,
                [&scratch.normal; 2],
                [8, 1],
            )?;
            card.look_at(
                &mut steps,
                tensors,
                scratch,
                &name,
                &token,
                8,
                [placed, patches],
                [TOKENS; 2],
            )?;
            card.think(&mut steps, tensors, scratch, &name, &token, 8)?;
        }
        card.run(&steps)?;
        let token = card.read(&token, SLIM)?;
        Ok(Norm::read(tensors, &name("encode_norm"), SLIM)?.apply(&token))
    }

    /// Everything in the photo that fits the text and is more likely than `least`.
    pub fn find(&mut self, text: &str, least: f32) -> Result<Found> {
        let mut prompt = self.pieces.understand(&self.model, text)?;
        let seen = self.seen.as_ref().context("There is no photo to look at")?;
        prompt.extend(&seen.summary);
        let words = prompt.len() / SLIM;
        ensure!(words <= PROMPT, "The text is too long");

        let (card, scratch, tensors) = (&mut self.card, &self.scratch, &mut self.tensors);
        let mut padded = prompt.clone();
        padded.resize(PROMPT * SLIM, 0.0);
        let padded = card.numbers(&padded);

        // The photo looks at the words.
        let mut steps = Vec::new();
        let image = card.blank(TOKENS * SLIM);
        let sizes = Sizes { input: SLIM, ..Default::default() };
        let places = card.numbers(&places());
        let nothing = card.numbers(&[0.0; 4]);
        let copy = [(2, &seen.patches), (4, &nothing), (3, &image)];
        card.step(&mut steps, "add", sizes, [TOKENS * SLIM / 4, 1], &copy);
        let placed = card.blank(TOKENS * SLIM);
        for layer in 0..6 {
            let name = |part: &str| format!("detector.transformer.encoder.layers.{layer}.{part}");
            // Its place in the photo counts for what looks and is looked at.
            let norm = card.norm(tensors, &name("norm1"), SLIM)?;
            card.normalize(&mut steps, &norm, SLIM, TOKENS, &image, &scratch.normal);
            let sum = [(2, &scratch.normal), (4, &places), (3, &placed)];
            card.step(&mut steps, "add", sizes, [TOKENS * SLIM / 4, 1], &sum);
            card.look_around(
                &mut steps,
                tensors,
                scratch,
                &name,
                &image,
                [&placed, &scratch.normal],
                [TOKENS; 2],
            )?;
            card.look_at(
                &mut steps,
                tensors,
                scratch,
                &name,
                &image,
                TOKENS,
                [&padded; 2],
                [PROMPT, words],
            )?;
            card.think(&mut steps, tensors, scratch, &name, &image, TOKENS)?;
        }
        let sum = [(2, &image), (4, &places), (3, &placed)];
        card.step(&mut steps, "add", sizes, [TOKENS * SLIM / 4, 1], &sum);
        card.run(&steps)?;

        let memory = Memory { image: &image, placed: &placed, prompt: &padded, words };
        let guesses = self.decoder.guess(card, tensors, scratch, memory)?;
        let scores = self.decoder.score(&guesses.tokens, &prompt);
        let mut best: Vec<(f32, usize)> =
            scores.into_iter().zip(0..).filter(|(s, _)| *s > least).collect();
        best.sort_by(|a, b| b.0.total_cmp(&a.0));
        let mut found = Found { presence: guesses.presence, things: Vec::new() };
        if best.is_empty() {
            return Ok(found);
        }

        // Draw them: from coarse to fine, with the details from the photo.
        let mut steps = Vec::new();
        let name = |part: &str| format!("detector.segmentation_head.{part}");
        let norm = card.norm(tensors, &name("cross_attn_norm"), SLIM)?;
        card.normalize(&mut steps, &norm, SLIM, TOKENS, &image, &scratch.normal);
        let attention = card.attention(tensors, &name("cross_attend_prompt"))?;
        let attend = Attend::slim([&scratch.normal, &padded, &padded], TOKENS, [PROMPT, words]);
        card.attend(&mut steps, scratch, &attention, attend, &image);
        let mut drawing = image.clone();
        for (i, details) in seen.details.iter().rev().enumerate() {
            let side = GRID << (i + 1);
            let sizes = Sizes { input: SLIM, output: SLIM, side, ..Default::default() };
            let count = side * side * SLIM;
            let (sum, larger, sums) =
                (card.blank(count), card.blank(count), card.bytes(&vec![0; (side + 1) * 64]));
            let bindings = [(2, details), (4, &drawing), (3, &sum)];
            card.step(&mut steps, "enlarge", sizes, [count / 4, 1], &bindings);
            let kernel = card.kernel(tensors, &name(&format!("pixel_decoder.conv_layers.{i}")))?;
            card.convolve(&mut steps, &kernel, side, &sum, &larger);
            let norm = card.norm(tensors, &name(&format!("pixel_decoder.norms.{i}")), SLIM)?;
            card.step(&mut steps, "sum_rows", sizes, [side * 8, 1], &[(2, &larger), (9, &sums)]);
            card.step(&mut steps, "sum_all", sizes, [8, 1], &[(9, &sums)]);
            let bindings =
                [(2, &larger), (9, &sums), (4, &norm.kernel), (1, &norm.bias), (3, &sum)];
            card.step(&mut steps, "normalize_groups", sizes, [count / 4, 1], &bindings);
            drawing = sum;
        }
        let tokens: Vec<f32> =
            best.iter().flat_map(|(_, i)| &guesses.tokens[i * SLIM..][..SLIM]).copied().collect();
        let (mut kernel, mut bias) = self.decoder.brushes(&tokens);
        let count = best.len().next_multiple_of(4);
        kernel.resize(count * SLIM, 0.0);
        bias.resize(count, 0.0);
        let layer = Layer { kernel: card.numbers(&kernel), bias: card.numbers(&bias) };
        let pixels = MASK * MASK;
        let masks = card.blank(pixels * count);
        card.linear(&mut steps, &layer, [SLIM, count], Then::Nothing, pixels, &drawing, &masks);
        card.run(&steps)?;
        let masks = card.read(&masks, pixels * count)?;
        found.things = best
            .iter()
            .enumerate()
            .map(|(i, (score, _))| {
                let mask = masks.iter().skip(i).step_by(count).copied().collect();
                Thing { score: *score, mask }
            })
            .collect();
        Ok(found)
    }
}

/// Makes the guesses. The graphics card does what looks at the photo, the processor the small rest.
struct Decoder {
    guesses: Vec<f32>,
    presence: Vec<f32>,
    boxes: Vec<f32>,
    norm: Norm,
    presence_norm: Norm,
    presence_head: Vec<Linear>,
    move_box: Vec<Linear>,
    place_box: Vec<Linear>,
    columns: Vec<Linear>,
    rows: Vec<Linear>,
    /// How well a guess fits the words.
    words: Vec<Linear>,
    words_norm: Norm,
    words_head: Linear,
    guess_head: Linear,
    /// What a guess looks like in the picture.
    brush: Vec<Linear>,
    pixels: Linear,
}

/// What the guesses are made from: the photo after it has seen the words, and the words.
struct Memory<'a> {
    image: &'a Part,
    placed: &'a Part,
    prompt: &'a Part,
    words: usize,
}

struct Guesses {
    tokens: Vec<f32>,
    presence: f32,
}

impl Decoder {
    fn read(tensors: &mut Tensors) -> Result<Self> {
        let name = |part: &str| format!("detector.transformer.decoder.{part}");
        let mut layers = |name: String, sizes: &[usize]| -> Result<Vec<Linear>> {
            let read = |(i, size): (usize, &[usize])| {
                Linear::read(tensors, &format!("{name}.layers.{i}"), size[0], size[1])
            };
            sizes.windows(2).enumerate().map(read).collect()
        };
        Ok(Self {
            presence_head: layers(name("presence_token_head"), &[SLIM, SLIM, SLIM, 1])?,
            move_box: layers(name("bbox_embed"), &[SLIM, SLIM, SLIM, 4])?,
            place_box: layers(name("ref_point_head"), &[SLIM * 2, SLIM, SLIM])?,
            columns: layers(name("boxRPB_embed_x"), &[2, SLIM, SLIM_HEADS])?,
            rows: layers(name("boxRPB_embed_y"), &[2, SLIM, SLIM_HEADS])?,
            words: layers(
                "detector.dot_prod_scoring.prompt_mlp".into(),
                &[SLIM, SLIM_HIDDEN, SLIM],
            )?,
            brush: layers(
                "detector.segmentation_head.mask_predictor.mask_embed".into(),
                &[SLIM, SLIM, SLIM, SLIM],
            )?,
            guesses: tensors.read(&name("query_embed.weight"), GUESSES * SLIM)?,
            presence: tensors.read(&name("presence_token.weight"), SLIM)?,
            boxes: tensors.read(&name("reference_points.weight"), GUESSES * 4)?,
            norm: Norm::read(tensors, &name("norm"), SLIM)?,
            presence_norm: Norm::read(tensors, &name("presence_token_out_norm"), SLIM)?,
            words_norm: Norm::read(tensors, "detector.dot_prod_scoring.prompt_mlp.out_norm", SLIM)?,
            words_head: Linear::read(tensors, "detector.dot_prod_scoring.prompt_proj", SLIM, SLIM)?,
            guess_head: Linear::read(tensors, "detector.dot_prod_scoring.hs_proj", SLIM, SLIM)?,
            pixels: Linear::read(
                tensors,
                "detector.segmentation_head.instance_seg_head",
                SLIM,
                SLIM,
            )?,
        })
    }

    fn guess(
        &self,
        card: &mut Card,
        tensors: &mut Tensors,
        scratch: &Scratch,
        memory: Memory,
    ) -> Result<Guesses> {
        let mut start = [&self.presence[..], &self.guesses].concat();
        start.resize(QUERIES * SLIM, 0.0);
        let tokens = card.numbers(&start);
        let (moved, places) = (card.blank(QUERIES * SLIM), card.blank(QUERIES * SLIM));
        let around = card.bytes(&vec![0; 2 * SLIM_HEADS * QUERIES * GRID * 4]);
        let sizes = Sizes { input: SLIM, ..Default::default() };
        let count = [QUERIES * SLIM / 4, 1];
        let mut boxes: Vec<f32> = self.boxes.iter().map(|v| sigmoid(*v)).collect();
        let mut answers = Vec::new();
        for layer in 0..6 {
            // Where the guesses are now.
            let mut at = vec![0.0; SLIM];
            at.extend(run(&self.place_box, waves(&boxes)));
            at.resize(QUERIES * SLIM, 0.0);
            card.write(&places, &at);
            card.write_bytes(&around, bytemuck::cast_slice(&self.distances(&boxes)));

            let name = |part: &str| format!("detector.transformer.decoder.layers.{layer}.{part}");
            let mut steps = Vec::new();
            // They look at each other, the words and the photo, and think about it. The sum of a
            // token and what it learned is normalized each time.
            let from = [(2, &tokens), (4, &places), (3, &moved)];
            card.step(&mut steps, "add", sizes, count, &from);
            let mut look =
                |steps: &mut Vec<Step>, part: &str, norm: &str, attend: Attend| -> Result<()> {
                    let attention = card.attention(tensors, &name(part))?;
                    card.attend(steps, scratch, &attention, attend, &tokens);
                    let norm = card.norm(tensors, &name(norm), SLIM)?;
                    card.normalize(steps, &norm, SLIM, QUERIES, &tokens, &scratch.normal);
                    let back = [(2, &scratch.normal), (4, &scratch.zero), (3, &tokens)];
                    card.step(steps, "add", sizes, count, &back);
                    card.step(steps, "add", sizes, count, &from);
                    Ok(())
                };
            let itself = Attend::slim([&moved, &moved, &tokens], QUERIES, [QUERIES, GUESSES + 1]);
            look(&mut steps, "self_attn", "norm2", itself)?;
            let prompt = Attend::slim(
                [&moved, memory.prompt, memory.prompt],
                QUERIES,
                [PROMPT, memory.words],
            );
            look(&mut steps, "ca_text", "catext_norm", prompt)?;
            let photo = Attend::slim([&moved, memory.placed, memory.image], QUERIES, [TOKENS; 2]);
            look(&mut steps, "cross_attn", "norm1", Attend { boxes: Some(&around), ..photo })?;
            let layers = [
                card.layer(tensors, &name("linear1"), SLIM, SLIM_HIDDEN)?,
                card.layer(tensors, &name("linear2"), SLIM_HIDDEN, SLIM)?,
            ];
            let sizes_wide = [SLIM, SLIM_HIDDEN];
            let source = tokens.clone();
            // The same tokens are read and changed, but not in the same step.
            card.widen(
                &mut steps,
                scratch,
                &layers,
                sizes_wide,
                Then::Relu,
                QUERIES,
                &source,
                &tokens,
            );
            let norm = card.norm(tensors, &name("norm3"), SLIM)?;
            card.normalize(&mut steps, &norm, SLIM, QUERIES, &tokens, &scratch.normal);
            let back = [(2, &scratch.normal), (4, &scratch.zero), (3, &tokens)];
            card.step(&mut steps, "add", sizes, count, &back);
            card.run(&steps)?;

            answers = card.read(&tokens, (GUESSES + 1) * SLIM)?;
            let moves = run(&self.move_box, self.norm.apply(&answers[SLIM..]));
            for (v, by) in boxes.iter_mut().zip(moves) {
                let before = (*v / (1.0 - *v + 1e-6) + 1e-6).ln();
                *v = sigmoid(before + by);
            }
        }
        let presence = run(&self.presence_head, self.presence_norm.apply(&answers[..SLIM]));
        Ok(Guesses { tokens: self.norm.apply(&answers[SLIM..]), presence: sigmoid(presence[0]) })
    }

    /// What each head thinks of the distance between the columns, then the rows, of the photo and
    /// the sides of each box.
    fn distances(&self, boxes: &[f32]) -> Vec<f32> {
        let axis = |layers: &[Linear], axis: usize| {
            let offset = |v: f32| (v * 8.0).signum() * ((v * 8.0).abs() + 1.0).log2() / 3.0;
            let offsets = boxes.chunks_exact(4).flat_map(|b| {
                let (middle, half) = (b[axis], b[axis + 2] / 2.0);
                (0..GRID).flat_map(move |i| {
                    let at = i as f32 / GRID as f32;
                    [offset(at - (middle - half)), offset(at - (middle + half))]
                })
            });
            let heads = run(layers, offsets.collect());
            // From guess, place, head to head, guess, place. The first query has no box.
            let mut ordered = vec![0.0; SLIM_HEADS * QUERIES * GRID];
            for (i, heads) in heads.chunks_exact(SLIM_HEADS).enumerate() {
                for (head, v) in heads.iter().enumerate() {
                    ordered[(head * QUERIES + 1) * GRID + i] = *v;
                }
            }
            ordered
        };
        [axis(&self.columns, 0), axis(&self.rows, 1)].concat()
    }

    /// How likely each guess is what the words mean, from 0 to 1.
    fn score(&self, guesses: &[f32], prompt: &[f32]) -> Vec<f32> {
        let mut words = run(&self.words, prompt.to_vec());
        words.iter_mut().zip(prompt).for_each(|(v, p)| *v += p);
        let words = self.words_norm.apply(&words);
        let count = (words.len() / SLIM) as f32;
        let mean: Vec<f32> =
            (0..SLIM).map(|i| words.iter().skip(i).step_by(SLIM).sum::<f32>() / count).collect();
        let mean = self.words_head.apply(&mean);
        let fit = |guess: &[f32]| crate::tensors::dot(guess, &mean) / (SLIM as f32).sqrt();
        self.guess_head.apply(guesses).chunks_exact(SLIM).map(|g| sigmoid(fit(g))).collect()
    }

    /// The weights that turn a pixel of the picture into how much it belongs to each guess. The last
    /// step of the picture is the same for all pixels, so it is done here, too.
    fn brushes(&self, guesses: &[f32]) -> (Vec<f32>, Vec<f32>) {
        let brushes = run(&self.brush, guesses.to_vec());
        let weight = |brush: &[f32], i: usize| -> f32 {
            let column = self.pixels.weight().iter().skip(i).step_by(SLIM);
            column.zip(brush).map(|(w, b)| w.to_f32() * b).sum()
        };
        let brushes = brushes.chunks_exact(SLIM);
        let bias = brushes.clone().map(|brush| crate::tensors::dot(brush, self.pixels.bias()));
        let kernel = brushes.flat_map(|brush| (0..SLIM).map(move |i| weight(brush, i)));
        (kernel.collect(), bias.collect())
    }
}

fn sigmoid(v: f32) -> f32 {
    1.0 / (1.0 + (-v).exp())
}

/// Layers with ReLU in between.
fn run(layers: &[Linear], mut tokens: Vec<f32>) -> Vec<f32> {
    for (i, layer) in layers.iter().enumerate() {
        if i > 0 {
            tokens.iter_mut().for_each(|v| *v = v.max(0.0));
        }
        tokens = layer.apply(&tokens);
    }
    tokens
}

/// 128 sines and cosines of a place between 0 and 1.
fn wave(at: f32) -> impl Iterator<Item = f32> {
    let half = SLIM / 2;
    (0..half).map(move |i| {
        let angle = at * TAU / 10000f32.powf((i / 2 * 2) as f32 / half as f32);
        if i % 2 == 0 { angle.sin() } else { angle.cos() }
    })
}

/// The same for all four numbers of each box, y first.
fn waves(boxes: &[f32]) -> Vec<f32> {
    boxes.chunks_exact(4).flat_map(|b| [b[1], b[0], b[2], b[3]]).flat_map(wave).collect()
}

/// Where each patch is, in reading order.
fn places() -> Vec<f32> {
    let at = |i: usize| (i + 1) as f32 / (GRID as f32 + 1e-6);
    (0..TOKENS).flat_map(|i| wave(at(i / GRID)).chain(wave(at(i % GRID)))).collect()
}

/// The large network orders patches by window, then by row and column in it.
fn by_window(x: usize, y: usize) -> usize {
    let window = y / WINDOW * (GRID / WINDOW) + x / WINDOW;
    (window * WINDOW + y % WINDOW) * WINDOW + x % WINDOW
}

/// The colors of each patch from -1 to 1: all red ones, then green and blue.
fn patches(photo: &RgbImage) -> Vec<f32> {
    let small = image::imageops::resize(photo, EDGE as u32, EDGE as u32, FilterType::Triangle);
    let mut colors = vec![0.0; EDGE * EDGE * 3];
    for (x, y, pixel) in small.enumerate_pixels() {
        let (x, y) = (x as usize, y as usize);
        let patch = by_window(x / PATCH, y / PATCH);
        for (c, v) in pixel.0.iter().enumerate() {
            let at = (c * PATCH + y % PATCH) * PATCH + x % PATCH;
            colors[patch * 3 * PATCH * PATCH + at] = f32::from(*v) / 127.5 - 1.0;
        }
    }
    colors
}

/// Cosine and sine of the angles for the 32 pairs of channels of a head: half of them turn with the
/// column of a patch, the others with its row. `across` patches are in a row.
fn turns(across: usize, scale: f32) -> Vec<f32> {
    let mut turns = vec![0.0; across * across * 64];
    for (i, turns) in turns.chunks_exact_mut(64).enumerate() {
        // Patches are ordered by window, whether or not only those are looked at.
        let (x, y) = if across == GRID {
            let (window, x, y) = (i / (WINDOW * WINDOW), i % WINDOW, i / WINDOW % WINDOW);
            let windows = GRID / WINDOW;
            (window % windows * WINDOW + x, window / windows * WINDOW + y)
        } else {
            (i % across, i / across)
        };
        for (pair, turn) in turns.chunks_exact_mut(2).enumerate() {
            let at = if pair < 16 { x } else { y };
            let angle = at as f32 * scale / 10000f32.powf((pair % 16) as f32 / 16.0);
            turn.copy_from_slice(&[angle.cos(), angle.sin()]);
        }
    }
    turns
}

/// A list of numbers on the graphics card, or a part of one.
#[derive(Clone)]
struct Part {
    buffer: wgpu::Buffer,
    /// In bytes.
    from: u64,
    size: u64,
}

/// Lists that share a buffer start at multiples of this many numbers.
const ALIGNED: usize = 128;

/// The weights and offsets of one layer, or the scales and offsets of a normalization.
#[derive(Clone)]
struct Layer {
    kernel: Part,
    bias: Part,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
enum Then {
    #[default]
    Nothing,
    Relu,
    Gelu,
}

/// The sizes a step is made for. Channels, not vec4s.
#[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
struct Sizes {
    input: usize,
    output: usize,
    then: Then,
    head: usize,
    side: usize,
}

impl Sizes {
    /// See `BLOCK` in sam.wgsl.
    fn block(self) -> usize {
        const CACHE: usize = 1 << 20;
        let fits = CACHE / self.input.max(1) / 4 / 64 * 64;
        fits.max(64).min(self.output / 4).max(1)
    }

    /// How often to call a linear step.
    fn count(self, tokens: usize) -> [usize; 2] {
        [tokens / 8 * self.block(), (self.output / 4).div_ceil(self.block())]
    }
}

struct Step {
    pipeline: wgpu::ComputePipeline,
    bindings: wgpu::BindGroup,
    groups: [u32; 2],
}

/// Who looks at what.
#[derive(Clone, Copy)]
struct Attend<'a> {
    /// What queries, keys and values are made from.
    from: [&'a Part; 3],
    queries: usize,
    keys: usize,
    real_keys: usize,
    span: usize,
    channels: usize,
    heads: usize,
    turns: Option<&'a Part>,
    boxes: Option<&'a Part>,
}

impl<'a> Attend<'a> {
    /// In the small network, where everything looks at everything. `keys` are with and without
    /// those that only fill up.
    fn slim(from: [&'a Part; 3], queries: usize, keys: [usize; 2]) -> Self {
        Self {
            from,
            queries,
            keys: keys[0],
            real_keys: keys[1],
            span: queries,
            channels: SLIM,
            heads: SLIM_HEADS,
            turns: None,
            boxes: None,
        }
    }
}

/// Space that all steps use in turn.
struct Scratch {
    normal: Part,
    queries: Part,
    keys: Part,
    values: Part,
    mixed: Part,
    scores: Part,
    hidden: Part,
    zero: Part,
}

/// How many scores there is room for: all for one head.
const SCORES: usize = TOKENS * TOKENS;

impl Scratch {
    fn new(card: &Card, channels: usize, hidden: usize) -> Self {
        let tokens = || card.blank(TOKENS * channels);
        Self {
            normal: tokens(),
            queries: tokens(),
            keys: tokens(),
            values: tokens(),
            mixed: tokens(),
            scores: card.blank(SCORES),
            hidden: card.blank(TOKENS * hidden),
            zero: card.numbers(&[0.0; 4]),
        }
    }
}

/// The graphics card, with all steps it has learned.
struct Card {
    device: wgpu::Device,
    queue: wgpu::Queue,
    half: bool,
    shader: wgpu::ShaderModule,
    pipelines: HashMap<(&'static str, Sizes), wgpu::ComputePipeline>,
    /// The weights of the small network.
    layers: HashMap<String, Layer>,
}

impl Card {
    fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
        let half = device.features().contains(wgpu::Features::SHADER_F16);
        Self {
            device: device.clone(),
            queue: queue.clone(),
            half,
            shader: neural::compile(device, half, include_str!("sam.wgsl")),
            pipelines: HashMap::new(),
            layers: HashMap::new(),
        }
    }

    fn number_bytes(&self) -> u64 {
        if self.half { 2 } else { 4 }
    }

    fn buffer(&self, size: u64, usage: wgpu::BufferUsages) -> Part {
        let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("sam"),
            size,
            usage: usage | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Part { buffer, from: 0, size }
    }

    fn blank(&self, count: usize) -> Part {
        use wgpu::BufferUsages as Use;
        self.buffer(count as u64 * self.number_bytes(), Use::STORAGE | Use::COPY_SRC)
    }

    fn part(&self, of: &Part, from: usize, count: usize) -> Part {
        let bytes = self.number_bytes();
        Part {
            buffer: of.buffer.clone(),
            from: of.from + from as u64 * bytes,
            size: count as u64 * bytes,
        }
    }

    fn write(&self, to: &Part, numbers: &[f32]) {
        self.write_bytes(to, &to_bytes(self.half, numbers.iter().copied()));
    }

    fn write_bytes(&self, to: &Part, bytes: &[u8]) {
        self.queue.write_buffer(&to.buffer, to.from, bytes);
    }

    /// 16-bit numbers as they are in the file.
    fn write_raw(&self, to: &Part, raw: &[u8], half: bool) {
        if half {
            return self.write_bytes(to, raw);
        }
        let numbers = raw.par_chunks_exact(2).map(|b| f16::from_le_bytes([b[0], b[1]]).to_f32());
        self.write_bytes(to, bytemuck::cast_slice(&numbers.collect::<Vec<_>>()));
    }

    fn numbers(&self, numbers: &[f32]) -> Part {
        let part = self.blank(numbers.len());
        self.write(&part, numbers);
        part
    }

    /// Always in 32 bits.
    fn floats(&self, numbers: &[f32]) -> Part {
        self.bytes(bytemuck::cast_slice(numbers))
    }

    fn bytes(&self, bytes: &[u8]) -> Part {
        let part = self.buffer(bytes.len() as u64, wgpu::BufferUsages::STORAGE);
        self.write_bytes(&part, bytes);
        part
    }

    fn keep(&mut self, name: &str, make: impl FnOnce(&Self) -> Result<Layer>) -> Result<Layer> {
        if let Some(layer) = self.layers.get(name) {
            return Ok(layer.clone());
        }
        let layer = make(self)?;
        self.layers.insert(name.to_owned(), layer.clone());
        Ok(layer)
    }

    fn layer(
        &mut self,
        tensors: &mut Tensors,
        name: &str,
        from: usize,
        to: usize,
    ) -> Result<Layer> {
        self.keep(name, |card| {
            let kernel = card.numbers(&tensors.read(&format!("{name}.weight"), from * to)?);
            Ok(Layer { kernel, bias: card.numbers(&tensors.read(&format!("{name}.bias"), to)?) })
        })
    }

    fn norm(&mut self, tensors: &mut Tensors, name: &str, channels: usize) -> Result<Layer> {
        self.layer(tensors, name, 1, channels)
    }

    /// A 3x3 convolution, from output, input, tap to output, tap, input.
    fn kernel(&mut self, tensors: &mut Tensors, name: &str) -> Result<Layer> {
        self.keep(name, |card| {
            let weights = tensors.read(&format!("{name}.weight"), SLIM * SLIM * 9)?;
            let order = weights.chunks_exact(SLIM * 9).flat_map(|output| {
                (0..9).flat_map(move |tap| output.iter().skip(tap).step_by(9).copied())
            });
            let kernel = card.numbers(&order.collect::<Vec<_>>());
            Ok(Layer { kernel, bias: card.numbers(&tensors.read(&format!("{name}.bias"), SLIM)?) })
        })
    }

    /// What makes queries, keys and values, and what comes after them.
    fn attention(&mut self, tensors: &mut Tensors, name: &str) -> Result<[Layer; 4]> {
        let all = self.keep(&format!("{name}.in_proj"), |card| {
            let kernel = tensors.read(&format!("{name}.in_proj_weight"), SLIM * SLIM * 3)?;
            let bias = tensors.read(&format!("{name}.in_proj_bias"), SLIM * 3)?;
            Ok(Layer { kernel: card.numbers(&kernel), bias: card.numbers(&bias) })
        })?;
        let part = |i: usize| Layer {
            kernel: self.part(&all.kernel, i * SLIM * SLIM, SLIM * SLIM),
            bias: self.part(&all.bias, i * SLIM, SLIM),
        };
        let parts = [part(0), part(1), part(2)];
        let [q, k, v] = parts;
        Ok([q, k, v, self.layer(tensors, &format!("{name}.out_proj"), SLIM, SLIM)?])
    }

    /// Append a step that calls `entry` for each number below `count`.
    fn step(
        &mut self,
        steps: &mut Vec<Step>,
        entry: &'static str,
        sizes: Sizes,
        count: [usize; 2],
        bindings: &[(u32, &Part)],
    ) {
        let pipeline = self.pipelines.entry((entry, sizes)).or_insert_with(|| {
            let vec4s = |channels: usize| (channels / 4).max(1) as f64;
            let constants = [
                ("IN", vec4s(sizes.input)),
                ("OUT", vec4s(sizes.output)),
                ("THEN", f64::from(sizes.then as u8)),
                ("HEAD", vec4s(sizes.head)),
                ("SIDE", sizes.side.max(1) as f64),
                ("BLOCK", sizes.block() as f64),
            ];
            self.device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(entry),
                layout: None,
                module: &self.shader,
                entry_point: Some(entry),
                compilation_options: wgpu::PipelineCompilationOptions {
                    constants: &constants,
                    zero_initialize_workgroup_memory: false,
                },
                cache: None,
            })
        });
        let entries = bindings.iter().map(|(binding, part)| wgpu::BindGroupEntry {
            binding: *binding,
            resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                buffer: &part.buffer,
                offset: part.from,
                size: wgpu::BufferSize::new(part.size),
            }),
        });
        let group_size = match entry {
            "sum_all" => 8,
            "add" | "arrange" | "enlarge" | "normalize_groups" => 256,
            _ => 64,
        };
        steps.push(Step {
            pipeline: pipeline.clone(),
            bindings: self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some(entry),
                layout: &pipeline.get_bind_group_layout(0),
                entries: &entries.collect::<Vec<_>>(),
            }),
            groups: [count[0].div_ceil(group_size) as u32, count[1] as u32],
        });
    }

    fn normalize(
        &mut self,
        steps: &mut Vec<Step>,
        norm: &Layer,
        channels: usize,
        tokens: usize,
        from: &Part,
        to: &Part,
    ) {
        let sizes = Sizes { input: channels, ..Default::default() };
        let bindings = [(4, &norm.kernel), (1, &norm.bias), (2, from), (3, to)];
        self.step(steps, "normalize_token", sizes, [tokens, 1], &bindings);
    }

    #[allow(clippy::too_many_arguments)]
    fn linear(
        &mut self,
        steps: &mut Vec<Step>,
        layer: &Layer,
        [input, output]: [usize; 2],
        then: Then,
        tokens: usize,
        from: &Part,
        to: &Part,
    ) {
        let sizes = Sizes { input, output, then, ..Default::default() };
        let bindings = [(0, &layer.kernel), (1, &layer.bias), (2, from), (3, to)];
        self.step(steps, "linear", sizes, sizes.count(tokens), &bindings);
    }

    fn convolve(
        &mut self,
        steps: &mut Vec<Step>,
        layer: &Layer,
        side: usize,
        from: &Part,
        to: &Part,
    ) {
        let sizes = Sizes { input: SLIM, output: SLIM, side, ..Default::default() };
        let bindings = [(0, &layer.kernel), (1, &layer.bias), (2, from), (3, to)];
        self.step(steps, "convolve", sizes, [side * side / 8 * SLIM / 4, 1], &bindings);
    }

    /// Two layers with more channels in between, added to `to`.
    #[allow(clippy::too_many_arguments)]
    fn widen(
        &mut self,
        steps: &mut Vec<Step>,
        scratch: &Scratch,
        layers: &[Layer; 2],
        [slim, wide]: [usize; 2],
        then: Then,
        tokens: usize,
        from: &Part,
        to: &Part,
    ) {
        self.linear(steps, &layers[0], [slim, wide], then, tokens, from, &scratch.hidden);
        let sizes = Sizes { input: wide, output: slim, ..Default::default() };
        let bindings =
            [(0, &layers[1].kernel), (1, &layers[1].bias), (2, &scratch.hidden), (3, to)];
        self.step(steps, "linear_add", sizes, sizes.count(tokens), &bindings);
    }

    /// Adds what the queries see to `to`.
    fn attend(
        &mut self,
        steps: &mut Vec<Step>,
        scratch: &Scratch,
        layers: &[Layer; 4],
        attend: Attend,
        to: &Part,
    ) {
        let Attend { queries, keys, channels, heads, .. } = attend;
        // Windows are parts of the same tokens.
        let all_keys = if attend.span < queries { queries } else { keys };
        let parts = [&scratch.queries, &scratch.keys, &scratch.values];
        for (i, tokens) in [queries, all_keys, all_keys].into_iter().enumerate() {
            self.linear(
                steps,
                &layers[i],
                [channels; 2],
                Then::Nothing,
                tokens,
                attend.from[i],
                parts[i],
            );
        }
        let head = channels / heads;
        let sizes = Sizes { input: channels, head, ..Default::default() };
        if let Some(turns) = attend.turns {
            for (part, tokens) in [(parts[0], queries), (parts[1], all_keys)] {
                self.step(
                    steps,
                    "turn",
                    sizes,
                    [tokens * channels / 4, 1],
                    &[(3, part), (7, turns)],
                );
            }
        }
        // As many heads at once as there is room for.
        let at_once = (SCORES / (queries * keys)).min(heads);
        for first in (0..heads).step_by(at_once) {
            let count = at_once.min(heads - first);
            let numbers = [queries, keys, attend.real_keys, attend.span, first, heads, 0, 0]
                .map(|v| v as u32);
            let task = self.buffer(32, wgpu::BufferUsages::UNIFORM);
            self.write_bytes(&task, bytemuck::cast_slice(&numbers));
            let bindings = [(2, parts[0]), (4, parts[1]), (5, &scratch.scores), (6, &task)];
            self.step(steps, "compare", sizes, [queries / 8 * keys / 4, count], &bindings);
            let bindings = [(5, &scratch.scores), (6, &task)];
            match attend.boxes {
                Some(boxes) => {
                    let sizes = Sizes { side: GRID, ..sizes };
                    let bindings = [bindings[0], bindings[1], (7, boxes)];
                    self.step(steps, "softmax_boxes", sizes, [queries, count], &bindings);
                }
                None => self.step(steps, "softmax", sizes, [queries, count], &bindings),
            }
            let bindings = [(2, parts[2]), (5, &scratch.scores), (6, &task), (3, &scratch.mixed)];
            self.step(steps, "gather", sizes, [queries / 8 * head / 4, count], &bindings);
        }
        let sizes = Sizes { input: channels, output: channels, ..Default::default() };
        let bindings = [(0, &layers[3].kernel), (1, &layers[3].bias), (2, &scratch.mixed), (3, to)];
        self.step(steps, "linear_add", sizes, sizes.count(queries), &bindings);
    }

    /// First part of a layer of the small network: tokens look at each other. `from` is what they
    /// look with, and what they see. If that is the same, it is made from `tokens` here.
    #[allow(clippy::too_many_arguments)]
    fn look_around(
        &mut self,
        steps: &mut Vec<Step>,
        tensors: &mut Tensors,
        scratch: &Scratch,
        name: &dyn Fn(&str) -> String,
        tokens: &Part,
        from: [&Part; 2],
        [count, real]: [usize; 2],
    ) -> Result<()> {
        if from[0].buffer == from[1].buffer {
            let norm = self.norm(tensors, &name("norm1"), SLIM)?;
            self.normalize(steps, &norm, SLIM, count, tokens, &scratch.normal);
        }
        let attention = self.attention(tensors, &name("self_attn"))?;
        let attend = Attend::slim([from[0], from[0], from[1]], count, [count, real]);
        self.attend(steps, scratch, &attention, attend, tokens);
        Ok(())
    }

    /// Second part: they look at something else.
    #[allow(clippy::too_many_arguments)]
    fn look_at(
        &mut self,
        steps: &mut Vec<Step>,
        tensors: &mut Tensors,
        scratch: &Scratch,
        name: &dyn Fn(&str) -> String,
        tokens: &Part,
        count: usize,
        at: [&Part; 2],
        keys: [usize; 2],
    ) -> Result<()> {
        let norm = self.norm(tensors, &name("norm2"), SLIM)?;
        self.normalize(steps, &norm, SLIM, count, tokens, &scratch.normal);
        let attention = self.attention(tensors, &name("cross_attn_image"))?;
        let attend = Attend::slim([&scratch.normal, at[0], at[1]], count, keys);
        self.attend(steps, scratch, &attention, attend, tokens);
        Ok(())
    }

    /// Third part: each one by itself.
    fn think(
        &mut self,
        steps: &mut Vec<Step>,
        tensors: &mut Tensors,
        scratch: &Scratch,
        name: &dyn Fn(&str) -> String,
        tokens: &Part,
        count: usize,
    ) -> Result<()> {
        let norm = self.norm(tensors, &name("norm3"), SLIM)?;
        self.normalize(steps, &norm, SLIM, count, tokens, &scratch.normal);
        let layers = [
            self.layer(tensors, &name("linear1"), SLIM, SLIM_HIDDEN)?,
            self.layer(tensors, &name("linear2"), SLIM_HIDDEN, SLIM)?,
        ];
        self.widen(
            steps,
            scratch,
            &layers,
            [SLIM, SLIM_HIDDEN],
            Then::Relu,
            count,
            &scratch.normal,
            tokens,
        );
        Ok(())
    }

    fn submit(&self, steps: &[Step]) -> wgpu::SubmissionIndex {
        let mut encoder = self.device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_compute_pass(&Default::default());
            for step in steps {
                pass.set_pipeline(&step.pipeline);
                pass.set_bind_group(0, &step.bindings, &[]);
                pass.dispatch_workgroups(step.groups[0], step.groups[1], 1);
            }
        }
        self.queue.submit([encoder.finish()])
    }

    fn wait(&self, submission: Option<wgpu::SubmissionIndex>) -> Result<()> {
        self.device.poll(wgpu::PollType::Wait { submission_index: submission, timeout: None })?;
        Ok(())
    }

    /// In pieces, so that the window can draw in between.
    fn run(&self, steps: &[Step]) -> Result<()> {
        for steps in steps.chunks(40) {
            let submission = self.submit(steps);
            self.wait(Some(submission))?;
        }
        Ok(())
    }

    /// The first numbers of a list.
    fn read(&self, part: &Part, count: usize) -> Result<Vec<f32>> {
        let size = count as u64 * self.number_bytes();
        let copy = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("sam"),
            size,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder = self.device.create_command_encoder(&Default::default());
        encoder.copy_buffer_to_buffer(&part.buffer, part.from, &copy, 0, size);
        let submission = self.queue.submit([encoder.finish()]);
        let (sender, receiver) = mpsc::channel();
        copy.slice(..).map_async(wgpu::MapMode::Read, move |result| drop(sender.send(result)));
        self.wait(Some(submission))?;
        receiver.recv().context("The graphics card doesn't answer")??;
        let bytes = copy.slice(..).get_mapped_range()?;
        Ok(if self.half {
            bytes.chunks_exact(2).map(|b| f16::from_le_bytes([b[0], b[1]]).to_f32()).collect()
        } else {
            bytes.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect()
        })
    }
}

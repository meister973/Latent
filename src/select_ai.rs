//! Selects the subject, the sky or an object in a photo, with a neural network or without.
//!
//! The networks run on the processor, so no special graphics card is needed. The exception finds things
//! by their name, see sam.rs. They only find out what belongs to it, on a small copy;
//! [`select::refine`] brings the edges back from the large photo.

use std::sync::atomic::AtomicBool;

use anyhow::{Context, Result};
use image::{RgbImage, imageops::FilterType};
use rayon::prelude::*;
use rten::{ModelOptions, OpRegistry, ValueOrView, op_registry};
use rten_tensor::{NdTensor, Tensor, prelude::*};
use serde::{Deserialize, Serialize};

use crate::{
    gpu::Gpu,
    look::smoothstep,
    models::{self, Source},
    sam::{MASK, Sam, Thing},
    select::{self, Hint},
};

/// The longer side of the photo that [`answer`] wants.
pub const EDGE: u32 = 2048;
/// Selections smaller than this share of the photo are mistakes.
const LEAST: f32 = 0.0005;
/// EdgeTAM looks at photos of this size, and answers with masks of the other one.
const OBJECT_SIZE: usize = 1024;
pub const OBJECT_MASK: usize = 256;
/// Answers with a larger share of the photo are mistakes.
const WHOLE_PHOTO: f32 = 0.8;

/// What to use for selecting.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Method {
    /// Classic algorithms.
    Plain,
    #[default]
    Ai,
    /// A large model where there is one.
    Best,
}

impl Method {
    pub const ALL: [Self; 3] = [Self::Plain, Self::Ai, Self::Best];

    pub fn name(self) -> &'static str {
        match self {
            Self::Plain => "Without AI",
            Self::Ai => "AI",
            Self::Best => "AI, best quality",
        }
    }

    /// What was chosen last time.
    pub fn remembered() -> Self {
        let read = || serde_json::from_slice(&std::fs::read(path()?).ok()?).ok();
        if cfg!(test) { Self::default() } else { read().unwrap_or_default() }
    }

    /// It is no problem if that fails.
    pub fn remember(self) {
        if let (false, Some(path), Ok(text)) = (cfg!(test), path(), serde_json::to_vec(&self)) {
            let _ = path.parent().map(std::fs::create_dir_all);
            let _ = std::fs::write(path, text);
        }
    }
}

fn path() -> Option<std::path::PathBuf> {
    Some(models::folder().ok()?.join("select.json"))
}

#[derive(Clone, Debug)]
pub enum Question {
    Subject,
    Sky,
    Object(Hint),
    Named {
        text: String,
        /// Take what comes closest, even if the photo doesn't seem to have such a thing.
        insist: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Model {
    /// U²-Net, small version (https://github.com/xuebinqin/U-2-Net), Apache 2.0.
    Subject,
    /// BiRefNet for 512 x 512 pixels (https://github.com/ZhengPeng7/BiRefNet), MIT.
    SubjectBest,
    /// U²-Net trained on skies (https://huggingface.co/JianyuanWang/skyseg), MIT.
    Sky,
    /// EdgeTAM (https://github.com/facebookresearch/EdgeTAM), Apache 2.0.
    Object,
    /// SAM 3.1 (https://github.com/facebookresearch/sam3), with Meta's own SAM license.
    Named,
}

/// The second one is CLIP's list of pairs of letters (https://github.com/openai/CLIP), MIT.
const NAMED: [Source; 2] = [
    Source {
        url: "https://huggingface.co/Comfy-Org/sam3.1/resolve/7bb8374780a725b4353ed31f3a9395c9742b5621/checkpoints/sam3.1_multiplex_fp16.safetensors",
        packed: None,
        bytes: 1_745_546_848,
        sha256: "9ba99c92703c2e8b4f47de2d34a539bb8e18923049e238b780d70dbe6368eb03",
        name: "sam3.1_multiplex_fp16.safetensors",
    },
    Source {
        url: "https://raw.githubusercontent.com/openai/CLIP/3bee28119e6b28e75b82b811b87b56935314e6a5/clip/bpe_simple_vocab_16e6.txt.gz",
        // What the file ends and starts with isn't compressed.
        packed: Some((10, 1_356_899)),
        bytes: 3_194_984,
        sha256: "67603cfda2e032ad77b5f8808af37789d590db664b26df8705d2bf8b3c553fc8",
        name: "clip-pairs.txt",
    },
];
/// How sure the network has to be that the photo has such a thing. Of 47 names of things that were in
/// 17 photos, 43 got more than this, and of 50 others only two did.
const PRESENT: f32 = 0.2;
/// How well a thing has to fit the name.
const FITS: f32 = 0.5;
/// Holes that are smaller than this share of the selection are mistakes.
const SPECK: f32 = 0.005;

const SUBJECT: [Source; 1] = [Source {
    url: "https://huggingface.co/BritishWerewolf/U-2-Netp/resolve/7112208dbac3a3642496c8d54e2f0f9bb3dc1dc8/onnx/model.onnx",
    packed: None,
    bytes: 4_574_861,
    sha256: "309c8469258dda742793dce0ebea8e6dd393174f89934733ecc8b14c76f4ddd8",
    name: "u2netp.onnx",
}];
const SUBJECT_BEST: [Source; 1] = [Source {
    url: "https://huggingface.co/onnx-community/BiRefNet_512x512-ONNX/resolve/b0b30aff33d009f6bcd7dacdc3cdcf2f8f42175b/onnx/model_fp16.onnx",
    packed: None,
    bytes: 473_498_113,
    sha256: "1b254749feb1edf83667a4c9da710cc1962a1980b8d0b2f4432100278c9ac0af",
    name: "birefnet-512.onnx",
}];
const SKY: [Source; 1] = [Source {
    url: "https://huggingface.co/JianyuanWang/skyseg/resolve/3ba8c6df1d9ba9ff26f637c7ba9568ac11a9aa7f/skyseg.onnx",
    packed: None,
    bytes: 175_997_079,
    sha256: "ab9c34c64c3d821220a2886a4a06da4642ffa14d5b30e8d5339056a089aa1d39",
    name: "skyseg.onnx",
}];
/// The first one looks at the photo, the second one at clicks. Their numbers are in files of their
/// own, whose names must stay the same.
const OBJECT: [Source; 4] = [
    Source {
        url: "https://huggingface.co/onnx-community/EdgeTAM-ONNX/resolve/9c77c7bff7fd0f3079585fa17af7f730ddc531ed/onnx/vision_encoder_fp16.onnx",
        packed: None,
        bytes: 167_617,
        sha256: "d8f560849085892866a5c652a600cafbbd301e11c15ff0d89c81e15fe91264ac",
        name: "edgetam/vision_encoder_fp16.onnx",
    },
    Source {
        url: "https://huggingface.co/onnx-community/EdgeTAM-ONNX/resolve/9c77c7bff7fd0f3079585fa17af7f730ddc531ed/onnx/prompt_encoder_mask_decoder_fp16.onnx",
        packed: None,
        bytes: 229_799,
        sha256: "f6c0e539017b05ff12cd5be869f2a125d946dee10f6e79b64a7466dfceafafb9",
        name: "edgetam/prompt_encoder_mask_decoder_fp16.onnx",
    },
    Source {
        url: "https://huggingface.co/onnx-community/EdgeTAM-ONNX/resolve/9c77c7bff7fd0f3079585fa17af7f730ddc531ed/onnx/vision_encoder_fp16.onnx_data",
        packed: None,
        bytes: 9_739_536,
        sha256: "6a6741eb00b3049939675569818b207953cb13113a80ca9580c9c714d8646b38",
        name: "edgetam/vision_encoder_fp16.onnx_data",
    },
    Source {
        url: "https://huggingface.co/onnx-community/EdgeTAM-ONNX/resolve/9c77c7bff7fd0f3079585fa17af7f730ddc531ed/onnx/prompt_encoder_mask_decoder_fp16.onnx_data",
        packed: None,
        bytes: 10_454_016,
        sha256: "bda4d98aef24b7589313f9771c8d2d6380716a256bf5c926326eaf5054097d5b",
        name: "edgetam/prompt_encoder_mask_decoder_fp16.onnx_data",
    },
];

impl Model {
    /// None without AI.
    pub fn for_question(question: &Question, method: Method) -> Option<Self> {
        match (method, question) {
            (Method::Plain, _) => None,
            (Method::Best, Question::Subject) => Some(Self::SubjectBest),
            (Method::Ai, Question::Subject) => Some(Self::Subject),
            (_, Question::Sky) => Some(Self::Sky),
            (_, Question::Object(_)) => Some(Self::Object),
            (_, Question::Named { .. }) => Some(Self::Named),
        }
    }

    fn sources(self) -> &'static [Source] {
        match self {
            Self::Subject => &SUBJECT,
            Self::SubjectBest => &SUBJECT_BEST,
            Self::Sky => &SKY,
            Self::Object => &OBJECT,
            Self::Named => &NAMED,
        }
    }

    /// Use a file that the user has already for the largest part.
    pub fn take(self, from: &std::path::Path, progress: impl Fn(f32)) -> Result<()> {
        self.sources()[0].take(from, progress)
    }

    pub fn is_here(self) -> bool {
        self.sources().iter().all(Source::is_here)
    }

    pub fn download_bytes(self) -> u64 {
        self.sources().iter().map(Source::download_bytes).sum()
    }

    pub fn download(self, stop: &AtomicBool, progress: impl Fn(f32)) -> Result<()> {
        let all = self.download_bytes() as f32;
        let mut before = 0;
        for source in self.sources() {
            if !source.is_here() {
                let bytes = source.bytes as f32;
                source.download(stop, |done| progress((before as f32 + done * bytes) / all))?;
            }
            before += source.bytes;
        }
        Ok(())
    }

    pub(crate) fn load(self, file: usize) -> Result<rten::Model> {
        let path = self.sources()[file].path()?;
        ModelOptions::with_ops(operators())
            .load_file(path)
            .context("Can't load the AI model")
    }
}

/// Only what these models need, which keeps the program small.
fn operators() -> OpRegistry {
    op_registry!(
        Add, BatchNormalization, Cast, Ceil, Clip, Concat, ConstantOfShape, Conv, ConvTranspose,
        Cos, Div, Equal, Erf, Expand, Floor, Gather, GatherND, GlobalAveragePool, GreaterOrEqual,
        Identity, LayerNormalization, MatMul, MaxPool, Mod, Mul, Not, OneHot, Pad, Range,
        ReduceMean, Relu, Reshape, Resize, ScatterND, Shape, Sigmoid, Sin, Slice, Softmax, Sub, Sum,
        Tile, Transpose, Unsqueeze, Where
    )
}

/// By EdgeTAM, with the names that its second part has for them.
pub type ObjectSeen = Vec<(String, Tensor<f32>)>;

/// What the networks saw in a photo. With it, the next question is answered faster.
#[derive(Default)]
pub struct Seen {
    /// By EdgeTAM. Takes 17 MB.
    object: ObjectSeen,
    /// Takes about 230 MB of video memory.
    named: Option<Sam>,
}

/// The weights from 0 to 255 of what was asked for, as large as `photo`: the upright, whole photo
/// with a longer side of up to [`EDGE`]. None if there is no such thing. Only call this with a model
/// that is here.
pub fn answer(
    gpu: &Gpu,
    photo: &RgbImage,
    question: &Question,
    method: Method,
    seen: &mut Seen,
) -> Result<Option<Vec<u8>>> {
    let refine = |rough: Vec<u8>, size: usize| {
        let share = rough.iter().filter(|v| **v > 127).count() as f32 / rough.len() as f32;
        (share > LEAST).then(|| select::refine(photo, &rough, [size as u32; 2]))
    };
    let Some(model) = Model::for_question(question, method) else {
        return Ok(match question {
            Question::Sky => select::sky(photo),
            Question::Object(hint) => select::object(photo, hint),
            // Whatever differs from the edges of the photo.
            Question::Subject => {
                let area = Some([0.02, 0.02, 0.98, 0.98]);
                select::object(photo, &Hint { area, ..Default::default() })
            }
            Question::Named { .. } => None,
        });
    };
    match (model, question) {
        (Model::Object, Question::Object(hint)) => {
            Ok(refine(object(photo, hint, &mut seen.object)?, OBJECT_MASK))
        }
        (Model::Named, Question::Named { text, insist }) => {
            let rough = gpu.checked(|| named(gpu, photo, text, *insist, &mut seen.named));
            if rough.is_err() {
                seen.named = None;
            }
            Ok(rough?.and_then(|rough| refine(rough, MASK)))
        }
        _ => {
            let finder = Finder::new(model)?;
            Ok(refine(finder.rough(photo)?, finder.size))
        }
    }
}

/// A network that finds the subject or the sky. For many photos it only has to be loaded once.
pub struct Finder {
    model: Model,
    network: rten::Model,
    pub size: usize,
}

impl Finder {
    pub fn new(model: Model) -> Result<Self> {
        let size = if model == Model::SubjectBest { 512 } else { 320 };
        Ok(Self { model, network: model.load(0)?, size })
    }

    /// How sure the network is about each place, from 0 to 1.
    pub fn look(&self, photo: &RgbImage) -> Result<Vec<f32>> {
        let output = self.network.run_one(input(photo, self.size).into(), None)?;
        let output: Tensor<f32> = output.try_into().context("The AI model answered nonsense")?;
        Ok(output.to_vec())
    }

    fn rough(&self, photo: &RgbImage) -> Result<Vec<u8>> {
        // The small model leaves most things half selected.
        let clear = |v: f32| if self.model == Model::Subject { smoothstep(0.2, 0.7, v) } else { v };
        Ok(self.look(photo)?.iter().map(|v| (clear(*v).clamp(0.0, 1.0) * 255.0) as u8).collect())
    }
}

/// The photo squeezed into a square, in the colors all these models were trained with.
fn input(photo: &RgbImage, size: usize) -> NdTensor<f32, 4> {
    let small = image::imageops::resize(photo, size as u32, size as u32, FilterType::Triangle);
    let mut data = vec![0.0; size * size * 3];
    data.par_chunks_mut(size * size).enumerate().for_each(|(c, plane)| {
        let (mean, spread) = [(0.485, 0.229), (0.456, 0.224), (0.406, 0.225)][c];
        for (v, px) in plane.iter_mut().zip(small.pixels()) {
            *v = (f32::from(px.0[c]) / 255.0 - mean) / spread;
        }
    });
    NdTensor::from_data([1, 3, size, size], data)
}

/// Everything in the photo that has this name.
fn named(
    gpu: &Gpu,
    photo: &RgbImage,
    text: &str,
    insist: bool,
    seen: &mut Option<Sam>,
) -> Result<Option<Vec<u8>>> {
    if seen.is_none() {
        let mut sam = Sam::load(gpu, &NAMED[0].path()?, &NAMED[1].path()?)?;
        sam.look(photo)?;
        *seen = Some(sam);
    }
    let Some(sam) = seen else { unreachable!() };
    let found = sam.find(text, if insist { 0.0 } else { FITS })?;
    if found.presence < PRESENT && !insist {
        return Ok(None);
    }
    let fits = found.things.iter().filter(|thing| thing.score > FITS).count();
    let things = &found.things[..fits.max(1).min(found.things.len())];
    Ok((!things.is_empty()).then(|| together(things)))
}

/// One selection of all things, from 0 to 255.
fn together(things: &[Thing]) -> Vec<u8> {
    let most = |i| things.iter().map(|thing| thing.mask[i]).fold(f32::MIN, f32::max);
    let mut mask: Vec<f32> = (0..MASK * MASK).map(most).collect();
    fill_specks(&mut mask);
    mask.iter().map(|v| weight(*v)).collect()
}

/// Steeper than the models' own certainty, which leaves most things half selected.
pub(crate) fn weight(v: f32) -> u8 {
    (255.0 / (1.0 + (-3.0 * v).exp())) as u8
}

/// Select tiny holes, too. Selected is what is above 0.
fn fill_specks(mask: &mut [f32]) {
    let selected = mask.iter().filter(|v| **v > 0.0).count();
    let largest = (selected as f32 * SPECK) as usize;
    let mut done: Vec<bool> = mask.iter().map(|v| *v > 0.0).collect();
    for start in 0..mask.len() {
        if done[start] {
            continue;
        }
        done[start] = true;
        let (mut hole, mut next) = (vec![start], 0);
        while let Some(at) = hole.get(next).copied() {
            next += 1;
            let (x, y) = (at % MASK, at / MASK);
            let around = [
                (x > 0).then(|| at - 1),
                (x + 1 < MASK).then_some(at + 1),
                (y > 0).then(|| at - MASK),
                (y + 1 < MASK).then_some(at + MASK),
            ];
            for at in around.into_iter().flatten() {
                if !std::mem::replace(&mut done[at], true) {
                    hole.push(at);
                }
            }
        }
        if hole.len() <= largest {
            hole.iter().for_each(|at| mask[*at] = 1.0);
        }
    }
}

fn object(photo: &RgbImage, hint: &Hint, seen: &mut ObjectSeen) -> Result<Vec<u8>> {
    if seen.is_empty() {
        *seen = see_objects(&Model::Object.load(0)?, photo)?;
    }
    let masks = object_masks(&Model::Object.load(1)?, seen, hint)?;
    let masks: Vec<&[f32]> = masks.chunks_exact(OBJECT_MASK * OBJECT_MASK).collect();
    let mask = choose(&masks, hint).context("The AI model answered nonsense")?;
    Ok(mask.iter().map(|v| weight(*v)).collect())
}

/// The first part of EdgeTAM looks at a photo.
pub(crate) fn see_objects(model: &rten::Model, photo: &RgbImage) -> Result<ObjectSeen> {
    let photo = input(photo, OBJECT_SIZE);
    let pixels = model.node_id("pixel_values")?;
    let outputs = model.run(vec![(pixels, photo.into())], model.output_ids(), None)?;
    let name = |id| Some(model.node_info(id)?.name()?.to_owned());
    let named = model.output_ids().iter().zip(outputs).map(|(id, value)| {
        let value: Tensor<f32> = value.try_into().ok()?;
        Some((name(*id)?, value))
    });
    named.collect::<Option<_>>().context("The AI model answered nonsense")
}

/// The second part draws what the hint is about: several masks after each other, above 0 where it is.
pub(crate) fn object_masks(model: &rten::Model, seen: &ObjectSeen, hint: &Hint) -> Result<Vec<f32>> {
    // The corners of the box count as points, too.
    let area = hint.area.into_iter();
    let corners = area.flat_map(|[l, t, r, b]| [([l, t], 2), ([r, b], 3)]);
    let inside = hint.inside.iter().map(|at| (*at, 1));
    let outside = hint.outside.iter().map(|at| (*at, 0));
    let points: Vec<([f32; 2], i32)> = corners.chain(inside).chain(outside).collect();
    let count = points.len();
    let places: Vec<f32> = points.iter().flat_map(|(at, _)| at.map(|v| v * OBJECT_SIZE as f32)).collect();
    let labels: Vec<i32> = points.iter().map(|(_, label)| *label).collect();

    let mut inputs: Vec<(rten::NodeId, ValueOrView)> = vec![
        (model.node_id("input_points")?, Tensor::from_data(&[1, 1, count, 2], places).into()),
        (model.node_id("input_labels")?, Tensor::<i32>::from_data(&[1, 1, count], labels).into()),
        // Boxes are given as points.
        (model.node_id("input_boxes")?, Tensor::<f32>::zeros(&[1, 0, 4]).into()),
    ];
    for (name, value) in seen.iter() {
        inputs.push((model.node_id(name)?, value.view().into()));
    }
    let [masks] = model.run_n(inputs, [model.node_id("pred_masks")?], None)?;
    let masks: Tensor<f32> = masks.try_into().context("The AI model answered nonsense")?;
    Ok(masks.to_vec())
}

/// Which of the answers to take: the largest that agrees with the clicks. The model gives its best
/// marks to details, like the eye of an animal, but almost nobody means those.
fn choose<'a>(masks: &[&'a [f32]], hint: &Hint) -> Option<&'a [f32]> {
    let size = OBJECT_MASK as f32;
    let index = |at: &[f32; 2]| {
        let [x, y] = at.map(|v| (v * size).clamp(0.0, size - 1.0) as usize);
        y * OBJECT_MASK + x
    };
    let agrees = |mask: &[f32]| {
        hint.inside.iter().all(|at| mask[index(at)] > 0.0)
            && hint.outside.iter().all(|at| mask[index(at)] <= 0.0)
    };
    let share = |mask: &[f32]| {
        mask.iter().filter(|v| **v > 0.0).count() as f32 / (size * size)
    };
    let largest = |masks: &mut dyn Iterator<Item = &&'a [f32]>| {
        let fine = masks.map(|mask| (share(mask), *mask)).filter(|(share, _)| *share < WHOLE_PHOTO);
        fine.max_by(|a, b| a.0.total_cmp(&b.0)).map(|(_, mask)| mask)
    };
    largest(&mut masks.iter().filter(|mask| agrees(mask)))
        .or_else(|| largest(&mut masks.iter()))
        .or_else(|| masks.first().copied())
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIDTH: u32 = 600;
    const HEIGHT: u32 = 400;

    /// A red ball on a gray background, with some texture on both.
    fn ball() -> RgbImage {
        RgbImage::from_fn(WIDTH, HEIGHT, |x, y| {
            let light = ((x * 7 + y * 13) % 11) as u8;
            if is_ball(x, y) {
                image::Rgb([190 + light, 40 + light, 30 + light])
            } else {
                image::Rgb([120 + light, 125 + light, 122 + light])
            }
        })
    }

    fn is_ball(x: u32, y: u32) -> bool {
        (x as f32 - 350.0).hypot(y as f32 - 200.0) < 90.0
    }

    /// The share of the weights that say the right thing.
    fn right(weights: &[u8]) -> f32 {
        assert_eq!(weights.len(), (WIDTH * HEIGHT) as usize);
        let is_right = |(i, v): (usize, &u8)| {
            (*v > 127) == is_ball(i as u32 % WIDTH, i as u32 / WIDTH)
        };
        weights.iter().enumerate().filter(|v| is_right(*v)).count() as f32 / weights.len() as f32
    }

    fn hint() -> Hint {
        let area = Some([255.0 / 600.0, 105.0 / 400.0, 445.0 / 600.0, 295.0 / 400.0]);
        Hint { area, ..Default::default() }
    }

    #[test]
    fn every_question_has_an_answer_without_ai() {
        let Ok(gpu) = Gpu::headless() else { return };
        let (photo, seen) = (ball(), &mut Seen::default());
        for question in [Question::Subject, Question::Object(hint())] {
            assert_eq!(Model::for_question(&question, Method::Plain), None);
            let weights = answer(&gpu, &photo, &question, Method::Plain, seen).unwrap();
            assert!(right(&weights.unwrap()) > 0.97, "{question:?}");
        }
        assert!(answer(&gpu, &photo, &Question::Sky, Method::Plain, seen).is_ok());
    }

    #[test]
    fn the_models_find_things() {
        let Ok(gpu) = Gpu::headless() else { return };
        let (photo, mut seen) = (ball(), Seen::default());
        let named = |text: &str| Question::Named { text: text.into(), insist: false };
        for (question, method) in [
            (Question::Subject, Method::Ai),
            (Question::Object(hint()), Method::Ai),
            // The second time it remembers the photo.
            (Question::Object(Hint { inside: vec![[350.0 / 600.0, 0.5]], ..hint() }), Method::Ai),
            (named("red ball"), Method::Ai),
            (named("circle"), Method::Ai),
        ] {
            let model = Model::for_question(&question, method).unwrap();
            if !model.is_here() {
                eprintln!("skipped: no model for {question:?}");
                continue;
            }
            let weights = answer(&gpu, &photo, &question, method, &mut seen).unwrap();
            let right = right(&weights.unwrap());
            assert!(right > 0.97, "{question:?} {right}");
        }
    }

    #[test]
    fn things_that_are_not_there_are_only_found_when_asked_twice() {
        let Ok(gpu) = Gpu::headless() else { return };
        if !Model::Named.is_here() {
            eprintln!("skipped: no model for names");
            return;
        }
        let (photo, mut seen) = (ball(), Seen::default());
        let mut ask = |text: &str, insist| {
            let question = Question::Named { text: text.into(), insist };
            answer(&gpu, &photo, &question, Method::Ai, &mut seen).unwrap()
        };
        assert!(ask("bicycle", false).is_none());
        assert!(ask("bicycle", true).is_some());
        // Too long, or nothing at all.
        ask(&"a very long text ".repeat(50), false);
        ask("", false);
    }

    #[test]
    fn things_are_joined_and_specks_filled() {
        let square = |from: usize, to: usize| {
            let inside = move |i: usize| (from..to).contains(&(i % MASK)) && (from..to).contains(&(i / MASK));
            (0..MASK * MASK).map(inside)
        };
        let thing = |mask: Vec<f32>| Thing { score: 0.9, mask };
        let first = square(10, 60).zip(square(20, 22)).zip(square(30, 45));
        let first = first.map(|((all, speck), hole)| if all && !speck && !hole { 2.0 } else { -2.0 });
        let second = square(100, 110).map(|all| if all { 2.0 } else { -2.0 });
        let weights = together(&[thing(first.collect()), thing(second.collect())]);
        let at = |x: usize, y: usize| weights[y * MASK + x] > 127;
        assert!(at(11, 11) && at(105, 105) && at(21, 21));
        assert!(!at(35, 35) && !at(80, 80) && !at(0, 0));
    }

    #[test]
    fn the_largest_answer_that_agrees_is_taken() {
        // The upper rows are selected.
        let mask = |share: f32| -> Vec<f32> {
            let rows = (share * OBJECT_MASK as f32) as usize;
            let selected = |i| i / OBJECT_MASK < rows;
            (0..OBJECT_MASK * OBJECT_MASK).map(|i| if selected(i) { 1.0 } else { -1.0 }).collect()
        };
        let (part, thing, all) = (mask(0.1), mask(0.4), mask(0.95));
        let masks = [&part[..], &thing, &all];
        let click = Hint { inside: vec![[0.5, 0.05]], ..Default::default() };
        assert!(choose(&masks, &click).unwrap() == thing);
        let without = Hint { outside: vec![[0.5, 0.3]], ..click.clone() };
        assert!(choose(&masks, &without).unwrap() == part);
        assert!(choose(&[&all[..]], &click).unwrap() == all);
        assert!(choose(&[], &click).is_none());
    }

    #[test]
    #[ignore = "downloads the models"]
    fn models_can_be_downloaded() {
        for model in [Model::Subject, Model::Object, Model::Sky] {
            if !model.is_here() {
                model.download(&AtomicBool::new(false), |_| ()).unwrap();
            }
            assert!(model.is_here());
        }
    }
}

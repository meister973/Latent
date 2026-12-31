//! The AI denoiser for photos that are already demosaiced: a UtNet2, made of the same parts as the
//! network in neural.rs and computed by unet.wgsl.

use std::path::Path;

use anyhow::{Result, ensure};
use eframe::wgpu;

use crate::neural::{Builder, Network, Shape, TILE, Tensor, Weights};

/// Channels at the full size. They double with every halving of the size.
const CHANNELS: usize = 32;

/// How large the numbers in each step get compared to its input, as powers of two.
///
/// They grow up to 10^10, far beyond what 16 bits can hold. Dividing a step's weights and offsets
/// divides its outcome and changes nothing else, so every step gets divided by its power. Measured
/// on photos; it only has to be right within a few hundred times.
const DOWN: [[i32; 2]; 4] = [[0, 1], [3, 4], [6, 8], [9, 11]];
const BOTTOM: [i32; 2] = [12, 10];
const UP: [[i32; 3]; 4] = [[8, 11, 13], [12, 14, 16], [17, 20, 23], [23, 25, 27]];
/// The finished photo is the input times this, which is taken out too.
const OUTPUT: f32 = -3.18e9;

fn power(exponent: i32) -> f32 {
    2f32.powi(exponent)
}

/// The network takes and makes one vec4 per pixel: red, green and blue in linear Rec. 2020, already
/// white balanced. What it makes is about as bright as what it got.
pub fn load(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    model: &Path,
    half: bool,
) -> Result<Network> {
    let mut layers = Layers {
        weights: Weights::open(model)?,
        builder: Builder::new(device, queue, half, include_str!("unet.wgsl")),
    };
    let input = layers.builder.image(TILE, 4);
    let mut image = layers.image(TILE, 4);
    let shape = |width, from, to| Shape { width, from, to };
    layers.builder.step(
        "frame",
        shape(TILE, 4, 4),
        TILE * TILE,
        &[(2, &input), (3, &image)],
    );

    let (mut width, mut from, mut scale) = (TILE, 4, 1.0);
    let mut skipped = Vec::new();
    for (level, scales) in DOWN.into_iter().enumerate() {
        let channels = CHANNELS << level;
        let scales = scales.map(power);
        let (scratch, done) = (layers.image(width, channels), layers.image(width, channels));
        let name = format!("convs{}", level + 1);
        layers.pair(
            &name,
            [&image, &scratch, &done],
            None,
            shape(width, from, channels),
            scale,
            scales,
        )?;
        image = layers.image(width / 2, channels);
        layers.builder.step(
            "shrink",
            shape(width, channels, channels),
            width * width / 4 * channels / 4,
            &[(2, &done), (3, &image)],
        );
        skipped.push((scratch, done, scales[1]));
        (width, from, scale) = (width / 2, channels, scales[1]);
    }
    let channels = from * 2;
    let (scratch, done) = (layers.image(width, channels), layers.image(width, channels));
    let scales = BOTTOM.map(power);
    layers.pair(
        "bottom",
        [&image, &scratch, &done],
        None,
        shape(width, from, channels),
        scale,
        scales,
    )?;
    (image, from, scale) = (done, channels, scales[1]);

    for (level, scales) in UP.into_iter().enumerate() {
        let (scratch, skip, skip_scale) = skipped.pop().expect("as many ups as downs");
        let [grown_scale, first, second] = scales.map(power);
        let channels = from / 2;
        // Holds the image before and after the convolutions.
        let larger = layers.image(width * 2, channels);
        layers.grow(
            level + 1,
            &image,
            &larger,
            shape(width, from, channels),
            scale / grown_scale,
            grown_scale,
        )?;
        width *= 2;
        let name = format!("tconvs{}", level + 1);
        layers.pair(
            &name,
            [&larger, &scratch, &larger],
            Some((&skip, skip_scale)),
            shape(width, from, channels),
            grown_scale,
            [first, second],
        )?;
        (image, from, scale) = (larger, channels, second);
    }

    let output = layers.builder.image(TILE, 4);
    // Three colors, and a fourth channel that stays 0.
    let mut kernel = layers.weights.read("output_module.0.weight")?;
    let mut bias = layers.weights.read("output_module.0.bias")?;
    kernel.resize(4 * from, 0.0);
    bias.resize(4, 0.0);
    kernel.iter_mut().for_each(|v| *v *= scale / OUTPUT);
    bias.iter_mut().for_each(|v| *v /= OUTPUT);
    let last = shape(TILE, from, 4);
    let kernel = layers.builder.kernel(&kernel, last, 1)?;
    let bias = layers.builder.numbers(&bias);
    let bindings = [(0, &kernel), (1, &bias), (2, &image), (3, &output)];
    layers
        .builder
        .step("finish", last, TILE * TILE / 8, &bindings);
    layers.weights.all_used()?;
    Ok(layers.builder.finish(input, output))
}

struct Layers {
    weights: Weights,
    builder: Builder,
}

impl Layers {
    /// With space for the border.
    fn image(&self, width: usize, channels: usize) -> Tensor {
        self.builder.image(width + 2, channels)
    }

    /// Two 3x3 convolutions, from the first image to the second and then to the third. `skipped` is
    /// an image that gives the second half of the channels, and its scale.
    fn pair(
        &mut self,
        name: &str,
        [source, scratch, result]: [&Tensor; 3],
        skipped: Option<(&Tensor, f32)>,
        shape: Shape,
        scale: f32,
        scales: [f32; 2],
    ) -> Result<()> {
        let pixels = shape.width * shape.width / 8;
        let same = Shape {
            from: shape.to,
            ..shape
        };
        let halves = [scale, skipped.map_or(scale, |(_, scale)| scale)];
        let (kernel, bias) = self.convolution(&format!("{name}.0"), shape, halves, scales[0])?;
        let mut bindings = vec![(0, &kernel), (1, &bias), (2, source), (3, scratch)];
        let entry = match skipped {
            Some((skipped, _)) => {
                bindings.push((4, skipped));
                "convolve_joined"
            }
            None => "convolve",
        };
        self.builder
            .step(entry, shape, pixels * shape.to / 4, &bindings);
        let halves = [scales[0]; 2];
        let (kernel, bias) = self.convolution(&format!("{name}.2"), same, halves, scales[1])?;
        let bindings = [(0, &kernel), (1, &bias), (2, scratch), (3, result)];
        self.builder
            .step("convolve", same, pixels * shape.to / 4, &bindings);
        Ok(())
    }

    /// The numbers of a 3x3 convolution, for inputs that are divided by `from` (each half of the
    /// channels) and a result divided by `to`.
    fn convolution(
        &mut self,
        name: &str,
        shape: Shape,
        from: [f32; 2],
        to: f32,
    ) -> Result<(Tensor, Tensor)> {
        let mut weights = self.weights.read(&format!("{name}.weight"))?;
        if name == "convs1.0" {
            // Three colors, but pixels have room for four.
            let four = |rgb: &[f32]| rgb.iter().copied().chain([0.0; 9]).collect::<Vec<_>>();
            weights = weights.chunks(3 * 9).flat_map(four).collect();
        }
        for (i, weight) in weights.iter_mut().enumerate() {
            let input = i / 9 % shape.from;
            *weight *= from[input / shape.from.div_ceil(2)] / to;
        }
        let kernel = self.builder.kernel(&weights, shape, 9)?;
        Ok((kernel, self.bias(name, to)?))
    }

    fn bias(&mut self, name: &str, scale: f32) -> Result<Tensor> {
        let bias = self.weights.read(&format!("{name}.bias"))?;
        let bias: Vec<f32> = bias.iter().map(|v| v / scale).collect();
        Ok(self.builder.numbers(&bias))
    }

    /// Transposed 2x2 convolution. `factor` is what its weights are multiplied with.
    fn grow(
        &mut self,
        number: usize,
        source: &Tensor,
        result: &Tensor,
        shape: Shape,
        factor: f32,
        scale: f32,
    ) -> Result<()> {
        let Shape { width, from, to } = shape;
        let weights = self.weights.read(&format!("up{number}.weight"))?;
        ensure!(weights.len() == from * to * 4, "Unexpected kernel size");
        // From input, output, corner to corner, output, input.
        let all = (0..4 * to * from).map(|n| {
            let (corner, o, i) = (n / from / to, n / from % to, n % from);
            weights[(i * to + o) * 4 + corner] * factor
        });
        let each = Shape {
            to: to * 4,
            ..shape
        };
        let kernel = self.builder.kernel(&all.collect::<Vec<_>>(), each, 1)?;
        let bias = self.bias(&format!("up{number}"), scale)?;
        let bindings = [(0, &kernel), (1, &bias), (2, source), (3, result)];
        self.builder
            .step("grow", each, width * width / 8 * to, &bindings);
        Ok(())
    }
}

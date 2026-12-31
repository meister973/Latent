//! Runs the AI denoiser on the graphics card: a NAFNet that turns a noisy tile of sensor data into
//! clean colors. It reads the published ONNX file, but only takes the weights from it; the network
//! itself is laid out here and computed by nafnet.wgsl. unet.rs builds another network from the
//! same parts.

use std::{
    collections::HashMap,
    fs::File,
    io::{BufReader, Read, Seek, SeekFrom},
    path::Path,
};

use anyhow::{Context, Result, bail, ensure};
use eframe::wgpu;
use half::f16;

/// A tile is this many 2x2 sensor blocks wide and high.
pub const TILE: usize = 512;

/// Channels after the first step. They double with every halving of the size.
const CHANNELS: usize = 32;
/// Blocks at each size on the way down, at the smallest size, and at each size on the way up.
const ENCODERS: [usize; 4] = [2, 2, 4, 8];
const MIDDLE: usize = 12;
const DECODERS: [usize; 4] = [2; 4];

/// Graphics cards finish a tile in this many pieces, so that the window can draw in between.
const PIECES: usize = 4;

pub struct Network {
    device: wgpu::Device,
    queue: wgpu::Queue,
    half: bool,
    input: wgpu::Buffer,
    output: wgpu::Buffer,
    steps: Vec<Step>,
}

struct Step {
    pipeline: wgpu::ComputePipeline,
    bindings: wgpu::BindGroup,
    groups: u32,
}

/// What [`Network`] can use to go faster.
pub fn wanted_features() -> wgpu::Features {
    wgpu::Features::SHADER_F16
}

impl Network {
    pub fn load(device: &wgpu::Device, queue: &wgpu::Queue, model: &Path) -> Result<Self> {
        let mut weights = Weights::open(model)?;
        let half = device.features().contains(wgpu::Features::SHADER_F16);
        Builder::new(device, queue, half, include_str!("nafnet.wgsl")).network(&mut weights)
    }

    /// Compute one tile: red, green, green, blue for each 2x2 block, between 0 and 1.
    /// The result ends up in [`Network::output`].
    pub fn run(&self, tile: &[[f32; 4]]) -> Result<()> {
        ensure!(tile.len() == TILE * TILE, "Wrong tile size");
        let bytes = to_bytes(self.half, tile.as_flattened().iter().copied());
        self.queue.write_buffer(&self.input, 0, &bytes);
        for steps in self.steps.chunks(self.steps.len().div_ceil(PIECES)) {
            let mut encoder = self.device.create_command_encoder(&Default::default());
            {
                let mut pass = encoder.begin_compute_pass(&Default::default());
                for step in steps {
                    pass.set_pipeline(&step.pipeline);
                    pass.set_bind_group(0, &step.bindings, &[]);
                    pass.dispatch_workgroups(step.groups, 1, 1);
                }
            }
            let submitted = self.queue.submit([encoder.finish()]);
            self.device.poll(wgpu::PollType::Wait {
                submission_index: Some(submitted),
                timeout: None,
            })?;
        }
        Ok(())
    }

    /// The tile that was given to [`Network::run`].
    pub fn input(&self) -> &wgpu::Buffer {
        &self.input
    }

    /// Three vec4s per 2x2 block: its 4 red, 4 green and 4 blue values, in reading order.
    /// Their brightness is arbitrary and has to be matched to the input.
    pub fn output(&self) -> &wgpu::Buffer {
        &self.output
    }
}

/// Goes in front of shaders that use the network's numbers.
pub fn number_type(device: &wgpu::Device) -> &'static str {
    type_name(device.features().contains(wgpu::Features::SHADER_F16))
}

fn type_name(half: bool) -> &'static str {
    if half {
        "enable f16;\nalias F = f16;\n"
    } else {
        "alias F = f32;\n"
    }
}

/// Every loop in `steps` has to end: it counts up to a constant, or to a number that `steps` is given.
/// Lines with a `#` are repeated for 0 to 7.
pub(crate) fn compile(device: &wgpu::Device, half: bool, steps: &str) -> wgpu::ShaderModule {
    let mut source = type_name(half).to_owned();
    for line in steps.lines() {
        if line.contains('#') && !line.starts_with("//") {
            for pixel in 0..8 {
                let next = |by: usize| (pixel + by).to_string();
                let line = line.replace("#1", &next(1)).replace("#2", &next(2));
                source += &line.replace('#', &next(0));
                source.push('\n');
            }
        } else {
            source += line;
            source.push('\n');
        }
    }
    let descriptor = wgpu::ShaderModuleDescriptor {
        label: Some("network"),
        source: wgpu::ShaderSource::Wgsl(source.into()),
    };
    // SAFETY: every loop in there ends. Guarding against endless loops makes a network take one and
    // a half times as long.
    unsafe {
        let checks = wgpu::ShaderRuntimeChecks {
            force_loop_bounding: false,
            ..wgpu::ShaderRuntimeChecks::checked()
        };
        device.create_shader_module_trusted(descriptor, checks)
    }
}

pub(crate) fn to_bytes(half: bool, values: impl Iterator<Item = f32>) -> Vec<u8> {
    if half {
        values
            .flat_map(|v| f16::from_f32(v).to_le_bytes())
            .collect()
    } else {
        values.flat_map(f32::to_le_bytes).collect()
    }
}

/// An image or a list of numbers on the graphics card.
#[derive(Clone)]
pub(crate) struct Tensor(wgpu::Buffer);

pub(crate) struct Builder {
    device: wgpu::Device,
    queue: wgpu::Queue,
    half: bool,
    shader: wgpu::ShaderModule,
    pipelines: HashMap<(&'static str, Shape), wgpu::ComputePipeline>,
    steps: Vec<Step>,
}

/// Pixels per row of the source, and channels per pixel.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Shape {
    pub width: usize,
    pub from: usize,
    pub to: usize,
}

impl Builder {
    /// `half` is whether to compute in 16-bit numbers. Every loop in `steps` has to count up to a
    /// constant.
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue, half: bool, steps: &str) -> Self {
        Self {
            device: device.clone(),
            queue: queue.clone(),
            half,
            shader: compile(device, half, steps),
            pipelines: HashMap::new(),
            steps: Vec::new(),
        }
    }

    fn network(mut self, weights: &mut Weights) -> Result<Network> {
        let input = self.image(TILE, 4);
        let mut image = self.image(TILE, CHANNELS);
        self.convolution(
            weights,
            "convolve",
            "intro",
            &input,
            &image,
            Shape {
                width: TILE,
                from: 4,
                to: CHANNELS,
            },
        )?;

        // Scratch space for the blocks. The largest size needs the most; the others reuse it.
        let wide = self.image(TILE, CHANNELS * 2);
        let narrow = self.image(TILE, CHANNELS);
        let scratch = [wide, narrow];

        let (mut width, mut channels) = (TILE, CHANNELS);
        let mut skipped = Vec::new();
        for (level, blocks) in ENCODERS.into_iter().enumerate() {
            for i in 0..blocks {
                let name = format!("encoders.{level}.{i}");
                self.block(weights, &name, &image, &scratch, width, channels)?;
            }
            let smaller = self.image(width / 2, channels * 2);
            self.convolution(
                weights,
                "down",
                &format!("downs.{level}"),
                &image,
                &smaller,
                Shape {
                    width,
                    from: channels,
                    to: channels * 2,
                },
            )?;
            skipped.push(std::mem::replace(&mut image, smaller));
            (width, channels) = (width / 2, channels * 2);
        }
        for i in 0..MIDDLE {
            let name = format!("middle_blocks.{i}");
            self.block(weights, &name, &image, &scratch, width, channels)?;
        }
        for (level, blocks) in DECODERS.into_iter().enumerate() {
            let larger = skipped.pop().context("Unbalanced network")?;
            let shape = Shape {
                width,
                from: channels,
                to: channels * 2,
            };
            let kernel = weights.read(&format!("ups.{level}.0.weight"))?;
            let kernel = self.kernel(&by_corner(&kernel, shape), shape, 1)?;
            let groups = width * width / 8 * (shape.to / 4);
            self.step(
                "up",
                shape,
                groups,
                &[(0, &kernel), (2, &image), (3, &larger)],
            );
            image = larger;
            (width, channels) = (width * 2, channels / 2);
            for i in 0..blocks {
                let name = format!("decoders.{level}.{i}");
                self.block(weights, &name, &image, &scratch, width, channels)?;
            }
        }
        let output = self.image(TILE, 12);
        self.convolution(
            weights,
            "convolve",
            "ending",
            &image,
            &output,
            Shape {
                width,
                from: channels,
                to: 12,
            },
        )?;
        weights.all_used()?;
        Ok(self.finish(input, output))
    }

    pub fn finish(self, input: Tensor, output: Tensor) -> Network {
        self.queue.submit([]); // sends off the last weights
        Network {
            device: self.device,
            queue: self.queue,
            half: self.half,
            input: input.0,
            output: output.0,
            steps: self.steps,
        }
    }

    /// One NAFNet block. Changes `image` in place.
    fn block(
        &mut self,
        weights: &mut Weights,
        name: &str,
        image: &Tensor,
        [wide, narrow]: &[Tensor; 2],
        width: usize,
        channels: usize,
    ) -> Result<()> {
        let shape = |from, to| Shape { width, from, to };
        let (same, widen) = (shape(channels, channels), shape(channels, channels * 2));
        let pixels = width * width;
        let spread = |shape: Shape| pixels / 8 * (shape.to / 4);
        let read = |weights: &mut Weights, part: &str| weights.read(&format!("{name}.{part}"));

        let (scale, offset) = self.norm(weights)?;
        let normalize = [(4, &scale), (1, &offset), (2, image), (3, narrow)];
        self.step("normalize_pixel", same, pixels, &normalize);

        let kernel = self.kernel(&read(weights, "conv1.weight")?, widen, 1)?;
        let bias = self.numbers(&read(weights, "conv1.bias")?);
        let bindings = [(0, &kernel), (1, &bias), (2, narrow), (3, wide)];
        self.step("widen", widen, spread(widen), &bindings);

        let taps = self.taps(&read(weights, "conv2.weight")?);
        let bias = self.numbers(&read(weights, "conv2.bias")?);
        let gate = shape(channels * 2, channels);
        let bindings = [(0, &taps), (1, &bias), (2, wide), (3, narrow)];
        self.step("depthwise_gate", gate, pixels * channels / 4, &bindings);

        let sums = self.buffer(width * channels * 4);
        let bindings = [(2, narrow), (6, &sums)];
        self.step("sum_rows", same, width * channels / 4, &bindings);
        let kernel = self.kernel(&read(weights, "channel_attention.1.weight")?, same, 1)?;
        let bias = self.numbers(&read(weights, "channel_attention.1.bias")?);
        let attention = self.buffer(channels * self.number_bytes());
        let bindings = [(0, &kernel), (1, &bias), (3, &attention), (6, &sums)];
        self.step("attend", same, channels / 4, &bindings);

        let kernel = self.kernel(&read(weights, "conv3.weight")?, same, 1)?;
        let bias = self.numbers(&read(weights, "conv3.bias")?);
        let beta = self.numbers(&read(weights, "beta")?);
        let bindings = [
            (0, &kernel),
            (1, &bias),
            (2, narrow),
            (3, image),
            (4, &beta),
            (5, &attention),
        ];
        self.step("project_attended", same, spread(same), &bindings);

        let (scale, offset) = self.norm(weights)?;
        let normalize = [(4, &scale), (1, &offset), (2, image), (3, narrow)];
        self.step("normalize_pixel", same, pixels, &normalize);

        let kernel = self.kernel(&read(weights, "conv4.weight")?, widen, 1)?;
        let bias = self.numbers(&read(weights, "conv4.bias")?);
        let bindings = [(0, &kernel), (1, &bias), (2, narrow), (3, wide)];
        self.step("widen_gate", same, spread(same), &bindings);

        let kernel = self.kernel(&read(weights, "conv5.weight")?, same, 1)?;
        let bias = self.numbers(&read(weights, "conv5.bias")?);
        let gamma = self.numbers(&read(weights, "gamma")?);
        let bindings = [(0, &kernel), (1, &bias), (2, wide), (3, image), (4, &gamma)];
        self.step("project", same, spread(same), &bindings);
        Ok(())
    }

    fn norm(&mut self, weights: &mut Weights) -> Result<(Tensor, Tensor)> {
        let (scale, offset) = weights.next_norm()?;
        Ok((self.numbers(&scale), self.numbers(&offset)))
    }

    fn convolution(
        &mut self,
        weights: &mut Weights,
        entry: &'static str,
        name: &str,
        source: &Tensor,
        result: &Tensor,
        shape: Shape,
    ) -> Result<()> {
        let (taps, pixels) = match entry {
            "down" => (4, shape.width * shape.width / 4),
            _ => (9, shape.width * shape.width),
        };
        let kernel = self.kernel(&weights.read(&format!("{name}.weight"))?, shape, taps)?;
        let bias = self.numbers(&weights.read(&format!("{name}.bias"))?);
        let bindings = [(0, &kernel), (1, &bias), (2, source), (3, result)];
        self.step(entry, shape, pixels * shape.to / 4, &bindings);
        Ok(())
    }

    /// Append a step that calls `entry` `invocations` times.
    pub fn step(
        &mut self,
        entry: &'static str,
        shape: Shape,
        invocations: usize,
        bindings: &[(u32, &Tensor)],
    ) {
        let pipeline = self.pipelines.entry((entry, shape)).or_insert_with(|| {
            let constants = [
                ("IN", (shape.from / 4) as f64),
                ("OUT", (shape.to / 4) as f64),
                ("WIDTH", shape.width as f64),
            ];
            self.device
                .create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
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
        let entries = bindings
            .iter()
            .map(|(binding, tensor)| wgpu::BindGroupEntry {
                binding: *binding,
                resource: tensor.0.as_entire_binding(),
            });
        let group_size = if entry == "attend" { 4 } else { 64 };
        self.steps.push(Step {
            pipeline: pipeline.clone(),
            bindings: self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some(entry),
                layout: &pipeline.get_bind_group_layout(0),
                entries: &entries.collect::<Vec<_>>(),
            }),
            groups: invocations.div_ceil(group_size) as u32,
        });
    }

    fn number_bytes(&self) -> usize {
        if self.half { 2 } else { 4 }
    }

    pub fn image(&self, width: usize, channels: usize) -> Tensor {
        self.buffer(width * width * channels * self.number_bytes())
    }

    fn buffer(&self, bytes: usize) -> Tensor {
        Tensor(self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("network"),
            size: bytes as u64,
            usage: wgpu::BufferUsages::STORAGE
                | wgpu::BufferUsages::COPY_DST
                | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        }))
    }

    pub fn numbers(&self, values: &[f32]) -> Tensor {
        let bytes = to_bytes(self.half, values.iter().copied());
        let tensor = self.buffer(bytes.len());
        self.queue.write_buffer(&tensor.0, 0, &bytes);
        tensor
    }

    /// From output, input, tap to 4x4 matrices ordered by output, tap, input.
    pub fn kernel(&self, weights: &[f32], shape: Shape, taps: usize) -> Result<Tensor> {
        let Shape { from, to, .. } = shape;
        ensure!(weights.len() == from * to * taps, "Unexpected kernel size");
        let mut ordered = Vec::with_capacity(weights.len());
        for out in (0..to).step_by(4) {
            for tap in 0..taps {
                for i in 0..from {
                    let column = (out..out + 4).map(|o| weights[(o * from + i) * taps + tap]);
                    ordered.extend(column);
                }
            }
        }
        Ok(self.numbers(&ordered))
    }

    /// The same for kernels that keep channels apart: vec4s ordered by channel, then tap.
    fn taps(&self, weights: &[f32]) -> Tensor {
        let ordered = weights
            .chunks(4 * 9)
            .flat_map(|four| (0..9).flat_map(move |tap| (0..4).map(move |c| four[c * 9 + tap])));
        self.numbers(&ordered.collect::<Vec<_>>())
    }
}

/// Four channels at a time become one 2x2 block. Order the kernel by place in that block first.
fn by_corner(weights: &[f32], shape: Shape) -> Vec<f32> {
    let row = |o: usize| &weights[o * shape.from..(o + 1) * shape.from];
    (0..4)
        .flat_map(|corner| (0..shape.to / 4).map(move |channel| channel * 4 + corner))
        .flat_map(|o| row(o).iter().copied())
        .collect()
}

/// The numbers in an ONNX file, read one list at a time to use little memory.
pub(crate) struct Weights {
    file: BufReader<File>,
    lists: HashMap<String, Place>,
    /// The lists without a useful name: scale and offset of each normalization, in order of use.
    norms: std::vec::IntoIter<(u32, Place)>,
}

#[derive(Clone, Copy)]
struct Place {
    offset: u64,
    bytes: u64,
}

impl Weights {
    pub fn open(path: &Path) -> Result<Self> {
        let file = File::open(path).with_context(|| format!("Can't read {}", path.display()))?;
        let size = file.metadata()?.len();
        let mut this = Self {
            file: BufReader::new(file),
            lists: HashMap::new(),
            norms: Vec::new().into_iter(),
        };
        // An ONNX file is a protobuf message. Its graph is field 7, and in that, field 5 holds the
        // lists: field 8 is the name, 2 the number type (1 is f32) and 9 the numbers.
        const F32: u64 = 1;
        let mut norms = Vec::new();
        for (field, graph) in this.fields(Place {
            offset: 0,
            bytes: size,
        })? {
            if field != 7 {
                continue;
            }
            for (field, list) in this.fields(graph)? {
                if field != 5 {
                    continue;
                }
                let (mut name, mut numbers, mut kind) = (String::new(), None, 0);
                for (field, part) in this.fields(list)? {
                    match field {
                        2 => kind = part.offset,
                        8 => name = String::from_utf8(this.bytes(part)?)?,
                        9 => numbers = Some(part),
                        _ => {}
                    }
                }
                let Some(numbers) = numbers.filter(|_| kind == F32) else {
                    continue;
                };
                // Exported as "onnx::Mul_4082" and "onnx::Add_4085", counting up.
                let counter = name.strip_prefix("onnx::").and_then(|n| n.get(4..));
                match counter.and_then(|n| n.parse().ok()) {
                    Some(counter) => norms.push((counter, numbers)),
                    None => {
                        this.lists.insert(name, numbers);
                    }
                }
            }
        }
        norms.sort_by_key(|(counter, _)| *counter);
        this.norms = norms.into_iter();
        Ok(this)
    }

    pub fn read(&mut self, name: &str) -> Result<Vec<f32>> {
        let place = self.lists.remove(name);
        let place = place.with_context(|| format!("The model has no {name}"))?;
        self.floats(place)
    }

    fn next_norm(&mut self) -> Result<(Vec<f32>, Vec<f32>)> {
        let mut next = || self.norms.next().context("The model has too few norms");
        let (scale, offset) = (next()?.1, next()?.1);
        Ok((self.floats(scale)?, self.floats(offset)?))
    }

    pub fn all_used(&self) -> Result<()> {
        if let Some(name) = self.lists.keys().next() {
            bail!("The model has an unexpected {name}");
        }
        ensure!(self.norms.len() == 0, "The model has too many norms");
        Ok(())
    }

    fn floats(&mut self, place: Place) -> Result<Vec<f32>> {
        let bytes = self.bytes(place)?;
        let (numbers, _) = bytes.as_chunks();
        Ok(numbers.iter().map(|b| f32::from_le_bytes(*b)).collect())
    }

    fn bytes(&mut self, place: Place) -> Result<Vec<u8>> {
        self.file.seek(SeekFrom::Start(place.offset))?;
        let mut bytes = Vec::new();
        self.file
            .by_ref()
            .take(place.bytes)
            .read_to_end(&mut bytes)?;
        ensure!(bytes.len() as u64 == place.bytes, "The model is cut short");
        Ok(bytes)
    }

    /// The fields of a protobuf message. Plain numbers come as the `offset` of an empty place.
    fn fields(&mut self, message: Place) -> Result<Vec<(u64, Place)>> {
        let end = message.offset + message.bytes;
        let mut at = self.file.seek(SeekFrom::Start(message.offset))?;
        let mut fields = Vec::new();
        while at < end {
            let key = self.number()?;
            let place = match key & 7 {
                0 => Place {
                    offset: self.number()?,
                    bytes: 0,
                },
                1 | 5 => {
                    self.file.seek_relative(if key & 7 == 1 { 8 } else { 4 })?;
                    Place {
                        offset: 0,
                        bytes: 0,
                    }
                }
                2 => {
                    let bytes = self.number()?;
                    let offset = self.file.stream_position()?;
                    ensure!(bytes <= end.saturating_sub(offset), "The model is damaged");
                    self.file.seek_relative(bytes as i64)?;
                    Place { offset, bytes }
                }
                _ => bail!("The model is damaged"),
            };
            fields.push((key >> 3, place));
            at = self.file.stream_position()?;
        }
        Ok(fields)
    }

    fn number(&mut self) -> Result<u64> {
        let mut number = 0;
        for shift in (0..64).step_by(7) {
            let mut byte = [0];
            self.file.read_exact(&mut byte)?;
            number |= u64::from(byte[0] & 127) << shift;
            if byte[0] < 128 {
                return Ok(number);
            }
        }
        bail!("The model is damaged")
    }
}

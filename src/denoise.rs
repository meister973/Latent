//! AI noise reduction. A neural network makes a clean photo, tile by tile, on the graphics card.
//! There are two, see [`Model`]. Both are under the GPL. That is why they aren't part of Latent but
//! separate downloads.

use std::{
    path::PathBuf,
    sync::{Mutex, atomic::AtomicBool, mpsc::sync_channel},
};

use anyhow::{Context, Result, bail, ensure};
use bytemuck::{Pod, Zeroable};
use eframe::wgpu;
use half::f16;
use rayon::prelude::*;

use crate::{
    gpu::{Gpu, RAW_FORMAT},
    models::Source,
    neural::{self, Network, TILE},
    raw::{BAND_ROWS, ColorParams, Mosaic, Negative, invert},
    unet,
};

/// Which network a photo needs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Model {
    /// Okeinla 1.0 (https://github.com/AyedaOk/okeinla) turns sensor data with a Bayer pattern into
    /// a clean photo. It replaces demosaicing.
    Bayer,
    /// RawNIND's UtNet2 (https://github.com/darktable-org/darktable-ai) cleans photos that are
    /// demosaiced already, whatever sensor they are from.
    Linear,
}

const BAYER: Source = Source {
    url: "https://huggingface.co/AyedaOk/okeinla/resolve/7d4480d305ac9a425832afb9c110ee0b1af0200a/onnx/model_bayer.onnx",
    packed: None,
    bytes: 117_179_233,
    sha256: "76077c2312cae19eb87aa7f5c6879d29324f556d4ba06ed36c50c1f021cc9c7c",
    name: "okeinla-1.0-bayer.onnx",
};
/// The package is a ZIP file that also has the network for Bayer sensors.
const LINEAR: Source = Source {
    url: "https://github.com/darktable-org/darktable-ai/releases/download/release-5.8.0/rawdenoise-nind.dtmodel",
    packed: Some((28_848_280, 28_851_602)),
    bytes: 31_053_823,
    sha256: "df957efadcc152c007d5d3b0917bdff9e41c0d4a0efe56584ef30b36393cd181",
    name: "rawnind-5.8.0-linear.onnx",
};

/// The outermost blocks of a tile are worse, because the network can't see what is next to them.
const MARGIN: usize = 32;
/// Tiles blend into each other over this many blocks.
const FADE: usize = 64;
/// The same for RawNIND's network, which is less wrong near the edge.
const FADE_LINEAR: usize = 32;
/// Same as in denoise.wgsl.
const PART: usize = 32;
const PARTS: usize = TILE / PART;
/// Below this average brightness of a tile, RawNIND's network gets colors wrong, so darker tiles are
/// brightened for it, up to so many times.
const DARK: f32 = 0.05;
const MOST_LIGHT: f32 = 64.0;

impl Model {
    /// None if AI noise reduction doesn't work with this type of sensor.
    pub fn for_photo(negative: &Negative) -> Option<Self> {
        if negative.mosaic().is_some() {
            Some(Self::Bayer)
        } else {
            negative.is_rgb().then_some(Self::Linear)
        }
    }

    fn source(self) -> &'static Source {
        match self {
            Self::Bayer => &BAYER,
            Self::Linear => &LINEAR,
        }
    }

    fn path(self) -> Result<PathBuf> {
        self.source().path()
    }

    pub fn is_here(self) -> bool {
        self.source().is_here()
    }

    pub fn download_bytes(self) -> u64 {
        self.source().download_bytes()
    }

    /// Get the model. `progress` hears about the share that has arrived.
    pub fn download(self, stop: &AtomicBool, progress: impl Fn(f32)) -> Result<()> {
        self.source().download(stop, progress)
    }
}

/// The loaded network. Takes about 140 MB on the graphics card, so don't keep it around.
pub struct Denoiser {
    model: Model,
    gpu: Gpu,
    network: Network,
    averages: wgpu::Buffer,
    readback: wgpu::Buffer,
    place: wgpu::Buffer,
    average: (wgpu::ComputePipeline, wgpu::BindGroup),
    draw: (wgpu::RenderPipeline, wgpu::BindGroup),
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Place {
    origin: [f32; 2],
    padding: [f32; 2],
    fade_x: [f32; 4],
    fade_y: [f32; 4],
    gains: [[f32; 4]; PARTS * PARTS],
    /// Columns that turn the network's colors into those of the camera. Unused for Bayer.
    to_camera: [[f32; 4]; 3],
}

impl Denoiser {
    pub fn load(gpu: &Gpu, model: Model) -> Result<Self> {
        ensure!(
            model.is_here(),
            "The AI model for this type of photo isn't downloaded yet"
        );
        let (device, queue) = (&gpu.device, &gpu.queue);
        gpu.checked(|| {
            let path = model.path()?;
            let network = match model {
                Model::Bayer => Network::load(device, queue, &path)?,
                Model::Linear => {
                    let half = device.features().contains(wgpu::Features::SHADER_F16);
                    unet::load(device, queue, &path, half)?
                }
            };
            Self::build(gpu, model, network)
        })
    }

    /// The one in `slot` if it is right for `model`. Otherwise it gets replaced.
    pub fn reuse<'a>(gpu: &Gpu, slot: &'a mut Option<Self>, model: Model) -> Result<&'a Self> {
        if slot.as_ref().is_none_or(|loaded| loaded.model != model) {
            *slot = None; // makes room first
            *slot = Some(Self::load(gpu, model)?);
        }
        slot.as_ref().context("No network")
    }

    fn build(gpu: &Gpu, model: Model, network: Network) -> Result<Self> {
        let device = &gpu.device;
        let [average_entry, draw_entry] = match model {
            Model::Bayer => ["average", "fs"],
            Model::Linear => ["average_pixels", "fs_pixels"],
        };
        let source = neural::number_type(device).to_owned() + include_str!("denoise.wgsl");
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("denoise"),
            source: wgpu::ShaderSource::Wgsl(source.into()),
        });
        let average = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("average"),
            layout: None,
            module: &shader,
            entry_point: Some(average_entry),
            compilation_options: Default::default(),
            cache: None,
        });
        let add = wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::One,
            dst_factor: wgpu::BlendFactor::One,
            operation: wgpu::BlendOperation::Add,
        };
        let draw = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("place tile"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some(draw_entry),
                targets: &[Some(wgpu::ColorTargetState {
                    format: RAW_FORMAT,
                    blend: Some(wgpu::BlendState {
                        color: add,
                        alpha: add,
                    }),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            multiview_mask: None,
            cache: None,
        });
        let buffer = |size: usize, usage| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("denoise"),
                size: size as u64,
                usage,
                mapped_at_creation: false,
            })
        };
        use wgpu::BufferUsages as Use;
        let size = PARTS * PARTS * size_of::<[f32; 4]>();
        let averages = buffer(size, Use::STORAGE | Use::COPY_SRC);
        let readback = buffer(size, Use::MAP_READ | Use::COPY_DST);
        let place = buffer(size_of::<Place>(), Use::UNIFORM | Use::COPY_DST);
        let group = |layout: wgpu::BindGroupLayout, buffers: &[(u32, &wgpu::Buffer)]| {
            let entries = buffers
                .iter()
                .map(|(binding, buffer)| wgpu::BindGroupEntry {
                    binding: *binding,
                    resource: buffer.as_entire_binding(),
                });
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("denoise"),
                layout: &layout,
                entries: &entries.collect::<Vec<_>>(),
            })
        };
        let (input, output) = (network.input(), network.output());
        let average_group = group(
            average.get_bind_group_layout(0),
            &[(0, output), (1, &averages)],
        );
        let draw_group = group(
            draw.get_bind_group_layout(0),
            &[(0, output), (2, &place), (3, input)],
        );
        Ok(Self {
            model,
            gpu: gpu.clone(),
            network,
            averages,
            readback,
            place,
            average: (average, average_group),
            draw: (draw, draw_group),
        })
    }

    /// The clean photo, the same size as what [`Negative::develop`] makes. `progress` hears about
    /// the share that is done and returns whether to go on.
    pub fn run(
        &self,
        negative: &Negative,
        progress: &dyn Fn(f32) -> bool,
    ) -> Result<Option<wgpu::Texture>> {
        // Two at a time would take twice the memory and be no faster.
        static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
        let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());

        let texture = self.gpu.checked(|| {
            self.gpu
                .texture(negative.width, negative.height, RAW_FORMAT)
        })?;
        let finished = match (self.model, negative.mosaic()) {
            (Model::Bayer, Some(mosaic)) => self.run_bayer(&mosaic, &texture, progress)?,
            (Model::Linear, None) => self.run_linear(negative, &texture, progress)?,
            _ => bail!("This AI model is for another type of sensor"),
        };
        if finished {
            self.gpu.fill_mips(&texture);
        }
        Ok(finished.then_some(texture))
    }

    /// Returns whether it was finished.
    fn run_bayer(
        &self,
        mosaic: &Mosaic,
        texture: &wgpu::Texture,
        progress: &dyn Fn(f32) -> bool,
    ) -> Result<bool> {
        let (columns, rows) = (tiles(mosaic.width, FADE), tiles(mosaic.height, FADE));
        let count = columns.len() * rows.len();
        let spots = rows
            .iter()
            .flat_map(|y| columns.iter().map(move |x| (x, y)));
        for (i, (x, y)) in spots.enumerate() {
            if !progress(i as f32 / count as f32) {
                return Ok(false);
            }
            let sensor: Vec<[f32; 4]> = (0..TILE * TILE)
                .into_par_iter()
                .map(|i| mosaic.block(x.start + (i % TILE) as i64, y.start + (i / TILE) as i64))
                .collect();
            let input: Vec<_> = sensor
                .iter()
                .map(|b| b.map(|v| v.clamp(0.0, 1.0)))
                .collect();
            self.network.run(&input)?;
            let gains = gains(&sensor, &self.output_averages()?);
            self.draw(texture, x, y, mosaic.offset, gains, [[0.0; 4]; 3], i == 0)?;
        }
        Ok(true)
    }

    /// The same for photos that are demosaiced on the way, with one pixel where Bayer has a block.
    /// Only the rows for one row of tiles are in memory at a time.
    fn run_linear(
        &self,
        negative: &Negative,
        texture: &wgpu::Texture,
        progress: &dyn Fn(f32) -> bool,
    ) -> Result<bool> {
        let (width, height) = (negative.width as usize, negative.height as usize);
        let (columns, rows) = (tiles(width, FADE_LINEAR), tiles(height, FADE_LINEAR));
        let count = columns.len() * rows.len();
        let to_network = camera_to_rec2020(&negative.color);
        let to_camera = invert(to_network).context("The file has unusable colors")?;

        // Room for a tile and the rows that come at once, or it would grow to twice of that.
        let mut strip: Vec<[f16; 4]> = Vec::with_capacity(width * (TILE + BAND_ROWS));
        let (mut strip_top, mut next) = (0, 0);
        std::thread::scope(|scope| {
            // Demosaics the next rows while the graphics card is busy.
            let (tx, rx) = sync_channel(0);
            let demosaic = scope.spawn(move || {
                negative.develop(|_, rows| tx.send(rows.to_vec()).ok().context("Stopped"))
            });
            for new in rx {
                strip.extend_from_slice(&new);
                while let Some(y) = rows.get(next) {
                    let have = strip_top + strip.len() / width;
                    if have < ((y.start + TILE as i64) as usize).min(height) {
                        break;
                    }
                    let pixel = |x: i64, y: i64| {
                        let (x, y) = (mirrored(x, width), mirrored(y, height));
                        strip[(y - strip_top) * width + x].map(f16::to_f32)
                    };
                    for (i, x) in columns.iter().enumerate() {
                        let done = next * columns.len() + i;
                        if !progress(done as f32 / count as f32) {
                            return Ok(false);
                        }
                        let camera: Vec<[f32; 4]> = (0..TILE * TILE)
                            .into_par_iter()
                            .map(|i| {
                                let (dx, dy) = ((i % TILE) as i64, (i / TILE) as i64);
                                let [r, g, b, _] = pixel(x.start + dx, y.start + dy);
                                [r, g, g, b]
                            })
                            .collect();
                        let (gains, to_camera) = self.clean(&camera, &to_network, &to_camera)?;
                        self.draw(texture, x, y, [0; 2], gains, to_camera, done == 0)?;
                    }
                    next += 1;
                    // Mirroring at the bottom looks back less far than a tile is high.
                    if let Some(y) = rows.get(next) {
                        let top = y.start.max(0) as usize;
                        strip.drain(..(top - strip_top) * width);
                        strip_top = top;
                    }
                }
            }
            demosaic
                .join()
                .ok()
                .context("Can't demosaic this photo")??;
            Ok(true)
        })
    }

    /// Runs the network on a tile of red, green, green and blue. Returns what turns the output into
    /// the camera's colors: the gains and columns of a matrix.
    fn clean(
        &self,
        camera: &[[f32; 4]],
        to_network: &Matrix,
        to_camera: &Matrix,
    ) -> Result<(Gains, [[f32; 4]; 3])> {
        let input: Vec<[f32; 3]> = camera
            .par_iter()
            .map(|&[r, g, _, b]| times(to_network, [r, g, b]))
            .collect();
        let mean = input.as_flattened().iter().sum::<f32>() / (input.len() * 3) as f32;
        let light = (DARK / mean.max(1e-6)).clamp(1.0, MOST_LIGHT);
        let input: Vec<[f32; 4]> = input
            .iter()
            .map(|&[r, g, b]| [r * light, g * light, b * light, 0.0])
            .collect();
        self.network.run(&input)?;
        let to_camera = to_camera.map(|row| row.map(|v| v / light));
        let output = self.output_averages()?;
        let output: Vec<_> = output.iter().map(|&c| times(&to_camera, c)).collect();
        let columns = std::array::from_fn(|c| {
            let [r, g, b] = to_camera.map(|row| row[c]);
            [r, g, b, 0.0]
        });
        Ok((gains(camera, &output), columns))
    }

    /// Add the tile that the network just made to the photo.
    #[allow(clippy::too_many_arguments)]
    fn draw(
        &self,
        texture: &wgpu::Texture,
        x: &Tile,
        y: &Tile,
        offset: [usize; 2],
        gains: Gains,
        to_camera: [[f32; 4]; 3],
        first: bool,
    ) -> Result<()> {
        // Pixels per block.
        let scale = match self.model {
            Model::Bayer => 2,
            Model::Linear => 1,
        };
        let place = Place {
            origin: [
                (x.start * scale - offset[0] as i64) as f32,
                (y.start * scale - offset[1] as i64) as f32,
            ],
            padding: [0.0; 2],
            fade_x: x.fade,
            fade_y: y.fade,
            gains,
            to_camera,
        };
        let queue = &self.gpu.queue;
        queue.write_buffer(&self.place, 0, bytemuck::bytes_of(&place));
        let mut encoder = self.gpu.device.create_command_encoder(&Default::default());
        let view = texture.create_view(&wgpu::TextureViewDescriptor {
            mip_level_count: Some(1),
            ..Default::default()
        });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("place tile"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: if first {
                            wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT)
                        } else {
                            wgpu::LoadOp::Load
                        },
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            let range = |start: f32, size: u32| {
                let end = (start + (TILE as i64 * scale) as f32).clamp(0.0, size as f32);
                let start = start.max(0.0);
                (start as u32, (end - start) as u32)
            };
            let (left, width) = range(place.origin[0], texture.width());
            let (top, height) = range(place.origin[1], texture.height());
            pass.set_scissor_rect(left, top, width, height);
            pass.set_pipeline(&self.draw.0);
            pass.set_bind_group(0, &self.draw.1, &[]);
            pass.draw(0..3, 0..1);
        }
        queue.submit([encoder.finish()]);
        Ok(())
    }

    /// Red, green and blue averages of the parts of the tile that the network just made.
    fn output_averages(&self) -> Result<Vec<[f32; 3]>> {
        let mut encoder = self.gpu.device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.average.0);
            pass.set_bind_group(0, &self.average.1, &[]);
            pass.dispatch_workgroups(1, 1, 1);
        }
        let size = self.averages.size();
        encoder.copy_buffer_to_buffer(&self.averages, 0, &self.readback, 0, size);
        self.gpu.queue.submit([encoder.finish()]);
        let bytes = self.gpu.read(&self.readback)?;
        let parts = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| f32::from_le_bytes(*b));
        let parts: Vec<f32> = parts.collect();
        Ok(parts
            .as_chunks()
            .0
            .iter()
            .map(|&[r, g, b, _]| [r, g, b])
            .collect())
    }
}

type Gains = [[f32; 4]; PARTS * PARTS];
type Matrix = [[f32; 3]; 3];

fn times(matrix: &Matrix, v: [f32; 3]) -> [f32; 3] {
    matrix.map(|row| row[0] * v[0] + row[1] * v[1] + row[2] * v[2])
}

/// From camera colors to white balanced linear Rec. 2020.
fn camera_to_rec2020(color: &ColorParams) -> Matrix {
    const SRGB_TO_REC2020: Matrix = [
        [0.6274039, 0.329283, 0.0433131],
        [0.0690973, 0.9195404, 0.0113623],
        [0.0163914, 0.0880133, 0.8955953],
    ];
    SRGB_TO_REC2020.map(|row| {
        std::array::from_fn(|c| {
            let column = color.cam_to_srgb.map(|row| row[c] * color.wb[c]);
            (0..3).map(|k| row[k] * column[k]).sum()
        })
    })
}

/// Where to look for pixel `at` in a row of `size`, which continues mirrored on both sides.
fn mirrored(at: i64, size: usize) -> usize {
    let size = size as i64;
    let at = at.rem_euclid((size * 2 - 2).max(1));
    (if at < size { at } else { size * 2 - 2 - at }) as usize
}

/// One row or column of tiles.
#[derive(Debug, PartialEq)]
struct Tile {
    /// In blocks from the start of the photo. Can be negative.
    start: i64,
    /// First and last block of fading in, and of fading out, from the start of the tile.
    fade: [f32; 4],
}

/// Spread as few tiles as possible evenly over `size` blocks. They overlap by `fade` and the margins.
fn tiles(size: usize, fade: usize) -> Vec<Tile> {
    let room = (size + 2 * MARGIN) as i64 - TILE as i64;
    let starts: Vec<i64> = if room <= 0 {
        vec![room / 2 - MARGIN as i64]
    } else {
        let most = (TILE - 2 * MARGIN - fade) as i64;
        let gaps = (room + most - 1) / most;
        (0..=gaps)
            .map(|k| k * room / gaps - MARGIN as i64)
            .collect()
    };
    // Halfway through the overlap of two neighbors.
    let middle = |a: i64, b: i64| (a + TILE as i64 + b) as f32 / 2.0;
    let half = fade as f32 / 2.0;
    let tile = |(k, &start): (usize, &i64)| {
        let before = k.checked_sub(1).map(|k| middle(starts[k], start));
        let after = starts.get(k + 1).map(|&next| middle(start, next));
        let from_start = |v: f32| v - start as f32;
        // Tiles at the ends don't fade there.
        let fade_in = before.map_or([-2.0, -1.0], |m| [m - half, m + half].map(from_start));
        let far = TILE as f32;
        let fade_out = after.map_or([far + 1.0, far + 2.0], |m| {
            [m - half, m + half].map(from_start)
        });
        Tile {
            start,
            fade: [fade_in[0], fade_in[1], fade_out[0], fade_out[1]],
        }
    };
    starts.iter().enumerate().map(tile).collect()
}

/// What to multiply each part of the network's `output` with to get the colors of the sensor back.
///
/// The network leaves the brightness of a tile open. It also shifts dark colors by up to a quarter
/// when much of the tile is blown out. The averages of the sensor data have next to no noise, so
/// they show how it should be.
fn gains(sensor: &[[f32; 4]], output: &[[f32; 3]]) -> Gains {
    let parts: Vec<Part> = (0..PARTS * PARTS).map(|i| Part::new(sensor, i)).collect();
    // First one gain for all, which would leave visible seams between the tiles.
    let fit = |only_intact: bool| {
        let (mut top, mut bottom) = (0.0, 0.0);
        for (part, made) in parts.iter().zip(output) {
            if !only_intact || part.is_intact() {
                let products = part.color.iter().zip(made);
                top += products.map(|(s, o)| s * o).sum::<f32>();
                bottom += made.iter().map(|o| o * o).sum::<f32>();
            }
        }
        (bottom > 0.0).then_some(top / bottom)
    };
    let overall = fit(true).or_else(|| fit(false)).unwrap_or(0.0);

    // Then compare each part and its neighbors. Clipped parts don't count, because the network
    // guesses what they would have looked like. If nothing is left, the ratio is 1.
    std::array::from_fn(|i| {
        let (x, y) = (i % PARTS, i / PARTS);
        // Large enough to calm down the ratio of nearly black colors.
        const FLOOR: f32 = 0.001;
        let mut sums = [[1e-4; 2]; 3];
        for ny in y.saturating_sub(1)..=(y + 1).min(PARTS - 1) {
            for nx in x.saturating_sub(1)..=(x + 1).min(PARTS - 1) {
                let n = ny * PARTS + nx;
                if parts[n].is_intact() {
                    let weight = [4.0, 2.0, 1.0][nx.abs_diff(x) + ny.abs_diff(y)];
                    for (c, [top, bottom]) in sums.iter_mut().enumerate() {
                        *top += weight * (parts[n].color[c].max(0.0) + FLOOR);
                        *bottom += weight * ((output[n][c] * overall).max(0.0) + FLOOR);
                    }
                }
            }
        }
        let [r, g, b] = sums.map(|[top, bottom]| overall * (top / bottom).clamp(0.5, 2.0));
        [r, g, b, 0.0]
    })
}

/// A part of a tile of sensor data.
struct Part {
    /// Average red, green and blue.
    color: [f32; 3],
    /// How many blocks have a blown out pixel.
    clipped: usize,
}

impl Part {
    fn new(sensor: &[[f32; 4]], i: usize) -> Self {
        let (left, top) = (i % PARTS * PART, i / PARTS * PART);
        let (mut sum, mut clipped) = ([0.0; 3], 0);
        for y in top..top + PART {
            for block in &sensor[y * TILE + left..][..PART] {
                let [r, g1, g2, b] = block;
                sum = [sum[0] + r, sum[1] + (g1 + g2) / 2.0, sum[2] + b];
                clipped += usize::from(block.iter().any(|v| *v > 0.97));
            }
        }
        Self {
            color: sum.map(|v| v / (PART * PART) as f32),
            clipped,
        }
    }

    fn is_intact(&self) -> bool {
        self.clipped < PART * PART / 50
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::look::Edits;

    #[test]
    fn tiles_cover_every_block_exactly_once() {
        let sizes = [1, 300, 448, 449, 700, 833, 1500, 2336, 3504, 6000];
        for (size, fade) in sizes
            .into_iter()
            .flat_map(|s| [(s, FADE), (s, FADE_LINEAR)])
        {
            let tiles = tiles(size, fade);
            for block in 0..size {
                let at = |t: &Tile| block as f32 + 0.5 - t.start as f32;
                let weight = |t: &Tile| {
                    let (v, f) = (at(t), t.fade);
                    let fade_in = ((v - f[0]) / (f[1] - f[0])).clamp(0.0, 1.0);
                    fade_in * ((f[3] - v) / (f[3] - f[2])).clamp(0.0, 1.0)
                };
                let used = tiles.iter().filter(|t| (0.0..TILE as f32).contains(&at(t)));
                let sum: f32 = used.map(weight).sum();
                assert!((sum - 1.0).abs() < 1e-4, "{size} {block} {sum}");
            }
            let last = tiles.last().unwrap();
            assert!(tiles[0].start <= -(MARGIN as i64));
            assert!(last.start + TILE as i64 >= (size + MARGIN) as i64);
        }
        assert_eq!(tiles(3504, FADE).len() * tiles(2336, FADE).len(), 54);
    }

    /// `cargo test --release -- --ignored`: downloads 117 and 29 MB, or nothing if they are there
    /// already.
    #[test]
    #[ignore]
    fn the_models_can_be_downloaded() {
        for model in [Model::Bayer, Model::Linear] {
            if !model.is_here() {
                model.download(&AtomicBool::new(false), |_| ()).unwrap();
            }
            assert!(model.is_here());
        }
    }

    #[test]
    fn the_network_removes_noise() {
        let (Ok(gpu), true) = (Gpu::headless(), Model::Bayer.is_here()) else {
            eprintln!("skipped: no graphics card or no model");
            return;
        };
        let mut seed = 1u32;
        let tile: Vec<[f32; 4]> = (0..TILE * TILE)
            .map(|i| {
                let clean = if i % TILE < 256 { 0.1 } else { 0.3 };
                [0.5, 1.0, 1.0, 0.6].map(|color| {
                    seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    clean * color + ((seed >> 8) as f32 / (1 << 24) as f32 - 0.5) * 0.1
                })
            })
            .collect();
        let denoiser = Denoiser::load(&gpu, Model::Bayer).unwrap();
        denoiser.network.run(&tile).unwrap();
        let output = denoiser.output_averages().unwrap();
        let gains = gains(&tile, &output);
        for (x, clean) in [(3, 0.1), (12, 0.3)] {
            let i = 7 * PARTS + x;
            for (c, color) in [0.5, 1.0, 0.6].into_iter().enumerate() {
                let made = output[i][c] * gains[i][c];
                assert!((made / (clean * color) - 1.0f32).abs() < 0.03, "{made}");
                // The network got the colors right by itself, up to one common factor.
                assert!((gains[i][c] / gains[i][1] - 1.0).abs() < 0.05, "{gains:?}");
            }
        }
    }

    /// A small photo without a color pattern: two gray areas and one that is blown out.
    fn photo(light: f32, noise: f32) -> Negative {
        const WIDTH: usize = 700;
        const HEIGHT: usize = 560;
        let mut seed = 1u32;
        let data = (0..WIDTH * HEIGHT * 3)
            .map(|i| {
                let color = [0.5, 1.0, 0.6][i % 3];
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                let noise = ((seed >> 8) as f32 / (1 << 24) as f32 - 0.5) * noise * light;
                match i / 3 % WIDTH {
                    0..250 => 0.1 * light * color + noise,
                    250..500 => 0.3 * light * color + noise,
                    _ => 1.0,
                }
            })
            .collect();
        Negative::from_rgb(WIDTH, HEIGHT, data)
    }

    #[test]
    fn photos_without_a_bayer_pattern_get_clean_and_keep_their_colors() {
        let (Ok(gpu), true) = (Gpu::headless(), Model::Linear.is_here()) else {
            eprintln!("skipped: no graphics card or no model");
            return;
        };
        let denoiser = Denoiser::load(&gpu, Model::Linear).unwrap();
        // The second is like a photo at night.
        for light in [1.0, 0.02] {
            let edits = Edits {
                ai_denoise: 100.0,
                exposure: -f32::log2(light),
                // This is about the network, not about what every raw starts with.
                plain_sharpness: true,
                plain_color: true,
                ..Default::default()
            };
            let draw = |negative: &Negative| {
                let image = gpu.upload_raw(negative).unwrap();
                let clean = denoiser.run(negative, &|_| true).unwrap().unwrap();
                let without = gpu.render(&image, &edits).unwrap();
                let with = gpu
                    .render(&gpu.with_denoised(&image, clean).unwrap(), &edits)
                    .unwrap();
                (without, with)
            };
            assert_eq!(Model::for_photo(&photo(light, 0.0)), Some(Model::Linear));
            let (expected, _) = draw(&photo(light, 0.0));
            let (noisy, made) = draw(&photo(light, 0.1));
            // Average and spread of one color in 16 x 16 pixels.
            let area = |image: &image::RgbImage, (x, y): (u32, u32), c: usize| {
                let values = (0..256).map(|i| image.get_pixel(x + i % 16, y + i / 16).0[c]);
                let values: Vec<f32> = values.map(f32::from).collect();
                let mean = values.iter().sum::<f32>() / 256.0;
                let squares = values.iter().map(|v| (v - mean).powi(2)).sum::<f32>();
                (mean, (squares / 256.0).sqrt())
            };
            // The middle and the edges of the gray areas and the blown out one, and all corners.
            for x in [0, 120, 220, 290, 380, 460, 530, 600, 684] {
                // Up to 50 pixels from a light 170 times as bright, the network gets this wrong.
                if x == 460 && light < 1.0 {
                    continue;
                }
                for y in [0, 100, 280, 400, 544] {
                    for c in 0..3 {
                        let (wanted, _) = area(&expected, (x, y), c);
                        let (mean, spread) = area(&made, (x, y), c);
                        let (_, noise) = area(&noisy, (x, y), c);
                        let what = format!("{light} {x} {y} {c}: {wanted} {mean} {spread} {noise}");
                        assert!((mean - wanted).abs() < 4.0, "{what}");
                        assert!(spread < 1.0 + noise / 4.0, "{what}");
                    }
                }
            }
        }
        // Stopping isn't an error.
        let negative = photo(1.0, 0.1);
        assert!(denoiser.run(&negative, &|_| false).unwrap().is_none());
    }

    #[test]
    fn mirrored_pixels_are_inside() {
        let around: Vec<_> = (-3..7).map(|at| mirrored(at, 4)).collect();
        assert_eq!(around, [3, 2, 1, 0, 1, 2, 3, 2, 1, 0]);
        assert_eq!(mirrored(-5, 1), 0);
    }

    #[test]
    fn gains_bring_back_the_colors_of_the_sensor() {
        // Dark on the left, blown out on the right.
        let sensor: Vec<[f32; 4]> = (0..TILE * TILE)
            .map(|i| {
                if i % TILE < 320 {
                    [0.1, 0.2, 0.2, 0.05]
                } else {
                    [1.0; 4]
                }
            })
            .collect();
        // The scale is arbitrary, red is wrong, and so is all that was clipped.
        let output: Vec<[f32; 3]> = (0..PARTS * PARTS)
            .map(|i| match i % PARTS * PART < 320 {
                true => [0.12, 0.2, 0.05],
                false => [0.7, 1.3, 1.2],
            })
            .map(|part| part.map(|v| v / -2000.0))
            .collect();
        let gains = gains(&sensor, &output);
        for (i, (made, gain)) in output.iter().zip(&gains).enumerate() {
            if i % PARTS * PART < 320 {
                for (c, expected) in [0.1, 0.2, 0.05].into_iter().enumerate() {
                    assert!((made[c] * gain[c] / expected - 1.0f32).abs() < 0.01, "{c}");
                }
            } else {
                assert!(gain[..3].iter().all(|g| (-2500.0..-1500.0).contains(g)));
            }
        }
        // Nothing to go by must not end in a division by zero.
        let black = super::gains(&vec![[0.0; 4]; TILE * TILE], &[[0.0; 3]; PARTS * PARTS]);
        assert!(black.iter().flatten().all(|g| *g == 0.0));
    }
}

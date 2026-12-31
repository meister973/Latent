//! Turns the values of a Fujifilm X-Trans sensor into a photo on the graphics card, see
//! `xtrans.wgsl`. Like [`crate::demosaic`], it works strip by strip.

use std::sync::OnceLock;

use anyhow::Result;
use bytemuck::{Pod, Zeroable, bytes_of, cast_slice, pod_collect_to_vec};
use eframe::wgpu::{self, util::DeviceExt};

use crate::{
    gpu::{Gpu, RAW_FORMAT},
    raw::Sensor,
};

/// Rows of the photo that are made at once.
const ROWS: u32 = 256;
/// How far away the steps look for one pixel, all together: 3 + 3 + 1 + 2.
const BORDER: u32 = 9;
/// How far beyond that the sensor data goes.
const MIRRORED: u32 = 4;
/// How much wider than the photo the textures are.
pub const MARGIN: u32 = 2 * (BORDER + MIRRORED);
/// Smaller sensors can't go on mirrored on all sides.
const SMALLEST: usize = 32;

const VALUE: wgpu::TextureFormat = wgpu::TextureFormat::R32Float;
const DIRECTION: wgpu::TextureFormat = wgpu::TextureFormat::Rg32Float;
const SLOPES: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;

/// One period of the pattern. All cameras have it, starting at different places.
const PATTERN: &[u8; 36] = b"GGRGGBGGBGGRBRGRBGGGBGGRGGRGGBRBGBRG";
/// All other places see the same around them as one of these, maybe turned, mirrored, or with red
/// and blue exchanged. Weights are only stored for these.
const PLACES: [[i32; 2]; 3] = [[0, 0], [2, 0], [2, 2]];
const TURNS: [[i32; 4]; 8] = [
    [1, 0, 0, 1],
    [-1, 0, 0, 1],
    [1, 0, 0, -1],
    [-1, 0, 0, -1],
    [0, 1, 1, 0],
    [0, -1, 1, 0],
    [0, 1, -1, 0],
    [0, -1, -1, 0],
];
const SETS: usize = 6;
/// Made by `tools/fit-xtrans.py`. By place: 5x5 weights for brightness; then again by place, 6 sets
/// of 7x7 weights for red, green and blue.
const FITTED: &[u8; 4 * (3 * 25 + 3 * SETS * 49 * 3)] = include_bytes!("xtrans.bin");

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Params {
    black: [f32; 4],
    gain: [f32; 4],
    wb: [f32; 4],
    origin: [i32; 2],
    data: [i32; 2],
    first: [i32; 2],
    last: [i32; 2],
    low: [i32; 2],
    high: [i32; 2],
    top: [i32; 2],
    shift: [i32; 2],
}

fn color_at(x: i32, y: i32) -> usize {
    match PATTERN[(y.rem_euclid(6) * 6 + x.rem_euclid(6)) as usize] {
        b'R' => 0,
        b'G' => 1,
        _ => 2,
    }
}

/// How far into the pattern a sensor starts whose first 6x6 `colors` are these. `None` for others,
/// and if so few pixels see light that this can't be used.
pub(crate) fn shift(size: [usize; 2], colors: impl Fn(usize, usize) -> usize) -> Option<[usize; 2]> {
    if size[0].min(size[1]) < SMALLEST {
        return None;
    }
    let fits = |[x, y]: [usize; 2]| {
        (0..36).all(|i| colors(i % 6, i / 6) == color_at((x + i % 6) as i32, (y + i / 6) as i32))
    };
    (0..36).map(|i| [i % 6, i / 6]).find(|at| fits(*at))
}

/// The weights for all 36 places: for brightness, and for the two missing colors. Of the latter, those
/// for one pixel are next to each other, two sets in each vector.
fn weights() -> (Vec<f32>, Vec<[f32; 4]>) {
    let fitted: Vec<f32> = pod_collect_to_vec(FITTED);
    let (light, colors) = fitted.split_at(3 * 25);
    let mut all = (vec![0.0; 36 * 25], vec![[0.0; 4]; 36 * 49 * SETS / 2]);
    for place in 0..36 {
        let (x, y) = (place as i32 % 6, place as i32 / 6);
        let around = |reach: i32| (-reach..=reach).flat_map(move |dy| (-reach..=reach).map(move |dx| (dx, dy)));
        let (which, turn, swap) = (0..3 * 8 * 2)
            .map(|i| (i / 16, TURNS[i / 2 % 8], i % 2 == 1))
            .find(|(which, [a, b, c, d], swap)| {
                let [qx, qy] = PLACES[*which];
                around(4).all(|(dx, dy)| {
                    let seen = color_at(x + a * dx + b * dy, y + c * dx + d * dy);
                    let expected = color_at(qx + dx, qy + dy);
                    seen == if *swap { 2 - expected } else { expected }
                })
            })
            .expect("every place is like one of the three");
        let [a, b, c, d] = turn;
        let index = |dx: i32, dy: i32, reach: i32| {
            ((c * dx + d * dy + reach) * (2 * reach + 1) + a * dx + b * dy + reach) as usize
        };
        for (i, (dx, dy)) in around(2).enumerate() {
            all.0[place * 25 + index(dx, dy, 2)] = light[which * 25 + i];
        }
        // What turning does to the direction, and so to the number that each set is multiplied by.
        let along = if a != 0 { 1.0 } else { -1.0 };
        let across = (a * d + b * c) as f32;
        let signs = [1.0, along, across, 1.0, along * across, 1.0];
        for (set, sign) in signs.into_iter().enumerate() {
            for (i, (dx, dy)) in around(3).enumerate() {
                let from = ((which * SETS + set) * 49 + i) * 3;
                let to = &mut all.1[(place * 49 + index(dx, dy, 3)) * SETS / 2 + set / 2];
                let missing = (0..3).filter(|color| *color != color_at(x, y));
                for (j, color) in missing.enumerate() {
                    to[set % 2 * 2 + j] = sign * colors[from + if swap { 2 - color } else { color }];
                }
            }
        }
    }
    all
}

struct Tools {
    steps: [wgpu::RenderPipeline; 6],
    light_weights: wgpu::Buffer,
    weights: wgpu::Buffer,
    pattern: wgpu::Buffer,
}

/// Made for the first photo.
#[derive(Default)]
pub(crate) struct XTrans(OnceLock<Tools>);

impl XTrans {
    fn tools(&self, gpu: &Gpu) -> &Tools {
        self.0.get_or_init(|| {
            let shader = gpu.device.create_shader_module(wgpu::include_wgsl!("xtrans.wgsl"));
            let table = |label, contents| {
                let usage = wgpu::BufferUsages::STORAGE;
                gpu.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some(label), contents, usage })
            };
            let (light_weights, weights) = weights();
            let pattern: [u32; 36] = std::array::from_fn(|i| color_at(i as i32 % 6, i as i32 / 6) as u32);
            Tools {
                steps: gpu.drawings(&shader, [
                    ("fs_values", VALUE),
                    ("fs_light", VALUE),
                    ("fs_slopes", SLOPES),
                    ("fs_smooth", SLOPES),
                    ("fs_direction", DIRECTION),
                    ("fs_colors", RAW_FORMAT),
                ]),
                light_weights: table("light weights", cast_slice(&light_weights)),
                weights: table("weights", cast_slice(&weights)),
                pattern: table("pattern", cast_slice(&pattern)),
            }
        })
    }

    /// Fills the largest copy of `photo`. `shift` is from [`shift`].
    pub fn run(
        &self,
        gpu: &Gpu,
        sensor: &Sensor,
        shift: [usize; 2],
        wb: [f32; 4],
        photo: &wgpu::Texture,
    ) -> Result<()> {
        let tools = self.tools(gpu);
        let [values_step, light_step, slopes_step, smooth_step, direction_step, colors_step] = &tools.steps;
        let (width, height) = (photo.width(), photo.height());
        let [left, top] = sensor.crop.map(|v| v as i32);
        let first = sensor.first.map(|v| v as i32);
        let last = sensor.last.map(|v| v as i32);
        let shift = shift.map(|v| v as i32);
        // The pattern is the same on both sides of every third row and column.
        let low = std::array::from_fn(|i| first[i] + (2 - first[i] - shift[i]).rem_euclid(3));
        let high = std::array::from_fn(|i| last[i] - (last[i] + shift[i] - 2).rem_euclid(3));
        let border = BORDER as i32;
        // What is mirrored into the border comes from a little further inside.
        let reach = border + MIRRORED as i32;

        let columns = (left - reach).max(first[0])..(left + width as i32 + reach).min(last[0] + 1);
        let texture = |label, format, width, rows, more| {
            gpu.device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d { width, height: rows, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | more,
                view_formats: &[],
            })
        };
        let rows_most = ROWS.min(height);
        let strip = width + 2 * BORDER;
        let data = texture(
            "sensor",
            wgpu::TextureFormat::R16Uint,
            columns.len() as u32,
            rows_most + 2 * reach as u32,
            wgpu::TextureUsages::COPY_DST,
        );
        let data_view = data.create_view(&Default::default());
        let [values, lights, slopes, smooth, directions] = [
            ("values", VALUE),
            ("light", VALUE),
            ("slopes", SLOPES),
            ("smooth slopes", SLOPES),
            ("directions", DIRECTION),
        ]
        .map(|(label, format)| {
            let drawn = wgpu::TextureUsages::RENDER_ATTACHMENT;
            texture(label, format, strip, rows_most + 2 * BORDER, drawn).create_view(&Default::default())
        });
        let target = photo.create_view(&wgpu::TextureViewDescriptor { mip_level_count: Some(1), ..Default::default() });

        let mut last_strip = None;
        for start in (0..height).step_by(ROWS as usize) {
            let count = ROWS.min(height - start);
            let from = top + start as i32 - border;
            let to = from + (count + 2 * BORDER) as i32;
            let rows = (from - 4).max(first[1])..(to + 4).min(last[1] + 1);
            let begin = rows.start as usize * sensor.stride + columns.start as usize;
            let end = (rows.end - 1) as usize * sensor.stride + columns.end as usize;
            gpu.queue.write_texture(
                data.as_image_copy(),
                cast_slice(&sensor.data[begin..end]),
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(sensor.stride as u32 * 2),
                    rows_per_image: None,
                },
                wgpu::Extent3d { width: columns.len() as u32, height: rows.len() as u32, depth_or_array_layers: 1 },
            );
            let params = Params {
                black: sensor.black,
                gain: sensor.gain,
                wb,
                origin: [left - border, from],
                data: [columns.start, rows.start],
                first,
                last,
                low,
                high,
                top: [border, border - start as i32],
                // Places in the border can be negative.
                shift: shift.map(|v| v + 12),
            };
            let params = gpu.uniform(bytes_of(&params));
            let mut encoder = gpu.device.create_command_encoder(&Default::default());
            let strip_area = [0, 0, strip, count + 2 * BORDER];
            let params = || (0, params.as_entire_binding());
            let view = |i, view| (i, wgpu::BindingResource::TextureView(view));
            let light_weights = (6, tools.light_weights.as_entire_binding());
            let weights = (7, tools.weights.as_entire_binding());
            let pattern = || (8, tools.pattern.as_entire_binding());
            for (pipeline, to, area, reads) in [
                (values_step, &values, strip_area, &[params(), view(1, &data_view), pattern()][..]),
                (light_step, &lights, strip_area, &[params(), view(2, &values), light_weights]),
                (slopes_step, &slopes, strip_area, &[view(3, &lights)]),
                (smooth_step, &smooth, strip_area, &[view(4, &slopes)]),
                (direction_step, &directions, strip_area, &[view(4, &smooth)]),
                (
                    colors_step,
                    &target,
                    [0, start, width, count],
                    &[params(), view(2, &values), view(5, &directions), weights, pattern()],
                ),
            ] {
                gpu.draw(&mut encoder, pipeline, to, area, reads);
            }
            let submitted = gpu.queue.submit([encoder.finish()]);
            // Two at a time keep the card busy without filling the memory.
            if let Some(before) = last_strip.replace(submitted) {
                gpu.device.poll(wgpu::PollType::Wait { submission_index: Some(before), timeout: None })?;
            }
        }
        gpu.wait()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raw::{Negative, RawFile};

    const SIZE: [usize; 2] = [420, 700];
    const AREA: [[usize; 2]; 2] = [[5, 3], [415, 697]];
    const CROP: [[usize; 2]; 2] = [[6, 3], [409, 680]];
    /// What the tests use for all sensors, see `Negative::from_bayer`.
    const WB: [f32; 3] = [2.0, 1.0, 1.5];

    /// The camera colors of a scene with soft waves, fine stripes and a hard edge.
    fn scene(x: usize, y: usize) -> [f32; 3] {
        let (x, y) = (x as f32, y as f32);
        let light = 0.32 + 0.1 * (x * 0.05).sin() + 0.1 * (y * 0.031 + x * 0.01).cos();
        let stripes = if y > 400.0 { 0.1 * (x * 1.9 + y * 0.9).sin() } else { 0.0 };
        let edge = if x + y * 0.3 > 330.0 { 0.3 } else { 1.0 };
        let v = (light + stripes) * edge;
        [v * 0.5, v, v * 0.6 + 0.02 * (1.0 + (x * 0.02).sin())]
    }

    fn sensor(at: [usize; 2], crop: [[usize; 2]; 2], scene: impl Fn(usize, usize) -> [f32; 3]) -> Negative {
        let color = |x: usize, y: usize| color_at((x + at[0]) as i32, (y + at[1]) as i32);
        let pattern: String = (0..36).map(|i| ["R", "G", "B"][color(i % 6, i / 6)]).collect();
        let data = (0..SIZE[0] * SIZE[1]).map(|i| {
            let (x, y) = (i % SIZE[0], i / SIZE[0]);
            // Nonsense where no light falls.
            let dark = x < AREA[0][0] || y < AREA[0][1] || x >= AREA[1][0] || y >= AREA[1][1];
            if dark { 0 } else { (scene(x, y)[color(x, y)] * 16000.0 + 100.0).round() as u16 }
        });
        Negative::from_bayer(&pattern, SIZE, AREA, crop, data.collect())
    }

    fn develop(gpu: &Gpu, negative: &Negative) -> Vec<[f32; 4]> {
        assert!(negative.sensor().unwrap().xtrans.is_some());
        let image = gpu.upload_raw(negative).unwrap();
        gpu.pixels(&image).unwrap()
    }

    /// The typical difference on a scale like a square root, and the largest one.
    fn error(pixels: impl Iterator<Item = [f32; 3]>, truth: impl Fn(usize) -> [f32; 3]) -> (f32, f32) {
        let (mut sum, mut most, mut count) = (0.0f64, 0.0f32, 0.0f64);
        for (i, pixel) in pixels.enumerate() {
            let truth = truth(i);
            for c in 0..3 {
                let off = pixel[c].max(0.0).sqrt() - truth[c].max(0.0).sqrt();
                sum += f64::from(off * off);
                most = most.max(off.abs());
                count += 1.0;
            }
        }
        ((sum / count).sqrt() as f32, most)
    }

    #[test]
    fn all_places_in_the_pattern_give_the_scene_back_better_than_on_the_processor() {
        let Ok(gpu) = Gpu::headless() else { return };
        let width = CROP[1][0] - CROP[0][0];
        let truth = |i: usize| scene(CROP[0][0] + i % width, CROP[0][1] + i / width);
        for at in [[0, 0], [1, 0], [2, 1], [0, 2], [4, 3], [5, 5]] {
            let negative = sensor(at, CROP, scene);
            let (typical, most) = error(develop(&gpu, &negative).iter().map(|p| [p[0], p[1], p[2]]), truth);
            let simple = negative.frame().unwrap();
            let (typical_simple, _) = error(simple.pixels.iter().map(|p| [0, 1, 2].map(|c| p[c].to_f32())), truth);
            println!("{at:?}: {typical} {most}, processor {typical_simple}");
            assert!(typical < typical_simple * 0.85, "{at:?}: {typical} {typical_simple}");
            assert!(typical < 0.02 && most < 0.3, "{at:?}: {typical} {most}");
        }
    }

    #[test]
    fn plain_areas_stay_plain_up_to_the_edge_and_when_clipped() {
        let Ok(gpu) = Gpu::headless() else { return };
        for color in [[1.0; 3], [0.2, 0.4, 0.3], [0.5, 0.02, 0.01], [0.0; 3], [-0.004, -0.002, -0.003]] {
            for pixel in develop(&gpu, &sensor([4, 1], CROP, |_, _| color)) {
                for c in 0..3 {
                    assert!((pixel[c] - color[c]).abs() < 1.5e-3, "{pixel:?} {color:?}");
                }
            }
        }
    }

    #[test]
    fn strips_have_no_seams() {
        let Ok(gpu) = Gpu::headless() else { return };
        const LOWER: usize = 50;
        let whole = develop(&gpu, &sensor([2, 5], CROP, scene));
        let mut crop = CROP;
        crop[0][1] += LOWER;
        let part = develop(&gpu, &sensor([2, 5], crop, scene));
        let width = CROP[1][0] - CROP[0][0];
        let differs = part.iter().zip(&whole[LOWER * width..]).position(|(a, b)| a != b);
        assert_eq!(differs.map(|i| [i % width, i / width]), None);
    }

    /// Photos from other cameras, made small so that every pixel has all its colors, as an X-Trans
    /// sensor would see them. `LATENT_PHOTOS` lists files, separated by `|`. Prints how close this and
    /// the processor get (PSNR on a scale like a square root) for different amounts of noise. With
    /// `LATENT_FIT`, writes the small photos to that folder instead, for `tools/fit-xtrans.py`.
    #[test]
    #[ignore = "needs photos"]
    fn on_photos() {
        const SHRINK: usize = 3;
        let gpu = Gpu::headless().unwrap();
        let photos = std::env::var("LATENT_PHOTOS").expect("LATENT_PHOTOS=FILE|FILE");
        for path in photos.split('|').map(std::path::Path::new) {
            let name = path.file_stem().unwrap().to_string_lossy();
            let frame = Negative::new(RawFile::open(path).unwrap().decode().unwrap()).unwrap().frame().unwrap();
            let stride = frame.width as usize;
            let (width, height) = (stride / SHRINK, frame.height as usize / SHRINK);
            let small = (0..width * height).map(|i| {
                let from = i / width * SHRINK * stride + i % width * SHRINK;
                [0, 1, 2].map(|c| {
                    let all = (0..SHRINK * SHRINK).map(|j| frame.pixels[from + j / SHRINK * stride + j % SHRINK][c].to_f32());
                    all.sum::<f32>() / (SHRINK * SHRINK) as f32 * frame.color.wb[c]
                })
            });
            let small: Vec<[f32; 3]> = small.collect();
            if let Ok(to) = std::env::var("LATENT_FIT") {
                let bytes = [cast_slice(&[width as f32, height as f32]), cast_slice::<_, u8>(&small)].concat();
                std::fs::write(std::path::Path::new(&to).join(format!("{name}.f32")), bytes).unwrap();
                continue;
            }
            let mut line = format!("{name:<44}");
            for noise in [0.0, 0.0008, 0.005] {
                let mut state = 1u32;
                let mut random = || {
                    state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                    (state >> 8) as f32 / (1 << 24) as f32
                };
                let data = small.iter().enumerate().map(|(i, pixel)| {
                    let c = color_at((i % width) as i32, (i / width) as i32);
                    // The sum of 12 random numbers is close to a normal distribution.
                    let off = (0..12).map(|_| random()).sum::<f32>() - 6.0;
                    let light = pixel[c] + off * (noise * pixel[c].max(0.0) + 4.0 * noise * noise).sqrt();
                    (light / WB[c] * 16000.0 + 100.0).round() as u16
                });
                let all = [[0, 0], [width, height]];
                let pattern = std::str::from_utf8(PATTERN).unwrap();
                let negative = Negative::from_bayer(pattern, [width, height], all, all, data.collect());
                let truth = |i: usize| small[i].map(|v| v.min(1.0));
                let seen = |pixel: [f32; 3]| std::array::from_fn(|c| (pixel[c] * WB[c]).min(1.0));
                let psnr = |(typical, _): (f32, f32)| -20.0 * typical.log10();
                let here = develop(&gpu, &negative).into_iter().map(|p| seen([p[0], p[1], p[2]]));
                let here = psnr(error(here, truth));
                let there = negative.frame().unwrap().pixels;
                let there = psnr(error(there.into_iter().map(|p| seen([0, 1, 2].map(|c| p[c].to_f32()))), truth));
                line += &format!("  {here:.2} dB, processor {there:.2} ({:+.2})", here - there);
            }
            println!("{line}");
        }
    }
}

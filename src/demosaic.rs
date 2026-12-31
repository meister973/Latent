//! Turns the values of a Bayer sensor into a photo on the graphics card, see `demosaic.wgsl`. The
//! sensor data goes there strip by strip, so a photo needs little memory on its way.

use std::sync::OnceLock;

use anyhow::Result;
use bytemuck::{Pod, Zeroable, bytes_of, cast_slice};
use eframe::wgpu;

use crate::{
    gpu::{Gpu, RAW_FORMAT},
    raw::Sensor,
};

/// Rows of the photo that are made at once. Twice as many take 35 MB more and are not faster.
const ROWS: u32 = 128;
/// How far away the steps look for one pixel, all together. Even, to keep the pattern.
const BORDER: u32 = 16;
/// How much wider than the photo the textures are.
pub const MARGIN: u32 = 2 * BORDER;

const VALUE: wgpu::TextureFormat = wgpu::TextureFormat::R32Float;
const DIFFERENCES: wgpu::TextureFormat = wgpu::TextureFormat::Rg32Float;
const STATISTICS: wgpu::TextureFormat = wgpu::TextureFormat::Rgba32Float;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Params {
    black: [f32; 4],
    scale: [f32; 4],
    color: [u32; 4],
    wb: [f32; 4],
    origin: [i32; 2],
    data: [i32; 2],
    first: [i32; 2],
    last: [i32; 2],
    top: [i32; 2],
    padding: [i32; 2],
}

/// Made for the first photo.
#[derive(Default)]
pub(crate) struct Demosaic(OnceLock<[wgpu::RenderPipeline; 5]>);

impl Demosaic {
    fn pipelines(&self, gpu: &Gpu) -> &[wgpu::RenderPipeline; 5] {
        self.0.get_or_init(|| {
            let shader = gpu.device.create_shader_module(wgpu::include_wgsl!("demosaic.wgsl"));
            let steps = [
                ("fs_values", VALUE),
                ("fs_differences", DIFFERENCES),
                ("fs_statistics", STATISTICS),
                ("fs_green", VALUE),
                ("fs_colors", RAW_FORMAT),
            ];
            gpu.drawings(&shader, steps)
        })
    }

    /// Fills the largest copy of `photo`.
    pub fn run(&self, gpu: &Gpu, sensor: &Sensor, wb: [f32; 4], photo: &wgpu::Texture) -> Result<()> {
        let [values_step, differences_step, statistics_step, green_step, colors_step] = self.pipelines(gpu);
        let (width, height) = (photo.width(), photo.height());
        let [left, top] = sensor.crop.map(|v| v as i32);
        let first = sensor.first.map(|v| v as i32);
        let last = sensor.last.map(|v| v as i32);
        let border = BORDER as i32;

        let columns = (left - border).max(first[0])..(left + width as i32 + border).min(last[0] + 1);
        let rows_most = ROWS.min(height) + 2 * BORDER;
        let texture = |label, format, width, more| {
            gpu.device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d { width, height: rows_most, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | more,
                view_formats: &[],
            })
        };
        let drawn = wgpu::TextureUsages::RENDER_ATTACHMENT;
        let strip = width + 2 * BORDER;
        let data = texture("sensor", wgpu::TextureFormat::R16Uint, columns.len() as u32, wgpu::TextureUsages::COPY_DST);
        let data_view = data.create_view(&Default::default());
        let [values, differences, statistics, greens] = [
            ("values", VALUE),
            ("differences", DIFFERENCES),
            ("statistics", STATISTICS),
            ("green", VALUE),
        ]
        .map(|(label, format)| texture(label, format, strip, drawn).create_view(&Default::default()));
        let target = photo.create_view(&wgpu::TextureViewDescriptor { mip_level_count: Some(1), ..Default::default() });

        let mut last_strip = None;
        for start in (0..height).step_by(ROWS as usize) {
            let count = ROWS.min(height - start);
            let from = top + start as i32 - border;
            let rows = from.max(first[1])..(from + (count + 2 * BORDER) as i32).min(last[1] + 1);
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
                scale: std::array::from_fn(|i| sensor.gain[i] * wb[sensor.colors[i] as usize]),
                color: sensor.colors,
                wb,
                origin: [left - border, from],
                data: [columns.start, rows.start],
                first,
                last,
                top: [border, border - start as i32],
                padding: [0; 2],
            };
            let params = gpu.uniform(bytes_of(&params));
            let mut encoder = gpu.device.create_command_encoder(&Default::default());
            let strip_area = [0, 0, strip, count + 2 * BORDER];
            let params = || (0, params.as_entire_binding());
            let view = |i, view| (i, wgpu::BindingResource::TextureView(view));
            for (pipeline, to, area, reads) in [
                (values_step, &values, strip_area, &[params(), view(1, &data_view)][..]),
                (differences_step, &differences, strip_area, &[params(), view(2, &values)]),
                (statistics_step, &statistics, strip_area, &[view(2, &values), view(3, &differences)]),
                (
                    green_step,
                    &greens,
                    strip_area,
                    &[params(), view(2, &values), view(3, &differences), view(4, &statistics)],
                ),
                (colors_step, &target, [0, start, width, count], &[params(), view(2, &values), view(5, &greens)]),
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
    use crate::raw::Negative;

    const SIZE: [usize; 2] = [420, 700];
    const AREA: [[usize; 2]; 2] = [[5, 3], [415, 697]];
    const CROP: [[usize; 2]; 2] = [[6, 3], [409, 680]];

    /// The camera colors of a scene with soft waves, fine stripes and a hard edge.
    fn scene(x: usize, y: usize) -> [f32; 3] {
        let (x, y) = (x as f32, y as f32);
        let light = 0.32 + 0.1 * (x * 0.05).sin() + 0.1 * (y * 0.031 + x * 0.01).cos();
        let stripes = if y > 400.0 { 0.1 * (x * 1.9 + y * 0.9).sin() } else { 0.0 };
        let edge = if x + y * 0.3 > 330.0 { 0.3 } else { 1.0 };
        let v = (light + stripes) * edge;
        [v * 0.5, v, v * 0.6 + 0.02 * (1.0 + (x * 0.02).sin())]
    }

    fn sensor(pattern: &str, scene: impl Fn(usize, usize) -> [f32; 3]) -> Negative {
        let data = (0..SIZE[0] * SIZE[1]).map(|i| {
            let (x, y) = (i % SIZE[0], i / SIZE[0]);
            let color = "RGB".find(&pattern[y % 2 * 2 + x % 2..][..1]).unwrap();
            // Nonsense where no light falls.
            let dark = x < AREA[0][0] || y < AREA[0][1] || x >= AREA[1][0] || y >= AREA[1][1];
            if dark { 0 } else { (scene(x, y)[color] * 16000.0 + 100.0).round() as u16 }
        });
        Negative::from_bayer(pattern, SIZE, AREA, CROP, data.collect())
    }

    fn develop(gpu: &Gpu, negative: &Negative) -> Vec<[f32; 4]> {
        let image = gpu.upload_raw(negative).unwrap();
        gpu.pixels(&image).unwrap()
    }

    /// On a scale like a square root, and the largest difference.
    fn error(pixels: impl Iterator<Item = [f32; 3]>) -> (f32, f32) {
        let width = CROP[1][0] - CROP[0][0];
        let (mut sum, mut most, mut count) = (0.0f32, 0.0f32, 0.0f32);
        for (i, pixel) in pixels.enumerate() {
            let truth = scene(CROP[0][0] + i % width, CROP[0][1] + i / width);
            for c in 0..3 {
                let off = pixel[c].max(0.0).sqrt() - truth[c].sqrt();
                sum += off * off;
                most = most.max(off.abs());
                count += 1.0;
            }
        }
        ((sum / count).sqrt(), most)
    }

    #[test]
    fn all_patterns_give_the_scene_back_better_than_on_the_processor() {
        let Ok(gpu) = Gpu::headless() else { return };
        for pattern in ["RGGB", "GRBG", "GBRG", "BGGR"] {
            let negative = sensor(pattern, scene);
            assert!(negative.sensor().is_some());
            let (typical, most) = error(develop(&gpu, &negative).iter().map(|p| [p[0], p[1], p[2]]));
            let simple = negative.frame().unwrap();
            let (typical_simple, _) = error(simple.pixels.iter().map(|p| [0, 1, 2].map(|c| p[c].to_f32())));
            assert!(typical < typical_simple * 0.85, "{pattern}: {typical} {typical_simple}");
            assert!(typical < 0.01 && most < 0.25, "{pattern}: {typical} {most}");
        }
    }

    #[test]
    fn photos_that_barely_fit_the_graphics_card_are_done_by_the_processor() {
        let Ok(gpu) = Gpu::headless() else { return };
        let negative = sensor("RGGB", scene);
        let simple = negative.frame().unwrap();
        let is_simple = |max| {
            let image = gpu.upload_raw_within(&negative, max).unwrap();
            let pixels = gpu.pixels(&image).unwrap();
            pixels.iter().zip(&simple.pixels).all(|(a, b)| (0..3).all(|c| a[c] == b[c].to_f32()))
        };
        assert!(is_simple(negative.width + MARGIN - 1));
        assert!(!is_simple(negative.width + MARGIN));
    }

    #[test]
    fn plain_areas_stay_plain_up_to_the_edge_and_when_clipped() {
        let Ok(gpu) = Gpu::headless() else { return };
        for color in [[1.0; 3], [0.2, 0.4, 0.3], [0.0; 3], [-0.004, -0.002, -0.003]] {
            for pixel in develop(&gpu, &sensor("GRBG", |_, _| color)) {
                for c in 0..3 {
                    assert!((pixel[c] - color[c]).abs() < 1.5e-3, "{pixel:?} {color:?}");
                }
            }
        }
    }
}

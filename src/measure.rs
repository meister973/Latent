//! Measures a photo on the graphics card: how noisy it is, so that the noise sliders do the same at
//! every ISO, and a small copy for [`crate::auto::Proxy`]. Only the results come back.

use std::sync::OnceLock;

use anyhow::Result;
use bytemuck::{Pod, Zeroable, bytes_of};
use eframe::wgpu;

use crate::{gpu::Gpu, raw::ColorParams};

/// Squares of this many pixels are looked at, one in every `STEP` x `STEP`.
const BLOCK: u32 = 16;
const STEP: u32 = 64;
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba32Float;

/// Standard deviations of brightness and of color in flat areas, after a square root that makes
/// noise equally strong in dark and bright areas.
pub type Noise = [f32; 2];

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Params {
    wb: [f32; 4],
    step: [i32; 2],
    unit: f32,
    padding: f32,
}

/// Made for the first photo.
#[derive(Default)]
pub(crate) struct Measure(OnceLock<[wgpu::RenderPipeline; 2]>);

impl Measure {
    fn pipelines(&self, gpu: &Gpu) -> &[wgpu::RenderPipeline; 2] {
        self.0.get_or_init(|| {
            let shader = gpu.device.create_shader_module(wgpu::include_wgsl!("measure.wgsl"));
            ["fs_shrink", "fs_noise"].map(|entry| gpu.drawing(&shader, entry, FORMAT))
        })
    }

    /// The averages of `width` x `height` squares of `step` pixels, starting in the corner.
    pub fn shrink(&self, gpu: &Gpu, photo: &wgpu::Texture, step: u32, [width, height]: [u32; 2]) -> Result<Vec<[f32; 4]>> {
        self.run(gpu, 0, photo, [1.0; 4], 1.0, step, [width, height])
    }

    /// The noise of the flattest areas: elsewhere it can't be told from detail.
    pub fn noise(&self, gpu: &Gpu, photo: &wgpu::Texture, color: &ColorParams) -> Result<Noise> {
        let (width, height) = (photo.width(), photo.height());
        if width.min(height) < BLOCK {
            return Ok([0.0; 2]);
        }
        let count = [width, height].map(|side| (side - BLOCK) / STEP + 1);
        let mut blocks = self.run(gpu, 1, photo, color.wb, color.unit(), STEP, count)?;
        blocks.retain(|block| block[2] > 0.0);
        let at = blocks.len() / 5;
        Ok(std::array::from_fn(|i| {
            if blocks.is_empty() {
                return 0.0;
            }
            blocks.select_nth_unstable_by(at, |a, b| a[i].total_cmp(&b[i])).1[i]
        }))
    }

    fn run(
        &self,
        gpu: &Gpu,
        which: usize,
        photo: &wgpu::Texture,
        wb: [f32; 4],
        unit: f32,
        step: u32,
        [width, height]: [u32; 2],
    ) -> Result<Vec<[f32; 4]>> {
        let target = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("measured"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let params = gpu.uniform(bytes_of(&Params { wb, step: [step as i32; 2], unit, padding: 0.0 }));
        let row_bytes = (width * 16).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("measured"),
            size: u64::from(row_bytes) * u64::from(height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let source = photo.create_view(&wgpu::TextureViewDescriptor { mip_level_count: Some(1), ..Default::default() });
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        gpu.draw(
            &mut encoder,
            &self.pipelines(gpu)[which],
            &target.create_view(&Default::default()),
            [0, 0, width, height],
            &[(0, params.as_entire_binding()), (1, wgpu::BindingResource::TextureView(&source))],
        );
        encoder.copy_texture_to_buffer(
            target.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row_bytes), rows_per_image: None },
            },
            target.size(),
        );
        gpu.queue.submit([encoder.finish()]);
        let bytes = gpu.read(&buffer)?;
        let rows = bytes.chunks_exact(row_bytes as usize);
        let number = |bytes: &[u8; 4]| f32::from_le_bytes(*bytes);
        let pixels = rows.flat_map(|row| row[..width as usize * 16].as_chunks::<16>().0);
        Ok(pixels.map(|pixel| {
            let parts = pixel.as_chunks::<4>().0;
            std::array::from_fn(|i| number(&parts[i]))
        }).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{auto::Proxy, raw::{Flips, RawFrame}};

    fn frame(width: usize, height: usize, pixel: impl FnMut(usize) -> [f32; 4]) -> RawFrame {
        RawFrame {
            width: width as u32,
            height: height as u32,
            pixels: (0..width * height).map(pixel).map(|p| p.map(half::f16::from_f32)).collect(),
            color: ColorParams::PICTURE,
            orientation: Flips::default(),
            camera: String::new(),
        }
    }

    #[test]
    fn finds_the_noise_and_ignores_detail_and_slopes() {
        let Ok(gpu) = Gpu::headless() else { return };
        const DARK: f32 = 0.004;
        let width = 640;
        let mut seed = 1u32;
        let mut random = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 8) as f32 / (1 << 24) as f32 - 0.5
        };
        for sigma in [0.0, 0.01, 0.04] {
            let photo = frame(width, 256, |i| {
                let (x, y) = (i % width, i / width);
                let detail = if x > 400 { ((x * 7 + y * 5) % 11) as f32 * 0.02 } else { 0.0 };
                let clean: f32 = 0.4 + x as f32 * 2e-4 + detail;
                let noise = random() * 12f32.sqrt() * sigma; // the same in all channels
                [(clean + noise).powi(2) - DARK; 4]
            });
            let [gray, color] = gpu.upload_frame(&photo).unwrap().noise();
            assert!((gray - sigma).abs() < sigma * 0.1 + 1e-3, "{sigma} {gray}");
            assert!(color < 1e-3, "{color}");
        }
    }

    /// The noise of real photos, which decides what raws start with. `LATENT_PHOTOS` lists files, separated by `|`.
    #[test]
    #[ignore = "needs photos"]
    fn the_noise_of_photos() {
        let gpu = Gpu::headless().unwrap();
        for path in std::env::var("LATENT_PHOTOS").expect("LATENT_PHOTOS=FILE|FILE").split('|') {
            let photo = crate::open::develop(&gpu, std::path::Path::new(path), &|| true);
            match photo {
                Ok(Some((_, image))) => {
                    let [gray, color] = image.noise();
                    println!("{gray:.4} {color:.4}  {path}");
                }
                _ => println!("not opened  {path}"),
            }
        }
    }

    #[test]
    fn the_small_copy_is_the_same_as_on_the_processor() {
        let Ok(gpu) = Gpu::headless() else { return };
        let photo = frame(1000, 731, |i| [(i % 1000) as f32 / 1000.0, (i / 1000) as f32 / 731.0, 0.25, 0.0]);
        let there = gpu.proxy(&gpu.upload_frame(&photo).unwrap()).unwrap();
        let here = Proxy::from_raw(&photo);
        for i in 0..100 {
            let at = [i as f32 / 100.0, (i * 7 % 100) as f32 / 100.0];
            let (there, here) = (there.at(at), here.at(at));
            assert!((0..4).all(|c| (there[c] - here[c]).abs() < 1e-3), "{at:?} {there:?} {here:?}");
        }
    }
}
